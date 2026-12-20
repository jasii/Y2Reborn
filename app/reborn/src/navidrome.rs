//! The Navidrome account: the worker that talks to the server, the state file,
//! the `Navidrome.json` import, what Settings > Navidrome shows and what the library pages
//! are told.
use crate::*;
use reborn_core::{
    AlbumKind, Browse, NavidromeEdit, NavidromePlay, NavidromeRequest, NavidromeSong,
    NavidromeSyncItem, NavidromeWhat, QueueHow, Track, NAVIDROME_BATCH,
};
use reborn_platform::navidrome::{self as account, Imported, State, StreamQuality, SyncFormat};
use reborn_platform::navidrome_stream::{self, Network, Prefetch, Setup};
use reborn_platform::navidrome_sync as sync;
use reborn_platform::subsonic::{
    self, AlbumList, Client, Credentials, Error, SearchLimits, ServerInfo,
};
use reborn_ui::navidrome_browse::{
    self as nd, Delivered, NdAlbum, NdArtist, NdFound, NdPlaylist, NdSong, NdSongs,
};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{channel, Receiver, Sender};

#[path = "navidrome_catalog.rs"]
pub(crate) mod catalog;
mod continuation;
mod edits;
mod offline;

enum Work {
    Request(Box<Job>),
    Check(Box<Job>, u32),
    Network(bool),
    Reset { clear: bool },
}

/// The size covers are asked for: the biggest tile is the album page's, 104 px.
const COVER_SIZE: u32 = 256;

/// Covers on disk, under the player's cache folder.
const COVER_DIR: &str = "navidrome-covers";

/// One call to the server.
#[derive(Clone, Debug)]
pub enum Call {
    Probe,
    Ping,
    Browse(Browse),
    Edit(NavidromeEdit),
    Replay(NavidromeEdit),
    /// Read the songs of an album or playlist a Play asked for.
    Songs(NavidromePlay),
    More(continuation::Read),
    /// Read an artist's albums to sync them.
    ArtistAlbums(String),
    /// Save a cover to `dest`; `key` is the thumbnail it becomes.
    Cover {
        key: u64,
        id: String,
        dest: PathBuf,
    },
}

/// What a call asks about: a newer call about the same thing makes an older answer stale.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    Refresh,
    Edit,
    Probe,
    Ping,
    Browse(Browse),
    Cover(u64),
    /// Only the newest Play is carried out.
    Songs,
    More,
    SyncArtist,
}

impl Call {
    fn key(&self) -> Key {
        match self {
            Call::Edit(_) | Call::Replay(_) => Key::Edit,
            Call::Probe => Key::Probe,
            Call::Ping => Key::Ping,
            Call::Browse(browse) => Key::Browse(browse.clone()),
            Call::Cover { key, .. } => Key::Cover(*key),
            Call::Songs(_) => Key::Songs,
            Call::More(_) => Key::More,
            Call::ArtistAlbums(_) => Key::SyncArtist,
        }
    }
}

/// What a finished call returns, one variant per [`Call`].
pub enum Answer {
    Offline,
    Removed(Browse),
    Edited(NavidromeEdit),
    Pong(ServerInfo),
    Browsed(Delivered),
    Albums(Vec<String>),
    Batch(Vec<NdSong>),
    /// The Play with its songs read.
    Songs(NavidromePlay),
    /// The cover is on disk (`true`) or could not be fetched.
    Cover(bool),
    /// An artist's albums, as sync items.
    SyncAlbums(Vec<NavidromeSyncItem>),
}

/// A request for the worker. `sequence` comes back in the [`Reply`]: an answer to an
/// older request than the newest about the same thing is dropped.
pub struct Job {
    pub sequence: u64,
    pub credentials: Credentials,
    pub call: Call,
}

pub struct Reply {
    pub sequence: u64,
    pub key: Key,
    pub result: Result<Answer, Error>,
}

/// The newest request about each thing; an answer is used only if it is that one.
#[derive(Default)]
struct Pending {
    fallback: Option<NavidromePlay>,
    source: Option<continuation::Anchor>,
    catalog_after: u64,
    last: u64,
    newest: HashMap<Key, u64>,
}

impl Pending {
    /// A new request about `key`: its sequence number.
    fn issue(&mut self, key: Key) -> u64 {
        self.last += 1;
        self.newest.insert(key, self.last);
        self.last
    }
    /// Whether an answer is the newest about its key; it is then used up.
    fn accept(&mut self, key: &Key, sequence: u64) -> bool {
        if *key == Key::Refresh {
            return sequence > self.catalog_after;
        }
        if self.newest.get(key) == Some(&sequence) {
            self.newest.remove(key);
            true
        } else {
            false
        }
    }
    /// Every answer still on the way is stale (sign out, another account).
    fn forget(&mut self) {
        self.newest.clear();
        self.fallback = None;
        self.source = None;
        self.catalog_after = self.last;
    }
}

/// Runs the calls one after the other on its own thread, so the screen never waits for the
/// network.
struct Worker {
    jobs: Receiver<Work>,
    catalog: catalog::Catalog,
    replies: Sender<Reply>,
}

impl Worker {
    fn run(mut self) {
        let mut online = false;
        loop {
            let work = if online && self.catalog.busy() {
                match self.jobs.recv_timeout(Duration::from_millis(120)) {
                    Ok(work) => work,
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(_) => {
                        if let Some(reply) = self.catalog.step() {
                            if self.replies.send(reply).is_err() {
                                break;
                            }
                        }
                        continue;
                    }
                }
            } else {
                let Ok(work) = self.jobs.recv() else { break };
                work
            };
            let job = match work {
                Work::Network(connected) => {
                    online = connected;
                    continue;
                }
                Work::Reset { clear } => {
                    self.catalog.reset(clear);
                    continue;
                }
                Work::Check(job, through) => {
                    self.catalog.check(&job, through);
                    continue;
                }
                Work::Request(job) => job,
            };
            let result = match &job.call {
                Call::Browse(browse) if catalog::supported(browse) => {
                    self.catalog.browse(&job, browse, online)
                }
                _ => Worker::call(&job),
            };
            if let Ok(Answer::Edited(NavidromeEdit::Favorite { song, starred })) = &result {
                let _ = self
                    .catalog
                    .favorite_changed(&job.credentials, song, *starred);
            }
            let reply = Reply {
                sequence: job.sequence,
                key: job.call.key(),
                result,
            };
            if self.replies.send(reply).is_err() {
                break;
            }
        }
    }

    fn call(job: &Job) -> Result<Answer, Error> {
        let client = Client::from_credentials(&job.credentials)?;
        match &job.call {
            Call::Edit(edit) => client.edit(edit).map(|()| Answer::Edited(edit.clone())),
            Call::Replay(edit) => edits::replay(&client, edit),
            Call::Probe | Call::Ping => client.ping().map(Answer::Pong),
            Call::Browse(browse) => read(&client, browse).map(Answer::Browsed),
            Call::More(read) => read.fetch(&client).map(Answer::Batch),
            Call::Songs(play) => songs_of(&client, play),
            Call::ArtistAlbums(id) => client.artist(id).map(|artist| {
                Answer::SyncAlbums(
                    artist
                        .album
                        .iter()
                        .map(|a| NavidromeSyncItem {
                            playlist: false,
                            id: a.id.clone(),
                            name: a.name.clone(),
                        })
                        .collect(),
                )
            }),
            Call::Cover { id, dest, .. } => {
                if let Some(dir) = dest.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                let url = client.cover_art_url(id, Some(COVER_SIZE));
                let stop = AtomicBool::new(false);
                let saved = client.download_file(&url, dest, &stop, &mut |_| {});
                Ok(Answer::Cover(saved.is_ok()))
            }
        }
    }
}

fn artist(a: &subsonic::Artist) -> NdArtist {
    NdArtist {
        starred: a.starred.is_some(),
        id: a.id.clone(),
        name: a.name.clone(),
        albums: a.album_count,
        cover: a.cover_art.clone(),
    }
}

fn album(a: &subsonic::Album) -> NdAlbum {
    NdAlbum {
        starred: a.starred.is_some(),
        id: a.id.clone(),
        title: a.name.clone(),
        artist: a.artist.clone(),
        artist_id: a.artist_id.clone(),
        year: a.year,
        songs: a.song_count,
        cover: a.cover_art.clone(),
    }
}

use sync::song;

/// A Play of an album or a playlist, with its songs read from the server.
fn songs_of(client: &Client, play: &NavidromePlay) -> Result<Answer, Error> {
    let songs: Vec<NavidromeSong> = match &play.what {
        NavidromeWhat::Artist(id) => {
            let mut ids: Vec<_> = client.artist(id)?.album.into_iter().map(|a| a.id).collect();
            if play.shuffle {
                shuffle_from(&mut ids, 0, shuffle_seed());
            }
            if play.how == QueueHow::Replace {
                return Ok(Answer::Albums(ids));
            }
            let mut tracks = Vec::new();
            for id in ids {
                if let Ok(album) = client.album(&id) {
                    tracks.extend(album.song.iter().map(song));
                }
            }
            tracks
        }
        NavidromeWhat::ShuffleAll => client.random_tracks()?.iter().map(song).collect(),
        NavidromeWhat::Songs { songs, .. } => songs.clone(),
        NavidromeWhat::Album(id) => client.album(id)?.song.iter().map(song).collect(),
        NavidromeWhat::Playlist(id) => client.playlist(id)?.entry.iter().map(song).collect(),
    };
    let start = match &play.what {
        NavidromeWhat::Songs { start, .. } => *start,
        _ => 0,
    };
    Ok(Answer::Songs(NavidromePlay {
        what: NavidromeWhat::Songs { songs, start },
        how: play.how,
        shuffle: play.shuffle,
        label: play.label.clone(),
    }))
}

/// The server can file "the bird and the bee" under T. Order the complete
/// index on the worker with the same key the wheel uses for letter jumps.
fn artist_list(mut artists: Vec<NdArtist>) -> Delivered {
    use reborn_core::sort::{sort_key, SortAs};
    artists.sort_by_cached_key(|artist| sort_key(&artist.name, SortAs::Artist));
    Delivered::Artists(artists)
}

/// One read of the library, as the pages show it.
fn read(client: &Client, browse: &Browse) -> Result<Delivered, Error> {
    Ok(match browse {
        Browse::Genres => {
            let mut genres = client.genres()?;
            genres.retain(|g| !g.trim().is_empty() && !g.contains(char::is_control));
            genres.sort_by_cached_key(|g| g.to_lowercase());
            genres.dedup();
            Delivered::Genres(genres)
        }
        Browse::Tracks { genre, offset } => Delivered::Tracks {
            genre: genre.clone(),
            offset: *offset,
            songs: client
                .tracks(genre, *offset, nd::TRACK_BATCH + 1)?
                .iter()
                .map(song)
                .collect(),
        },
        Browse::Artists => artist_list(
            client
                .artists()?
                .index
                .iter()
                .flat_map(|index| index.artist.iter().map(artist))
                .collect(),
        ),
        Browse::Artist(id) => Delivered::Artist {
            id: id.clone(),
            albums: client.artist(id)?.album.iter().map(album).collect(),
        },
        Browse::Album(id) => {
            let a = client.album(id)?;
            Delivered::Album {
                id: id.clone(),
                page: NdSongs {
                    artist: a.artist.clone(),
                    year: a.year,
                    cover: a.cover_art.clone(),
                    songs: a.song.iter().map(song).collect(),
                },
            }
        }
        Browse::AlbumList { kind, offset } => {
            let order = match kind {
                AlbumKind::Recent => AlbumList::Recent,
                AlbumKind::Newest => AlbumList::Newest,
                AlbumKind::Frequent => AlbumList::Frequent,
                AlbumKind::Random => AlbumList::Random,
                AlbumKind::AlphabeticalByName => AlbumList::AlphabeticalByName,
            };
            let albums = client.album_list(order, NAVIDROME_BATCH, *offset)?;
            Delivered::AlbumList {
                kind: *kind,
                offset: *offset,
                more: albums.len() as u32 >= NAVIDROME_BATCH,
                albums: albums.iter().map(album).collect(),
            }
        }
        Browse::Playlists => Delivered::Playlists(
            client
                .playlists()?
                .iter()
                .map(|p| NdPlaylist {
                    id: p.id.clone(),
                    name: p.name.clone(),
                    songs: p.song_count,
                    seconds: p.duration,
                })
                .collect(),
        ),
        Browse::Favorites => {
            let starred = client.favorites()?;
            Delivered::Favorites(NdFound {
                artists: starred.artist.iter().map(artist).collect(),
                albums: starred.album.iter().map(album).collect(),
                songs: starred.song.iter().map(song).collect(),
            })
        }
        Browse::Playlist(id) => {
            let p = client.playlist(id)?;
            Delivered::Playlist {
                id: id.clone(),
                page: NdSongs {
                    artist: String::new(),
                    year: None,
                    cover: p.cover_art.clone(),
                    songs: p.entry.iter().map(song).collect(),
                },
            }
        }
        Browse::Search(query) => {
            let found = client.search(query, SearchLimits::default())?;
            Delivered::Search {
                query: query.clone(),
                found: NdFound {
                    artists: found.artist.iter().map(artist).collect(),
                    albums: found.album.iter().map(album).collect(),
                    songs: found.song.iter().map(song).collect(),
                },
            }
        }
    })
}

/// What the connection test last said.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Check {
    Untested,
    Running,
    Said(String),
}

pub struct Navidrome {
    pub(crate) storage: crate::service_storage::Storage,
    pub(crate) availability: crate::service_storage::Availability,
    pub(crate) state: State,
    path: PathBuf,
    jobs: Option<Sender<Work>>,
    covers: Option<Sender<Job>>,
    catalog_online: bool,
    offline: offline::Library,
    edits: edits::Edits,
    indexing: Option<Receiver<(offline::Library, Vec<nd::SyncedItem>)>>,
    queued_index: Option<Vec<sync::Synced>>,
    selection: Option<reborn_ui::ServiceSelection>,
    showing_offline: bool,
    catalog_check: Instant,
    refresh_check: Instant,
    catalog_home: bool,
    pub(crate) replies: Receiver<Reply>,
    continuation: Option<continuation::Plan>,
    pending: Pending,
    check: Check,
    /// Covers in flight, temporarily unavailable, or rejected by the decoder.
    fetching: HashSet<u64>,
    pub(crate) retries: crate::artwork::CoverRetries,
    settled: HashSet<u64>,
    /// What the player was last told about how songs play (`None`: never).
    configured: Option<Configured>,
    /// The next song being fetched into the cache, and what it was started for.
    prefetch: Option<Prefetch>,
    prefetch_for: Option<(String, Network)>,
    prefetch_check: crate::navidrome::PrefetchCheck,
    pub(crate) network: Option<Network>,
    /// The sync worker, and what it last said it was doing.
    sync: Option<sync::Handle>,
    sync_status: sync::Status,
    /// Songs or playlists changed: the library is to be scanned again.
    pub(crate) rescan_wanted: bool,
    /// Plays reported to the server (`navidrome_plays`).
    pub(crate) plays: crate::navidrome_plays::Plays,
}

/// The settings that decide how a song plays: a change tells the player again.
#[derive(Clone, PartialEq)]
struct Configured {
    credentials: Option<Credentials>,
    quality: StreamQuality,
    sync_format: SyncFormat,
    cache_mb: u32,
    directory: PathBuf,
    music: PathBuf,
}

fn identity(state: &State) -> u64 {
    state.credentials.as_ref().map_or(0, |c| {
        crate::service_storage::Storage::identity(&c.url, &c.user)
    })
}

impl Navidrome {
    fn set_online(&mut self, online: bool) {
        if self.catalog_online != online {
            self.catalog_online = online;
            self.catalog_check = Instant::now();
            if let Some(jobs) = &self.jobs {
                let _ = jobs.send(Work::Network(online));
            }
        }
    }

    fn reset_catalog(&mut self, clear: bool) {
        self.catalog_home = false;
        self.pending.catalog_after = self.pending.last;
        self.pending
            .newest
            .retain(|key, _| !matches!(key,Key::Browse(b) if catalog::supported(b)));
        if let Some(jobs) = &self.jobs {
            let _ = jobs.send(Work::Reset { clear });
        }
    }

    /// Queue a call; whether the worker took it.
    fn send(&mut self, credentials: Credentials, call: Call) -> bool {
        let key = call.key();
        if matches!(&key, Key::Browse(read) if catalog::supported(read))
            && self.pending.newest.contains_key(&key)
        {
            return true;
        }
        let sequence = self.pending.issue(key.clone());
        let job = Job {
            sequence,
            credentials,
            call,
        };
        if matches!(job.call, Call::Cover { .. }) {
            if let Some(covers) = &self.covers {
                return covers.send(job).is_ok();
            }
        }
        let sent = self
            .jobs
            .as_ref()
            .is_some_and(|jobs| jobs.send(Work::Request(Box::new(job))).is_ok());
        if !sent {
            self.pending.newest.remove(&key);
        }
        sent
    }

    /// A cover that does not decode is not asked for again.
    pub fn settle(&mut self, thumb: u64) {
        self.settled.insert(thumb);
    }

    /// The file of a cover the screen wants (`cache` is the player's cache folder), fetched
    /// from the server first when it is not on disk. `None` until it is (the screen asks
    /// again) and for a cover that cannot be had.
    pub fn cover(&mut self, cache: &Path, online: bool, thumb: u64, id: &str) -> Option<PathBuf> {
        if let Some(path) = self.offline.covers.get(id) {
            return Some(path.clone());
        }
        if id.starts_with("local-cover-") {
            return None;
        }
        let owner = catalog::scope(self.state.credentials.as_ref()?, None);
        let file = cache.join(COVER_DIR).join(format!(
            "{:016x}-{thumb:016x}.img",
            reborn_core::logo_key(&owner)
        ));
        if file.exists() {
            return Some(file);
        }
        if self.retries.waiting(thumb)
            || self.settled.contains(&thumb)
            || self.fetching.len() >= 3
            || self.fetching.contains(&thumb)
        {
            return None;
        }
        let credentials = self.state.credentials.clone().filter(|_| online)?;
        let call = Call::Cover {
            key: thumb,
            id: id.to_owned(),
            dest: file,
        };
        if self.send(credentials, call) {
            self.fetching.insert(thumb);
        } else {
            self.retries.defer(thumb);
        }
        None
    }

    pub fn load(root: &Path) -> Navidrome {
        let path = root.join(account::STATE_FILE);
        let (jobs, queue) = channel::<Work>();
        let (replies_tx, replies) = channel();
        // Limit the queue of obsolete images and keep artwork off the
        // worker that serves cached lists and controls playback.
        let (covers, images) = channel::<Job>();
        let finished = replies_tx.clone();
        let covers = std::thread::Builder::new()
            .name("navidrome-covers".into())
            .spawn(move || {
                for job in images {
                    let reply = Reply {
                        sequence: job.sequence,
                        key: job.call.key(),
                        result: Worker::call(&job),
                    };
                    if finished.send(reply).is_err() {
                        break;
                    }
                }
            })
            .ok()
            .map(|_| covers);
        let worker = Worker {
            catalog: catalog::Catalog::new(root.join("cache/navidrome.sqlite")),
            jobs: queue,
            replies: replies_tx,
        };
        let jobs = std::thread::Builder::new()
            .name("navidrome".into())
            .spawn(move || worker.run())
            .ok()
            .map(|_| jobs);
        let state = State::load(&path);
        let storage = crate::service_storage::Storage::new(root, "navidrome", identity(&state));
        let root = &storage.root;
        Navidrome {
            state,
            storage: storage.clone(),
            availability: Default::default(),
            path,
            jobs,
            covers,
            catalog_online: false,
            offline: Default::default(),
            edits: edits::Edits::load(root),
            indexing: None,
            queued_index: None,
            selection: None,
            showing_offline: false,
            catalog_check: Instant::now(),
            refresh_check: Instant::now(),
            catalog_home: false,
            replies,
            continuation: None,
            pending: Pending::default(),
            check: Check::Untested,
            fetching: HashSet::new(),
            retries: Default::default(),
            settled: HashSet::new(),
            configured: None,
            prefetch: None,
            prefetch_for: None,
            prefetch_check: Default::default(),
            network: None,
            sync: sync::Handle::spawn(),
            sync_status: sync::Status::default(),
            rescan_wanted: false,
            plays: crate::navidrome_plays::Plays::load(root),
        }
    }
}

fn synced_item(item: sync::Synced) -> nd::SyncedItem {
    nd::SyncedItem {
        key: item.key,
        playlist: item.kind == sync::Kind::Playlist,
        id: item.id,
        name: item.name,
        artist: item.artist,
        songs: item.songs,
        complete: item.complete,
        synced_at: item.synced_at,
    }
}

/// Wi-Fi as streaming sees it. An idle power-down is a radio that is about to come back.
pub(crate) fn network_for(status: &WifiStatus, idle_off: bool) -> Network {
    match status {
        WifiStatus::Connected(_) | WifiStatus::NoInternet(_) => Network::Online,
        WifiStatus::Connecting(_) | WifiStatus::GettingAddress(_) => Network::Recovering,
        WifiStatus::Disconnected if idle_off => Network::Recovering,
        WifiStatus::Disconnected => Network::Offline,
    }
}

/// What starting a Navidrome song needs from Wi-Fi.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Start {
    Ready,
    /// The idle power-down switched Wi-Fi off: it has to come back first.
    WifiBack,
}

/// A song in the cache starts anywhere; one that has to stream needs Wi-Fi.
pub(crate) fn start_needs(
    cached: bool,
    status: &WifiStatus,
    idle_off: bool,
) -> Result<Start, String> {
    if cached {
        Ok(Start::Ready)
    } else if idle_off {
        Ok(Start::WifiBack)
    } else if *status == WifiStatus::Disconnected {
        Err(navidrome_stream::WIFI_NEEDED.into())
    } else {
        Ok(Start::Ready)
    }
}

/// File sizes can change while a stream fills. Check at most once a second
/// for a stable queue, but respond immediately to skips and network changes.
#[derive(Default)]
pub(crate) struct PrefetchCheck {
    last: std::cell::Cell<Option<(i64, i64, Network, Instant)>>,
}

impl PrefetchCheck {
    pub(crate) fn due(&self, current: i64, next: i64, net: Network, now: Instant) -> bool {
        if self.last.get().is_some_and(|(a, b, n, at)| {
            (a, b, n) == (current, next, net) && now.duration_since(at) < Duration::from_secs(1)
        }) {
            return false;
        }
        self.last.set(Some((current, next, net, now)));
        true
    }
}

/// The song to fetch ahead: the one after the song playing, unless that one is still arriving
/// (two downloads would share the Wi-Fi) or is a song in the cache already.
fn prefetch_wanted(
    setup: &Setup,
    current: Option<&Track>,
    upcoming: &[Track],
) -> Option<navidrome_stream::Song> {
    let next = upcoming.first().and_then(navidrome_stream::Song::of)?;
    let waiting = current
        .and_then(navidrome_stream::Song::of)
        .is_some_and(|song| !setup.is_cached(&song));
    if waiting {
        return None;
    }
    (!setup.is_cached(&next)).then_some(next)
}

/// "OK, Navidrome 0.54.1" for a server that said so.
fn said_ok(info: &ServerInfo) -> String {
    let product = if info.product.is_empty() {
        "server"
    } else {
        info.product.as_str()
    };
    let mut name = product.to_owned();
    if let Some(first) = name.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    if info.server_version.is_empty() {
        format!("OK, {name}")
    } else {
        format!("OK, {name} {}", info.server_version)
    }
}

impl Runtime {
    pub(crate) fn defer_navidrome_retries(&self, defer: bool) {
        if let Some(worker) = &self.navidrome.sync {
            worker.defer_retries(defer);
        }
    }

    /// What Settings > Navidrome shows.
    pub(crate) fn navidrome_view(&mut self) {
        let owner = identity(&self.navidrome.state);
        if self.navidrome.storage.identity != owner {
            self.ui.clear_search_history();
            let storage = crate::service_storage::Storage::new(&self.root, "navidrome", owner);
            let n = &mut self.navidrome;
            n.plays = crate::navidrome_plays::Plays::load(&storage.root);
            n.edits = edits::Edits::load(&storage.root);
            n.storage = storage;
            n.offline = Default::default();
            n.indexing = None;
            n.queued_index = None;
            n.availability = Default::default();
            n.sync = sync::Handle::spawn();
            n.configured = None;
            n.pending.forget();
            n.continuation = None;
            self.ui.nd.sync = Default::default();
            self.ui.nd.clear();
        }
        let n = &self.navidrome;
        let settings = &n.state.settings;
        let view = reborn_ui::NavidromeView {
            signed_in: n.state.credentials.is_some(),
            server: n
                .state
                .credentials
                .as_ref()
                .map(|c| {
                    reborn_platform::endpoints::current_address(reborn_platform::subsonic::SERVICE)
                        .unwrap_or_else(|| c.url.clone())
                })
                .unwrap_or_default(),
            user: n
                .state
                .credentials
                .as_ref()
                .map(|c| c.user.clone())
                .unwrap_or_default(),
            quality: settings.stream_quality.label().to_owned(),
            sync_format: settings.sync_format.label().to_owned(),
            downloaded_only: settings.downloaded_only,
            unavailable: self.navidrome.availability.reason,
            send_plays: settings.send_plays,
            auto_refresh: settings.auto_refresh,
            cache_size: account::cache_label(settings.cache_mb),
            status: match &n.check {
                Check::Said(text) => Some(text.clone()),
                Check::Untested | Check::Running => None,
            },
            busy: n.check == Check::Running,
            cached: self.ui.navidrome.cached,
        };
        if view != self.ui.navidrome {
            self.ui.navidrome = view;
            self.dirty.mark_render();
        }
    }

    /// Answers from the worker; those to an older request than the newest about the same
    /// thing are dropped.
    pub(crate) fn navidrome_tick(&mut self) {
        if self.ui.online() && self.navidrome.availability.due() {
            if let Some(c) = self.navidrome.state.credentials.clone() {
                self.navidrome.send(c, Call::Probe);
            }
        }
        let offline = !self.ui.nd_online();
        if offline != self.navidrome.showing_offline {
            if self.ui.navidrome_read(&self.model).is_some() {
                self.navidrome.selection = self.ui.service_selection(&self.model);
            }
            self.navidrome.showing_offline = offline;
            self.navidrome.edits.reconnected();
            self.ui.nd.clear();
            let pending = &mut self.navidrome.pending;
            pending.catalog_after = pending.last;
            pending
                .newest
                .retain(|key, _| !matches!(key, Key::Browse(_)));
            self.dirty.mark_render();
        }
        self.navidrome.set_online(self.ui.nd_online());
        let replies: Vec<Reply> = self.navidrome.replies.try_iter().collect();
        for reply in replies {
            if let Key::Cover(thumb) = &reply.key {
                self.navidrome.fetching.remove(thumb);
            }
            if !self.navidrome.pending.accept(&reply.key, reply.sequence) {
                continue;
            }
            if reply.key == Key::Songs
                && self
                    .navidrome
                    .pending
                    .source
                    .take()
                    .is_some_and(|s| !s.matches(&self.model))
            {
                self.navidrome.pending.fallback = None;
                continue;
            }
            if matches!(
                reply.key,
                Key::Ping | Key::Probe | Key::Browse(_) | Key::Songs | Key::Refresh
            ) {
                match &reply.result {
                    Ok(Answer::Pong(_)) => self.navidrome.availability = Default::default(),
                    Err(Error::WrongCredentials | Error::Http(401)) => {
                        self.navidrome.availability.failed(true)
                    }
                    Err(
                        Error::Dns
                        | Error::Connect
                        | Error::Timeout
                        | Error::Tls
                        | Error::Http(500..=599)
                        | Error::BadResponse(_)
                        | Error::Curl { .. },
                    ) => self.navidrome.availability.failed(false),
                    _ => {}
                }
                if self.ui.navidrome.unavailable != self.navidrome.availability.reason {
                    self.navidrome_view();
                    self.dirty.mark_render();
                }
            }
            match (reply.key, reply.result) {
                (Key::Probe, _) => {}
                (Key::Edit, result) => {
                    self.finish_nd_edit(result);
                    self.dirty.mark_render();
                }
                (Key::Ping, result) => {
                    let said = match result {
                        Ok(Answer::Pong(info)) => said_ok(&info),
                        Ok(_) => continue,
                        Err(error) => error.to_string(),
                    };
                    self.ui.flash(said.clone());
                    self.navidrome.check = Check::Said(said);
                    self.navidrome_view();
                }
                (Key::Browse(_) | Key::Refresh, Ok(Answer::Browsed(mut delivered))) => {
                    if let Delivered::Favorites(found) = &mut delivered {
                        self.navidrome
                            .edits
                            .remember_groups(found, &mut self.navidrome.offline);
                        self.navidrome.edits.overlay(found, &self.navidrome.offline);
                    }
                    if let Delivered::Playlists(lists) = &delivered {
                        self.navidrome.edits.remember(lists);
                    }
                    self.ui.nd_deliver(&mut self.model, delivered);
                    self.ui
                        .restore_service_selection(&mut self.model, &mut self.navidrome.selection);
                    self.dirty.mark_render();
                }
                (Key::Refresh, Ok(Answer::Removed(browse))) => {
                    self.ui.nd.fail(&browse, Error::NotFound.to_string());
                    self.dirty.mark_render();
                }
                (Key::Refresh, _) => {}
                (Key::Browse(browse), Ok(Answer::Offline)) => {
                    self.ui.nd.fail(&browse, nd::OFFLINE.into());
                    self.dirty.mark_render();
                }
                (Key::Browse(browse), Err(error)) => {
                    self.ui.nd.fail(&browse, error.to_string());
                    self.dirty.mark_render();
                }
                (Key::Cover(_), Ok(Answer::Cover(true))) => self.dirty.mark_render(),
                (Key::Cover(thumb), _) => {
                    self.navidrome.retries.defer(thumb);
                    self.ui.mark_cover_missing(thumb);
                    self.dirty.mark_render();
                }
                (Key::Songs, Ok(Answer::Albums(ids))) => {
                    if let Some(play) = self.navidrome.pending.fallback.take() {
                        self.navidrome.continuation =
                            Some(continuation::Plan::artist(&self.model, play, ids));
                    }
                }
                (Key::More, result) => self.nd_batch(result),
                (Key::Songs, Ok(Answer::Songs(play))) => {
                    self.navidrome.pending.fallback = None;
                    // Worker replies run outside effect(). Register the pending sink
                    // open so the main loop polls it and starts the decoder.
                    if let Err(error) = self.with_model_action(|rt| rt.navidrome_enqueue(play)) {
                        self.fail("navidrome", error);
                    }
                }
                (Key::Songs, Err(error)) => {
                    let saved = self.navidrome.pending.fallback.take();
                    let artist = saved.as_ref().and_then(|p| match &p.what {
                        NavidromeWhat::Artist(id) => Some(id.clone()),
                        _ => None,
                    });
                    if let Some(play) = saved.filter(|_| !self.ui.nd_online()) {
                        if self.with_model_action(|rt| rt.navidrome_play(play)).is_ok() {
                            self.ui.flash("Playing saved songs");
                            continue;
                        }
                    }
                    if artist.is_some() {
                        self.ui.nd.retry_artist = artist;
                        self.ui.flash("Couldn't load artist · Hold Select to retry");
                    } else {
                        self.fail("navidrome", error.to_string());
                    }
                }
                (Key::SyncArtist, Ok(Answer::SyncAlbums(items))) => {
                    if let Err(error) = self.navidrome_sync_request(items) {
                        self.fail("navidrome", error);
                    }
                }
                (Key::SyncArtist, Err(error)) => {
                    self.fail("navidrome", error.to_string());
                }
                (Key::SyncArtist, Ok(_)) | (Key::Songs, Ok(_)) | (Key::Browse(_), Ok(_)) => {}
            }
        }
        if let Some(browse) = self.ui.nd_resume_online(&self.model) {
            self.navidrome_browse(browse);
            self.dirty.mark_render();
        }
        self.nd_fill_queue();
        self.flush_nd_edits();
        self.navidrome_check_visible();
        self.navidrome_follow();
    }

    /// Once per tick: the setup the player streams with, Wi-Fi as streaming sees it, the next
    /// song fetched ahead, and what Now Playing says about the song.
    fn navidrome_follow(&mut self) {
        self.navidrome_configure();
        self.navidrome_network();
        self.navidrome_prefetch();
        self.navidrome_sync_tick();
        self.refresh_downloads_if_due();
        let cached = self
            .model
            .current()
            .is_some_and(crate::playback::stream_cached);
        if cached != self.ui.navidrome.cached {
            self.ui.navidrome.cached = cached;
            self.dirty.mark_render();
        }
    }

    /// Tell the player about the account, the quality and the cache when any changed.
    fn navidrome_configure(&mut self) {
        let state = &self.navidrome.state;
        let now = Configured {
            credentials: state.credentials.clone(),
            quality: state.settings.stream_quality,
            sync_format: state.settings.sync_format,
            cache_mb: state.settings.cache_mb,
            directory: self
                .navidrome
                .storage
                .media(&self.model.settings.music_directory)
                .join(account::CACHE_DIR),
            music: self
                .navidrome
                .storage
                .media(&self.model.settings.music_directory),
        };
        if self.navidrome.configured.as_ref() == Some(&now) {
            return;
        }
        if self
            .navidrome
            .configured
            .as_ref()
            .is_some_and(|old| old.credentials != now.credentials)
        {
            self.forget_song_links();
        }
        let first = self.navidrome.configured.is_none();
        let setup = now
            .credentials
            .as_ref()
            .and_then(|credentials| Client::from_credentials(credentials).ok())
            .map(|client| Setup {
                client,
                quality: now.quality,
                cache_dir: now.directory.clone(),
                cap_bytes: u64::from(now.cache_mb) * 1_000_000,
            });
        if first {
            // What an earlier run left half-written.
            navidrome_stream::sweep(&now.directory);
        }
        let sized = setup.clone();
        if let Some(handle) = &self.navidrome.sync {
            let config = setup.clone().map(|setup| {
                Box::new(sync::Config {
                    client: setup.client.clone(),
                    format: now.sync_format,
                    setup: Some(setup),
                    music: now.music.clone(),
                    manifest: self.navidrome.storage.root.join(sync::MANIFEST),
                })
            });
            if config.is_none() {
                self.ui.nd.sync = Default::default();
            }
            handle.send(sync::Command::Configure(config));
        }
        navidrome_stream::configure(setup);
        if let Some(setup) = sized {
            setup.trim();
        }
        self.navidrome.prefetch = None;
        self.navidrome.prefetch_for = None;
        self.navidrome.prefetch_check = Default::default();
        self.navidrome.configured = Some(now);
    }

    /// Wi-Fi as a start and a running download need it. A drop while a song streams ends it.
    fn navidrome_network(&mut self) {
        let net = network_for(&self.ui.wifi.status, self.wifi_idle_off);
        let before = self.navidrome.network.replace(net);
        navidrome_stream::set_network(net);
        if net == Network::Offline
            && before != Some(Network::Offline)
            && navidrome_stream::network_lost()
        {
            self.ui.flash(navidrome_stream::WIFI_LOST);
            self.dirty.mark_render();
        }
    }

    /// The song after the one playing is fetched into the cache while it is not there yet; a
    /// change of the queue drops the fetch (which ends it) and starts the new one.
    pub(crate) fn next_to_prefetch(&self) -> Option<&Track> {
        if self.casting() || self.model.playback != PlaybackState::Playing {
            return None;
        }
        self.model.next_entry().map(|(track, _)| track)
    }

    fn navidrome_prefetch(&mut self) {
        let net = self.navidrome.network.unwrap_or(Network::Offline);
        let Some(next) = self
            .next_to_prefetch()
            .filter(|track| net == Network::Online && track.is_navidrome())
        else {
            self.navidrome.prefetch = None;
            self.navidrome.prefetch_for = None;
            self.navidrome.prefetch_check = Default::default();
            return;
        };
        let current = self.model.current();
        if !self.navidrome.prefetch_check.due(
            current.map_or(0, |t| t.id),
            next.id,
            net,
            Instant::now(),
        ) {
            return;
        }
        let Some(setup) = navidrome_stream::setup() else {
            return;
        };
        let want = prefetch_wanted(&setup, current, std::slice::from_ref(next));
        let key = want.as_ref().map(|song| (song.id.clone(), net));
        if key == self.navidrome.prefetch_for {
            return;
        }
        self.navidrome.prefetch_for = key;
        self.navidrome.prefetch = want.and_then(|song| setup.prefetch(&song));
    }

    /// A sync job runs or waits: Wi-Fi and the player stay awake for it.
    pub(crate) fn navidrome_syncing(&self) -> bool {
        self.navidrome
            .sync
            .as_ref()
            .is_some_and(sync::Handle::active)
            || self.abs_downloading()
    }

    /// What the sync worker said: the progress line, what is on the player, notices and the
    /// rescan its changes call for.
    fn navidrome_sync_tick(&mut self) {
        let Some(handle) = &self.navidrome.sync else {
            return;
        };
        let events: Vec<sync::Event> = handle.events.try_iter().collect();
        let active = handle.active();
        let mut changed = active != self.ui.nd.sync.active;
        self.ui.nd.sync.active = active;
        for event in events {
            changed = true;
            match event {
                sync::Event::Status(status) => {
                    self.ui.nd.sync.line = status.line();
                    self.navidrome.sync_status = status;
                }
                sync::Event::Index(list) => self.navidrome.queued_index = Some(list),
                sync::Event::Changed => self.navidrome.rescan_wanted = true,
                sync::Event::Notice(text) => self.ui.flash(text),
            }
        }
        if let Some(rx) = &self.navidrome.indexing {
            match rx.try_recv() {
                Ok((library, items)) => {
                    self.navidrome.indexing = None;
                    self.navidrome.offline = library;
                    self.navidrome
                        .edits
                        .apply_stars(&mut self.navidrome.offline);
                    let page = self.ui.navidrome_read(&self.model);
                    if !self.ui.nd_online() || page.as_ref().is_some_and(offline::local) {
                        self.navidrome.selection = self.ui.service_selection(&self.model);
                        self.ui.nd.clear();
                    }
                    self.ui.nd.sync.set_items(items);
                    changed = true;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.navidrome.indexing = None;
                    self.ui.flash("Couldn't index downloads");
                }
                Err(_) => {}
            }
        }
        if self.navidrome.indexing.is_none() {
            if let Some(mut list) = self.navidrome.queued_index.take() {
                let legacy: HashSet<_> = list
                    .iter()
                    .flat_map(|g| &g.tracks)
                    .filter(|(_, s)| s.title.is_empty())
                    .map(|(p, _)| p)
                    .collect();
                let tags = if legacy.is_empty() {
                    Vec::new()
                } else {
                    self.model
                        .library
                        .tracks
                        .iter()
                        .filter(|t| legacy.contains(&t.path))
                        .cloned()
                        .collect()
                };
                let (tx, rx) = channel();
                self.navidrome.indexing = Some(rx);
                let _ = std::thread::Builder::new()
                    .name("navidrome-index".into())
                    .spawn(move || {
                        let library = offline::Library::build(&mut list, &tags);
                        let _ = tx.send((library, list.into_iter().map(synced_item).collect()));
                    });
            }
        }
        if self.navidrome.rescan_wanted {
            self.navidrome_rescan();
        }
        if changed {
            self.dirty.mark_render();
        }
    }

    /// The files under Navidrome or the playlists changed: scan the library again, the way a
    /// finished USB copy does. It waits while a scan or the sleep preparation is under way.
    pub(crate) fn navidrome_rescan(&mut self) {
        if self.model.library.scanning || self.sleep_prepared || self.model.sources.is_empty() {
            return;
        }
        self.navidrome.rescan_wanted = false;
        self.model.apply(Event::LibraryScanStarted);
        if let Err(error) = self.scanner.scan(self.model.sources.clone()) {
            self.model.apply(Event::LibraryScanFailed(error.clone()));
            self.fail("scanner", error);
        }
        self.dirty.mark_render();
    }

    /// Sync albums and playlists to the player.
    fn refresh_downloads_if_due(&mut self) {
        if !self.navidrome.state.settings.auto_refresh
            || !self.ui.nd_online()
            || self.ui.nd.sync.items().is_empty()
            || self.navidrome.refresh_check > Instant::now()
            || self.navidrome_syncing()
            || self.navidrome.indexing.is_some()
            || self.navidrome.queued_index.is_some()
            || navidrome_stream::busy()
        {
            return;
        }
        self.navidrome.refresh_check = Instant::now() + Duration::from_secs(3600);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let due: Vec<_> = self
            .ui
            .nd
            .sync
            .items()
            .iter()
            .filter(|i| now.saturating_sub(i.synced_at) >= 86400)
            .map(|i| NavidromeSyncItem {
                playlist: i.playlist,
                id: i.id.clone(),
                name: i.name.clone(),
            })
            .collect();
        if !due.is_empty() {
            if let Err(why) = self.navidrome_sync_request(due) {
                self.ui.flash(why);
            }
        }
    }

    fn navidrome_sync_request(&mut self, items: Vec<NavidromeSyncItem>) -> Result<(), String> {
        if self.navidrome.state.credentials.is_none() {
            return Err("Sign in to Navidrome first".into());
        }
        if items.is_empty() {
            return Err("There is nothing to sync".into());
        }
        let handle = self
            .navidrome
            .sync
            .as_ref()
            .ok_or("The sync worker isn't running")?;
        let words = match items.as_slice() {
            [one] if !one.name.is_empty() => format!("Syncing {}", one.name),
            [one] if one.playlist => "Syncing playlist".to_owned(),
            [_] => "Syncing album".to_owned(),
            many => format!("Syncing {} items", many.len()),
        };
        let targets = items
            .into_iter()
            .map(|item| sync::Target {
                kind: if item.playlist {
                    sync::Kind::Playlist
                } else {
                    sync::Kind::Album
                },
                id: item.id,
                name: item.name,
            })
            .collect();
        if !handle.send(sync::Command::Enqueue(targets)) {
            return Err("The sync worker isn't running".into());
        }
        // A radio the idle power-down switched off comes back for the downloads.
        self.wifi_idle_restore();
        self.ui.flash(words);
        Ok(())
    }

    /// Take albums and playlists off the player.
    fn navidrome_unsync(&mut self, keys: Vec<String>) -> Result<(), String> {
        let handle = self
            .navidrome
            .sync
            .as_ref()
            .ok_or("The sync worker isn't running")?;
        let running = keys.contains(&self.navidrome.sync_status.key);
        for key in keys {
            if !handle.send(sync::Command::Remove(key)) {
                return Err("The sync worker isn't running".into());
            }
        }
        if running {
            handle.abort();
        }
        self.ui.flash("Removed from this player");
        Ok(())
    }

    fn navidrome_cancel_sync(&mut self) -> Result<(), String> {
        let handle = self
            .navidrome
            .sync
            .as_ref()
            .ok_or("The sync worker isn't running")?;
        if !handle.send(sync::Command::CancelAll) {
            return Err("The sync worker isn't running".into());
        }
        handle.abort();
        self.ui.flash("Sync cancelled");
        Ok(())
    }

    /// Whether the song playing or a download needs Wi-Fi: Wi-Fi stays on while it does.
    pub(crate) fn navidrome_needs_wifi(&self) -> bool {
        if navidrome_stream::busy() || self.navidrome_syncing() {
            return true;
        }
        let Some(song) = self.model.current().and_then(navidrome_stream::Song::of) else {
            return false;
        };
        navidrome_stream::setup().is_some_and(|setup| !setup.is_cached(&song))
    }

    /// Before a Navidrome song loads: signed in, and Wi-Fi when the song is not cached.
    pub(crate) fn navidrome_ready(&mut self, track: &Track) -> Result<(), String> {
        let setup = navidrome_stream::setup().ok_or("Sign in to Navidrome to play this song")?;
        let song = navidrome_stream::Song::of(track).ok_or("track source unavailable")?;
        match start_needs(
            setup.is_cached(&song),
            &self.ui.wifi.status,
            self.wifi_idle_off,
        )? {
            Start::Ready => {}
            Start::WifiBack => {
                // Dark playback of a stream: the radio comes back and the start waits for it.
                self.wifi_idle_restore();
                navidrome_stream::set_network(Network::Recovering);
                self.navidrome.network = Some(Network::Recovering);
            }
        }
        Ok(())
    }

    /// A seek the song cannot do yet: said, and the song plays on.
    pub(crate) fn navidrome_seek_refused(&mut self) -> bool {
        let refused = self
            .model
            .current()
            .and_then(navidrome_stream::Song::of)
            .zip(navidrome_stream::setup())
            .is_some_and(|(song, setup)| {
                setup.seek_policy(&song) == navidrome_stream::Seek::Refuse
            });
        if refused {
            self.ui.flash(navidrome_stream::SEEK_REFUSED);
            self.dirty.mark_render();
        }
        refused
    }

    /// Play, Play Next or Add to Queue with songs in hand.
    fn navidrome_enqueue(&mut self, play: NavidromePlay) -> Result<(), String> {
        let NavidromeWhat::Songs { songs, start } = play.what else {
            return Err("Couldn't read the songs".into());
        };
        if songs.is_empty() {
            return Err("There are no songs to play".into());
        }
        let mut tracks: Vec<Track> = songs.iter().map(Track::navidrome).collect();
        if play.how != QueueHow::Replace {
            return self.navidrome_queue(tracks, play.how == QueueHow::Next);
        }
        let mut start = start.min(tracks.len() - 1);
        if play.shuffle || self.model.settings.shuffle_mode() != ShuffleMode::Off {
            // The picked song first, the rest mixed; Shuffle mixes all of them.
            let first = usize::from(!play.shuffle);
            if first == 1 {
                let picked = tracks.remove(start);
                tracks.insert(0, picked);
            }
            shuffle_from(&mut tracks, first, shuffle_seed());
            start = 0;
        }
        let window = reborn_core::queue_window(tracks.len(), start, reborn_core::MAX_QUEUE);
        start -= window.start;
        tracks.truncate(window.end);
        tracks.drain(..window.start);
        let natural: Vec<usize> = (0..tracks.len()).collect();
        self.save_book();
        self.model.replace_queue(tracks, start)?;
        self.model.set_source(play.label, Some(&natural));
        self.model.queue_origin = None;
        // A deferred seek belongs to the previous queue. It must not reopen
        // the chosen song just as the new output becomes ready.
        self.seek_until = None;
        self.seek_run = None;
        self.load()
    }

    /// Play Next (`next`) or Add to Queue of Navidrome songs.
    fn navidrome_queue(&mut self, tracks: Vec<Track>, next: bool) -> Result<(), String> {
        let count = tracks.len();
        let fresh = if next {
            self.model.queue_next(tracks)?
        } else {
            self.model.queue_last(tracks)?
        };
        if fresh && next {
            self.load()?;
        } else if fresh {
            self.model.playback = PlaybackState::Paused;
        } else {
            self.upcoming_changed();
        }
        self.ui.flash(match (next, count) {
            (true, 1) => "Plays next".to_owned(),
            (true, n) => format!("{n} songs play next"),
            (false, 1) => "Added to queue".to_owned(),
            (false, n) => format!("{n} songs added to queue"),
        });
        self.checkpoint();
        Ok(())
    }

    fn nd_local_star(&mut self, song: &str, starred: bool) {
        for track in &mut self.model.queue {
            if track.is_navidrome() && track.path.to_str() == Some(song) {
                track
                    .navidrome_links
                    .get_or_insert_with(Default::default)
                    .starred = starred;
            }
        }
        self.navidrome.offline.star(song, starred);
        self.ui.nd.set_starred(song, starred);
        self.dirty.mark_persistence();
    }

    fn refresh_nd_favorites(&mut self) {
        if self.model.screen == Screen::NavidromePlaylist
            && nd::id_and_name(&self.model.navigation.filter).0.is_empty()
        {
            self.navidrome_browse(Browse::Favorites);
        }
    }

    fn navidrome_edited(&mut self, edit: NavidromeEdit) {
        match edit {
            NavidromeEdit::FavoriteGroup {
                artist,
                id,
                starred,
            } => {
                self.navidrome.edits.confirm_group(artist, &id, starred);
                self.navidrome.offline.group_star(artist, &id, starred);
                self.ui.nd.group_stars.insert((artist, id), starred);
                self.refresh_nd_favorites();
                self.ui.flash(if starred {
                    "Added to Favorites"
                } else {
                    "Removed from Favorites"
                });
            }
            NavidromeEdit::Favorite { song, starred } => {
                self.nd_local_star(&song, starred);
                if let Some(handle) = &self.navidrome.sync {
                    handle.send(sync::Command::Favorite(song, starred));
                }
                self.ui.flash(if starred {
                    "Added to Favorites"
                } else {
                    "Removed from Favorites"
                });
                if self.model.screen == Screen::NavidromePlaylist
                    && nd::id_and_name(&self.model.navigation.filter).0.is_empty()
                {
                    self.navidrome_browse(Browse::Favorites);
                }
            }
            NavidromeEdit::Add { playlist, .. } | NavidromeEdit::Remove { playlist, .. } => {
                self.ui.flash("Playlist updated");
                if let Some(item) = self.ui.nd.sync.saved_playlist(&playlist) {
                    if let Err(why) = self.navidrome_sync_request(vec![item]) {
                        self.ui.flash(why);
                    }
                }
                self.navidrome_browse(Browse::Playlist(playlist));
                self.navidrome_browse(Browse::Playlists);
            }
            NavidromeEdit::Rename { .. } => {
                self.ui.flash("Playlist renamed");
                self.navidrome_browse(Browse::Playlists);
            }
            NavidromeEdit::Create { .. } => {
                self.ui.flash("Playlist created");
                self.navidrome_browse(Browse::Playlists);
            }
        }
    }

    fn navidrome_check_visible(&mut self) {
        let home = !self.model.screen_off && self.model.screen == Screen::NavidromeRoot;
        let n = &mut self.navidrome;
        let entered = home && !n.catalog_home;
        n.catalog_home = home;
        let now = Instant::now();
        // set_online makes the check due immediately on a Wi-Fi reconnect.
        if self.model.screen_off || !n.catalog_online || (!entered && now < n.catalog_check) {
            return;
        }
        n.catalog_check = now + Duration::from_secs(60);
        if home {
            for browse in catalog::home_lists() {
                self.navidrome_check_page(browse);
            }
        } else if let Some(browse) = self
            .ui
            .navidrome_read(&self.model)
            .filter(|b| catalog::supported(b) && !offline::local(b))
        {
            self.navidrome_check_page(browse);
        }
    }

    fn navidrome_check_page(&mut self, browse: Browse) {
        let n = &mut self.navidrome;
        let through = if let Browse::AlbumList { kind, .. } = &browse {
            self.ui.nd.list(*kind).map_or(0, |list| {
                list.next.saturating_sub(1) / NAVIDROME_BATCH * NAVIDROME_BATCH
            })
        } else {
            0
        };
        if let (Some(jobs), Some(credentials)) = (&n.jobs, &n.state.credentials) {
            n.pending.last += 1;
            let job = Job {
                sequence: n.pending.last,
                credentials: credentials.clone(),
                call: Call::Browse(browse),
            };
            let _ = jobs.send(Work::Check(Box::new(job), through));
        }
    }

    fn navidrome_browse(&mut self, browse: Browse) {
        let Some(credentials) = self.navidrome.state.credentials.clone() else {
            self.ui.nd.fail(&browse, "Sign in first".into());
            return;
        };
        self.navidrome.set_online(self.ui.nd_online());
        if !self.ui.nd_online() || offline::local(&browse) {
            let page = self.navidrome.offline.read(&browse);
            if let Delivered::Playlists(lists) = &page {
                self.ui.nd.offline_targets = self.navidrome.edits.targets(lists);
            }
            self.ui.nd_deliver(&mut self.model, page);
            self.ui
                .restore_service_selection(&mut self.model, &mut self.navidrome.selection);
            self.dirty.mark_render();
            return;
        }
        if !self
            .navidrome
            .send(credentials, Call::Browse(browse.clone()))
        {
            self.ui
                .nd
                .fail(&browse, "The network worker isn't running".into());
        }
    }

    /// A Play, Play Next or Add to Queue. An album or a playlist is read first.
    fn navidrome_play(&mut self, mut play: NavidromePlay) -> Result<(), String> {
        // A late album reply must not replace a newer selection of a saved song.
        self.navidrome.continuation = None;
        self.navidrome.pending.newest.remove(&Key::More);
        self.navidrome.pending.newest.remove(&Key::Songs);
        self.navidrome.pending.fallback = None;
        if !self.ui.nd_online()
            || matches!(
                &play.what,
                NavidromeWhat::Album(id) | NavidromeWhat::Playlist(id)
                    if id.starts_with("local-album-") || id.starts_with("saved:")
            )
        {
            let library = &self.navidrome.offline;
            let songs = match &play.what {
                NavidromeWhat::Artist(id) => library.by_artist(id),
                NavidromeWhat::ShuffleAll => library.matching(|_| true),
                NavidromeWhat::Album(id) => library.songs(&format!("album:{}", offline::raw(id))),
                NavidromeWhat::Playlist(id) => {
                    library.songs(&format!("playlist:{}", offline::raw(id)))
                }
                NavidromeWhat::Songs { .. } => return self.navidrome_enqueue(play),
            };
            if songs.is_empty() {
                return Err("No saved songs here".into());
            }
            play.what = NavidromeWhat::Songs { songs, start: 0 };
        }
        if let NavidromeWhat::Songs { songs, .. } = &play.what {
            let next = self
                .ui
                .track_continuation(&self.model)
                .filter(|(_, offset)| {
                    play.how == QueueHow::Replace && *offset as usize == songs.len()
                });
            self.navidrome_enqueue(play)?;
            self.navidrome.continuation =
                next.map(|(genre, offset)| continuation::Plan::tracks(&self.model, genre, offset));
            return Ok(());
        }
        let credentials = self
            .navidrome
            .state
            .credentials
            .clone()
            .ok_or("Sign in to Navidrome first")?;
        if self.ui.wifi.status == WifiStatus::Disconnected {
            return Err(nd::OFFLINE.into());
        }
        if matches!(play.what, NavidromeWhat::Artist(_)) {
            self.ui.flash(format!("Loading {}…", play.label));
        }
        self.ui.nd.retry_artist = None;
        self.navidrome.pending.source = Some(continuation::Anchor::new(&self.model));
        self.navidrome.pending.fallback = Some(play.clone());
        if !self.navidrome.send(credentials, Call::Songs(play)) {
            return Err("The network worker isn't running".into());
        }
        Ok(())
    }

    /// The account changed: what was read and fetched for the old one is gone.
    fn navidrome_forget(&mut self) {
        self.invalidate_artwork();
        self.navidrome.continuation = None;
        let n = &mut self.navidrome;
        n.pending.forget();
        n.edits.reset_request();
        n.reset_catalog(n.state.credentials.is_none());
        n.fetching.clear();
        n.settled.clear();
        n.retries.clear();
        self.ui.nd.clear();
        let _ = std::fs::remove_dir_all(self.root.join("cache").join(COVER_DIR));
    }

    pub(crate) fn navidrome_request(&mut self, request: NavidromeRequest) -> Result<(), String> {
        match request {
            NavidromeRequest::SignIn {
                url,
                user,
                password,
            } => {
                let credentials = Credentials::from_password(&url, &user, &password)
                    .map_err(|e| e.to_string())?;
                Client::from_credentials(&credentials).map_err(|e| e.to_string())?;
                self.navidrome_forget();
                self.navidrome.state.credentials = Some(credentials);
                self.navidrome_saved("Couldn't save the account")?;
                self.model.navigation.focus = 0;
                self.navidrome_test();
            }
            NavidromeRequest::SetServer(url) => {
                let credentials = self
                    .navidrome
                    .state
                    .credentials
                    .as_mut()
                    .ok_or("Sign in first")?;
                let valid = credentials
                    .set_url(&url)
                    .and_then(|()| Client::from_credentials(credentials).map(|_| ()));
                if let Err(e) = valid {
                    self.navidrome.state = State::load(&self.navidrome.path);
                    return Err(e.to_string());
                }
                reborn_platform::endpoints::forget_address(reborn_platform::subsonic::SERVICE);
                self.navidrome_forget();
                self.navidrome_saved("Couldn't save the server")?;
                self.navidrome_test();
            }
            NavidromeRequest::TestConnection => self.navidrome_test(),
            NavidromeRequest::SignOut => {
                self.navidrome.state.credentials = None;
                self.navidrome_forget();
                self.navidrome.check = Check::Untested;
                self.navidrome_saved("Couldn't save the change")?;
                self.model.navigation.focus = 0;
                self.ui.flash("Signed out of Navidrome");
            }
            NavidromeRequest::NextQuality => {
                let settings = &mut self.navidrome.state.settings;
                settings.stream_quality = settings.stream_quality.next();
                self.navidrome_saved("Couldn't save the setting")?;
            }
            NavidromeRequest::NextSyncFormat => {
                let settings = &mut self.navidrome.state.settings;
                settings.sync_format = settings.sync_format.next();
                self.navidrome_saved("Couldn't save the setting")?;
            }
            NavidromeRequest::ToggleDownloadedOnly => {
                let settings = &mut self.navidrome.state.settings;
                settings.downloaded_only = !settings.downloaded_only;
                self.navidrome_saved("Couldn't save the setting")?;
            }
            NavidromeRequest::ToggleAutoRefresh => {
                let settings = &mut self.navidrome.state.settings;
                settings.auto_refresh = !settings.auto_refresh;
                self.navidrome.refresh_check = Instant::now();
                self.navidrome_saved("Couldn't save the setting")?;
            }
            NavidromeRequest::ToggleSendPlays => {
                let settings = &mut self.navidrome.state.settings;
                settings.send_plays = !settings.send_plays;
                self.navidrome_saved("Couldn't save the setting")?;
            }
            NavidromeRequest::NextCacheSize => {
                let settings = &mut self.navidrome.state.settings;
                settings.cache_mb = settings.next_cache_mb();
                self.navidrome_saved("Couldn't save the setting")?;
            }
            NavidromeRequest::ClearCache => self.navidrome_clear_cache()?,
            NavidromeRequest::Edit(edit) => self.navidrome_edit(edit),
            NavidromeRequest::Browse(browse) => self.navidrome_browse(browse),
            NavidromeRequest::Play(play) => self.navidrome_play(play)?,
            NavidromeRequest::Sync(items) => self.navidrome_sync_request(items)?,
            NavidromeRequest::SyncArtist { id, name } => {
                let credentials = self
                    .navidrome
                    .state
                    .credentials
                    .clone()
                    .ok_or("Sign in to Navidrome first")?;
                if self.ui.wifi.status == WifiStatus::Disconnected {
                    return Err(nd::OFFLINE.into());
                }
                if !self.navidrome.send(credentials, Call::ArtistAlbums(id)) {
                    return Err("The network worker isn't running".into());
                }
                self.ui.flash(format!("Reading {name}"));
            }
            NavidromeRequest::Unsync(keys) => self.navidrome_unsync(keys)?,
            NavidromeRequest::CancelSync => self.navidrome_cancel_sync()?,
        }
        self.navidrome_view();
        self.dirty.mark_render();
        Ok(())
    }

    fn navidrome_saved(&mut self, failure: &str) -> Result<(), String> {
        self.navidrome
            .state
            .save(&self.navidrome.path)
            .map_err(|e| format!("{failure}: {e}"))
    }

    /// Ping the server; the answer arrives in [`Runtime::navidrome_tick`].
    fn navidrome_test(&mut self) {
        let Some(credentials) = self.navidrome.state.credentials.clone() else {
            return;
        };
        if self.ui.wifi.status == WifiStatus::Disconnected {
            self.navidrome.pending.issue(Key::Ping);
            self.navidrome.check = Check::Said(nd::OFFLINE.into());
            return;
        }
        let sent = self.navidrome.send(credentials, Call::Ping);
        self.navidrome.check = if sent {
            Check::Running
        } else {
            Check::Said("The network worker isn't running".into())
        };
    }

    fn navidrome_clear_cache(&mut self) -> Result<(), String> {
        self.invalidate_artwork();
        self.navidrome.reset_catalog(true);
        self.ui.nd.clear_catalog();
        let dir = self
            .navidrome
            .storage
            .media(&self.model.settings.music_directory)
            .join(account::CACHE_DIR);
        if !dir.exists() {
            self.ui.flash("Catalog cache reset");
            return Ok(());
        }
        // The song playing and the one arriving stay.
        let freed = navidrome_stream::clear(&dir);
        self.ui.flash(if freed == 0 {
            "Catalog cache reset".to_owned()
        } else {
            format!("Cache cleared ({} MB)", freed.div_ceil(1_000_000))
        });
        Ok(())
    }

    /// Deletes an import file (`Navidrome.json`, `SubWave.json`). The SD card is read-only
    /// between writes: deleting a file on it opens a write window.
    pub(crate) fn import_remover(&self) -> impl Fn(&Path) -> std::io::Result<()> + 'static {
        let cards: Vec<PathBuf> = self
            .model
            .sources
            .iter()
            .filter(|s| s.online && matches!(s.kind, reborn_core::MediaSource::SdCard(_)))
            .map(|s| s.root.clone())
            .collect();
        move |path: &Path| {
            let on_card = cards.iter().any(|root| path.starts_with(root));
            if on_card {
                let _ = client::sd_write_window(true);
            }
            let removed = std::fs::remove_file(path);
            if on_card {
                let _ = client::sd_write_window(false);
            }
            removed
        }
    }

    /// Web Setup changed the addresses or headers: take them from the saved file, keep the
    /// signed-in account and settings as they are.
    pub(crate) fn navidrome_reload_net(&mut self) {
        let saved = State::load(&self.navidrome.path).credentials;
        if let (Some(now), Some(saved)) = (self.navidrome.state.credentials.as_mut(), saved) {
            let changed = now.url != saved.url;
            now.url = saved.url;
            now.net = saved.net;
            if changed {
                self.navidrome_forget();
            }
        }
    }

    /// Look for `Navidrome.json` on the storages and sign in with it. At start and whenever a
    /// storage comes or goes.
    pub(crate) fn navidrome_import(&mut self) {
        let roots = self.storage_roots();
        let remove = self.import_remover();
        let path = self.navidrome.path.clone();
        match account::import(&roots, &mut self.navidrome.state, &path, remove) {
            Imported::NoFile => return,
            Imported::SignedIn { user, left_file } => {
                self.log.emit(
                    Level::Info,
                    "navidrome",
                    "imported",
                    "Navidrome account imported",
                    None,
                    json!({"left_file": left_file}),
                );
                self.ui.flash(if left_file {
                    format!(
                        "Signed in as {user}. Delete {} yourself",
                        account::IMPORT_FILE
                    )
                } else {
                    format!("Signed in to Navidrome as {user}")
                });
                self.navidrome.check = Check::Untested;
                self.navidrome_forget();
            }
            Imported::Bad(why) => {
                self.log.emit(
                    Level::Warn,
                    "navidrome",
                    "import_failed",
                    &why,
                    None,
                    json!({}),
                );
                self.ui.flash(why);
            }
        }
        self.navidrome_view();
        self.dirty.mark_render();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_to_an_older_request_about_the_same_thing_is_dropped() {
        let mut pending = Pending::default();
        let artists = Key::Browse(Browse::Artists);
        let first = pending.issue(artists.clone());
        let other = pending.issue(Key::Browse(Browse::Playlists));
        let second = pending.issue(artists.clone());
        assert!(
            !pending.accept(&artists, first),
            "the artists were asked for again"
        );
        assert!(pending.accept(&Key::Browse(Browse::Playlists), other));
        assert!(pending.accept(&artists, second));
        assert!(!pending.accept(&artists, second), "an answer is used once");
    }

    #[test]
    fn answers_on_the_way_when_the_account_changes_are_stale() {
        let mut pending = Pending::default();
        let sequence = pending.issue(Key::Ping);
        pending.forget();
        assert!(!pending.accept(&Key::Ping, sequence));
    }

    #[test]
    fn refresh_from_an_old_library_cannot_replace_the_new_one() {
        let mut pending = Pending::default();
        let old = pending.issue(Key::Browse(Browse::Artists));
        pending.forget();
        let new = pending.issue(Key::Browse(Browse::Artists));
        assert!(!pending.accept(&Key::Refresh, old));
        assert!(pending.accept(&Key::Browse(Browse::Artists), new));
        assert!(pending.accept(&Key::Refresh, new));
    }

    #[test]
    fn each_album_list_batch_is_its_own_request() {
        let batch = |offset| {
            Key::Browse(Browse::AlbumList {
                kind: AlbumKind::Newest,
                offset,
            })
        };
        let mut pending = Pending::default();
        let first = pending.issue(batch(0));
        let second = pending.issue(batch(NAVIDROME_BATCH));
        assert!(pending.accept(&batch(NAVIDROME_BATCH), second));
        assert!(pending.accept(&batch(0), first));
    }

    #[test]
    fn the_connection_test_names_the_server() {
        let info = ServerInfo {
            product: "navidrome".into(),
            server_version: "0.54.1".into(),
            ..ServerInfo::default()
        };
        assert_eq!(said_ok(&info), "OK, Navidrome 0.54.1");
        assert_eq!(said_ok(&ServerInfo::default()), "OK, Server");
    }

    fn setup_in(dir: &Path) -> Setup {
        Setup {
            client: Client::new("https://music.example/", "joe", "slt", "tok").expect("client"),
            quality: StreamQuality::Original,
            cache_dir: dir.to_path_buf(),
            cap_bytes: 1 << 30,
        }
    }

    fn song(id: &str) -> Track {
        Track::navidrome(&NavidromeSong {
            id: id.into(),
            suffix: "flac".into(),
            ..NavidromeSong::default()
        })
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("reborn-nd-app-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch folder");
        dir
    }

    #[test]
    fn a_song_that_has_to_stream_is_refused_without_wi_fi_and_a_cached_one_is_not() {
        let off = WifiStatus::Disconnected;
        let on = WifiStatus::Connected("home".into());
        assert_eq!(
            start_needs(false, &off, false),
            Err(navidrome_stream::WIFI_NEEDED.to_owned())
        );
        assert_eq!(start_needs(true, &off, false), Ok(Start::Ready));
        assert_eq!(start_needs(false, &on, false), Ok(Start::Ready));
        // Dark playback: the idle power-down is undone, not refused.
        assert_eq!(start_needs(false, &off, true), Ok(Start::WifiBack));
        assert_eq!(navidrome_stream::WIFI_NEEDED, "Connect to Wi-Fi to stream");
    }

    #[test]
    fn prefetch_checks_follow_queue_changes_without_polling_storage_every_tick() {
        let check = PrefetchCheck::default();
        let now = Instant::now();
        assert!(check.due(1, 2, Network::Online, now));
        assert!(!check.due(1, 2, Network::Online, now + Duration::from_millis(50)));
        assert!(check.due(1, 2, Network::Online, now + Duration::from_secs(1)));
        assert!(check.due(1, 3, Network::Online, now + Duration::from_secs(1)));
        assert!(check.due(3, 4, Network::Online, now + Duration::from_secs(1)));
    }

    #[test]
    fn wi_fi_reads_as_online_recovering_or_offline() {
        let name = || "home".to_owned();
        assert_eq!(
            network_for(&WifiStatus::Connected(name()), false),
            Network::Online
        );
        assert_eq!(
            network_for(&WifiStatus::Connecting(name()), false),
            Network::Recovering
        );
        assert_eq!(
            network_for(&WifiStatus::Disconnected, true),
            Network::Recovering
        );
        assert_eq!(
            network_for(&WifiStatus::Disconnected, false),
            Network::Offline
        );
    }

    #[test]
    fn the_next_song_is_fetched_once_the_one_playing_is_whole_and_follows_the_queue() {
        let dir = scratch("prefetch");
        let setup = setup_in(&dir);
        let (playing, next, later) = (song("p1"), song("n1"), song("n2"));
        // The song playing still arrives: nothing else is fetched.
        assert!(prefetch_wanted(&setup, Some(&playing), std::slice::from_ref(&next)).is_none());
        std::fs::write(
            setup.cache_path(&navidrome_stream::Song::of(&playing).unwrap()),
            b"x",
        )
        .expect("cached");
        let wanted = prefetch_wanted(&setup, Some(&playing), &[next.clone(), later.clone()]);
        assert_eq!(wanted.map(|s| s.id), Some("n1".to_owned()));
        // The queue changed: the one wanted changes with it, which drops the old fetch.
        let wanted = prefetch_wanted(&setup, Some(&playing), std::slice::from_ref(&later));
        assert_eq!(wanted.map(|s| s.id), Some("n2".to_owned()));
        // A song in the cache already, a file on the card and an empty queue need nothing.
        std::fs::write(
            setup.cache_path(&navidrome_stream::Song::of(&later).unwrap()),
            b"x",
        )
        .expect("cached");
        assert!(prefetch_wanted(&setup, Some(&playing), &[later]).is_none());
        assert!(prefetch_wanted(&setup, Some(&playing), &[Track::default()]).is_none());
        assert!(prefetch_wanted(&setup, Some(&playing), &[]).is_none());
        let _ = std::fs::remove_dir_all(dir);
    }
}
