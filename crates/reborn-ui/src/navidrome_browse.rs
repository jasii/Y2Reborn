//! Browsing a Navidrome library: what the server answered for each page, the page's state
//! while it is on the way, and what Select does on the Navidrome screens.
use crate::*;
use reborn_core::{
    AlbumKind, Browse, NavidromePlay, NavidromeRequest, NavidromeSyncItem, NavidromeWhat, QueueHow,
};
use std::collections::HashMap;

/// What a page says when Wi-Fi is off.
pub const OFFLINE: &str = "Connect to Wi-Fi first";

pub const TRACK_BATCH: u32 = 250;

// Reuse the song window and queue logic, keeping virtual lists out of playlist edits.
fn tracks_id(genre: &str, offset: u32) -> String {
    format!("tracks:{offset}:{genre}")
}
pub(crate) fn tracks_page(id: &str) -> Option<(&str, u32)> {
    let (offset, genre) = id.strip_prefix("tracks:")?.split_once(':')?;
    Some((genre, offset.parse().ok()?))
}

/// The first part of a cover's address in `Ui::take_wanted_logos`; the application fetches
/// what follows it from the server.
pub const COVER_PREFIX: &str = "navidrome:";

/// The thumbnail key and address of a cover, as `Ui::want_logo` takes them.
pub fn cover_address(cover: &str) -> (u64, String) {
    let address = format!("{COVER_PREFIX}{cover}");
    (reborn_core::logo_key(&address), address)
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct NdArtist {
    #[serde(default)]
    pub starred: bool,
    pub id: String,
    pub name: String,
    pub albums: u32,
    #[serde(default)]
    pub cover: Option<String>,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct NdAlbum {
    #[serde(default)]
    pub starred: bool,
    pub id: String,
    pub title: String,
    pub artist: String,
    #[serde(default)]
    pub artist_id: Option<String>,
    pub year: Option<i32>,
    pub songs: u32,
    pub cover: Option<String>,
}

/// A song as the pages carry it: everything a queue entry needs.
pub type NdSong = reborn_core::NavidromeSong;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct NdPlaylist {
    pub id: String,
    pub name: String,
    pub songs: u32,
    pub seconds: u32,
}

/// An album's or a playlist's songs with what its header shows.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct NdSongs {
    pub artist: String,
    pub year: Option<i32>,
    pub cover: Option<String>,
    pub songs: Vec<NdSong>,
}

/// What a search found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NdFound {
    pub artists: Vec<NdArtist>,
    pub albums: Vec<NdAlbum>,
    pub songs: Vec<NdSong>,
}

/// An answer from the server, ready to be shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Delivered {
    Genres(Vec<String>),
    Tracks {
        genre: String,
        offset: u32,
        songs: Vec<NdSong>,
    },
    Artists(Vec<NdArtist>),
    Artist {
        id: String,
        albums: Vec<NdAlbum>,
    },
    Album {
        id: String,
        page: NdSongs,
    },
    /// `more`: the server may hold albums after this batch.
    AlbumList {
        kind: AlbumKind,
        offset: u32,
        albums: Vec<NdAlbum>,
        more: bool,
    },
    Favorites(NdFound),
    Playlists(Vec<NdPlaylist>),
    Playlist {
        id: String,
        page: NdSongs,
    },
    Search {
        query: String,
        found: NdFound,
    },
}

/// A page's state: asked for, failed (with the words to show) or here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Load<T> {
    Loading,
    Failed(String),
    Ready(T),
}

/// One of the album lists: the batches so far.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NdAlbumList {
    by_artist: HashMap<String, usize>,
    pub albums: Vec<NdAlbum>,
    /// The first batch has arrived.
    pub loaded: bool,
    /// Why the last request failed.
    pub error: Option<String>,
    /// The server may hold more after the albums here.
    pub more: bool,
    /// A batch is on the way.
    pub asking: bool,
    /// Where the next batch starts (albums the server sent, repeats included).
    pub next: u32,
}

/// An album or playlist on the player.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncedItem {
    /// The sync manifest's key ("album:ID", "playlist:ID").
    pub key: String,
    pub playlist: bool,
    pub id: String,
    pub name: String,
    pub artist: String,
    pub songs: usize,
    /// Every song arrived.
    pub complete: bool,
    pub synced_at: u64,
}

/// What is on the player from Navidrome, and what the sync is doing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NdSync {
    pub(crate) items: Vec<SyncedItem>,
    keys: std::collections::HashSet<String>,
    /// "Syncing 3 of 12 \u{b7} Night Drive", "Waiting for Wi-Fi", why it stopped; `None` when idle.
    pub line: Option<String>,
    /// A job runs or waits (Cancel Sync is offered).
    pub active: bool,
}

impl NdSync {
    pub fn items(&self) -> &[SyncedItem] {
        &self.items
    }
    pub fn saved_playlist(&self, id: &str) -> Option<NavidromeSyncItem> {
        self.items
            .iter()
            .find(|i| i.playlist && i.id == id)
            .map(|i| NavidromeSyncItem {
                playlist: true,
                id: i.id.clone(),
                name: i.name.clone(),
            })
    }
    /// Rebuild on manifest changes, never once per drawn album.
    pub fn set_items(&mut self, items: Vec<SyncedItem>) {
        self.keys = items.iter().map(|i| i.key.clone()).collect();
        self.items = items;
    }

    pub fn has(&self, key: &str) -> bool {
        self.keys.contains(key)
    }
    pub fn album(&self, id: &str) -> bool {
        self.has(&format!("album:{id}"))
    }
    pub fn playlist(&self, id: &str) -> bool {
        self.has(&format!("playlist:{id}"))
    }
    /// The keys of the albums of `artist` on the player.
    pub fn albums_of(&self, artist: &str) -> Vec<String> {
        self.items
            .iter()
            .filter(|i| !i.playlist && i.artist == artist)
            .map(|i| i.key.clone())
            .collect()
    }
}

/// The most pages of one kind kept; a longer browse drops the others.
const KEPT: usize = 24;

#[derive(Clone, Debug, Default)]
pub struct NdBrowse {
    pub(crate) positions: crate::service_focus::Positions,
    artist_index: crate::pages::window::Letters,
    album_index: crate::pages::window::Letters,
    album_seconds: HashMap<String, u32>,
    playlist_seconds: HashMap<String, u32>,
    artists: Option<Load<Vec<NdArtist>>>,
    artist: HashMap<String, Load<Vec<NdAlbum>>>,
    album: HashMap<String, Load<NdSongs>>,
    lists: HashMap<AlbumKind, NdAlbumList>,
    playlists: Option<Load<Vec<NdPlaylist>>>,
    pub(crate) favorite_artists: Vec<NdArtist>,
    pub(crate) favorite_albums: Vec<NdAlbum>,
    pub retry_artist: Option<String>,
    pub group_stars: HashMap<(bool, String), bool>,
    pub(crate) genres: Option<Load<Vec<String>>>,
    track_index: HashMap<String, crate::pages::window::Letters>,
    pending_tracks: std::collections::HashSet<String>,
    failed_tracks: std::collections::HashSet<String>,
    pub(crate) more_tracks: std::collections::HashSet<String>,
    playlist: HashMap<String, Load<NdSongs>>,
    search: HashMap<String, Load<NdFound>>,
    /// Includes known server playlists only for choosing an offline edit target.
    pub offline_targets: Vec<NdPlaylist>,
    /// Albums and playlists on the player; kept when the pages are cleared.
    pub sync: NdSync,
}

fn put<T>(map: &mut HashMap<String, T>, key: &str, value: T) {
    if map.len() >= KEPT && !map.contains_key(key) {
        map.clear();
    }
    map.insert(key.to_owned(), value);
}

/// `Loading`, unless the page is here already (a page that is here stays while it is read again).
fn waiting<T>(old: Option<&Load<T>>) -> Option<Load<T>> {
    match old {
        Some(Load::Ready(_)) => None,
        _ => Some(Load::Loading),
    }
}

impl NdBrowse {
    /// Everything forgotten (sign out).
    pub fn clear(&mut self) {
        *self = NdBrowse {
            sync: std::mem::take(&mut self.sync),
            ..NdBrowse::default()
        };
    }

    pub fn set_starred(&mut self, song: &str, starred: bool) {
        let update = |songs: &mut [NdSong]| {
            for row in songs.iter_mut().filter(|row| row.id == song) {
                row.links.starred = starred;
            }
        };
        for state in self.album.values_mut().chain(self.playlist.values_mut()) {
            if let Load::Ready(page) = state {
                update(&mut page.songs);
            }
        }
        for state in self.search.values_mut() {
            if let Load::Ready(page) = state {
                update(&mut page.songs);
            }
        }
        if starred
            && matches!(self.playlist.get(""), Some(Load::Ready(page))
                if !page.songs.iter().any(|s| s.id == song))
        {
            self.playlist.remove("");
        }
        if !starred {
            if let Some(Load::Ready(page)) = self.playlist.get_mut("") {
                page.songs.retain(|row| row.id != song);
            }
        }
    }

    /// Forget only cached catalog pages. Playlists, search and downloads are separate.
    pub fn clear_catalog(&mut self) {
        self.artist_index = Default::default();
        self.album_index = Default::default();
        self.artists = None;
        self.artist.clear();
        self.album_seconds.clear();
        self.album.clear();
        self.lists.remove(&AlbumKind::AlphabeticalByName);
    }

    /// A request goes out: show Loading where nothing is shown yet.
    pub fn asking(&mut self, browse: &Browse) {
        match browse {
            Browse::Genres => {
                if let Some(state) = waiting(self.genres.as_ref()) {
                    self.genres = Some(state);
                }
            }
            Browse::Tracks { genre, offset } => {
                let id = tracks_id(genre, 0);
                self.failed_tracks.remove(&id);
                if *offset != 0 {
                    self.pending_tracks.insert(id);
                    return;
                }
                if let Some(state) = waiting(self.playlist.get(&id)) {
                    put(&mut self.playlist, &id, state);
                }
            }
            Browse::Favorites => {
                if let Some(state) = waiting(self.playlist.get("")) {
                    put(&mut self.playlist, "", state);
                }
            }
            Browse::Artists => {
                if let Some(state) = waiting(self.artists.as_ref()) {
                    self.artists = Some(state);
                }
            }
            Browse::Playlists => {
                if let Some(state) = waiting(self.playlists.as_ref()) {
                    self.playlists = Some(state);
                }
            }
            Browse::Artist(id) => {
                if let Some(state) = waiting(self.artist.get(id)) {
                    put(&mut self.artist, id, state);
                }
            }
            Browse::Album(id) => {
                if let Some(state) = waiting(self.album.get(id)) {
                    put(&mut self.album, id, state);
                }
            }
            Browse::Playlist(id) => {
                if let Some(state) = waiting(self.playlist.get(id)) {
                    put(&mut self.playlist, id, state);
                }
            }
            Browse::Search(query) => {
                if let Some(state) = waiting(self.search.get(query)) {
                    put(&mut self.search, query, state);
                }
            }
            Browse::AlbumList { kind, .. } => {
                let list = self.lists.entry(*kind).or_default();
                list.asking = true;
                list.error = None;
            }
        }
    }

    pub(crate) fn seconds(&self, id: &str, playlist: bool) -> u32 {
        let totals = if playlist {
            &self.playlist_seconds
        } else {
            &self.album_seconds
        };
        totals.get(id).copied().unwrap_or_default()
    }

    pub fn apply(&mut self, delivered: Delivered) {
        match delivered {
            Delivered::Favorites(mut found) => {
                for a in &mut found.artists {
                    a.starred = true;
                }
                for a in &mut found.albums {
                    a.starred = true;
                }
                for s in &mut found.songs {
                    s.links.starred = true;
                }
                self.group_stars.clear();
                self.group_stars
                    .extend(found.artists.iter().map(|a| ((true, a.id.clone()), true)));
                self.group_stars
                    .extend(found.albums.iter().map(|a| ((false, a.id.clone()), true)));
                self.favorite_artists = found.artists;
                self.favorite_albums = found.albums;
                self.apply(Delivered::Playlist {
                    id: String::new(),
                    page: NdSongs {
                        songs: found.songs,
                        ..Default::default()
                    },
                });
            }
            Delivered::Genres(g) => self.genres = Some(Load::Ready(g)),
            Delivered::Tracks {
                genre,
                offset,
                mut songs,
            } => {
                let id = tracks_id(&genre, 0);
                self.pending_tracks.remove(&id);
                let mut more = songs.len() > TRACK_BATCH as usize;
                songs.truncate(TRACK_BATCH as usize);
                if offset == 0 {
                    self.apply(Delivered::Playlist {
                        id: id.clone(),
                        page: NdSongs {
                            songs,
                            ..Default::default()
                        },
                    });
                } else if let Some(Load::Ready(page)) = self.playlist.get_mut(&id) {
                    if page.songs.len() != offset as usize {
                        return;
                    }
                    if page.songs.starts_with(&songs) {
                        more = false;
                    } else {
                        self.track_index.entry(id.clone()).or_default().extend(
                            page.songs.len(),
                            Screen::NavidromePlaylist,
                            songs.iter().map(|s| s.title.as_str()),
                        );
                        page.songs.extend(songs);
                    }
                } else {
                    return;
                }
                if more {
                    self.more_tracks.insert(id);
                } else {
                    self.more_tracks.remove(&id);
                }
            }
            Delivered::Artists(artists) => {
                self.artist_index.extend(
                    0,
                    Screen::Artists,
                    artists.iter().map(|a| a.name.as_str()),
                );
                self.artists = Some(Load::Ready(artists));
            }
            Delivered::Playlists(lists) => self.playlists = Some(Load::Ready(lists)),
            Delivered::Artist { id, albums } => put(&mut self.artist, &id, Load::Ready(albums)),
            Delivered::Album { id, page } => {
                let seconds = page
                    .songs
                    .iter()
                    .fold(0u32, |s, song| s.saturating_add(song.seconds));
                put(&mut self.album, &id, Load::Ready(page));
                self.album_seconds
                    .retain(|key, _| self.album.contains_key(key));
                self.album_seconds.insert(id, seconds);
            }
            Delivered::Playlist { id, page } => {
                if tracks_page(&id).is_some() {
                    self.track_index.entry(id.clone()).or_default().extend(
                        0,
                        Screen::NavidromePlaylist,
                        page.songs.iter().map(|s| s.title.as_str()),
                    );
                }
                let seconds = page
                    .songs
                    .iter()
                    .fold(0u32, |s, song| s.saturating_add(song.seconds));
                put(&mut self.playlist, &id, Load::Ready(page));
                self.track_index
                    .retain(|k, _| self.playlist.contains_key(k));
                self.more_tracks.retain(|k| self.playlist.contains_key(k));
                self.failed_tracks.retain(|k| self.playlist.contains_key(k));
                self.playlist_seconds
                    .retain(|key, _| self.playlist.contains_key(key));
                self.playlist_seconds.insert(id, seconds);
            }
            Delivered::Search { query, found } => put(&mut self.search, &query, Load::Ready(found)),
            Delivered::AlbumList {
                kind,
                offset,
                albums,
                more,
            } => {
                let list = self.lists.entry(kind).or_default();
                if offset == 0 {
                    list.albums.clear();
                    list.by_artist.clear();
                }
                list.next = offset + albums.len() as u32;
                // A refreshed prefix can span many pages. Avoid scanning the
                // growing list for every row of that replacement.
                let mut seen: std::collections::HashSet<_> =
                    list.albums.iter().map(|a| a.id.clone()).collect();
                let start = list.albums.len();
                list.albums
                    .extend(albums.into_iter().filter(|a| seen.insert(a.id.clone())));
                for (i, album) in list.albums.iter().enumerate().skip(start) {
                    if let Some(id) = album.artist_id.as_ref().filter(|id| !id.is_empty()) {
                        if album.cover.as_ref().is_some_and(|c| !c.is_empty()) {
                            list.by_artist.entry(id.clone()).or_insert(i);
                        }
                    }
                }
                if kind == AlbumKind::AlphabeticalByName {
                    self.album_index.extend(
                        start,
                        Screen::Albums,
                        list.albums[start..].iter().map(|a| a.title.as_str()),
                    );
                }
                list.loaded = true;
                list.asking = false;
                list.error = None;
                list.more = more;
            }
        }
    }

    /// A request failed: the page shows `why`.
    pub fn fail(&mut self, browse: &Browse, why: String) {
        match browse {
            Browse::Genres => self.genres = Some(Load::Failed(why)),
            Browse::Tracks { genre, offset } => {
                let id = tracks_id(genre, 0);
                self.pending_tracks.remove(&id);
                if *offset > 0 {
                    self.failed_tracks.insert(id);
                } else {
                    put(&mut self.playlist, &id, Load::Failed(why));
                }
            }
            Browse::Favorites => put(&mut self.playlist, "", Load::Failed(why)),
            Browse::Artists => self.artists = Some(Load::Failed(why)),
            Browse::Playlists => self.playlists = Some(Load::Failed(why)),
            Browse::Artist(id) => put(&mut self.artist, id, Load::Failed(why)),
            Browse::Album(id) => put(&mut self.album, id, Load::Failed(why)),
            Browse::Playlist(id) => put(&mut self.playlist, id, Load::Failed(why)),
            Browse::Search(query) => put(&mut self.search, query, Load::Failed(why)),
            Browse::AlbumList { kind, .. } => {
                let list = self.lists.entry(*kind).or_default();
                list.asking = false;
                list.error = Some(why);
            }
        }
    }

    pub fn artists(&self) -> Option<&Load<Vec<NdArtist>>> {
        self.artists.as_ref()
    }
    pub fn artist_albums(&self, id: &str) -> Option<&Load<Vec<NdAlbum>>> {
        self.artist.get(id)
    }
    pub fn album(&self, id: &str) -> Option<&Load<NdSongs>> {
        self.album.get(id)
    }
    pub fn list(&self, kind: AlbumKind) -> Option<&NdAlbumList> {
        self.lists.get(&kind)
    }
    pub fn playlists(&self) -> Option<&Load<Vec<NdPlaylist>>> {
        self.playlists.as_ref()
    }
    pub fn playlist(&self, id: &str) -> Option<&Load<NdSongs>> {
        self.playlist.get(id)
    }
    pub fn found(&self, query: &str) -> Option<&Load<NdFound>> {
        self.search.get(query)
    }

    /// The album with this id from whichever page holds it.
    pub fn find_album(&self, id: &str) -> Option<&NdAlbum> {
        let in_artists = self.artist.values().filter_map(|l| match l {
            Load::Ready(albums) => Some(albums.iter()),
            _ => None,
        });
        let in_search = self.search.values().filter_map(|l| match l {
            Load::Ready(found) => Some(found.albums.iter()),
            _ => None,
        });
        self.lists
            .values()
            .map(|l| l.albums.iter())
            .chain(in_artists)
            .chain(in_search)
            .flatten()
            .chain(&self.favorite_albums)
            .find(|a| a.id == id)
    }

    /// Resolve visible rows by index. Never scan the full library for each tile.
    pub(crate) fn artist_cover(&self, artist: &NdArtist) -> Option<&str> {
        if let Some(Load::Ready(albums)) = self.artist_albums(&artist.id) {
            if let Some(id) = albums
                .iter()
                .filter_map(|a| a.cover.as_deref())
                .find(|c| !c.is_empty())
            {
                return Some(id);
            }
        }
        AlbumKind::ALL.iter().find_map(|kind| {
            let list = self.lists.get(kind)?;
            list.albums
                .get(*list.by_artist.get(&artist.id)?)?
                .cover
                .as_deref()
        })
    }

    pub fn find_artist(&self, id: &str) -> Option<&NdArtist> {
        let listed = match &self.artists {
            Some(Load::Ready(artists)) => artists.iter(),
            _ => [].iter(),
        };
        let found = self.search.values().filter_map(|l| match l {
            Load::Ready(found) => Some(found.artists.iter()),
            _ => None,
        });
        listed
            .chain(found.flatten())
            .chain(&self.favorite_artists)
            .find(|a| a.id == id)
    }

    pub fn find_playlist(&self, id: &str) -> Option<&NdPlaylist> {
        match &self.playlists {
            Some(Load::Ready(lists)) => lists.iter().find(|p| p.id == id),
            _ => None,
        }
    }
}

/// A page's filter that carries the name its title shows after the id.
pub fn named(id: &str, name: &str) -> String {
    format!("{id}\u{1f}{name}")
}

/// The id and the name of a [`named`] filter.
pub fn id_and_name(filter: &str) -> (&str, &str) {
    filter.split_once('\u{1f}').unwrap_or((filter, ""))
}

pub(crate) fn is_navidrome_screen(screen: Screen) -> bool {
    matches!(
        screen,
        Screen::NavidromeRoot
            | Screen::NavidromeArtists
            | Screen::NavidromeArtist
            | Screen::NavidromeAlbums
            | Screen::NavidromeAlbumList
            | Screen::NavidromeAlbum
            | Screen::NavidromePlaylists
            | Screen::NavidromePlaylist
            | Screen::NavidromeSearch
            | Screen::NavidromeSynced
    )
}

/// "m:ss" of a length in seconds.
pub(crate) fn clock(seconds: u32) -> String {
    components::time(u64::from(seconds) * 1000)
}

impl Ui {
    /// The read that fills the current Navidrome page.
    pub fn navidrome_read(&self, m: &AppModel) -> Option<Browse> {
        let filter = m.navigation.filter.as_str();
        let (id, _) = id_and_name(filter);
        Some(match m.screen {
            Screen::NavidromeArtists => Browse::Artists,
            Screen::NavidromeArtist => Browse::Artist(id.to_owned()),
            Screen::NavidromeAlbum => Browse::Album(id.to_owned()),
            Screen::NavidromeAlbumList => Browse::AlbumList {
                kind: AlbumKind::from_key(filter)?,
                offset: 0,
            },
            Screen::NavidromePlaylists => Browse::Playlists,
            Screen::NavidromePlaylist if id.is_empty() => Browse::Favorites,
            Screen::NavidromeRoot if filter == "menu:genres" => Browse::Genres,
            Screen::NavidromePlaylist => match tracks_page(id) {
                Some((genre, offset)) => Browse::Tracks {
                    genre: genre.into(),
                    offset,
                },
                None => Browse::Playlist(id.to_owned()),
            },
            Screen::NavidromeSearch => Browse::Search(filter.to_owned()),
            _ => return None,
        })
    }

    /// Reopen a missing page or retry a visible offline failure once Wi-Fi is ready.
    /// Check by reference on each tick, allocating a request only when needed.
    pub fn nd_resume_online(&mut self, m: &AppModel) -> Option<Browse> {
        fn due<T>(page: Option<&Load<T>>, online: bool) -> bool {
            match page {
                None => true,
                Some(Load::Failed(why)) => online && why == OFFLINE,
                Some(Load::Ready(_) | Load::Loading) => false,
            }
        }

        if !self.navidrome.signed_in {
            return None;
        }
        let online = self.nd_online();
        let filter = &m.navigation.filter;
        let should_read = match m.screen {
            Screen::NavidromeRoot if filter == "menu:genres" => {
                due(self.nd.genres.as_ref(), online)
            }
            Screen::NavidromeArtists => due(self.nd.artists(), online),
            Screen::NavidromeArtist => due(self.nd.artist_albums(id_and_name(filter).0), online),
            Screen::NavidromeAlbum => due(self.nd.album(id_and_name(filter).0), online),
            Screen::NavidromePlaylists => due(self.nd.playlists(), online),
            // Favorites uses the empty playlist ID.
            Screen::NavidromePlaylist => due(self.nd.playlist(id_and_name(filter).0), online),
            Screen::NavidromeSearch => due(self.nd.found(filter), online),
            Screen::NavidromeAlbumList => {
                let kind = AlbumKind::from_key(filter)?;
                let offset = match self.nd.list(kind) {
                    None => 0,
                    Some(list) if online && list.error.as_deref() == Some(OFFLINE) => list.next,
                    _ => return None,
                };
                let request = Browse::AlbumList { kind, offset };
                self.nd.asking(&request);
                return Some(request);
            }
            _ => false,
        };
        if !should_read {
            return None;
        }
        let read = self.navidrome_read(m)?;
        self.nd.asking(&read);
        Some(read)
    }

    /// Follow the selected item through insertions, removals and resorting.
    pub fn nd_deliver(&mut self, m: &mut AppModel, page: Delivered) {
        let focus = m.navigation.focus;
        let anchor = match (&page, self.navidrome_read(m)) {
            (Delivered::Artists(new), Some(Browse::Artists)) => match self.nd.artists() {
                Some(Load::Ready(old)) => Some(nd_anchor(old, new, focus, |row| &row.id)),
                _ => None,
            },
            (
                Delivered::AlbumList {
                    kind,
                    offset: 0,
                    albums,
                    ..
                },
                Some(Browse::AlbumList { kind: open, .. }),
            ) if *kind == open => self
                .nd
                .list(open)
                .map(|old| nd_anchor(&old.albums, albums, focus, |row| &row.id)),
            (Delivered::Artist { id, albums }, Some(Browse::Artist(open))) if id == &open => {
                match self.nd.artist_albums(id) {
                    Some(Load::Ready(old)) => Some(nd_anchor(old, albums, focus, |row| &row.id)),
                    _ => None,
                }
            }
            (Delivered::Album { id, page }, Some(Browse::Album(open))) if id == &open => {
                match self.nd.album(id) {
                    Some(Load::Ready(old)) => {
                        Some(nd_anchor(&old.songs, &page.songs, focus, |row| &row.id))
                    }
                    _ => None,
                }
            }
            _ => None,
        };
        self.nd.apply(page);
        if let Some(index) = anchor {
            m.navigation.focus = index;
            m.navigation.scroll = index.saturating_sub(focus.saturating_sub(m.navigation.scroll));
        }
    }

    /// Ask for a read and note that the page waits for it.
    pub(crate) fn navidrome_ask(&mut self, browse: Browse) -> Effect {
        self.nd.asking(&browse);
        Effect::Navidrome(NavidromeRequest::Browse(browse))
    }

    /// Open a Navidrome page and read what it shows.
    fn navidrome_open(
        &mut self,
        m: &mut AppModel,
        screen: Screen,
        filter: impl Into<String>,
    ) -> Effect {
        Self::go(m, screen, filter);
        match self.navidrome_read(m) {
            Some(browse) => self.navidrome_ask(browse),
            None => Effect::None,
        }
    }

    /// Follow the queue entry even if its original browse page has been evicted.
    pub(crate) fn navidrome_related(
        &mut self,
        m: &mut AppModel,
        index: usize,
        album: bool,
    ) -> Effect {
        let Some(track) = m.queue.get(index) else {
            return Effect::None;
        };
        let links = track.navidrome_links.as_deref();
        let (screen, id, name) = if album {
            (
                Screen::NavidromeAlbum,
                links.and_then(|l| l.album.as_deref()),
                &track.album,
            )
        } else {
            (
                Screen::NavidromeArtist,
                links.and_then(|l| l.artist.as_deref()),
                &track.artist,
            )
        };
        if let Some(id) = id.filter(|id| !id.is_empty()) {
            let filter = named(id, name);
            return self.navidrome_open(m, screen, filter);
        }
        // Older saved queues and some Subsonic servers only supply display names.
        if !name.trim().is_empty() {
            let query = name.clone();
            return self.navidrome_search(m, query);
        }
        self.flash("No Navidrome details for this song");
        Effect::None
    }

    /// Select on a Navidrome screen. A song plays its page from that song.
    pub(crate) fn navidrome_select(&mut self, m: &mut AppModel, key: &str) -> Effect {
        if m.screen == Screen::NavidromePlaylists {
            if let Some(song) = m.navigation.filter.strip_prefix("add:") {
                if key == "nd_create" {
                    self.keyboard = Some(keyboard::Keyboard::new(
                        keyboard::Purpose::NavidromeCreate(song.to_owned()),
                        String::new(),
                    ));
                    return Effect::None;
                }
                if let Some(playlist) = key.strip_prefix("nd_add_to:") {
                    let song = song.to_owned();
                    Self::back(m);
                    return Effect::Navidrome(NavidromeRequest::Edit(
                        reborn_core::NavidromeEdit::Add {
                            song,
                            playlist: playlist.to_owned(),
                        },
                    ));
                }
            }
        }
        match key {
            "nd_songs" => {
                return self.navidrome_open(
                    m,
                    Screen::NavidromePlaylist,
                    named(&tracks_id("", 0), "Songs"),
                )
            }
            "nd_genres" => return self.navidrome_open(m, Screen::NavidromeRoot, "menu:genres"),
            "nd_next_tracks" => {
                return self.next_tracks(m, true).unwrap_or(Effect::None);
            }
            "nd_shuffle_all" => {
                return Effect::Navidrome(NavidromeRequest::Play(NavidromePlay {
                    what: NavidromeWhat::ShuffleAll,
                    how: QueueHow::Replace,
                    shuffle: true,
                    label: if self.nd_online() {
                        "Shuffle Mix"
                    } else {
                        "Shuffle All"
                    }
                    .into(),
                }))
            }
            _ if key.starts_with("nd_genre:") => {
                let genre = &key[9..];
                return self.navidrome_open(
                    m,
                    Screen::NavidromePlaylist,
                    named(&tracks_id(genre, 0), genre),
                );
            }
            "nd_favorites" => {
                return self.navidrome_open(m, Screen::NavidromePlaylist, named("", "Favorites"))
            }
            "nd_artists" => return self.navidrome_open(m, Screen::NavidromeArtists, ""),
            "nd_search" | "nd_search_again" => {
                let typed = if key == "nd_search_again" {
                    m.navigation.filter.clone()
                } else {
                    String::new()
                };
                self.keyboard = Some(keyboard::Keyboard::new(
                    keyboard::Purpose::NavidromeSearch,
                    typed,
                ));
            }
            "nd_albums" => {
                let kind = AlbumKind::from_key(&m.settings.music_album_sort)
                    .filter(|_| self.nd_online())
                    .unwrap_or(AlbumKind::AlphabeticalByName);
                return self.navidrome_open(m, Screen::NavidromeAlbumList, kind.key());
            }
            "nd_playlists" => return self.navidrome_open(m, Screen::NavidromePlaylists, ""),
            "nd_retry" | "nd_more_retry" => {
                let read = match self.navidrome_paging_read(m) {
                    Some(read) if key == "nd_more_retry" => Some(read),
                    _ => self.navidrome_read(m),
                };
                if let Some(browse) = read {
                    return self.navidrome_ask(browse);
                }
            }
            "nd_sync_all" => {
                return Effect::Navidrome(NavidromeRequest::Sync(
                    self.nd
                        .sync
                        .items
                        .iter()
                        .map(|i| NavidromeSyncItem {
                            playlist: i.playlist,
                            id: i.id.clone(),
                            name: i.name.clone(),
                        })
                        .collect(),
                ))
            }
            "nd_synced" => Self::go(m, Screen::NavidromeSynced, ""),
            "nd_cancel_sync" => return Effect::Navidrome(NavidromeRequest::CancelSync),
            "nd_wifi" => Self::go(m, Screen::Wifi, ""),
            "nd_settings" => Self::go(m, Screen::Navidrome, ""),
            _ if key.starts_with("nd_song:") => {
                return self.navidrome_play_song(m, key, QueueHow::Replace, false);
            }
            _ => return self.navidrome_open_item(m, key),
        }
        Effect::None
    }

    /// Select on a list or album row: open what it names.
    fn navidrome_open_item(&mut self, m: &mut AppModel, key: &str) -> Effect {
        // A row of On This Player opens the album or playlist it names.
        if let Some(synced) = key.strip_prefix("nd_synced:") {
            let (kind, id) = synced.split_once(':').unwrap_or(("", synced));
            let title = self
                .nd
                .sync
                .items
                .iter()
                .find(|i| i.key == synced)
                .map_or("", |i| i.name.as_str());
            let filter = named(&format!("saved:{id}"), title);
            return if kind == "album" || kind == "playlist" {
                self.navidrome_open(
                    m,
                    if kind == "album" {
                        Screen::NavidromeAlbum
                    } else {
                        Screen::NavidromePlaylist
                    },
                    filter,
                )
            } else {
                Effect::None
            };
        }
        if let Some(kind) = key.strip_prefix("nd_list:").and_then(AlbumKind::from_key) {
            return self.navidrome_open(m, Screen::NavidromeAlbumList, kind.key());
        }
        if let Some(id) = key.strip_prefix("nd_artist:") {
            let name = self.nd.find_artist(id).map(|a| a.name.clone());
            let filter = named(id, &name.unwrap_or_default());
            return self.navidrome_open(m, Screen::NavidromeArtist, filter);
        }
        if let Some(id) = key.strip_prefix("nd_album:") {
            let title = self.nd.find_album(id).map(|a| a.title.clone());
            let filter = named(id, &title.unwrap_or_default());
            return self.navidrome_open(m, Screen::NavidromeAlbum, filter);
        }
        if let Some(id) = key.strip_prefix("nd_playlist:") {
            let name = self.nd.find_playlist(id).map(|p| p.name.clone());
            let filter = named(id, &name.unwrap_or_default());
            return self.navidrome_open(m, Screen::NavidromePlaylist, filter);
        }
        Effect::None
    }

    /// The songs the page on screen lists, in order.
    pub(crate) fn navidrome_page_songs(&self, m: &AppModel) -> &[NdSong] {
        let (id, _) = id_and_name(&m.navigation.filter);
        let page = match m.screen {
            Screen::NavidromeAlbum => self.nd.album(id),
            Screen::NavidromePlaylist => self.nd.playlist(id),
            Screen::NavidromeSearch | Screen::Search => {
                let query = crate::catalog::search_parts(&m.navigation.filter).0;
                return match self.nd.found(query) {
                    Some(Load::Ready(found)) => &found.songs,
                    _ => &[],
                };
            }
            _ => None,
        };
        match page {
            Some(Load::Ready(page)) => &page.songs,
            _ => &[],
        }
    }

    /// What the page on screen is called, for the queue's source line.
    fn navidrome_page_label(&self, m: &AppModel) -> String {
        let (_, name) = id_and_name(&m.navigation.filter);
        match m.screen {
            Screen::NavidromeAlbum | Screen::NavidromePlaylist if !name.is_empty() => {
                name.to_owned()
            }
            Screen::NavidromeSearch | Screen::Search => {
                format!(
                    "Search: {}",
                    crate::catalog::search_parts(&m.navigation.filter).0
                )
            }
            _ => "Navidrome".to_owned(),
        }
    }

    /// Play a song, or queue it, with the page it is on: a played song brings the songs after
    /// it (`shuffle` mixes the whole page instead).
    pub(crate) fn navidrome_play_song(
        &mut self,
        m: &AppModel,
        key: &str,
        how: QueueHow,
        shuffle: bool,
    ) -> Effect {
        let id = key.strip_prefix("nd_song:").unwrap_or(key);
        let songs = self.navidrome_page_songs(m);
        let Some(at) = self.nd_song_index(m, id) else {
            return Effect::None;
        };
        let label = self.navidrome_page_label(m);
        let (songs, start) = match how {
            QueueHow::Replace => (songs.to_vec(), at),
            QueueHow::Next | QueueHow::Last => (vec![songs[at].clone()], 0),
        };
        Effect::Navidrome(NavidromeRequest::Play(NavidromePlay {
            what: NavidromeWhat::Songs { songs, start },
            how,
            shuffle,
            label,
        }))
    }

    fn nd_song_index(&self, m: &AppModel, id: &str) -> Option<usize> {
        let songs = self.navidrome_page_songs(m);
        let at = m.navigation.context_target.unwrap_or(m.navigation.focus);
        if songs.get(at).is_some_and(|s| s.id == id) {
            return Some(at);
        }
        songs.iter().position(|song| song.id == id)
    }

    pub(crate) fn nd_edit_rows(starred: bool) -> [Item; 2] {
        [
            Item::new(
                if starred {
                    "Remove from Favorites"
                } else {
                    "Add to Favorites"
                },
                "nd_favorite",
            ),
            Item::new("Add to Playlist…", "nd_add"),
        ]
    }

    pub(crate) fn nd_edit_song(&mut self, m: &mut AppModel, key: &str, action: &str) -> Effect {
        use reborn_core::NavidromeEdit;
        let selected = if m.screen == Screen::NowPlaying {
            m.current()
        } else if m.screen == Screen::Queue {
            self.queue_target(m, Some(key)).and_then(|i| m.queue.get(i))
        } else {
            None
        };
        let (song, starred, index) =
            if let Some(track) = selected.filter(|track| track.is_navidrome()) {
                (
                    track.path.to_string_lossy().into_owned(),
                    track.navidrome_links.as_ref().is_some_and(|l| l.starred),
                    None,
                )
            } else if let Some(id) = key.strip_prefix("nd_song:") {
                let Some(index) = self.nd_song_index(m, id) else {
                    return Effect::None;
                };
                (
                    id.to_owned(),
                    self.navidrome_page_songs(m)[index].links.starred,
                    Some(index),
                )
            } else {
                return Effect::None;
            };
        Self::close_modal(m);
        let playlist = id_and_name(&m.navigation.filter).0;
        match action {
            "nd_favorite" => Effect::Navidrome(NavidromeRequest::Edit(NavidromeEdit::Favorite {
                song,
                starred: !starred,
            })),
            "nd_add" => self.navidrome_open(m, Screen::NavidromePlaylists, format!("add:{song}")),
            "nd_remove" if m.screen == Screen::NavidromePlaylist && !playlist.is_empty() => {
                let Some(index) = index else {
                    return Effect::None;
                };
                Effect::Navidrome(NavidromeRequest::Edit(NavidromeEdit::Remove {
                    playlist: playlist.to_owned(),
                    song,
                    index,
                }))
            }
            _ => Effect::None,
        }
    }

    /// The menu of a Navidrome row: songs, and albums and playlists as a whole.
    pub(crate) fn navidrome_context_rows(&self, m: &AppModel, key: &str) -> Vec<Item> {
        let whole = |shuffle: bool| {
            let mut rows = vec![Item::new("Play", "nd_play")];
            if shuffle {
                rows.push(Item::new("Shuffle", "nd_shuffle"));
            }
            rows.push(Item::new("Play Next", "nd_next"));
            rows.push(Item::new("Add to Queue", "nd_queue"));
            rows
        };
        let with_sync = |mut rows: Vec<Item>, subject: Option<NavidromeSyncItem>| {
            if let Some(subject) = subject.filter(|s| {
                self.nd.sync.has(&s.key())
                    || (self.nd_online() && !s.id.starts_with("local-album-"))
            }) {
                rows.push(self.sync_row(&subject.key()));
            }
            rows
        };
        if let Some(song_id) = key.strip_prefix("nd_song:") {
            let in_list = matches!(m.screen, Screen::NavidromeAlbum | Screen::NavidromePlaylist);
            let mut rows = with_sync(
                whole(in_list),
                self.sync_subject(m, key).filter(|_| in_list),
            );
            if let Some(index) = self.nd_song_index(m, song_id) {
                rows.extend(Self::nd_edit_rows(
                    self.navidrome_page_songs(m)[index].links.starred,
                ));
                if self.nd_online()
                    && !id_and_name(&m.navigation.filter).0.starts_with("saved:")
                    && m.screen == Screen::NavidromePlaylist
                    && tracks_page(id_and_name(&m.navigation.filter).0).is_none()
                    && !id_and_name(&m.navigation.filter).0.is_empty()
                {
                    rows.push(Item::new("Remove from Playlist", "nd_remove"));
                }
            }
            return rows;
        }
        let favorite = |artist: bool, id: &str, starred: bool| {
            let current = self
                .nd
                .group_stars
                .get(&(artist, id.into()))
                .copied()
                .unwrap_or(starred);
            if current {
                Item::new("Remove from Favorites", "nd_unstar_group")
            } else {
                Item::new("Add to Favorites", "nd_star_group")
            }
        };
        if key.starts_with("nd_album:") || key.starts_with("nd_playlist:") {
            let mut rows = whole(true);
            if let Some(id) = key
                .strip_prefix("nd_album:")
                .filter(|id| !id.starts_with("local-album-"))
            {
                rows.push(favorite(
                    false,
                    id,
                    self.nd.find_album(id).is_some_and(|a| a.starred),
                ));
            }
            let mut rows = with_sync(rows, self.sync_subject(m, key));
            if self.nd_online() && key.starts_with("nd_playlist:") {
                rows.push(Item::new("Rename Playlist…", "nd_rename"));
            }
            return rows;
        }
        if let Some(id) = key.strip_prefix("nd_artist:") {
            let name = self.nd.find_artist(id).map(|a| a.name.clone());
            let mut rows = whole(true);
            if self.nd.retry_artist.as_deref() == Some(id) {
                rows[0].label = "Retry Play".into();
            }
            if !id.starts_with("local-artist-") {
                rows.push(favorite(
                    true,
                    id,
                    self.nd.find_artist(id).is_some_and(|a| a.starred),
                ));
            }
            if self.nd_online() && !id.starts_with("local-artist-") {
                rows.push(Item::new("Sync to Player", "nd_sync"));
            }
            if name.is_some_and(|n| !self.nd.sync.albums_of(&n).is_empty()) {
                rows.push(Item::new("Remove from Player", "nd_unsync"));
            }
            return rows;
        }
        if key.starts_with("nd_synced:") {
            let mut rows = whole(true);
            if self.nd_online() {
                let repair =
                    self.nd.sync.items.iter().any(|i| {
                        !i.complete && Some(i.key.as_str()) == key.strip_prefix("nd_synced:")
                    });
                rows.push(Item::new(
                    if repair {
                        "Repair Download"
                    } else {
                        "Update Download"
                    },
                    "nd_sync",
                ));
            }
            rows.push(Item::new("Remove from Player", "nd_unsync"));
            return rows;
        }
        Vec::new()
    }

    /// "Sync to Player", or "Remove from Player" for what is on the player already.
    fn sync_row(&self, key: &str) -> Item {
        if self.nd.sync.has(key) {
            Item::new("Remove from Player", "nd_unsync")
        } else {
            Item::new("Sync to Player", "nd_sync")
        }
    }

    /// The album or playlist a row (or the page a song is on) stands for.
    fn sync_subject(&self, m: &AppModel, key: &str) -> Option<NavidromeSyncItem> {
        let item = |playlist: bool, id: &str, name: Option<String>| NavidromeSyncItem {
            playlist,
            id: id.to_owned(),
            name: name.unwrap_or_default(),
        };
        if let Some(id) = key.strip_prefix("nd_album:") {
            return Some(item(
                false,
                id,
                self.nd.find_album(id).map(|a| a.title.clone()),
            ));
        }
        if let Some(id) = key.strip_prefix("nd_playlist:") {
            return Some(item(
                true,
                id,
                self.nd.find_playlist(id).map(|p| p.name.clone()),
            ));
        }
        if let Some(synced) = key.strip_prefix("nd_synced:") {
            let found = self.nd.sync.items.iter().find(|i| i.key == synced)?;
            return Some(item(found.playlist, &found.id, Some(found.name.clone())));
        }
        let (id, name) = id_and_name(&m.navigation.filter);
        let id = id.strip_prefix("saved:").unwrap_or(id);
        match m.screen {
            Screen::NavidromeAlbum => Some(item(false, id, Some(name.to_owned()))),
            Screen::NavidromePlaylist if !id.is_empty() && tracks_page(id).is_none() => {
                Some(item(true, id, Some(name.to_owned())))
            }
            _ => None,
        }
    }

    /// Sync to Player and Remove from Player.
    fn navidrome_sync_action(&mut self, m: &mut AppModel, key: &str, remove: bool) -> Effect {
        Self::close_modal(m);
        if let Some(id) = key.strip_prefix("nd_artist:") {
            let name = self.nd.find_artist(id).map(|a| a.name.clone());
            let name = name.unwrap_or_default();
            return Effect::Navidrome(if remove {
                NavidromeRequest::Unsync(self.nd.sync.albums_of(&name))
            } else {
                NavidromeRequest::SyncArtist {
                    id: id.to_owned(),
                    name,
                }
            });
        }
        let Some(subject) = self.sync_subject(m, key) else {
            return Effect::None;
        };
        Effect::Navidrome(if remove {
            NavidromeRequest::Unsync(vec![subject.key()])
        } else {
            NavidromeRequest::Sync(vec![subject])
        })
    }

    /// A choice of a Navidrome row's menu.
    pub(crate) fn navidrome_context_action(
        &mut self,
        m: &mut AppModel,
        key: &str,
        choice: &str,
    ) -> Effect {
        if matches!(choice, "nd_star_group" | "nd_unstar_group") {
            Self::close_modal(m);
            if let Some((kind, id)) = key.split_once(':') {
                return Effect::Navidrome(NavidromeRequest::Edit(
                    reborn_core::NavidromeEdit::FavoriteGroup {
                        artist: kind == "nd_artist",
                        id: id.into(),
                        starred: choice == "nd_star_group",
                    },
                ));
            }
            return Effect::None;
        }
        if choice == "nd_rename" {
            Self::close_modal(m);
            if let Some(list) = key
                .strip_prefix("nd_playlist:")
                .and_then(|id| self.nd.find_playlist(id))
            {
                self.keyboard = Some(keyboard::Keyboard::new(
                    keyboard::Purpose::NavidromeRename(list.id.clone()),
                    list.name.clone(),
                ));
            }
            return Effect::None;
        }
        let (how, shuffle) = match choice {
            "nd_sync" => return self.navidrome_sync_action(m, key, false),
            "nd_unsync" => return self.navidrome_sync_action(m, key, true),
            "nd_play" => (QueueHow::Replace, false),
            "nd_shuffle" => (QueueHow::Replace, true),
            "nd_next" => (QueueHow::Next, false),
            "nd_queue" => (QueueHow::Last, false),
            _ => return Effect::None,
        };
        Self::close_modal(m);
        if key.starts_with("nd_song:") {
            return self.navidrome_play_song(m, key, how, shuffle);
        }
        let (what, label) = if let Some(item) = key
            .strip_prefix("nd_synced:")
            .and_then(|key| self.nd.sync.items.iter().find(|i| i.key == key))
        {
            (
                if item.playlist {
                    NavidromeWhat::Playlist(format!("saved:{}", item.id))
                } else {
                    NavidromeWhat::Album(format!("saved:{}", item.id))
                },
                Some(item.name.clone()),
            )
        } else if let Some(id) = key.strip_prefix("nd_artist:") {
            (
                NavidromeWhat::Artist(id.into()),
                self.nd.find_artist(id).map(|a| a.name.clone()),
            )
        } else if let Some(id) = key.strip_prefix("nd_album:") {
            let title = self.nd.find_album(id).map(|a| a.title.clone());
            let what = match self.nd.album(id) {
                Some(Load::Ready(page)) if self.nd_online() && !page.songs.is_empty() => {
                    NavidromeWhat::Songs {
                        songs: page.songs.clone(),
                        start: 0,
                    }
                }
                _ => NavidromeWhat::Album(id.to_owned()),
            };
            (what, title)
        } else if let Some(id) = key.strip_prefix("nd_playlist:") {
            let name = self.nd.find_playlist(id).map(|p| p.name.clone());
            (NavidromeWhat::Playlist(id.to_owned()), name)
        } else {
            return Effect::None;
        };
        Effect::Navidrome(NavidromeRequest::Play(NavidromePlay {
            what,
            how,
            shuffle,
            label: label.unwrap_or_else(|| "Navidrome".to_owned()),
        }))
    }

    /// The words of the Search keyboard were typed: search for them.
    pub(crate) fn navidrome_search(&mut self, m: &mut AppModel, query: String) -> Effect {
        self.keyboard = None;
        let query = query.trim().to_owned();
        // A search from a results page replaces it.
        if m.screen == Screen::NavidromeSearch {
            Self::back(m);
        }
        if query.is_empty() {
            self.nd.search.clear();
            return Effect::None;
        }
        self.navidrome_open(m, Screen::NavidromeSearch, query)
    }

    /// Only the two alphabetically ordered views support letter jumps.
    pub(crate) fn nd_lettered(m: &AppModel) -> bool {
        m.screen == Screen::NavidromeArtists
            || (m.screen == Screen::NavidromePlaylist
                && tracks_page(id_and_name(&m.navigation.filter).0).is_some())
            || (m.screen == Screen::NavidromeAlbumList
                && m.settings.fast_scroll.album_views
                && AlbumKind::from_key(&m.navigation.filter) == Some(AlbumKind::AlphabeticalByName))
    }

    fn nd_index(&self, m: &AppModel) -> Option<&crate::pages::window::Letters> {
        if !Self::nd_lettered(m) {
            return None;
        }
        match m.screen {
            Screen::NavidromeArtists if matches!(self.nd.artists(), Some(Load::Ready(_))) => {
                Some(&self.nd.artist_index)
            }
            Screen::NavidromePlaylist => {
                self.nd.track_index.get(id_and_name(&m.navigation.filter).0)
            }
            Screen::NavidromeAlbumList => Some(&self.nd.album_index),
            _ => None,
        }
    }

    pub(crate) fn nd_letter(&self, m: &AppModel, index: usize) -> Option<char> {
        self.nd_index(m)?.letter(index)
    }

    pub(crate) fn nd_letter_step(&self, m: &AppModel, forward: bool) -> Option<usize> {
        self.nd_index(m)?.step(m.navigation.focus, forward)
    }

    pub fn track_continuation(&self, m: &AppModel) -> Option<(String, u32)> {
        if m.screen != Screen::NavidromePlaylist {
            return None;
        }
        let id = id_and_name(&m.navigation.filter).0;
        let (genre, _) = tracks_page(id)?;
        if !self.nd.more_tracks.contains(id) {
            return None;
        }
        Some((genre.to_owned(), self.navidrome_page_songs(m).len() as u32))
    }
    fn next_tracks(&mut self, m: &AppModel, manual: bool) -> Option<Effect> {
        let (genre, offset) = self.track_continuation(m)?;
        let id = id_and_name(&m.navigation.filter).0;
        if self.nd.pending_tracks.contains(id)
            || (!manual
                && (self.nd.failed_tracks.contains(id)
                    || m.navigation.focus + 20 < offset as usize))
        {
            return None;
        }
        Some(self.navidrome_ask(Browse::Tracks { genre, offset }))
    }
    pub(crate) fn tracks_tail(&self, id: &str) -> Option<Item> {
        self.nd.more_tracks.contains(id).then(|| {
            let label = if self.nd.pending_tracks.contains(id) {
                "Loading Songs…"
            } else if self.nd.failed_tracks.contains(id) {
                "Try Again"
            } else {
                "More Songs"
            };
            Item::new(label, "nd_next_tracks")
        })
    }
    /// The next batch of the album list on screen, if one is due.
    fn navidrome_paging_read(&self, m: &AppModel) -> Option<Browse> {
        if m.screen != Screen::NavidromeAlbumList {
            return None;
        }
        let kind = AlbumKind::from_key(&m.navigation.filter)?;
        let list = self.nd.list(kind)?;
        list.loaded.then_some(Browse::AlbumList {
            kind,
            offset: list.next,
        })
    }

    /// As the listener scrolls an album list towards its end, the next batch is asked for.
    pub(crate) fn navidrome_paging(&mut self, m: &AppModel) -> Option<Effect> {
        if m.screen == Screen::NavidromePlaylist {
            return self.next_tracks(m, false);
        }
        let read = self.navidrome_paging_read(m)?;
        let Browse::AlbumList { kind, .. } = &read else {
            return None;
        };
        let list = self.nd.list(*kind)?;
        // A letter jump can consume most of a batch at once. Keep one batch
        // ahead while spinning, and retain the normal threshold at walking pace.
        let lookahead = if Self::nd_lettered(m)
            && self
                .fast_scroll_until
                .is_some_and(|until| Instant::now() < until)
        {
            reborn_core::NAVIDROME_BATCH as usize
        } else {
            10
        };
        let near_end = m.navigation.focus + lookahead >= list.albums.len();
        if !list.more || list.asking || list.error.is_some() || !near_end {
            return None;
        }
        Some(self.navidrome_ask(read))
    }
}

fn nd_anchor<T>(old: &[T], new: &[T], focus: usize, id: impl Fn(&T) -> &str) -> usize {
    old.get(focus)
        .and_then(|current| new.iter().position(|row| id(row) == id(current)))
        .unwrap_or_else(|| focus.min(new.len().saturating_sub(1)))
}
