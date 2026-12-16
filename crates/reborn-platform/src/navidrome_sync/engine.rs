//! The sync job queue's logic: one job at a time (an album or a playlist), one download at a
//! time, resumable. The network is behind [`Remote`] so the logic runs without a server.

use super::manifest::{
    free_bytes, prune, publish, sanitize, song_name, Copied, Group, Kind, Manifest, Target,
    COVER_FILE, DIR,
};
use crate::subsonic::{Error, Song};
use reborn_core::playlist::{Playlist, PlaylistEntry};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Free space left on the player after a sync file.
pub const KEEP_FREE: u64 = 200_000_000;
pub const STORAGE_FULL: &str = "Storage is full. Sync stopped";
pub const WAITING_FOR_WIFI: &str = "Waiting for Wi-Fi";

/// An album or a playlist as the server lists it.
pub struct Resolved {
    pub name: String,
    pub artist: String,
    pub songs: Vec<Song>,
}

/// The server, as far as a sync needs it.
pub trait Remote: Send {
    fn resolve(&self, target: &Target) -> Result<Resolved, Error>;
    /// Fetch the song (in the sync format) to `dest`, resuming `<dest>.part`.
    fn fetch(
        &self,
        song: &Song,
        dest: &Path,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(u64),
    ) -> Result<u64, Error>;
    fn cover(&self, id: &str, dest: &Path) -> Result<(), Error>;
    /// The song complete in the stream cache, in the format the sync wants.
    fn cached(&self, song: &Song) -> Option<PathBuf>;
    /// The bytes a song takes in the sync format (an estimate when it is transcoded).
    fn estimate(&self, song: &Song) -> u64;
    /// The extension the file gets in the sync format.
    fn extension(&self, song: &Song) -> String;
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Phase {
    #[default]
    Idle,
    Syncing,
    WaitingForWifi,
    Stopped(String),
}

/// What the sync is doing now.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Status {
    pub phase: Phase,
    /// The manifest key of the job running.
    pub key: String,
    pub name: String,
    /// Songs of the job done, and all of them.
    pub done: usize,
    pub total: usize,
    /// Jobs waiting after this one.
    pub queued: usize,
}

impl Status {
    /// The line the Navidrome page shows ("Syncing 3 of 12 · Night Drive").
    pub fn line(&self) -> Option<String> {
        let more = if self.queued > 0 {
            format!(" (+{} more)", self.queued)
        } else {
            String::new()
        };
        match &self.phase {
            Phase::Idle => None,
            Phase::Syncing => Some(format!(
                "Syncing {} of {} \u{b7} {}{more}",
                (self.done + 1).min(self.total.max(1)),
                self.total,
                self.name
            )),
            Phase::WaitingForWifi => Some(format!("{WAITING_FOR_WIFI} \u{b7} {}", self.name)),
            Phase::Stopped(why) => Some(why.clone()),
        }
    }
}

/// An album or playlist on the player, for the lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Synced {
    pub key: String,
    pub kind: Kind,
    pub id: String,
    pub name: String,
    pub artist: String,
    pub songs: usize,
    pub tracks: Vec<(PathBuf, reborn_core::NavidromeSong)>,
    pub complete: bool,
    pub synced_at: u64,
}

pub enum Event {
    Status(Status),
    /// What is on the player changed.
    Index(Vec<Synced>),
    /// Files or playlists changed: the library has to look again.
    Changed,
    Notice(String),
}

#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Done { changed: bool },
    Waiting,
    Cancelled,
    Stopped(String),
    Failed(String),
}

/// What one [`Engine::step`] did.
#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    /// Nothing queued.
    Idle,
    /// A job ended; more work may follow at once.
    Worked,
    /// No Wi-Fi: try again in a moment.
    Waiting,
}

/// Reports the free bytes under a path (swapped out in tests).
type FreeFn = Box<dyn Fn(&Path) -> Option<u64> + Send>;

pub struct Engine {
    remote: Box<dyn Remote>,
    /// The music folder of Internal Storage.
    music: PathBuf,
    epoch: u64,
    manifest_path: PathBuf,
    manifest: Manifest,
    online: Box<dyn Fn() -> bool + Send>,
    free: FreeFn,
    cancel: Arc<AtomicBool>,
    status: Status,
    outbox: std::sync::mpsc::Sender<Event>,
}

impl Engine {
    pub fn new(
        remote: Box<dyn Remote>,
        music: &Path,
        manifest_path: &Path,
        online: Box<dyn Fn() -> bool + Send>,
        cancel: Arc<AtomicBool>,
        outbox: std::sync::mpsc::Sender<Event>,
        epoch: u64,
    ) -> Engine {
        let manifest = Manifest::load(manifest_path);
        let mut engine = Engine {
            epoch,
            remote,
            music: music.to_path_buf(),
            manifest_path: manifest_path.to_path_buf(),
            manifest,
            online,
            free: Box::new(free_bytes),
            cancel,
            status: Status::default(),
            outbox,
        };
        let owner = super::generation();
        if *owner == engine.epoch {
            publish(&engine.manifest, &engine.dir());
        }
        drop(owner);
        engine.announce_index();
        engine
    }

    #[cfg(test)]
    pub fn with_free(mut self, free: FreeFn) -> Engine {
        self.free = free;
        self
    }

    pub fn dir(&self) -> PathBuf {
        self.music.join(DIR)
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// Jobs waiting or running.
    pub fn busy(&self) -> bool {
        !self.manifest.queue.is_empty() && !matches!(self.status.phase, Phase::Stopped(_))
    }

    fn save(&mut self) {
        if let Err(e) = self.manifest.save(&self.manifest_path) {
            self.emit(Event::Notice(format!("Couldn't save the sync list: {e}")));
        }
        let owner = super::generation();
        if *owner == self.epoch {
            publish(&self.manifest, &self.dir());
        }
    }

    fn announce_index(&mut self) {
        let dir = self.dir();
        let list = self
            .manifest
            .groups
            .iter()
            .map(|(key, g)| Synced {
                key: key.clone(),
                kind: g.kind,
                id: key.split_once(':').map_or("", |(_, id)| id).to_owned(),
                name: g.name.clone(),
                artist: g.artist.clone(),
                songs: g.songs.len(),
                tracks: g
                    .songs
                    .iter()
                    .filter_map(|id| {
                        let saved = self.manifest.songs.get(id)?;
                        let path = dir.join(&saved.path);
                        let meta = path.metadata().ok()?;
                        if !meta.is_file()
                            || meta.len() == 0
                            || (saved.size != 0 && meta.len() != saved.size)
                        {
                            return None;
                        }
                        let mut row = saved.metadata.as_deref().cloned().unwrap_or_default();
                        row.id.clone_from(id);
                        Some((path, row))
                    })
                    .collect(),
                complete: g.complete,
                synced_at: g.synced_at,
            })
            .map(|mut item| {
                item.complete &= item.tracks.len() == item.songs;
                item
            })
            .collect();
        self.emit(Event::Index(list));
    }

    // Album and playlist jobs may run for minutes before step returns.
    fn emit(&self, event: Event) {
        let _ = self.outbox.send(event);
    }

    fn set_status(&mut self, status: Status) {
        if status != self.status {
            self.status = status.clone();
            self.emit(Event::Status(status));
        }
    }

    fn queued_after(&self) -> usize {
        self.manifest.queue.len().saturating_sub(1)
    }

    pub(super) fn favorite(&mut self, id: &str, value: bool) {
        if let Some(song) = self
            .manifest
            .songs
            .get_mut(id)
            .and_then(|s| s.metadata.as_deref_mut())
        {
            song.links.starred = value;
            self.save();
            self.announce_index();
        }
    }

    /// Add jobs; one already waiting or running is not added twice.
    pub fn enqueue(&mut self, targets: Vec<Target>) {
        if matches!(self.status.phase, Phase::Stopped(_)) {
            self.set_status(Status::default());
        }
        for target in targets {
            if !self.manifest.queue.iter().any(|t| t.key() == target.key()) {
                self.manifest.queue.push(target);
            }
        }
        self.save();
    }

    /// Drop every job; what was copied stays.
    pub fn cancel_all(&mut self) {
        self.manifest.queue.clear();
        self.save();
        self.set_status(Status::default());
    }

    /// Take an album or a playlist off the player: its files no other album or playlist holds,
    /// the empty folders and the playlist file go.
    pub fn remove(&mut self, key: &str) {
        self.manifest.queue.retain(|t| t.key() != key);
        let playlist_file = self
            .manifest
            .groups
            .get(key)
            .and_then(|g| g.playlist_file.clone());
        let freed = self.manifest.remove_group(key);
        let dir = self.dir();
        for rel in freed {
            let file = dir.join(&rel);
            let _ = fs::remove_file(&file);
            let _ = fs::remove_file(part_of(&file));
            if let Some(parent) = file.parent() {
                prune(&dir, parent);
            }
        }
        if let Some(file) = playlist_file {
            let _ = fs::remove_file(self.music.join(file));
        }
        self.save();
        self.announce_index();
        self.emit(Event::Changed);
        if self.manifest.queue.is_empty() {
            self.set_status(Status::default());
        }
    }

    /// Work on the first job until it ends or has to wait.
    pub fn step(&mut self) -> Step {
        let Some(target) = self.manifest.queue.first().cloned() else {
            if !matches!(self.status.phase, Phase::Stopped(_)) {
                self.set_status(Status::default());
            }
            return Step::Idle;
        };
        match self.run(&target) {
            Outcome::Done { changed } => {
                self.manifest.queue.retain(|t| t.key() != target.key());
                self.save();
                self.announce_index();
                if changed {
                    self.emit(Event::Changed);
                }
                if self.manifest.queue.is_empty() {
                    self.set_status(Status::default());
                }
                Step::Worked
            }
            Outcome::Waiting => {
                let status = Status {
                    phase: Phase::WaitingForWifi,
                    queued: self.queued_after(),
                    ..self.status.clone()
                };
                let status = Status {
                    key: target.key(),
                    name: target.name,
                    ..status
                };
                self.set_status(status);
                Step::Waiting
            }
            Outcome::Cancelled => Step::Worked,
            Outcome::Stopped(why) => {
                self.manifest.queue.clear();
                self.save();
                self.announce_index();
                self.emit(Event::Changed);
                self.emit(Event::Notice(why.clone()));
                self.set_status(Status {
                    phase: Phase::Stopped(why),
                    ..Status::default()
                });
                Step::Worked
            }
            Outcome::Failed(why) => {
                self.manifest.queue.retain(|t| t.key() != target.key());
                self.save();
                self.emit(Event::Notice(why));
                if self.manifest.queue.is_empty() {
                    self.set_status(Status::default());
                }
                Step::Worked
            }
        }
    }

    fn wait_or_fail(&self, error: &Error) -> Outcome {
        if (self.online)() {
            Outcome::Failed(error.to_string())
        } else {
            Outcome::Waiting
        }
    }

    fn run(&mut self, target: &Target) -> Outcome {
        if !(self.online)() {
            return Outcome::Waiting;
        }
        let resolved = match self.remote.resolve(target) {
            Ok(resolved) => resolved,
            Err(Error::Cancelled) => return Outcome::Cancelled,
            Err(error) => return self.wait_or_fail(&error),
        };
        let key = target.key();
        let ids: Vec<String> = resolved.songs.iter().map(|s| s.id.clone()).collect();
        self.join(&key, target, &resolved, &ids);
        let dir = self.dir();
        let total = resolved.songs.len();
        let mut failed = 0usize;
        let mut changed = false;
        for (i, song) in resolved.songs.iter().enumerate() {
            if self.cancel.load(Ordering::Relaxed) {
                return Outcome::Cancelled;
            }
            self.set_status(Status {
                phase: Phase::Syncing,
                key: key.clone(),
                name: target.name.clone(),
                done: i,
                total,
                queued: self.queued_after(),
            });
            if self.manifest.present(&song.id, &dir) {
                if let Some(saved) = self.manifest.songs.get_mut(&song.id) {
                    saved.metadata = Some(Box::new(super::song(song)));
                }
                continue;
            }
            if !(self.online)() {
                return Outcome::Waiting;
            }
            match self.copy_song(song, target.kind, &resolved) {
                Ok(()) => changed = true,
                Err(Outcome::Failed(_)) => failed += 1,
                Err(other) => return other,
            }
        }
        let complete = failed == 0;
        if let Some(group) = self.manifest.groups.get_mut(&key) {
            group.complete = complete;
            if complete {
                group.synced_at = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
            }
        }
        if target.kind == Kind::Playlist {
            changed |= self.write_playlist(&key, &resolved);
        }
        self.save();
        if failed > 0 {
            let words = if failed == 1 { "song" } else { "songs" };
            self.emit(Event::Notice(format!(
                "{failed} {words} couldn't be copied"
            )));
        }
        Outcome::Done { changed }
    }

    /// Register the group (songs it dropped since last time leave if nothing else holds them).
    fn join(&mut self, key: &str, target: &Target, resolved: &Resolved, ids: &[String]) {
        let old = self
            .manifest
            .groups
            .get(key)
            .map(|g| g.songs.clone())
            .unwrap_or_default();
        let dropped: Vec<String> = old.into_iter().filter(|id| !ids.contains(id)).collect();
        let freed = self.manifest.release(key, &dropped);
        let dir = self.dir();
        for rel in freed {
            let file = dir.join(&rel);
            let _ = fs::remove_file(&file);
            if let Some(parent) = file.parent() {
                prune(&dir, parent);
            }
        }
        let playlist_file = self
            .manifest
            .groups
            .get(key)
            .and_then(|g| g.playlist_file.clone());
        self.manifest.groups.insert(
            key.to_owned(),
            Group {
                kind: target.kind,
                name: resolved.name.clone(),
                artist: resolved.artist.clone(),
                songs: ids.to_vec(),
                complete: false,
                synced_at: 0,
                playlist_file,
            },
        );
        self.save();
        self.announce_index();
    }

    /// Where a song goes: "Artist/Album/03 Title.ext".
    fn plan(&self, song: &Song, kind: Kind, resolved: &Resolved) -> String {
        let who = match kind {
            Kind::Album if !resolved.artist.is_empty() => &resolved.artist,
            Kind::Album | Kind::Playlist => &song.artist,
        };
        let album = if song.album.is_empty() {
            "Unknown Album"
        } else {
            &song.album
        };
        let who = if who.is_empty() {
            "Unknown Artist"
        } else {
            who
        };
        let ext = self.remote.extension(song);
        let stem = song_name(song.track, song.disc_number, &song.title);
        let base = format!("{}/{}/{stem}", sanitize(who), sanitize(album));
        let rel = format!("{base}.{ext}");
        if self.manifest.path_taken(&rel, &song.id) {
            let id = sanitize(&song.id);
            format!("{base} [{id}].{ext}")
        } else {
            rel
        }
    }

    /// Copy one song: from the stream cache when it is whole there, else download it.
    fn copy_song(&mut self, song: &Song, kind: Kind, resolved: &Resolved) -> Result<(), Outcome> {
        let rel = self.plan(song, kind, resolved);
        let dir = self.dir();
        let dest = dir.join(&rel);
        let need = self.remote.estimate(song).saturating_add(KEEP_FREE);
        let free = (self.free)(&dir);
        if free.is_some_and(|free| free < need) {
            return Err(Outcome::Stopped(STORAGE_FULL.to_owned()));
        }
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|e| Outcome::Failed(e.to_string()))?;
        }
        let size = match self.remote.cached(song) {
            Some(cached) => {
                copy_file(&cached, &dest).map_err(|e| Outcome::Failed(e.to_string()))?
            }
            None => match self.remote.fetch(song, &dest, &self.cancel, &mut |_| {}) {
                Ok(size) => size,
                Err(Error::Cancelled) => return Err(Outcome::Cancelled),
                Err(Error::Io(why)) if full(&why) => {
                    return Err(Outcome::Stopped(STORAGE_FULL.to_owned()))
                }
                Err(error) => return Err(self.wait_or_fail(&error)),
            },
        };
        self.manifest.songs.insert(
            song.id.clone(),
            Copied {
                path: rel,
                size,
                metadata: Some(Box::new(super::song(song))),
            },
        );
        self.save();
        self.cover_for(song, &dest);
        Ok(())
    }

    /// `cover.jpg` into the song's folder, once.
    fn cover_for(&self, song: &Song, file: &Path) {
        let (Some(id), Some(folder)) = (&song.cover_art, file.parent()) else {
            return;
        };
        let dest = folder.join(COVER_FILE);
        if !dest.exists() {
            let _ = self.remote.cover(id, &dest);
        }
    }

    /// The playlist's `.m3u8` in the player's own playlists folder; whether it changed.
    fn write_playlist(&mut self, key: &str, resolved: &Resolved) -> bool {
        let Some(file) = crate::playlists::file_name_for(&resolved.name) else {
            return false;
        };
        let owned = self
            .manifest
            .groups
            .get(key)
            .and_then(|g| g.playlist_file.clone());
        let mut rel = format!("{}/{file}.m3u8", crate::playlists::FOLDER);
        // A playlist of the listener's own with that name is not overwritten.
        if self.music.join(&rel).exists() && owned.as_deref() != Some(rel.as_str()) {
            rel = format!("{}/{file} (Navidrome).m3u8", crate::playlists::FOLDER);
        }
        let dir = self.dir();
        let entries = resolved
            .songs
            .iter()
            .filter_map(|song| {
                let copied = self.manifest.songs.get(&song.id)?;
                dir.join(&copied.path).is_file().then(|| PlaylistEntry {
                    location: format!("../{DIR}/{}", copied.path),
                    info: Some(info(song)),
                    extra: Vec::new(),
                })
            })
            .collect();
        let list = Playlist {
            path: self.music.join(&rel),
            name: file,
            entries,
            ..Playlist::default()
        };
        if crate::playlists::write(&list).is_err() {
            return false;
        }
        if let Some(group) = self.manifest.groups.get_mut(key) {
            group.playlist_file = Some(rel);
        }
        true
    }
}

fn info(song: &Song) -> String {
    if song.artist.is_empty() {
        format!("#EXTINF:{},{}", song.duration, song.title)
    } else {
        format!("#EXTINF:{},{} - {}", song.duration, song.artist, song.title)
    }
}

fn part_of(file: &Path) -> PathBuf {
    let mut name = file.as_os_str().to_os_string();
    name.push(".part");
    PathBuf::from(name)
}

/// The words of an out-of-space write error.
fn full(why: &str) -> bool {
    let lower = why.to_ascii_lowercase();
    lower.contains("no space") || lower.contains("quota")
}

/// Copy through a `.part` so a cut never leaves half a song under its name.
fn copy_file(from: &Path, to: &Path) -> std::io::Result<u64> {
    let part = part_of(to);
    let size = fs::copy(from, &part)?;
    fs::rename(&part, to)?;
    Ok(size)
}
