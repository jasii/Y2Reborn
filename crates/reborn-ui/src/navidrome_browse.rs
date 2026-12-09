//! Browsing a Navidrome library: what the server answered for each page, the page's state
//! while it is on the way, and what Select does on the Navidrome screens.
use crate::*;
use reborn_core::{
    AlbumKind, Browse, NavidromePlay, NavidromeRequest, NavidromeSyncItem, NavidromeWhat, QueueHow,
};
use std::collections::HashMap;

/// What a page says when Wi-Fi is off.
pub const OFFLINE: &str = "Connect to Wi-Fi first";

/// The first part of a cover's address in `Ui::take_wanted_logos`; the application fetches
/// what follows it from the server.
pub const COVER_PREFIX: &str = "navidrome:";

/// The thumbnail key and address of a cover, as `Ui::want_logo` takes them.
pub fn cover_address(cover: &str) -> (u64, String) {
    let address = format!("{COVER_PREFIX}{cover}");
    (reborn_core::logo_key(&address), address)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NdArtist {
    pub id: String,
    pub name: String,
    pub albums: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NdAlbum {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub year: Option<i32>,
    pub songs: u32,
    pub cover: Option<String>,
}

/// A song as the pages carry it: everything a queue entry needs.
pub type NdSong = reborn_core::NavidromeSong;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NdPlaylist {
    pub id: String,
    pub name: String,
    pub songs: u32,
    pub seconds: u32,
}

/// An album's or a playlist's songs with what its header shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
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
}

/// What is on the player from Navidrome, and what the sync is doing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NdSync {
    pub items: Vec<SyncedItem>,
    /// "Syncing 3 of 12 \u{b7} Night Drive", "Waiting for Wi-Fi", why it stopped; `None` when idle.
    pub line: Option<String>,
    /// A job runs or waits (Cancel Sync is offered).
    pub active: bool,
}

impl NdSync {
    pub fn has(&self, key: &str) -> bool {
        self.items.iter().any(|i| i.key == key)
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
    artists: Option<Load<Vec<NdArtist>>>,
    artist: HashMap<String, Load<Vec<NdAlbum>>>,
    album: HashMap<String, Load<NdSongs>>,
    lists: HashMap<AlbumKind, NdAlbumList>,
    playlists: Option<Load<Vec<NdPlaylist>>>,
    playlist: HashMap<String, Load<NdSongs>>,
    search: HashMap<String, Load<NdFound>>,
    /// The words last typed in Search.
    pub query: String,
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

    /// A request goes out: show Loading where nothing is shown yet.
    pub fn asking(&mut self, browse: &Browse) {
        match browse {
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

    pub fn apply(&mut self, delivered: Delivered) {
        match delivered {
            Delivered::Artists(artists) => self.artists = Some(Load::Ready(artists)),
            Delivered::Playlists(lists) => self.playlists = Some(Load::Ready(lists)),
            Delivered::Artist { id, albums } => put(&mut self.artist, &id, Load::Ready(albums)),
            Delivered::Album { id, page } => put(&mut self.album, &id, Load::Ready(page)),
            Delivered::Playlist { id, page } => put(&mut self.playlist, &id, Load::Ready(page)),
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
                }
                list.next = offset + albums.len() as u32;
                for album in albums {
                    if !list.albums.iter().any(|a| a.id == album.id) {
                        list.albums.push(album);
                    }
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
            .find(|a| a.id == id)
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
        listed.chain(found.flatten()).find(|a| a.id == id)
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
pub(crate) fn id_and_name(filter: &str) -> (&str, &str) {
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
    fn navidrome_read(&self, m: &AppModel) -> Option<Browse> {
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
            Screen::NavidromePlaylist => Browse::Playlist(id.to_owned()),
            Screen::NavidromeSearch => Browse::Search(filter.to_owned()),
            _ => return None,
        })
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

    /// Select on a Navidrome screen. A song plays its page from that song.
    pub(crate) fn navidrome_select(&mut self, m: &mut AppModel, key: &str) -> Effect {
        match key {
            "nd_artists" => return self.navidrome_open(m, Screen::NavidromeArtists, ""),
            "nd_albums" => Self::go(m, Screen::NavidromeAlbums, ""),
            "nd_playlists" => return self.navidrome_open(m, Screen::NavidromePlaylists, ""),
            "nd_search" | "nd_search_again" => {
                let typed = if key == "nd_search_again" {
                    m.navigation.filter.clone()
                } else {
                    self.nd.query.clone()
                };
                self.keyboard = Some(keyboard::Keyboard::new(
                    keyboard::Purpose::NavidromeSearch,
                    typed,
                ));
            }
            "nd_retry" | "nd_more_retry" => {
                let read = match self.navidrome_paging_read(m) {
                    Some(read) if key == "nd_more_retry" => Some(read),
                    _ => self.navidrome_read(m),
                };
                if let Some(browse) = read {
                    return self.navidrome_ask(browse);
                }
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
            let opened = format!("nd_{kind}:{id}");
            return if kind == "album" || kind == "playlist" {
                self.navidrome_open_item(m, &opened)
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
    fn navidrome_page_songs(&self, m: &AppModel) -> Vec<NdSong> {
        let (id, _) = id_and_name(&m.navigation.filter);
        let page = match m.screen {
            Screen::NavidromeAlbum => self.nd.album(id),
            Screen::NavidromePlaylist => self.nd.playlist(id),
            Screen::NavidromeSearch | Screen::Search => {
                let query = crate::catalog::search_parts(&m.navigation.filter).0;
                return match self.nd.found(query) {
                    Some(Load::Ready(found)) => found.songs.clone(),
                    _ => Vec::new(),
                };
            }
            _ => None,
        };
        match page {
            Some(Load::Ready(page)) => page.songs.clone(),
            _ => Vec::new(),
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
        let Some(at) = songs.iter().position(|s| s.id == id) else {
            return Effect::None;
        };
        let label = self.navidrome_page_label(m);
        let (songs, start) = match how {
            QueueHow::Replace => (songs, at),
            QueueHow::Next | QueueHow::Last => (vec![songs[at].clone()], 0),
        };
        Effect::Navidrome(NavidromeRequest::Play(NavidromePlay {
            what: NavidromeWhat::Songs { songs, start },
            how,
            shuffle,
            label,
        }))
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
            if let Some(subject) = subject {
                rows.push(self.sync_row(&subject.key()));
            }
            rows
        };
        if key.starts_with("nd_song:") {
            let in_list = matches!(m.screen, Screen::NavidromeAlbum | Screen::NavidromePlaylist);
            return with_sync(
                whole(in_list),
                self.sync_subject(m, key).filter(|_| in_list),
            );
        }
        if key.starts_with("nd_album:") || key.starts_with("nd_playlist:") {
            return with_sync(whole(true), self.sync_subject(m, key));
        }
        if let Some(id) = key.strip_prefix("nd_artist:") {
            let name = self.nd.find_artist(id).map(|a| a.name.clone());
            let mut rows = vec![Item::new("Sync to Player", "nd_sync")];
            if name.is_some_and(|n| !self.nd.sync.albums_of(&n).is_empty()) {
                rows.push(Item::new("Remove from Player", "nd_unsync"));
            }
            return rows;
        }
        if key.starts_with("nd_synced:") {
            return vec![Item::new("Remove from Player", "nd_unsync")];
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
        match m.screen {
            Screen::NavidromeAlbum => Some(item(false, id, Some(name.to_owned()))),
            Screen::NavidromePlaylist => Some(item(true, id, Some(name.to_owned()))),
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
        let (what, label) = if let Some(id) = key.strip_prefix("nd_album:") {
            let title = self.nd.find_album(id).map(|a| a.title.clone());
            (NavidromeWhat::Album(id.to_owned()), title)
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
        self.nd.query.clone_from(&query);
        // A search from a results page replaces it.
        if m.screen == Screen::NavidromeSearch {
            Self::back(m);
        }
        self.navidrome_open(m, Screen::NavidromeSearch, query)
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
        let read = self.navidrome_paging_read(m)?;
        let Browse::AlbumList { kind, .. } = &read else {
            return None;
        };
        let list = self.nd.list(*kind)?;
        let near_end = m.navigation.focus + 10 >= list.albums.len();
        if !list.more || list.asking || list.error.is_some() || !near_end {
            return None;
        }
        Some(self.navidrome_ask(read))
    }
}
