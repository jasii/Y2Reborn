//! Build playable pages from verified sync records. No dependency on the HTTP cache.
use super::*;
use reborn_core::sort::{sort_key, SortAs};

#[derive(Default)]
pub(super) struct Library {
    songs: HashMap<String, NdSong>,
    pub(super) covers: HashMap<String, PathBuf>,
    search: HashMap<String, String>,
    pub(super) albums: Vec<NdAlbum>,
    pub(super) artists: Vec<NdArtist>,
    playlists: Vec<NdPlaylist>,
    order: HashMap<String, Vec<String>>,
}

fn legacy(path: &Path, row: &mut NdSong, track: Option<&Track>) {
    if let Some(t) = track {
        row.title.clone_from(&t.title);
        row.artist.clone_from(&t.artist);
        row.album.clone_from(&t.album);
        row.album_artist.clone_from(&t.album_artist);
        row.seconds = (t.duration_ms / 1000) as u32;
        row.track = Some(t.track);
        row.disc = Some(t.disc);
    }
    let part = |i| {
        path.ancestors()
            .nth(i)
            .and_then(Path::file_name)
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    };
    if row.title.is_empty() {
        row.title = path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
    }
    if row.album.is_empty() {
        row.album = part(1);
    }
    if row.artist.is_empty() {
        row.artist = part(2);
    }
    row.suffix = path
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
}

impl Library {
    pub(super) fn build(groups: &mut [sync::Synced], tracks: &[Track]) -> Self {
        let mut lib = Self::default();
        let tags: HashMap<_, _> = if groups
            .iter()
            .any(|g| g.tracks.iter().any(|(_, s)| s.title.is_empty()))
        {
            tracks.iter().map(|t| (t.path.as_path(), t)).collect()
        } else {
            HashMap::new()
        };
        // Album groups take priority over playlist-derived album membership.
        groups.sort_by_key(|g| g.kind == sync::Kind::Playlist);
        let mut artists = HashMap::<String, NdArtist>::new();
        let mut albums = HashMap::<String, NdAlbum>::new();
        let mut explicit = HashSet::new();
        for group in groups {
            let playlist = group.kind == sync::Kind::Playlist;
            if !playlist {
                explicit.insert(group.id.clone());
            }
            group.complete &= group.tracks.len() == group.songs;
            let mut order = Vec::new();
            let mut seconds = 0u32;
            for (path, mut row) in std::mem::take(&mut group.tracks) {
                if row.title.is_empty() {
                    legacy(&path, &mut row, tags.get(path.as_path()).copied());
                }
                if let Some(parent) = path.parent() {
                    let cover = parent.join(sync::COVER_FILE);
                    let id = row
                        .cover_art
                        .clone()
                        .unwrap_or_else(|| format!("local-cover-{}", row.id));
                    if lib.covers.contains_key(&id) || cover.is_file() {
                        row.cover_art = Some(id.clone());
                        lib.covers.insert(id, cover);
                    }
                }
                order.push(row.id.clone());
                seconds = seconds.saturating_add(row.seconds);
                if lib.songs.contains_key(&row.id) {
                    continue;
                }
                if !playlist {
                    row.album.clone_from(&group.name);
                    row.links.album = Some(group.id.clone());
                    if !group.artist.is_empty() {
                        row.album_artist.clone_from(&group.artist);
                    }
                }
                let artist = if row.album_artist.is_empty() {
                    row.artist.clone()
                } else {
                    row.album_artist.clone()
                };
                let artist_id = row
                    .links
                    .artist
                    .get_or_insert_with(|| {
                        format!("local-artist-{:x}", reborn_core::logo_key(&artist))
                    })
                    .clone();
                let album_id = row
                    .links
                    .album
                    .get_or_insert_with(|| {
                        format!(
                            "local-album-{:x}",
                            reborn_core::logo_key(&format!("{artist}\n{}", row.album))
                        )
                    })
                    .clone();
                let album = albums.entry(album_id.clone()).or_insert_with(|| {
                    artists
                        .entry(artist_id.clone())
                        .or_insert_with(|| NdArtist {
                            starred: false,
                            id: artist_id.clone(),
                            name: artist.clone(),
                            albums: 0,
                            cover: row.cover_art.clone(),
                        })
                        .albums += 1;
                    NdAlbum {
                        starred: false,
                        id: album_id.clone(),
                        title: row.album.clone(),
                        artist,
                        artist_id: Some(artist_id),
                        year: row.year,
                        songs: 0,
                        cover: row.cover_art.clone(),
                    }
                });
                album.songs += 1;
                if playlist && !explicit.contains(&album_id) {
                    lib.order
                        .entry(format!("album:{album_id}"))
                        .or_default()
                        .push(row.id.clone());
                }
                lib.search.insert(
                    row.id.clone(),
                    format!("{}\n{}\n{}", row.title, row.artist, row.album).to_lowercase(),
                );
                lib.songs.insert(row.id.clone(), row);
            }
            if playlist && !order.is_empty() {
                lib.playlists.push(NdPlaylist {
                    id: group.id.clone(),
                    name: group.name.clone(),
                    songs: order.len() as u32,
                    seconds,
                });
            }
            lib.order.insert(group.key.clone(), order);
        }
        for (key, ids) in &mut lib.order {
            if key
                .strip_prefix("album:")
                .is_some_and(|id| !explicit.contains(id))
            {
                ids.sort_by_key(|id| {
                    let s = &lib.songs[id];
                    (s.disc, s.track)
                });
            }
        }
        lib.albums = albums.into_values().collect();
        lib.artists = artists.into_values().collect();
        lib.albums
            .sort_by_cached_key(|a| sort_key(&a.title, SortAs::Title));
        lib.artists
            .sort_by_cached_key(|a| sort_key(&a.name, SortAs::Artist));
        lib.playlists.sort_by_cached_key(|p| p.name.to_lowercase());
        lib
    }

    pub(super) fn songs(&self, key: &str) -> Vec<NdSong> {
        self.order
            .get(key)
            .into_iter()
            .flatten()
            .filter_map(|id| self.songs.get(id).cloned())
            .collect()
    }

    pub(super) fn group_star(&mut self, artist: bool, id: &str, starred: bool) {
        if artist {
            if let Some(a) = self.artists.iter_mut().find(|a| a.id == id) {
                a.starred = starred;
            }
        } else if let Some(a) = self.albums.iter_mut().find(|a| a.id == id) {
            a.starred = starred;
        }
    }
    pub(super) fn star(&mut self, song: &str, starred: bool) {
        if let Some(row) = self.songs.get_mut(song) {
            row.links.starred = starred;
        }
    }

    pub(super) fn read(&self, b: &Browse) -> Delivered {
        match b {
            Browse::Genres => {
                let mut names: Vec<_> = self
                    .songs
                    .values()
                    .map(|s| s.genre.clone())
                    .filter(|s| !s.trim().is_empty() && !s.contains(char::is_control))
                    .collect();
                names.sort_by_cached_key(|s| s.to_lowercase());
                names.dedup();
                Delivered::Genres(names)
            }
            Browse::Tracks { genre, offset } => {
                let mut songs = self.matching(|s| genre.is_empty() || s.genre == *genre);
                songs.sort_by_cached_key(|s| (s.title.to_lowercase(), s.id.clone()));
                Delivered::Playlist {
                    id: format!("tracks:{offset}:{genre}"),
                    page: NdSongs {
                        songs,
                        ..Default::default()
                    },
                }
            }
            Browse::Artists => Delivered::Artists(self.artists.clone()),
            Browse::Artist(id) => Delivered::Artist {
                id: id.clone(),
                albums: self
                    .albums
                    .iter()
                    .filter(|a| a.artist_id.as_ref() == Some(id))
                    .cloned()
                    .collect(),
            },
            Browse::AlbumList { kind, .. } => Delivered::AlbumList {
                kind: *kind,
                offset: 0,
                albums: self.albums.clone(),
                more: false,
            },
            Browse::Album(id) => {
                let a = self.albums.iter().find(|a| a.id == raw(id));
                Delivered::Album {
                    id: id.clone(),
                    page: NdSongs {
                        songs: self.songs(&format!("album:{}", raw(id))),
                        artist: a.map(|a| a.artist.clone()).unwrap_or_default(),
                        cover: a.and_then(|a| a.cover.clone()),
                        year: a.and_then(|a| a.year),
                    },
                }
            }
            Browse::Playlists => Delivered::Playlists(self.playlists.clone()),
            Browse::Playlist(id) => Delivered::Playlist {
                id: id.clone(),
                page: NdSongs {
                    songs: self.songs(&format!("playlist:{}", raw(id))),
                    ..Default::default()
                },
            },
            Browse::Favorites => Delivered::Favorites(NdFound {
                artists: self.artists.iter().filter(|a| a.starred).cloned().collect(),
                albums: self.albums.iter().filter(|a| a.starred).cloned().collect(),
                songs: self.matching(|s| s.links.starred),
            }),
            Browse::Search(q) => {
                let needle = q.to_lowercase();
                let hit = |s: &str| s.to_lowercase().contains(&needle);
                Delivered::Search {
                    query: q.clone(),
                    found: NdFound {
                        songs: self.matching(|s| self.search[&s.id].contains(&needle)),
                        artists: self
                            .artists
                            .iter()
                            .filter(|a| hit(&a.name))
                            .cloned()
                            .collect(),
                        albums: self
                            .albums
                            .iter()
                            .filter(|a| hit(&a.title) || hit(&a.artist))
                            .cloned()
                            .collect(),
                    },
                }
            }
        }
    }

    pub(super) fn by_artist(&self, id: &str) -> Vec<NdSong> {
        self.albums
            .iter()
            .filter(|a| a.artist_id.as_deref() == Some(id))
            .flat_map(|a| self.songs(&format!("album:{}", raw(&a.id))))
            .collect()
    }
    pub(super) fn matching(&self, include: impl Fn(&NdSong) -> bool) -> Vec<NdSong> {
        let mut rows: Vec<_> = self
            .songs
            .values()
            .filter(|s| include(s))
            .cloned()
            .collect();
        rows.sort_by_cached_key(|s| s.title.to_lowercase());
        rows
    }
}

pub(super) fn raw(id: &str) -> &str {
    id.strip_prefix("saved:").unwrap_or(id)
}
pub(super) fn local(b: &Browse) -> bool {
    matches!(b,Browse::Album(id)|Browse::Playlist(id) if id.starts_with("saved:"))
        || matches!(b,Browse::Artist(id) if id.starts_with("local-artist-"))
        || matches!(b,Browse::Album(id) if id.starts_with("local-album-"))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn playlist() -> sync::Synced {
        let tracks = ["b", "a", "b"]
            .into_iter()
            .map(|id| {
                (
                    PathBuf::new(),
                    NdSong {
                        id: id.into(),
                        title: format!("Track {id}"),
                        artist: "Port".into(),
                        album: "Blue".into(),
                        track: Some(if id == "a" { 1 } else { 2 }),
                        ..Default::default()
                    },
                )
            })
            .collect();
        sync::Synced {
            key: "playlist:mix".into(),
            id: "mix".into(),
            name: "Mix".into(),
            kind: sync::Kind::Playlist,
            artist: String::new(),
            songs: 3,
            complete: true,
            synced_at: 42,
            tracks,
        }
    }

    #[test]
    fn playlist_repeats_survive_but_library_and_search_are_unique() {
        let lib = Library::build(&mut [playlist()], &[]);
        let Delivered::Playlist { page, .. } = lib.read(&Browse::Playlist("mix".into())) else {
            panic!()
        };
        assert_eq!(
            page.songs.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            ["b", "a", "b"]
        );
        let Delivered::Search { found, .. } = lib.read(&Browse::Search("PORT".into())) else {
            panic!()
        };
        assert_eq!(found.songs.len(), 2);
        assert_eq!(found.artists.len(), 1);
        let Delivered::Artist { albums, .. } =
            lib.read(&Browse::Artist(found.artists[0].id.clone()))
        else {
            panic!()
        };
        assert_eq!(albums.len(), 1);
        let songs = lib.songs(&format!("album:{}", albums[0].id));
        assert_eq!(songs[0].id, "a");
        assert_eq!(songs.len(), 2);
    }

    #[test]
    fn old_sync_with_no_metadata_can_play_before_a_scan() {
        let mut group = playlist();
        group.tracks = vec![(
            PathBuf::from("Navidrome/Artist/Record/01 Track.flac"),
            NdSong {
                id: "a".into(),
                ..Default::default()
            },
        )];
        let lib = Library::build(std::slice::from_mut(&mut group), &[]);
        assert!(!group.complete);
        let songs = lib.songs("playlist:mix");
        assert_eq!(songs[0].artist, "Artist");
        assert_eq!(songs[0].album, "Record");
        assert_eq!(songs[0].title, "01 Track");
        assert_eq!(songs[0].id, "a");
    }
}
