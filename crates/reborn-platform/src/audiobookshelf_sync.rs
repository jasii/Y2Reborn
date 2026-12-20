//! Downloading Audiobookshelf books to storage so they play offline through the normal library.
//!
//! A book lands in `<storage>/Audiobooks/<Author>/<Title>/` as `NN <file name>` with a
//! `cover.jpg`: the library takes the folder for a book like any book on the card. The manifest
//! (`<root>/state/audiobookshelf-sync.json`) ties the folder to the server's item (so what is
//! heard locally goes back to the right book), keeps the title, chapters and file list (so the
//! book is known without the server) and the jobs not done yet, so a restart goes on where it
//! stopped (a half-written file resumes from its `.part`). One worker thread runs one download
//! at a time; the player talks to it through [`Handle`].

mod engine;
mod episodes;
mod manifest;
#[cfg(test)]
mod tests;

pub use engine::{
    Downloaded, Engine, Event, Next, Phase, Remote, RemoteFile, Resolved, Status, Step, KEEP_FREE,
    STORAGE_FULL, WAITING_FOR_WIFI,
};
pub use manifest::{
    file_name, folder_of, item_of_file, load_or_set_aside, part_of, publish, Book, Chapter, File,
    Job, Keep, Manifest, BOOKS_DIR, COVER_FILE, MANIFEST, PODCASTS_DIR,
};

use crate::audiobookshelf::{Client, Error, Filter, ItemsQuery, LibraryItem, MediaType};
use crate::navidrome_stream::{self, Network};
use reborn_core::audiobookshelf_episode::{is_episode, split_item};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::Duration;

/// How long a job that waits for Wi-Fi sleeps before it looks again.
const WAIT: Duration = Duration::from_secs(2);

/// How often a keep-next request that waits for the server is tried again.
const KEEP_RETRY: Duration = Duration::from_secs(20);

/// The size a downloaded cover is asked for.
const COVER_SIZE: u32 = 600;

/// The server as a download uses it.
pub struct ClientRemote {
    pub client: Client,
}

impl Remote for ClientRemote {
    fn resolve(&self, item: &str) -> Result<Resolved, Error> {
        if is_episode(item) {
            return episodes::resolve(&self.client, item);
        }
        let item = self.client.item(item)?;
        if item.media_type == MediaType::Podcast {
            return Err(Error::BadResponse(
                "A podcast downloads by its episodes".to_owned(),
            ));
        }
        Ok(describe(&item))
    }

    fn fetch(
        &self,
        item: &str,
        ino: &str,
        dest: &Path,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(u64),
    ) -> Result<u64, Error> {
        let path = Client::file_download_path(split_item(item).0, ino);
        self.client.download_file(&path, dest, cancel, progress)
    }

    fn cover(&self, item: &str, dest: &Path) -> Result<(), Error> {
        let path = Client::cover_path(split_item(item).0, Some(COVER_SIZE));
        let stop = AtomicBool::new(false);
        self.client
            .download_file(&path, dest, &stop, &mut |_| {})
            .map(|_| ())
    }

    fn next_books(&self, item: &str, count: usize) -> Result<Vec<Next>, Error> {
        if is_episode(item) {
            return Ok(Vec::new());
        }
        let this = self.client.item(item)?;
        if let Some(series) = this.media.metadata.series.first() {
            let query = ItemsQuery {
                filter: Some(Filter::Series(series.id.clone())),
                ..ItemsQuery::default()
            };
            let page = self.client.items(&this.library_id, &query)?;
            let mut books: Vec<(&LibraryItem, String)> = page
                .results
                .iter()
                .map(|b| (b, sequence_in(b, &series.id)))
                .collect();
            books.sort_by(|a, b| order(&a.1, a.0.title(), &b.1, b.0.title()));
            if let Some(at) = books.iter().position(|(b, _)| b.id == item) {
                return Ok(books
                    .into_iter()
                    .skip(at + 1)
                    .take(count)
                    .map(|(b, _)| next_of(b))
                    .collect());
            }
        }
        for list in self.client.playlists(&this.library_id)? {
            let books: Vec<&LibraryItem> = list
                .items
                .iter()
                .filter(|i| i.episode_id.is_none())
                .map(|i| &i.library_item)
                .collect();
            if let Some(at) = books.iter().position(|b| b.id == item) {
                return Ok(books
                    .into_iter()
                    .skip(at + 1)
                    .take(count)
                    .map(next_of)
                    .collect());
            }
        }
        Ok(Vec::new())
    }
}

pub(crate) fn next_of(book: &LibraryItem) -> Next {
    Next {
        item: book.id.clone(),
        title: book.title().to_owned(),
    }
}

/// A book's place in the series `series`: "2", "2.5" or empty.
pub(crate) fn sequence_in(book: &LibraryItem, series: &str) -> String {
    book.media
        .metadata
        .series
        .iter()
        .find(|s| s.id == series)
        .and_then(|s| s.sequence.clone())
        .or_else(|| book.series_sequence.clone())
        .unwrap_or_default()
}

/// Numbers in order, then text, then by title.
pub(crate) fn order(a: &str, a_title: &str, b: &str, b_title: &str) -> std::cmp::Ordering {
    let key = |s: &str| match s.trim().parse::<f64>() {
        Ok(n) if n.is_finite() => (false, n),
        _ => (true, 0.),
    };
    let ((a_text, a_n), (b_text, b_n)) = (key(a), key(b));
    a_text
        .cmp(&b_text)
        .then(a_n.total_cmp(&b_n))
        .then_with(|| a_title.to_lowercase().cmp(&b_title.to_lowercase()))
}

/// What a download needs to know of a book the server sent.
fn describe(item: &LibraryItem) -> Resolved {
    let metadata = &item.media.metadata;
    let place = metadata.series.first();
    let narrator = metadata
        .narrator_name
        .clone()
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| metadata.narrators.join(", "));
    let mut files: Vec<_> = item
        .media
        .audio_files
        .iter()
        .filter(|f| !f.ino.is_empty())
        .collect();
    files.sort_by_key(|f| f.index);
    Resolved {
        title: item.title().to_owned(),
        author: item.author(),
        author_id: metadata
            .authors
            .first()
            .map(|a| a.id.clone())
            .unwrap_or_default(),
        series_id: place.map(|s| s.id.clone()).unwrap_or_default(),
        narrator,
        series: place.map(|s| s.name.clone()).unwrap_or_default(),
        sequence: place.and_then(|s| s.sequence.clone()).unwrap_or_default(),
        seconds: item.duration(),
        library_id: item.library_id.clone(),
        chapters: item
            .media
            .chapters
            .iter()
            .map(|c| Chapter {
                title: c.title.clone(),
                start: c.start,
                end: c.end,
            })
            .collect(),
        files: files
            .into_iter()
            .map(|f| RemoteFile {
                ino: f.ino.clone(),
                filename: f.metadata.filename.clone(),
                size: u64::try_from(f.metadata.size).unwrap_or(0),
                seconds: f.duration,
            })
            .collect(),
    }
}

/// What the worker needs to download for one account.
pub struct Config {
    pub client: Client,
    /// The storage new books go to.
    pub root: PathBuf,
    /// The manifest file.
    pub manifest: PathBuf,
}

pub enum Command {
    /// The account or the storage changed (`None`: signed out).
    Configure(Option<Box<Config>>),
    Enqueue(Vec<Job>),
    /// Take a book (by the server's id) off the player.
    Remove(String),
    /// Queue the next `count` books after one in its series or playlist.
    KeepNext {
        item: String,
        count: usize,
    },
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
    publish(&Manifest::default());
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
            .name("audiobookshelf-sync".into())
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
                Some(engine) if engine.busy() || engine.keep_waiting() => engine.step(),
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
                Step::Idle => {
                    // A keep-next request waiting for the server looks again now and then.
                    let wait = self.engine.as_ref().is_some_and(Engine::keep_waiting);
                    let heard = if wait {
                        self.inbox.recv_timeout(KEEP_RETRY)
                    } else {
                        self.inbox
                            .recv()
                            .map_err(|_| RecvTimeoutError::Disconnected)
                    };
                    match heard {
                        Ok(command) => self.apply(command),
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                }
            }
            self.update_active();
        }
    }

    fn apply(&mut self, command: Command) {
        match command {
            Command::Configure(config) => {
                self.engine = config.map(|config| {
                    Engine::new(
                        Box::new(ClientRemote {
                            client: config.client,
                        }),
                        &config.root,
                        &config.manifest,
                        Box::new(|| navidrome_stream::network() == Network::Online),
                        Arc::clone(&self.cancel),
                        self.outbox.clone(),
                        self.epoch,
                    )
                });
            }
            Command::Enqueue(jobs) => {
                if let Some(engine) = self.engine.as_mut() {
                    engine.enqueue(jobs);
                }
            }
            Command::Remove(item) => {
                if let Some(engine) = self.engine.as_mut() {
                    engine.remove(&item);
                }
            }
            Command::KeepNext { item, count } => {
                if let Some(engine) = self.engine.as_mut() {
                    engine.keep_next(&item, count);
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
