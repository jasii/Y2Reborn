//! The Navidrome account: the worker that talks to the server, the state file,
//! the `Navidrome.json` import, what Settings > Navidrome shows and what the library pages
//! are told.
use crate::*;
use reborn_core::{AlbumKind, Browse, NavidromeRequest, NAVIDROME_BATCH};
use reborn_platform::navidrome::{self as account, Imported, State};
use reborn_platform::subsonic::{
    self, AlbumList, Client, Credentials, Error, SearchLimits, ServerInfo,
};
use reborn_ui::navidrome_browse::{
    self as nd, Delivered, NdAlbum, NdArtist, NdFound, NdPlaylist, NdSong, NdSongs,
};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{channel, Receiver, Sender};

/// The size covers are asked for: the biggest tile is the album page's, 104 px.
const COVER_SIZE: u32 = 256;

/// Covers on disk, under the player's cache folder.
const COVER_DIR: &str = "navidrome-covers";

/// One call to the server.
#[derive(Clone, Debug)]
pub enum Call {
    Ping,
    Browse(Browse),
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
    Ping,
    Browse(Browse),
    Cover(u64),
}

impl Call {
    fn key(&self) -> Key {
        match self {
            Call::Ping => Key::Ping,
            Call::Browse(browse) => Key::Browse(browse.clone()),
            Call::Cover { key, .. } => Key::Cover(*key),
        }
    }
}

/// What a finished call returns, one variant per [`Call`].
pub enum Answer {
    Pong(ServerInfo),
    Browsed(Delivered),
    /// The cover is on disk (`true`) or could not be fetched.
    Cover(bool),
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
    }
}

/// Runs the calls one after the other on its own thread, so the screen never waits for the
/// network.
struct Worker {
    jobs: Receiver<Job>,
    replies: Sender<Reply>,
}

impl Worker {
    fn run(self) {
        while let Ok(job) = self.jobs.recv() {
            let result = Worker::call(&job);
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
            Call::Ping => client.ping().map(Answer::Pong),
            Call::Browse(browse) => read(&client, browse).map(Answer::Browsed),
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
        id: a.id.clone(),
        name: a.name.clone(),
        albums: a.album_count,
    }
}

fn album(a: &subsonic::Album) -> NdAlbum {
    NdAlbum {
        id: a.id.clone(),
        title: a.name.clone(),
        artist: a.artist.clone(),
        year: a.year,
        songs: a.song_count,
        cover: a.cover_art.clone(),
    }
}

fn song(s: &subsonic::Song) -> NdSong {
    NdSong {
        id: s.id.clone(),
        title: s.title.clone(),
        artist: s.artist.clone(),
        track: s.track,
        seconds: s.duration,
    }
}

/// One read of the library, as the pages show it.
fn read(client: &Client, browse: &Browse) -> Result<Delivered, Error> {
    Ok(match browse {
        Browse::Artists => Delivered::Artists(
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
    pub(crate) state: State,
    path: PathBuf,
    jobs: Option<Sender<Job>>,
    pub(crate) replies: Receiver<Reply>,
    pending: Pending,
    check: Check,
    /// Covers being fetched, and those that could not be (not asked for again this session).
    fetching: HashSet<u64>,
    settled: HashSet<u64>,
}

impl Navidrome {
    /// Queue a call; whether the worker took it.
    fn send(&mut self, credentials: Credentials, call: Call) -> bool {
        let sequence = self.pending.issue(call.key());
        let job = Job {
            sequence,
            credentials,
            call,
        };
        self.jobs
            .as_ref()
            .is_some_and(|jobs| jobs.send(job).is_ok())
    }

    /// A cover that does not decode is not asked for again.
    pub fn settle(&mut self, thumb: u64) {
        self.settled.insert(thumb);
    }

    /// The file of a cover the screen wants (`cache` is the player's cache folder), fetched
    /// from the server first when it is not on disk. `None` until it is (the screen asks
    /// again) and for a cover that cannot be had.
    pub fn cover(&mut self, cache: &Path, online: bool, thumb: u64, id: &str) -> Option<PathBuf> {
        let file = cache.join(COVER_DIR).join(format!("{thumb:016x}.img"));
        if file.exists() {
            return Some(file);
        }
        if self.settled.contains(&thumb)
            || self.fetching.len() >= 8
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
            self.settled.insert(thumb);
        }
        None
    }

    pub fn load(root: &Path) -> Navidrome {
        let path = root.join(account::STATE_FILE);
        let (jobs, queue) = channel::<Job>();
        let (replies_tx, replies) = channel();
        let worker = Worker {
            jobs: queue,
            replies: replies_tx,
        };
        let jobs = std::thread::Builder::new()
            .name("navidrome".into())
            .spawn(move || worker.run())
            .ok()
            .map(|_| jobs);
        Navidrome {
            state: State::load(&path),
            path,
            jobs,
            replies,
            pending: Pending::default(),
            check: Check::Untested,
            fetching: HashSet::new(),
            settled: HashSet::new(),
        }
    }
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
    /// What Settings > Navidrome shows.
    pub(crate) fn navidrome_view(&mut self) {
        let n = &self.navidrome;
        let settings = &n.state.settings;
        let view = reborn_ui::NavidromeView {
            signed_in: n.state.credentials.is_some(),
            server: n
                .state
                .credentials
                .as_ref()
                .map(|c| c.url.clone())
                .unwrap_or_default(),
            user: n
                .state
                .credentials
                .as_ref()
                .map(|c| c.user.clone())
                .unwrap_or_default(),
            quality: settings.stream_quality.label().to_owned(),
            sync_format: settings.sync_format.label().to_owned(),
            cache_size: account::cache_label(settings.cache_mb),
            status: match &n.check {
                Check::Said(text) => Some(text.clone()),
                Check::Untested | Check::Running => None,
            },
            busy: n.check == Check::Running,
        };
        if view != self.ui.navidrome {
            self.ui.navidrome = view;
            self.dirty.mark_render();
        }
    }

    /// Answers from the worker; those to an older request than the newest about the same
    /// thing are dropped.
    pub(crate) fn navidrome_tick(&mut self) {
        let replies: Vec<Reply> = self.navidrome.replies.try_iter().collect();
        for reply in replies {
            if let Key::Cover(thumb) = &reply.key {
                self.navidrome.fetching.remove(thumb);
            }
            if !self.navidrome.pending.accept(&reply.key, reply.sequence) {
                continue;
            }
            match (reply.key, reply.result) {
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
                (Key::Browse(_), Ok(Answer::Browsed(delivered))) => {
                    self.ui.nd.apply(delivered);
                    self.dirty.mark_render();
                }
                (Key::Browse(browse), Err(error)) => {
                    self.ui.nd.fail(&browse, error.to_string());
                    self.dirty.mark_render();
                }
                (Key::Cover(thumb), Ok(Answer::Cover(saved))) => {
                    if saved {
                        // The next frame asks again and finds the file.
                        self.dirty.mark_render();
                    } else {
                        self.navidrome.settled.insert(thumb);
                    }
                }
                (Key::Cover(thumb), _) => {
                    self.navidrome.settled.insert(thumb);
                }
                (Key::Browse(_), Ok(_)) => {}
            }
        }
    }

    /// A library page asks for a read.
    fn navidrome_browse(&mut self, browse: Browse) {
        let Some(credentials) = self.navidrome.state.credentials.clone() else {
            self.ui.nd.fail(&browse, "Sign in first".into());
            return;
        };
        if self.ui.wifi.status == WifiStatus::Disconnected {
            self.ui.nd.fail(&browse, nd::OFFLINE.into());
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

    /// The account changed: what was read and fetched for the old one is gone.
    fn navidrome_forget(&mut self) {
        let n = &mut self.navidrome;
        n.pending.forget();
        n.fetching.clear();
        n.settled.clear();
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
                credentials.url = url;
                let valid = Client::from_credentials(credentials).map(|_| ());
                if let Err(e) = valid {
                    self.navidrome.state = State::load(&self.navidrome.path);
                    return Err(e.to_string());
                }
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
            NavidromeRequest::NextCacheSize => {
                let settings = &mut self.navidrome.state.settings;
                settings.cache_mb = settings.next_cache_mb();
                self.navidrome_saved("Couldn't save the setting")?;
            }
            NavidromeRequest::ClearCache => self.navidrome_clear_cache()?,
            NavidromeRequest::Browse(browse) => self.navidrome_browse(browse),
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
        let dir = self.model.settings.music_directory.join(account::CACHE_DIR);
        if !dir.exists() {
            self.ui.flash("Cache is empty");
            return Ok(());
        }
        let freed =
            account::clear_cache(&dir).map_err(|e| format!("Couldn't clear the cache: {e}"))?;
        self.ui.flash(if freed == 0 {
            "Cache is empty".to_owned()
        } else {
            format!("Cache cleared ({} MB)", freed.div_ceil(1_000_000))
        });
        Ok(())
    }

    /// Look for `Navidrome.json` on the storages and sign in with it. At start and whenever a
    /// storage comes or goes.
    pub(crate) fn navidrome_import(&mut self) {
        let roots = self.storage_roots();
        let cards: Vec<PathBuf> = self
            .model
            .sources
            .iter()
            .filter(|s| s.online && matches!(s.kind, reborn_core::MediaSource::SdCard(_)))
            .map(|s| s.root.clone())
            .collect();
        // The SD card is read-only between writes: deleting the file opens a write window.
        let remove = |path: &Path| {
            let on_card = cards.iter().any(|root| path.starts_with(root));
            if on_card {
                let _ = client::sd_write_window(true);
            }
            let removed = std::fs::remove_file(path);
            if on_card {
                let _ = client::sd_write_window(false);
            }
            removed
        };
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
}
