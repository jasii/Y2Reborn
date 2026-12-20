//! Syncing Navidrome albums and playlists to Internal Storage so they play offline through the
//! normal library.
//!
//! Songs land in `<music>/Navidrome/<Artist>/<Album>/<NN Title>.<ext>` with a `cover.jpg` in each
//! album folder; a playlist becomes an `.m3u8` in `<music>/Playlists`. The manifest
//! (`<root>/state/navidrome-sync.json`) maps every Subsonic song id to its file, lists the albums
//! and playlists on the player and keeps the jobs not done yet, so a restart goes on where it
//! stopped (a half-written song resumes from its `.part`). One worker thread runs one download at
//! a time; the player talks to it through [`Handle`].

mod engine;
mod manifest;
#[cfg(test)]
mod tests;

pub use engine::{
    Engine, Event, Phase, Remote, Resolved, Status, Step, Synced, KEEP_FREE, STORAGE_FULL,
    WAITING_FOR_WIFI,
};
pub use manifest::{
    extension, free_bytes, id_of_path, key, local_path, publish, sanitize, song_name, Copied,
    Group, Kind, Manifest, Target, COVER_FILE, DIR, MANIFEST,
};

use crate::navidrome::SyncFormat;
use reborn_core::NavidromeSong as NdSong;

/// Metadata shared by streaming and offline queues.
pub fn song(s: &Song) -> NdSong {
    NdSong {
        links: reborn_core::NavidromeLinks {
            starred: s.starred.is_some(),
            album: s.album_id.clone(),
            artist: s.artist_id.clone(),
        },
        cover_art: s.cover_art.clone().filter(|id| !id.is_empty()),
        id: s.id.clone(),
        title: s.title.clone(),
        artist: s.artist.clone(),
        album: s.album.clone(),
        album_artist: s.artist.clone(),
        track: s.track,
        disc: s.disc_number,
        year: s.year,
        genre: s.genre.clone().unwrap_or_default(),
        suffix: s.suffix.clone().unwrap_or_default(),
        size: s.size,
        bit_rate: s.bit_rate.unwrap_or(0),
        seconds: s.duration,
    }
}
use crate::navidrome_stream::{self, Network, Setup};
use crate::subsonic::{Client, Error, Song, StreamOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::Duration;

/// How long a job that waits for Wi-Fi sleeps before it looks again.
const WAIT: Duration = Duration::from_secs(2);

/// The server as a sync uses it.
pub struct ClientRemote {
    pub client: Client,
    pub format: SyncFormat,
    /// The stream cache, for copying a song that is whole there.
    pub setup: Option<Setup>,
}

impl Remote for ClientRemote {
    fn resolve(&self, target: &Target) -> Result<Resolved, Error> {
        match target.kind {
            Kind::Album => {
                let album = self.client.album(&target.id)?;
                Ok(Resolved {
                    name: album.name,
                    artist: album.artist,
                    songs: album.song,
                })
            }
            Kind::Playlist => {
                let list = self.client.playlist(&target.id)?;
                Ok(Resolved {
                    name: list.name,
                    artist: String::new(),
                    songs: list.entry,
                })
            }
        }
    }

    fn fetch(
        &self,
        song: &Song,
        dest: &Path,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(u64),
    ) -> Result<u64, Error> {
        let url = match self.format.transcode() {
            None => self.client.download_url(&song.id),
            Some((format, rate)) => self.client.stream_url(
                &song.id,
                &StreamOptions {
                    format: Some(format.to_owned()),
                    max_bit_rate: Some(rate),
                    time_offset: None,
                },
            ),
        };
        self.client.download_file(&url, dest, cancel, progress)
    }

    fn cover(&self, id: &str, dest: &Path) -> Result<(), Error> {
        let url = self.client.cover_art_url(id, None);
        let stop = AtomicBool::new(false);
        self.client
            .download_file(&url, dest, &stop, &mut |_| {})
            .map(|_| ())
    }

    fn cached(&self, song: &Song) -> Option<PathBuf> {
        let setup = self
            .setup
            .as_ref()
            .filter(|s| s.quality.transcode() == self.format.transcode())?;
        let id = navidrome_stream::Song {
            cover_art: song.cover_art.clone(),
            id: song.id.clone(),
            suffix: song.suffix.clone().unwrap_or_default(),
        };
        let path = setup.cache_path(&id);
        std::fs::metadata(&path)
            .is_ok_and(|m| m.is_file() && m.len() > 0)
            .then_some(path)
    }

    fn estimate(&self, song: &Song) -> u64 {
        match self.format.transcode() {
            None => song.size.max(1),
            Some((_, rate)) => u64::from(song.duration) * u64::from(rate) * 125,
        }
    }

    fn extension(&self, song: &Song) -> String {
        match self.format.transcode() {
            Some((format, _)) => format.to_owned(),
            None => extension(song.suffix.as_deref().unwrap_or("")),
        }
    }
}

/// What the worker needs to sync for one account.
pub struct Config {
    pub client: Client,
    pub format: SyncFormat,
    pub setup: Option<Setup>,
    /// The music folder of Internal Storage.
    pub music: PathBuf,
    /// The manifest file.
    pub manifest: PathBuf,
}

pub enum Command {
    /// The account or format changed (`None`: signed out).
    Configure(Option<Box<Config>>),
    Enqueue(Vec<Target>),
    Favorite(String, bool),
    /// Take an album or playlist (by manifest key) off the player.
    Remove(String),
    /// Drop every job.
    CancelAll,
}

/// The player's end of the worker.
pub struct Handle {
    commands: Sender<Command>,
    pub events: Receiver<Event>,
    cancel: Arc<AtomicBool>,
    active: Arc<AtomicBool>,
    idle: Arc<crate::download_idle::DownloadIdle>,
}

// The playback index is global. Revoke the previous writer synchronously,
// including when its last transfer has not yet returned.
static GENERATION: std::sync::Mutex<u64> = std::sync::Mutex::new(0);
fn generation() -> std::sync::MutexGuard<'static, u64> {
    GENERATION.lock().unwrap_or_else(|e| e.into_inner())
}
fn claim_index() -> u64 {
    let mut epoch = generation();
    *epoch = epoch.wrapping_add(1);
    publish(&Manifest::default(), std::path::Path::new(""));
    *epoch
}
impl Drop for Handle {
    fn drop(&mut self) {
        self.abort();
        self.idle.set(false);
    }
}
impl Handle {
    pub fn spawn() -> Option<Handle> {
        let epoch = claim_index();
        let (commands, inbox) = channel();
        let (outbox, events) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let idle = Arc::new(crate::download_idle::DownloadIdle::default());
        let active = Arc::new(AtomicBool::new(false));
        let worker = Worker {
            epoch,
            inbox,
            outbox,
            cancel: Arc::clone(&cancel),
            idle: Arc::clone(&idle),
            active: Arc::clone(&active),
            engine: None,
        };
        std::thread::Builder::new()
            .name("navidrome-sync".into())
            .spawn(move || worker.run())
            .ok()?;
        Some(Handle {
            commands,
            events,
            cancel,
            idle,
            active,
        })
    }

    pub fn defer_retries(&self, defer: bool) {
        self.idle.set(defer);
    }

    pub fn send(&self, command: Command) -> bool {
        self.idle.set(false);
        self.commands.send(command).is_ok()
    }

    /// Stop the download in progress (a partial file stays and resumes); the command that
    /// explains why must be sent first.
    pub fn abort(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// A job is queued or running: Wi-Fi stays on.
    pub fn active(&self) -> bool {
        self.active.load(Ordering::Relaxed)
    }
}

struct Worker {
    epoch: u64,
    inbox: Receiver<Command>,
    outbox: Sender<Event>,
    cancel: Arc<AtomicBool>,
    active: Arc<AtomicBool>,
    idle: Arc<crate::download_idle::DownloadIdle>,
    engine: Option<Engine>,
}

impl Worker {
    fn run(mut self) {
        loop {
            // The flag goes down before the commands are read: a command sent after this point
            // is either read now or comes with a flag that is still up.
            self.cancel.store(false, Ordering::Relaxed);
            loop {
                if *generation() != self.epoch {
                    return;
                }
                match self.inbox.try_recv() {
                    Ok(command) => self.apply(command),
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => return,
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                }
            }
            self.update_active();
            let step = match self.engine.as_mut() {
                Some(engine) if engine.busy() => engine.step(),
                _ => Step::Idle,
            };
            self.update_active();
            if matches!(step, Step::Waiting) {
                self.idle.waiting(&self.active);
            }
            match step {
                Step::Worked => {}
                Step::Waiting => match self.inbox.recv_timeout(WAIT) {
                    Ok(command) => self.apply(command),
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => return,
                },
                Step::Idle => match self.inbox.recv() {
                    Ok(command) => self.apply(command),
                    Err(_) => return,
                },
            }
            self.update_active();
        }
    }

    fn apply(&mut self, command: Command) {
        match command {
            Command::Configure(config) => {
                self.engine = config.map(|config| {
                    let remote = ClientRemote {
                        client: config.client,
                        format: config.format,
                        setup: config.setup,
                    };
                    Engine::new(
                        Box::new(remote),
                        &config.music,
                        &config.manifest,
                        Box::new(|| navidrome_stream::network() == Network::Online),
                        Arc::clone(&self.cancel),
                        self.outbox.clone(),
                        self.epoch,
                    )
                });
            }
            Command::Favorite(id, value) => {
                if let Some(engine) = self.engine.as_mut() {
                    engine.favorite(&id, value);
                }
            }
            Command::Enqueue(targets) => {
                if let Some(engine) = self.engine.as_mut() {
                    engine.enqueue(targets);
                }
            }
            Command::Remove(key) => {
                if let Some(engine) = self.engine.as_mut() {
                    engine.remove(&key);
                }
            }
            Command::CancelAll => {
                if let Some(engine) = self.engine.as_mut() {
                    engine.cancel_all();
                }
            }
        }
    }

    fn update_active(&self) {
        let busy = self.engine.as_ref().is_some_and(Engine::busy);
        self.active.store(busy, Ordering::Relaxed);
    }
}
