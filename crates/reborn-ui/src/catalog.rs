//! Cached ordered row identities, rebuilt on catalog/route change, not wheel ticks.
use crate::{album_filter, display_or_unknown, track_matches, Item};
use reborn_core::{
    sort::{sort_key, SortAs},
    AppModel, Screen, Track,
};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
/// A genre's cover track, its albums, its song count and whether the cover
/// track has artwork.
type GenreStats<'a> = (usize, BTreeSet<(&'a str, &'a str)>, usize, bool);
#[derive(Clone)]
pub enum Row {
    Track(usize),
    /// A track on its album's own page; the artist line is redundant there.
    AlbumTrack(usize),
    /// A song among search results: its album too, to tell versions apart.
    SearchSong(usize),
    /// An album among search results (a track of it).
    SearchAlbum(usize),
    /// A song in Folders, named by its file (Beta 8.39).
    FolderTrack(usize),
    Item(Item),
}

/// What a row of the search page is: the field, a section heading, Play All,
/// a section's See All or a result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchKind {
    Field,
    Heading,
    PlayAll,
    SeeAll,
    Result,
}

/// Keys of the search page's own rows.
pub const SEARCH_FIELD: &str = "search_edit";
pub const SEARCH_FILTER: &str = "search_filter";
pub const SEARCH_PLAY_ALL: &str = "search_play_all";
/// "See All 24 Songs": `search_all:songs` opens that section alone (#44).
pub const SEARCH_SEE_ALL: &str = "search_all:";
const HEADING: &str = "heading:";
/// Results each section shows on the whole search page; See All shows the rest.
pub const SECTION_PREVIEW: usize = 4;

/// A Jellyfin or Plex library the search can be narrowed to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchLibrary {
    pub id: String,
    pub name: String,
}

/// The sources the search can query now, as the filter offers them.
#[derive(Clone, Debug, Default)]
pub struct SearchSources {
    pub navidrome: bool,
    pub abs: bool,
    pub immich: bool,
    pub subwave: bool,
    /// Signed in to Jellyfin: its libraries, as far as they are known.
    pub jellyfin: Option<Vec<SearchLibrary>>,
    /// Signed in to Plex: its libraries, as far as they are known.
    pub plex: Option<Vec<SearchLibrary>>,
}

/// Which libraries the built-in Search queries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SearchFilter {
    #[default]
    All,
    Local,
    Videos,
    Immich,
    SubWave,
    Navidrome,
    Audiobookshelf,
    /// Jellyfin: every library, or one.
    Jellyfin(Option<SearchLibrary>),
    /// Plex: every library, or one.
    Plex(Option<SearchLibrary>),
}

impl SearchFilter {
    pub fn label(&self) -> String {
        match self {
            Self::All => "All".into(),
            Self::Local => "Local".into(),
            Self::Videos => "Videos".into(),
            Self::Immich => "Immich".into(),
            Self::SubWave => "SUB/WAVE".into(),
            Self::Navidrome => "Navidrome".into(),
            Self::Audiobookshelf => "Audiobookshelf".into(),
            Self::Jellyfin(None) => "Jellyfin".into(),
            Self::Plex(None) => "Plex".into(),
            Self::Jellyfin(Some(lib)) => format!("Jellyfin · {}", lib.name),
            Self::Plex(Some(lib)) => format!("Plex · {}", lib.name),
        }
    }

    /// Every filter the sources offer, in the order Filter steps through them.
    pub fn options(sources: &SearchSources) -> Vec<Self> {
        let mut out = vec![Self::All, Self::Local];
        if sources.navidrome {
            out.push(Self::Navidrome);
        }
        if sources.abs {
            out.push(Self::Audiobookshelf);
        }
        if let Some(libs) = &sources.jellyfin {
            out.push(Self::Jellyfin(None));
            out.extend(libs.iter().cloned().map(|l| Self::Jellyfin(Some(l))));
        }
        if let Some(libs) = &sources.plex {
            out.push(Self::Plex(None));
            out.extend(libs.iter().cloned().map(|l| Self::Plex(Some(l))));
        }
        if sources.immich {
            out.push(Self::Immich);
        }
        if sources.subwave {
            out.push(Self::SubWave);
        }
        out
    }

    /// The filter after this one; past the last, or when this one is gone, All.
    pub fn next(&self, sources: &SearchSources) -> Self {
        let options = Self::options(sources);
        options
            .iter()
            .position(|o| o == self)
            .and_then(|i| options.get(i + 1))
            .cloned()
            .unwrap_or_default()
    }

    pub fn includes_local(&self) -> bool {
        matches!(self, Self::All | Self::Local)
    }

    pub fn includes_navidrome(&self) -> bool {
        matches!(self, Self::All | Self::Navidrome)
    }

    pub fn includes_abs(&self) -> bool {
        matches!(self, Self::All | Self::Audiobookshelf)
    }

    /// Whether Jellyfin is searched and in which library (`Some(None)`: all of them).
    pub fn jellyfin_scope(&self) -> Option<Option<&str>> {
        match self {
            Self::All => Some(None),
            Self::Jellyfin(lib) => Some(lib.as_ref().map(|l| l.id.as_str())),
            _ => None,
        }
    }

    /// Whether Plex is searched and in which library (`Some(None)`: all of them).
    pub fn plex_scope(&self) -> Option<Option<&str>> {
        match self {
            Self::All => Some(None),
            Self::Plex(lib) => Some(lib.as_ref().map(|l| l.id.as_str())),
            _ => None,
        }
    }
}

/// A kind of search result, in the order the page lists them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    Artists,
    Albums,
    Playlists,
    Audiobooks,
    Videos,
    Songs,
}
impl Section {
    pub fn key(self) -> &'static str {
        match self {
            Self::Artists => "artists",
            Self::Albums => "albums",
            Self::Playlists => "playlists",
            Self::Audiobooks => "audiobooks",
            Self::Videos => "videos",
            Self::Songs => "songs",
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Artists => "Artists",
            Self::Albums => "Albums",
            Self::Playlists => "Playlists",
            Self::Audiobooks => "Audiobooks",
            Self::Videos => "Videos",
            Self::Songs => "Songs",
        }
    }
    fn parse(key: &str) -> Option<Self> {
        [
            Self::Artists,
            Self::Albums,
            Self::Playlists,
            Self::Audiobooks,
            Self::Videos,
            Self::Songs,
        ]
        .into_iter()
        .find(|s| s.key() == key)
    }
}

/// The search page's filter: what was typed and, after U+1F, the section
/// shown alone ("love\u{1f}songs", from See All).
pub fn search_parts(filter: &str) -> (&str, Option<Section>) {
    match filter.split_once('\u{1f}') {
        Some((query, section)) => (query, Section::parse(section)),
        None => (filter, None),
    }
}
impl Row {
    pub fn item(&self, tracks: &[Track]) -> Item {
        match self {
            Self::Track(i) => track_item(*i, &tracks[*i]),
            Self::AlbumTrack(i) => {
                let mut item = track_item(*i, &tracks[*i]);
                item.secondary.clear();
                item
            }
            Self::SearchSong(i) => {
                let t = &tracks[*i];
                let mut item = track_item(*i, t);
                if !t.album.is_empty() {
                    item.secondary = format!("{} · {}", item.secondary, t.album);
                }
                item
            }
            Self::SearchAlbum(i) => {
                let t = &tracks[*i];
                album_item(&t.album, &t.album_artist, *i, t, t.year)
            }
            Self::FolderTrack(i) => file_item(*i, &tracks[*i]),
            Self::Item(i) => i.clone(),
        }
    }
    pub fn track(&self) -> Option<usize> {
        match self {
            Self::Track(i) | Self::AlbumTrack(i) | Self::SearchSong(i) | Self::FolderTrack(i) => {
                Some(*i)
            }
            Self::SearchAlbum(_) | Self::Item(_) => None,
        }
    }
    /// The row's part of the search page, without making its item.
    pub fn search_kind(&self) -> SearchKind {
        match self {
            Self::Item(i) if i.key == SEARCH_FIELD => SearchKind::Field,
            Self::Item(i) if i.key == SEARCH_FILTER => SearchKind::SeeAll,
            Self::Item(i) if i.key == SEARCH_PLAY_ALL => SearchKind::PlayAll,
            Self::Item(i) if i.key.starts_with(SEARCH_SEE_ALL) => SearchKind::SeeAll,
            Self::Item(i) if i.key.starts_with(HEADING) => SearchKind::Heading,
            _ => SearchKind::Result,
        }
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SearchStatus {
    #[default]
    Complete,
    Searching,
    Incomplete,
}

#[derive(Default)]
pub struct Catalog {
    pub(crate) search_status: SearchStatus,
    stamp: Option<Stamp>,
    /// Shared with `whole` for a whole-library list: Songs opened again shows the kept rows, not
    /// a copy of 120 000 of them.
    pub rows: Rc<Vec<Row>>,
    /// The letter each row files under, read when a letter jump first
    /// passes it (#30); cleared with the rows.
    letters: Vec<Option<char>>,
    /// The search page: what it found ("2 artists · 9 songs", or "No
    /// matches") and how many results that is.
    pub summary: String,
    pub found: usize,
    /// Folded names for the library search (kept across routes).
    pub index: crate::search::Index,
    /// Every song the search found, in its order: Play All and a song's
    /// queue take them all, not only the few the page shows.
    pub search_songs: Vec<usize>,
    /// The playlists as Playlists lists them, for the search (#44), and the
    /// playlists' generation they were made from.
    pub playlists: Vec<Item>,
    pub playlists_generation: Option<u64>,
    /// Active source filter for built-in Search.
    pub search_filter: SearchFilter,
    /// Remote search sections (Navidrome / Audiobookshelf) for the current query.
    pub remote_sections: Vec<(&'static str, Vec<Item>)>,
    /// Every folder's songs and folders, made once per library.
    pub(crate) folders: crate::folders::FolderIndex,
    /// The whole-library lists (Songs, Albums, Artists, Genres) as last
    /// built for this library: opening one again does not sort 120 000
    /// songs again (Beta 8.39).
    whole: Vec<(WholeKey, Rc<Vec<Row>>)>,
}
/// What the rows were built from: the library, the screen and its filter, who Artists lists
/// and how albums are ordered (Albums, and within an artist, Y2Reborn #75).
type Stamp = (
    usize,
    usize,
    Screen,
    String,
    reborn_core::ArtistsList,
    (reborn_core::AlbumOrder, reborn_core::ArtistAlbums),
    // The play history, for the lists made from it (Recently Played, Most Played): no other
    // list changes when a song is counted.
    Option<u64>,
);
/// A whole-library list: the library, the screen, who Artists lists and how
/// Albums orders them.
type WholeKey = (
    (usize, usize),
    Screen,
    reborn_core::ArtistsList,
    (reborn_core::AlbumOrder, reborn_core::ArtistAlbums),
);
impl Catalog {
    /// The search page (Beta 8.32): the field, then each kind of result
    /// under its heading — artists, albums, playlists, audiobooks, then songs
    /// with Play All. Each section shows its first results and See All; See
    /// All shows one section whole (#44). The keyboard's preview shows the
    /// first results of these rows.
    fn search_rows(&mut self, m: &AppModel, tracks: &[Track]) {
        let (query, only) = search_parts(&m.navigation.filter);
        let include_local = self.search_filter.includes_local();
        let results = if include_local {
            self.index.search(tracks, query)
        } else {
            crate::search::Results::default()
        };
        // Audiobooks and playlists by name, matched as music is: every typed
        // word begins a word (they are not among the songs).
        let folded = reborn_core::sort::fold(query);
        let named =
            |name: &str| crate::search::words_match(&folded, &reborn_core::sort::fold(name));
        let blank = folded.trim().is_empty();
        let books: Vec<reborn_core::books::Book> = if blank || !include_local {
            vec![]
        } else {
            reborn_core::books::books(tracks)
                .into_iter()
                .filter(|b| named(&format!("{} {}", b.title, b.author)))
                .collect()
        };
        let playlists: Vec<Item> = if blank || !include_local {
            vec![]
        } else {
            self.playlists
                .iter()
                .filter(|p| named(&p.label))
                .cloned()
                .collect()
        };
        let videos: Vec<Row> =
            if !blank && (include_local || self.search_filter == SearchFilter::Videos) {
                tracks
                    .iter()
                    .enumerate()
                    .filter(|(_, t)| t.is_video() && named(crate::track_title(t)))
                    .map(|(i, t)| Row::Item(crate::views_videos::video_item(i, t)))
                    .collect()
            } else {
                Vec::new()
            };
        let remote_count: usize = if only.is_none() {
            self.remote_sections
                .iter()
                .map(|(_, items)| items.len())
                .sum()
        } else {
            0
        };
        let mut parts: Vec<String> = [
            (results.artists.len(), "artist", "artists"),
            (results.albums.len(), "album", "albums"),
            (playlists.len(), "playlist", "playlists"),
            (videos.len(), "video", "videos"),
            (books.len(), "audiobook", "audiobooks"),
            (results.songs.len(), "song", "songs"),
        ]
        .into_iter()
        .filter(|(n, ..)| *n > 0)
        .map(|(n, one, many)| crate::components::count(n, one, many))
        .collect();
        if remote_count > 0 {
            parts.push(crate::components::count(
                remote_count,
                "service result",
                "service results",
            ));
        }
        self.found = results.artists.len()
            + results.albums.len()
            + playlists.len()
            + books.len()
            + results.songs.len()
            + videos.len()
            + remote_count;
        self.summary = match self.search_status {
            SearchStatus::Searching => "Searching…".into(),
            SearchStatus::Incomplete if parts.is_empty() => "Search incomplete".into(),
            SearchStatus::Incomplete => "Partial results".into(),
            SearchStatus::Complete if parts.is_empty() => "No matches".into(),
            SearchStatus::Complete => parts.join(" · "),
        };
        self.search_songs = results.songs.clone();
        // One section alone has no field: Back returns to the whole page.
        if only.is_none() {
            // Skins show this row as a list row: it names the search.
            self.push(
                Item::new("Edit Search", SEARCH_FIELD)
                    .with_secondary(format!("“{query}” · {}", self.summary)),
            );
            self.push(
                Item::new("Filter", SEARCH_FILTER).with_secondary(self.search_filter.label()),
            );
        }
        let artists = results
            .artists
            .into_iter()
            .map(|(artist, i, albums)| {
                let mut item = Item::new(display_or_unknown(&artist), format!("artist:{artist}"))
                    .with_secondary(crate::components::count(albums, "album", "albums"));
                item.art = Some(i);
                Row::Item(item)
            })
            .collect();
        self.section(only, Section::Artists, artists, None);
        let albums = results.albums.into_iter().map(Row::SearchAlbum).collect();
        self.section(only, Section::Albums, albums, None);
        self.section(
            only,
            Section::Playlists,
            playlists.into_iter().map(Row::Item).collect(),
            None,
        );
        let books = books
            .into_iter()
            .map(|book| {
                let mut item = Item::new(book.title.clone(), format!("book:{}", book.key))
                    .with_secondary(if book.author.is_empty() {
                        "Audiobook".to_owned()
                    } else {
                        book.author.clone()
                    });
                item.art = book.art;
                Row::Item(item)
            })
            .collect();
        self.section(only, Section::Audiobooks, books, None);
        self.section(only, Section::Videos, videos, None);
        let play_all = (results.songs.len() > 1).then(|| {
            Item::new("Play All", SEARCH_PLAY_ALL).with_secondary(crate::components::count(
                results.songs.len(),
                "song",
                "songs",
            ))
        });
        let songs = results.songs.into_iter().map(Row::SearchSong).collect();
        self.section(only, Section::Songs, songs, play_all);
        if only.is_none() {
            let remote = std::mem::take(&mut self.remote_sections);
            for (heading, items) in &remote {
                if !items.is_empty() {
                    let mut head = Item::new(*heading, format!("{HEADING}{heading}"));
                    head.enabled = false;
                    self.push(head);
                    for item in items {
                        self.push(item.clone());
                    }
                }
            }
            self.remote_sections = remote;
        }
    }

    /// Update the active Search filter and remote sections; invalidates the cached rows if changed.
    pub fn set_search_remote(
        &mut self,
        filter: SearchFilter,
        sections: Vec<(&'static str, Vec<Item>)>,
        status: SearchStatus,
    ) {
        if self.search_filter != filter
            || self.remote_sections != sections
            || self.search_status != status
        {
            self.search_status = status;
            self.search_filter = filter;
            self.remote_sections = sections;
            self.stamp = None;
        }
    }

    /// One kind of result under its heading: on the whole page its first
    /// few and See All, alone all of it (`only`); another section alone
    /// leaves it out.
    fn section(
        &mut self,
        only: Option<Section>,
        section: Section,
        rows: Vec<Row>,
        lead: Option<Item>,
    ) {
        let total = rows.len();
        if total == 0 || only.is_some_and(|o| o != section) {
            return;
        }
        let mut heading = Item::new(section.name(), format!("{HEADING}{}", section.key()))
            .with_secondary(crate::screens::count_label(total));
        heading.enabled = false;
        self.push(heading);
        if let Some(lead) = lead {
            self.push(lead);
        }
        let whole = only.is_some() || total <= SECTION_PREVIEW;
        self.rows_mut().extend(
            rows.into_iter()
                .take(if whole { total } else { SECTION_PREVIEW }),
        );
        if !whole {
            self.push(Item::new(
                format!("See All {total} {}", section.name()),
                format!("{SEARCH_SEE_ALL}{}", section.key()),
            ));
        }
    }

    /// Folders: the storages, or an opened folder (its Shuffle, its folders, its songs).
    fn folder_rows(&mut self, m: &AppModel, tracks: &[Track]) {
        let parent =
            std::path::Path::new(m.navigation.filter.strip_prefix("folder:").unwrap_or(""));
        if parent.as_os_str().is_empty() {
            self.folder_roots(m, tracks);
            return;
        }
        // A folder as a file manager shows it (Beta 8.39): its
        // folders, then its songs, both by name with numbers in
        // number order; songs by file name, not by title or artist.
        self.folders.ensure(tracks);
        let (folders, songs) = self.folders.listing(tracks, parent);
        // Shuffle the folder with everything in its folders (a Reddit user, 2026-11-13;
        // holding Select on the folder's row did it from the folder above).
        if !songs.is_empty() || folders.iter().any(|(_, n)| *n > 0) {
            for item in crate::play_options::header_rows(Screen::Folders) {
                self.push(item);
            }
        }
        for (child, songs) in folders {
            let name = child
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            self.push(
                Item::new(name, format!("folder:{}", child.display()))
                    .with_secondary(crate::components::count(songs, "song", "songs")),
            );
        }
        self.rows_mut()
            .extend(songs.into_iter().map(Row::FolderTrack));
    }

    fn push(&mut self, item: Item) {
        self.rows_mut().push(Row::Item(item));
    }
    /// The rows being built. `ensure` starts each list with rows of its own, so they are not
    /// shared yet and nothing is copied here.
    fn rows_mut(&mut self) -> &mut Vec<Row> {
        Rc::make_mut(&mut self.rows)
    }
    pub fn clear(&mut self) {
        self.stamp = None;
        self.index = Default::default();
        self.whole.clear();
        self.folders = Default::default();
    }
    /// The playlists the search looks through, as Playlists lists them.
    pub fn set_playlists(&mut self, generation: u64, items: Vec<Item>) {
        self.playlists = items;
        self.playlists_generation = Some(generation);
        self.stamp = None;
    }
    pub fn ensure(&mut self, m: &AppModel, tracks: &[Track]) {
        let stamp = (
            tracks.as_ptr() as usize,
            tracks.len(),
            m.screen,
            m.navigation.filter.clone(),
            m.settings.artists_list,
            (m.settings.album_order, m.settings.artist_albums),
            crate::play_options::follows_plays(&m.navigation.filter)
                .then(|| m.play_stats.generation()),
        );
        if self.stamp.as_ref() == Some(&stamp) {
            return;
        }
        self.stamp = Some(stamp);
        self.rows = Rc::default();
        self.letters.clear();
        let whole = (m.navigation.filter.is_empty()
            && matches!(
                m.screen,
                Screen::Tracks | Screen::Albums | Screen::Artists | Screen::Genres
            ))
        .then(|| {
            (
                crate::library_stamp(tracks),
                m.screen,
                m.settings.artists_list,
                (m.settings.album_order, m.settings.artist_albums),
            )
        });
        if let Some(key) = whole {
            self.whole.retain(|(k, _)| k.0 == key.0);
            if let Some((_, rows)) = self.whole.iter().find(|(k, _)| *k == key) {
                self.rows = Rc::clone(rows);
                return;
            }
            self.build(m, tracks);
            self.whole.push((key, Rc::clone(&self.rows)));
            return;
        }
        self.build(m, tracks);
    }
    /// A whole-library list built ahead (`Ui::prewarm`); the rows on screen
    /// stay as they are.
    pub(crate) fn prewarm(&mut self, m: &AppModel, tracks: &[Track], screen: Screen) {
        let key = (
            crate::library_stamp(tracks),
            screen,
            m.settings.artists_list,
            (m.settings.album_order, m.settings.artist_albums),
        );
        if self.whole.iter().any(|(k, _)| *k == key) {
            return;
        }
        let view = AppModel {
            screen,
            settings: m.settings.clone(),
            sources: m.sources.clone(),
            ..Default::default()
        };
        let shown = std::mem::take(&mut self.rows);
        self.build(&view, tracks);
        self.whole.retain(|(k, _)| k.0 == key.0);
        self.whole
            .push((key, std::mem::replace(&mut self.rows, shown)));
    }
    fn build(&mut self, m: &AppModel, tracks: &[Track]) {
        match m.screen {
            Screen::Search => self.search_rows(m, tracks),
            Screen::Albums => {
                let mut albums = BTreeMap::new();
                for (i, t) in tracks.iter().enumerate().filter(|(_, t)| {
                    t.is_music()
                        && (m.navigation.filter.is_empty()
                            || track_matches(t, &m.navigation.filter))
                }) {
                    let entry = albums
                        .entry((t.album.as_str(), t.album_artist.as_str()))
                        .or_insert((i, t, 0));
                    entry.2 = crate::earliest_year(entry.2, t.year);
                }
                // A to Z by title, then album artist, articles skipped; or
                // by the artist shown, then oldest first (Customize > Album
                // Order, #56; Y2Reborn #66).
                let mut albums: Vec<_> = albums.into_iter().collect();
                match m.settings.album_order {
                    reborn_core::AlbumOrder::Title => {
                        albums.sort_by_cached_key(|((album, artist), _)| {
                            (title_key(album), artist_key(artist))
                        })
                    }
                    reborn_core::AlbumOrder::Artist => {
                        albums.sort_by_cached_key(|((album, artist), (_, t, year))| {
                            let artist = artist_key(shown_artist(artist, t));
                            let order = m.settings.artist_albums;
                            (artist, within_artist(order, *year, album))
                        })
                    }
                }
                // A genre's album view opens with all of its songs, then
                // Shuffle (as on an album page; user request).
                if m.navigation.filter.starts_with("genre:") && !albums.is_empty() {
                    let songs = tracks
                        .iter()
                        .filter(|t| track_matches(t, &m.navigation.filter))
                        .count();
                    self.push(
                        Item::new("All Songs", "all_songs")
                            .with_secondary(crate::components::count(songs, "song", "songs")),
                    );
                    for item in crate::play_options::header_rows(Screen::Albums) {
                        self.push(item);
                    }
                }
                // A genre's album opens on that genre's songs (#50).
                let genre = m.navigation.filter.strip_prefix("genre:");
                for ((album, artist), (i, t, year)) in albums {
                    let mut item = album_item(album, artist, i, t, year);
                    if let Some(genre) = genre {
                        item.key = format!("{}\u{1f}genre:{genre}", item.key);
                    }
                    self.push(item);
                }
            }
            Screen::Genres => {
                let mut genres: BTreeMap<&str, GenreStats> = BTreeMap::new();
                // Each genre of a joined tag is a genre of its own (#40).
                for (i, t) in tracks.iter().enumerate().filter(|(_, t)| t.is_music()) {
                    for genre in t.genres() {
                        let entry =
                            genres
                                .entry(genre)
                                .or_insert((i, BTreeSet::new(), 0, t.artwork));
                        entry.1.insert((t.album.as_str(), t.album_artist.as_str()));
                        entry.2 += 1;
                        if !entry.3 && t.artwork {
                            entry.0 = i;
                            entry.3 = true;
                        }
                    }
                }
                // Untagged songs go last, under one honest name.
                let (mut named, untagged): (Vec<_>, Vec<_>) =
                    genres.into_iter().partition(|(genre, _)| !genre.is_empty());
                // A to Z as everywhere: case, accents and a leading article aside.
                named.sort_by_cached_key(|(genre, _)| title_key(genre));
                for (genre, (i, albums, songs, _)) in named.into_iter().chain(untagged) {
                    let label = if genre.is_empty() { "No Genre" } else { genre };
                    let albums = crate::components::count(albums.len(), "album", "albums");
                    let songs = crate::components::count(songs, "song", "songs");
                    let mut item = Item::new(label, format!("genre:{genre}"))
                        .with_secondary(format!("{albums} · {songs}"));
                    item.art = Some(i);
                    self.push(item);
                }
            }
            Screen::Artists => {
                let mut artists: BTreeMap<&str, (usize, BTreeSet<&str>, bool)> = BTreeMap::new();
                // Each name of a joined or "feat." tag is an artist of its
                // own, so a collaboration doesn't list its album again (#38);
                // or only album artists (Customize > Artists, #41).
                let album_artists =
                    m.settings.artists_list == reborn_core::ArtistsList::AlbumArtists;
                let prefix = if album_artists {
                    "albumartist"
                } else {
                    "artist"
                };
                for (i, t) in tracks.iter().enumerate().filter(|(_, t)| t.is_music()) {
                    let names = if album_artists {
                        vec![crate::album_artist_of(t)]
                    } else {
                        t.artists()
                    };
                    for artist in names {
                        let entry =
                            artists
                                .entry(artist)
                                .or_insert((i, BTreeSet::new(), t.artwork));
                        entry.1.insert(t.album.as_str());
                        if !entry.2 && t.artwork {
                            entry.0 = i;
                            entry.2 = true;
                        }
                    }
                }
                let mut artists: Vec<_> = artists.into_iter().collect();
                artists.sort_by_cached_key(|(artist, _)| artist_key(artist));
                for (artist, (i, albums, _)) in artists {
                    let mut item =
                        Item::new(display_or_unknown(artist), format!("{prefix}:{artist}"))
                            .with_secondary(crate::components::count(
                                albums.len(),
                                "album",
                                "albums",
                            ));
                    item.art = Some(i);
                    self.push(item);
                }
            }
            Screen::Folders => self.folder_rows(m, tracks),
            Screen::Tracks | Screen::Album | Screen::Artist => {
                for item in crate::play_options::header_rows(m.screen) {
                    self.push(item);
                }
                // Music's own lists (Recently Added, Played, Most Played): in their order.
                let list = crate::play_options::list_songs(m, tracks, &m.navigation.filter);
                let mut ids: Vec<_> = match &list {
                    Some(list) => list.iter().map(|&i| (i, &tracks[i])).collect(),
                    None => tracks
                        .iter()
                        .enumerate()
                        .filter(|(_, t)| t.is_music() && track_matches(t, &m.navigation.filter))
                        .collect(),
                };
                if ids.is_empty() {
                    self.rows_mut().clear();
                    return;
                }
                if m.screen == Screen::Tracks && m.navigation.filter.is_empty() {
                    ids.sort_by_cached_key(|(_, t)| {
                        title_key(if t.title.is_empty() {
                            &t.filename
                        } else {
                            &t.title
                        })
                    });
                }
                if m.screen == Screen::Album {
                    ids.sort_by_key(|(_, t)| album_order(t));
                }
                // An album opened from a genre shows that genre's songs and
                // offers the whole album at the end (#50).
                let whole = crate::album_parts(&m.navigation.filter)
                    .filter(|(_, _, genre)| genre.is_some() && m.screen == Screen::Album)
                    .map(|(artist, album, genre)| {
                        let key = format!("album:{artist}\u{1f}{album}");
                        let total = tracks
                            .iter()
                            .filter(|t| t.is_music() && track_matches(t, &key))
                            .count();
                        (key, total, genre.unwrap_or_default())
                    })
                    .filter(|(_, total, _)| *total > ids.len());
                if matches!(m.screen, Screen::Album | Screen::Artist) {
                    if let Some(Row::Item(item)) = self.rows_mut().first_mut() {
                        item.secondary = page_detail(m.screen, &ids, whole.as_ref());
                    }
                }
                if m.screen == Screen::Artist {
                    // An artist page lists the artist's albums, not their songs, in
                    // Customize > Browsing > Artist's Albums order (Y2Reborn #66, #75).
                    let mut albums = BTreeMap::new();
                    for (i, t) in &ids {
                        let entry = albums
                            .entry((t.album.as_str(), t.album_artist.as_str()))
                            .or_insert((*i, *t, 0));
                        entry.2 = crate::earliest_year(entry.2, t.year);
                    }
                    let mut albums: Vec<_> = albums.into_iter().collect();
                    let order = m.settings.artist_albums;
                    albums.sort_by_cached_key(|((album, artist), (_, _, year))| {
                        (within_artist(order, *year, album), artist_key(artist))
                    });
                    for ((album, artist), (i, t, year)) in albums {
                        self.push(album_item(album, artist, i, t, year));
                    }
                    return;
                }
                for (i, t) in ids {
                    // Album rows only name an artist when it differs.
                    if m.screen == Screen::Album
                        && (t.artist == t.album_artist || t.album_artist.is_empty())
                    {
                        self.rows_mut().push(Row::AlbumTrack(i));
                    } else {
                        self.rows_mut().push(Row::Track(i));
                    }
                }
                if let Some((key, total, _)) = whole {
                    self.push(Item::new(format!("Show All {total} Songs"), key));
                }
            }
            _ => {}
        }
    }
}
impl Catalog {
    /// Folders' first page: the storages (Internal Storage, SD Card), or
    /// the songs' folders when none is online.
    fn folder_roots(&mut self, m: &AppModel, tracks: &[Track]) {
        self.folders.ensure(tracks);
        let mut children = BTreeSet::new();
        for s in m.sources.iter().filter(|s| s.online) {
            children.insert(s.root.clone());
        }
        if children.is_empty() {
            for t in tracks.iter().filter(|t| t.is_music()) {
                if let Some(p) = t.path.parent() {
                    children.insert(p.to_path_buf());
                }
            }
        }
        for child in children {
            // Storage roots are named for what they are, not their path.
            let source = m.sources.iter().find(|s| s.root == child);
            let label = match source.map(|s| &s.kind) {
                Some(reborn_core::MediaSource::Internal) => "Internal Storage".into(),
                Some(reborn_core::MediaSource::SdCard(_)) => "SD Card".into(),
                None => child
                    .file_name()
                    .map(|x| x.to_string_lossy().into_owned())
                    .unwrap_or_else(|| child.display().to_string()),
            };
            // What a listener finds there (UI v4); free space is on Storage.
            let songs = self.folders.total(&child);
            let detail = match songs {
                0 if source.is_none() => "Folder".into(),
                0 => String::new(),
                n => crate::components::count(n, "song", "songs"),
            };
            self.push(
                Item::new(label, format!("folder:{}", child.display())).with_secondary(detail),
            );
        }
    }
}
impl Catalog {
    /// The letter row `index` files under in an A to Z list
    /// (`crate::initial`; Albums by artist: the artist's, #56), read once
    /// per row.
    pub(crate) fn letter(
        &mut self,
        tracks: &[Track],
        index: usize,
        screen: Screen,
        by_artist: bool,
    ) -> Option<char> {
        let row = self.rows.get(index)?;
        if self.letters.len() != self.rows.len() {
            self.letters = vec![None; self.rows.len()];
        }
        if let Some(letter) = self.letters[index] {
            return Some(letter);
        }
        let letter = match row {
            // Play All and Shuffle All stand above the letters.
            Row::Item(item) if crate::play_options::header_choice(&item.key).is_some() => {
                return None;
            }
            Row::Item(item) if by_artist && screen == Screen::Albums => {
                let t = tracks.get(item.art?)?;
                crate::initial(shown_artist(&t.album_artist, t), Screen::Artists)
            }
            Row::Item(item) => crate::initial(&item.label, screen),
            Row::FolderTrack(i) => crate::initial(&file_item(*i, &tracks[*i]).label, screen),
            Row::Track(i) | Row::AlbumTrack(i) | Row::SearchSong(i) => {
                crate::initial(crate::track_title(&tracks[*i]), screen)
            }
            Row::SearchAlbum(_) => return None,
        };
        self.letters[index] = Some(letter);
        Some(letter)
    }

    /// A letter jump from row `from` (#30): forward to the first row of the
    /// next letter (after the last letter: the last row); back to the first
    /// row of this letter, else of the one before. None when the row has no
    /// letter.
    pub(crate) fn letter_jump(
        &mut self,
        tracks: &[Track],
        from: usize,
        forward: bool,
        screen: Screen,
        by_artist: bool,
    ) -> Option<usize> {
        let letter = |c: &mut Self, i: usize| c.letter(tracks, i, screen, by_artist);
        let here = letter(self, from)?;
        if forward {
            let mut i = from + 1;
            while i < self.rows.len() && letter(self, i) == Some(here) {
                i += 1;
            }
            return Some(i.min(self.rows.len() - 1));
        }
        let mut first = from;
        while first > 0 && letter(self, first - 1) == Some(here) {
            first -= 1;
        }
        if first < from || first == 0 {
            return Some(first);
        }
        let before = letter(self, first - 1);
        let mut i = first - 1;
        while i > 0 && letter(self, i - 1) == before {
            i -= 1;
        }
        Some(i)
    }
}
/// A file or folder name's place in Folders (`natural_key`); the name
/// itself breaks ties.
pub(crate) fn name_key(name: &str) -> (String, String) {
    (reborn_core::sort::natural_key(name), name.to_owned())
}
/// A song in Folders: its file name without the extension.
fn file_item(i: usize, t: &Track) -> Item {
    let mut item = track_item(i, t);
    let stem = std::path::Path::new(&t.filename)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty());
    if let Some(stem) = stem {
        item.label = stem;
    }
    item
}
/// A to Z keys (`reborn_core::sort::sort_key`): an artist skips a leading
/// "The ", a title "The", "A" or "An". The name itself breaks ties.
fn artist_key(name: &str) -> (String, String) {
    (sort_key(name, SortAs::Artist), name.to_owned())
}
fn title_key(name: &str) -> (String, String) {
    (sort_key(name, SortAs::Title), name.to_owned())
}
/// The artist an album row shows: its album artist, else its first song's.
fn shown_artist<'a>(album_artist: &'a str, t: &'a Track) -> &'a str {
    if album_artist.is_empty() {
        &t.artist
    } else {
        album_artist
    }
}
/// The artist an album row names for `t`, one of its songs, without the year (Cover Flow shows
/// the year in its own line, Y2Reborn #73).
pub(crate) fn album_artist(t: &Track) -> std::borrow::Cow<'_, str> {
    crate::names_or_unknown(shown_artist(&t.album_artist, t))
}
/// Where a song stands on its album's page: by disc, track, then file name.
pub(crate) fn album_order(t: &Track) -> (u32, u32, &str) {
    (t.disc, t.track, t.filename.as_str())
}
/// An album row: its artist, and its year when known (Y2Reborn #66).
fn album_item(album: &str, artist: &str, index: usize, t: &Track, year: u16) -> Item {
    let artist = crate::names_or_unknown(shown_artist(artist, t));
    let secondary = match year {
        0 => artist.into_owned(),
        year => format!("{artist} · {year}"),
    };
    let mut item = Item::new(display_or_unknown(album), album_filter(t)).with_secondary(secondary);
    item.art = Some(index);
    item
}
/// Sorts years oldest first and unknown ones last.
/// Where an album stands among one artist's albums (Y2Reborn #75): by year either way, albums
/// without a year last, or A to Z.
fn within_artist(
    order: reborn_core::ArtistAlbums,
    year: u16,
    album: &str,
) -> (u16, (String, String)) {
    use reborn_core::ArtistAlbums::*;
    let year = match (order, year) {
        (Title, _) => 0,
        (NewestFirst, 1..) => u16::MAX - 1 - year,
        _ => year_key(year),
    };
    (year, title_key(album))
}
fn year_key(year: u16) -> u16 {
    if year == 0 {
        u16::MAX
    } else {
        year
    }
}
fn track_item(i: usize, t: &Track) -> Item {
    let mut item = Item::new(
        if t.title.is_empty() {
            &t.filename
        } else {
            &t.title
        },
        format!("track:{i}"),
    )
    .with_secondary(crate::names_or_unknown(&t.artist));
    item.art = Some(i);
    item
}

/// The line under an album's or artist's page title: "2019 · 12 songs · 48:10". An album opened from
/// a genre counts that genre's songs of all of them; an album's page leads with its year, as album
/// lists do (Y2Linux #125).
fn page_detail(
    screen: Screen,
    ids: &[(usize, &Track)],
    whole: Option<&(String, usize, &str)>,
) -> String {
    let songs = match whole {
        Some((_, total, genre)) => format!(
            "{} · {} of {total} songs",
            if genre.is_empty() { "No Genre" } else { genre },
            ids.len()
        ),
        None => crate::components::count(ids.len(), "song", "songs"),
    };
    let length = crate::components::time(ids.iter().map(|(_, t)| t.duration_ms).sum());
    let year = ids
        .iter()
        .fold(0, |y, (_, t)| crate::earliest_year(y, t.year));
    match year {
        year if year > 0 && screen == Screen::Album => format!("{year} · {songs} · {length}"),
        _ => format!("{songs} · {length}"),
    }
}
