//! The download queue's logic: one book at a time, one file at a time, resumable. The server is
//! behind [`Remote`] so the logic runs without one.

use super::manifest::{
    file_name, part_of, prune, publish, Book, Chapter, File, Job, Keep, Manifest, COVER_FILE,
};
use crate::audiobookshelf::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc::Sender, Arc};

/// Free space left on the player after a download.
pub const KEEP_FREE: u64 = 200_000_000;
pub const STORAGE_FULL: &str = "Storage is full. Download stopped";
pub const WAITING_FOR_WIFI: &str = "Waiting for Wi-Fi";

/// One file of a book as the server lists it.
#[derive(Debug, Clone, PartialEq)]
pub struct RemoteFile {
    pub ino: String,
    pub filename: String,
    pub size: u64,
    pub seconds: f64,
}

/// A book as the server describes it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Resolved {
    pub title: String,
    pub author: String,
    pub narrator: String,
    pub series: String,
    pub sequence: String,
    pub author_id: String,
    pub series_id: String,
    pub seconds: f64,
    pub library_id: String,
    pub chapters: Vec<Chapter>,
    pub files: Vec<RemoteFile>,
}

/// A book that follows another in its series or playlist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Next {
    pub item: String,
    pub title: String,
}

/// The server, as far as a download needs it.
pub trait Remote: Send {
    fn resolve(&self, item: &str) -> Result<Resolved, Error>;
    /// Fetch one file to `dest`, resuming `<dest>.part`; `progress` gets the bytes so far.
    fn fetch(
        &self,
        item: &str,
        ino: &str,
        dest: &Path,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(u64),
    ) -> Result<u64, Error>;
    fn cover(&self, item: &str, dest: &Path) -> Result<(), Error>;
    /// The books after `item` in its series, else in a playlist holding it (at most `count`).
    fn next_books(&self, item: &str, count: usize) -> Result<Vec<Next>, Error>;
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Phase {
    #[default]
    Idle,
    Downloading,
    WaitingForWifi,
    Stopped(String),
}

/// What the downloads are doing now.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Status {
    pub phase: Phase,
    /// The server's id of the book running.
    pub item: String,
    pub name: String,
    /// Bytes of the book on the player, and all of them.
    pub bytes: u64,
    pub total: u64,
    /// Jobs waiting after this one.
    pub queued: usize,
}

impl Status {
    /// 0 to 100.
    pub fn percent(&self) -> u8 {
        if self.total == 0 {
            return 0;
        }
        (u128::from(self.bytes.min(self.total)) * 100 / u128::from(self.total)) as u8
    }

    /// The status line ("Downloading Night Drive \u{b7} 45 %").
    pub fn line(&self) -> Option<String> {
        let more = if self.queued > 0 {
            format!(" (+{} more)", self.queued)
        } else {
            String::new()
        };
        match &self.phase {
            Phase::Idle => None,
            Phase::Downloading => Some(format!(
                "Downloading {} \u{b7} {} %{more}",
                self.name,
                self.percent()
            )),
            Phase::WaitingForWifi => Some(format!("{WAITING_FOR_WIFI} \u{b7} {}", self.name)),
            Phase::Stopped(why) => Some(why.clone()),
        }
    }
}

/// A book on the player, for the lists and the pages.
#[derive(Debug, Clone, PartialEq)]
pub struct Downloaded {
    pub item: String,
    pub book: Book,
}

pub enum Event {
    Status(Status),
    /// The books on the player or the jobs waiting changed: every book (whole or not) and the
    /// ids of the jobs in order, the running one first.
    Index(Vec<Downloaded>, Vec<String>),
    /// Files changed: the library has to look again.
    Changed,
    Notice(String),
}

#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Done,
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
    /// The storage new books go to.
    root: PathBuf,
    epoch: u64,
    manifest_path: PathBuf,
    manifest: Manifest,
    online: Box<dyn Fn() -> bool + Send>,
    free: FreeFn,
    cancel: Arc<AtomicBool>,
    status: Status,
    outbox: Sender<Event>,
}

impl Engine {
    pub fn new(
        remote: Box<dyn Remote>,
        root: &Path,
        manifest_path: &Path,
        online: Box<dyn Fn() -> bool + Send>,
        cancel: Arc<AtomicBool>,
        outbox: Sender<Event>,
        epoch: u64,
    ) -> Engine {
        let mut engine = Engine {
            epoch,
            remote,
            root: root.to_path_buf(),
            manifest_path: manifest_path.to_path_buf(),
            manifest: Manifest::default(),
            online,
            free: Box::new(crate::navidrome_sync::free_bytes),
            cancel,
            status: Status::default(),
            outbox,
        };
        let (manifest, damaged) = Manifest::load_checked(manifest_path);
        engine.manifest = manifest;
        if damaged {
            engine.emit(Event::Notice(
                "The download list was damaged; kept as audiobookshelf-sync.json.bad".into(),
            ));
        }
        let owner = super::generation();
        if *owner == engine.epoch {
            publish(&engine.manifest);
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

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// Jobs waiting or running.
    pub fn busy(&self) -> bool {
        !self.manifest.queue.is_empty() && !matches!(self.status.phase, Phase::Stopped(_))
    }

    fn save(&mut self) {
        if let Err(e) = self.manifest.save(&self.manifest_path) {
            self.emit(Event::Notice(format!(
                "Couldn't save the download list: {e}"
            )));
        }
        let owner = super::generation();
        if *owner == self.epoch {
            publish(&self.manifest);
        }
    }

    fn announce_index(&mut self) {
        let list = self
            .manifest
            .books
            .iter()
            .map(|(item, book)| Downloaded {
                item: item.clone(),
                book: Book {
                    complete: book.present(),
                    ..book.clone()
                },
            })
            .collect();
        let queue = self.manifest.queue.iter().map(|j| j.item.clone()).collect();
        self.emit(Event::Index(list, queue));
    }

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

    /// Add jobs; a book already on the player, waiting or running is not added again.
    pub fn enqueue(&mut self, jobs: Vec<Job>) {
        if matches!(self.status.phase, Phase::Stopped(_)) {
            self.set_status(Status::default());
        }
        for job in jobs {
            let there = self
                .manifest
                .books
                .get(&job.item)
                .is_some_and(Book::present);
            if !there && !self.manifest.queue.iter().any(|j| j.item == job.item) {
                self.manifest.queue.push(job);
            }
        }
        self.save();
        self.announce_index();
    }

    /// Queue the books that follow `item` in its series or playlist, `count` of them.
    /// Without Wi-Fi, or when the server cannot be reached, the request waits (it is saved) and
    /// is made again by `step` once it can.
    pub fn keep_next(&mut self, item: &str, count: usize) {
        if count == 0 {
            return;
        }
        if !self.manifest.keep.iter().any(|k| k.item == item) {
            self.manifest.keep.push(Keep {
                item: item.to_owned(),
                count,
            });
            self.save();
        }
        self.ask_keep();
    }

    /// A keep-next request is waiting for the server.
    pub fn keep_waiting(&self) -> bool {
        !self.manifest.keep.is_empty()
    }

    /// Ask for the books after each waiting request. One the server cannot answer now stays;
    /// one it refuses is dropped with a notice.
    fn ask_keep(&mut self) {
        if self.manifest.keep.is_empty() || !(self.online)() {
            return;
        }
        let waiting = std::mem::take(&mut self.manifest.keep);
        let mut jobs = Vec::new();
        for keep in waiting {
            match self.remote.next_books(&keep.item, keep.count) {
                Ok(next) => jobs.extend(next.into_iter().map(|n| Job {
                    item: n.item,
                    title: n.title,
                })),
                Err(
                    Error::Unreachable { .. }
                    | Error::Timeout { .. }
                    | Error::Tls { .. }
                    | Error::RateLimited { .. },
                ) => self.manifest.keep.push(keep),
                Err(error) => self.emit(Event::Notice(error.to_string())),
            }
        }
        // Saved with the jobs (or alone when there are none).
        if jobs.is_empty() {
            self.save();
        } else {
            self.enqueue(jobs);
        }
    }

    /// Drop every job: the books that were not whole go with their files, the whole ones stay.
    pub fn cancel_all(&mut self) {
        let waiting: Vec<String> = self.manifest.queue.drain(..).map(|j| j.item).collect();
        for item in waiting {
            if self.manifest.books.get(&item).is_some_and(|b| !b.complete) {
                self.discard(&item);
            }
        }
        self.save();
        self.announce_index();
        self.emit(Event::Changed);
        self.set_status(Status::default());
    }

    /// A book's files, its cover and its folders when they are empty; the manifest forgets it.
    fn discard(&mut self, item: &str) {
        let Some(book) = self.manifest.books.remove(item) else {
            return;
        };
        if !book.contained() {
            return;
        }
        for i in 0..book.files.len() {
            if let Some(file) = book.file_path(i) {
                let _ = fs::remove_file(part_of(&file));
                let _ = fs::remove_file(file);
            }
        }
        prune(&book.root, &book.dir());
    }

    /// Take a book off the player: its files, its cover, its folders when they are empty.
    pub fn remove(&mut self, item: &str) {
        self.manifest.queue.retain(|j| j.item != item);
        self.discard(item);
        self.save();
        self.announce_index();
        self.emit(Event::Changed);
        if self.manifest.queue.is_empty() {
            self.set_status(Status::default());
        }
    }

    /// Work on the first job until it ends or has to wait.
    pub fn step(&mut self) -> Step {
        let Some(job) = self.manifest.queue.first().cloned() else {
            if !matches!(self.status.phase, Phase::Stopped(_)) {
                self.set_status(Status::default());
            }
            // A keep-next request that waited for the server may be answerable now.
            self.ask_keep();
            return if self.manifest.queue.is_empty() {
                Step::Idle
            } else {
                Step::Worked
            };
        };
        match self.run(&job) {
            Outcome::Done => {
                self.manifest.queue.retain(|j| j.item != job.item);
                self.save();
                self.announce_index();
                self.emit(Event::Changed);
                if self.manifest.queue.is_empty() {
                    self.set_status(Status::default());
                }
                Step::Worked
            }
            Outcome::Waiting => {
                let status = Status {
                    phase: Phase::WaitingForWifi,
                    item: job.item,
                    name: job.title,
                    queued: self.queued_after(),
                    ..self.status.clone()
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
                self.manifest.queue.retain(|j| j.item != job.item);
                self.save();
                self.announce_index();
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
            Outcome::Failed(match error {
                Error::NotFound => "This book is not on the server".to_owned(),
                other => other.to_string(),
            })
        } else {
            Outcome::Waiting
        }
    }

    fn run(&mut self, job: &Job) -> Outcome {
        if !(self.online)() {
            return Outcome::Waiting;
        }
        let resolved = match self.remote.resolve(&job.item) {
            Ok(resolved) => resolved,
            Err(Error::Cancelled) => return Outcome::Cancelled,
            Err(error) => return self.wait_or_fail(&error),
        };
        if resolved.files.is_empty() {
            return Outcome::Failed(format!("{} has no audio files", job.title));
        }
        self.register(&job.item, &resolved);
        let Some(book) = self.manifest.books.get(&job.item).cloned() else {
            return Outcome::Failed("The book could not be saved".to_owned());
        };
        let missing: u64 = (0..book.files.len())
            .filter(|i| !book.has_file(*i))
            .map(|i| book.files[i].size)
            .sum();
        let free = (self.free)(&book.root);
        if free.is_some_and(|free| free < missing.saturating_add(KEEP_FREE)) {
            return Outcome::Stopped(STORAGE_FULL.to_owned());
        }
        if let Err(why) = fs::create_dir_all(book.dir()) {
            return Outcome::Failed(why.to_string());
        }
        let total: u64 = book.files.iter().map(|f| f.size).sum();
        let mut done: u64 = (0..book.files.len())
            .filter(|i| book.has_file(*i))
            .map(|i| book.files[i].size)
            .sum();
        for i in 0..book.files.len() {
            if self.cancel.load(Ordering::Relaxed) {
                return Outcome::Cancelled;
            }
            if book.has_file(i) {
                continue;
            }
            if !(self.online)() {
                return Outcome::Waiting;
            }
            match self.fetch_file(job, &book, i, done, total) {
                Ok(size) => done += size,
                Err(outcome) => return outcome,
            }
        }
        let cover = book.dir().join(COVER_FILE);
        if !cover.exists() {
            let _ = self.remote.cover(&job.item, &cover);
        }
        if let Some(entry) = self.manifest.books.get_mut(&job.item) {
            entry.complete = true;
        }
        self.save();
        Outcome::Done
    }

    fn fetch_file(
        &mut self,
        job: &Job,
        book: &Book,
        i: usize,
        done: u64,
        total: u64,
    ) -> Result<u64, Outcome> {
        let (Some(file), Some(dest)) = (book.files.get(i), book.file_path(i)) else {
            return Err(Outcome::Failed("The book could not be saved".to_owned()));
        };
        self.set_status(Status {
            phase: Phase::Downloading,
            item: job.item.clone(),
            name: job.title.clone(),
            bytes: done,
            total,
            queued: self.queued_after(),
        });
        // A single file can contain the entire book. Publish while curl is running.
        let shown = &mut self.status;
        let outbox = &self.outbox;
        let result = self
            .remote
            .fetch(&job.item, &file.ino, &dest, &self.cancel, &mut |bytes| {
                let previous = shown.percent();
                shown.bytes = done.saturating_add(bytes);
                if previous != shown.percent() {
                    let _ = outbox.send(Event::Status(shown.clone()));
                }
            });
        match result {
            Ok(size) => Ok(size),
            Err(Error::Cancelled) => Err(Outcome::Cancelled),
            Err(Error::Io(why)) if full(&why) => Err(Outcome::Stopped(STORAGE_FULL.to_owned())),
            Err(error) => Err(self.wait_or_fail(&error)),
        }
    }

    /// Put the book in the manifest as the server describes it now (not whole until its files
    /// are). Where it lives stays when it was downloaded before.
    fn register(&mut self, item: &str, resolved: &Resolved) {
        let old = self.manifest.books.get(item).cloned();
        let (root, folder) = match &old {
            Some(b) if !b.folder.is_empty() => (b.root.clone(), b.folder.clone()),
            _ => (
                self.root.clone(),
                self.manifest
                    .plan_folder(&self.root, item, &resolved.author, &resolved.title),
            ),
        };
        let count = resolved.files.len();
        let files: Vec<File> = resolved
            .files
            .iter()
            .enumerate()
            .map(|(i, f)| File {
                name: file_name(i, count, &f.filename, &f.ino),
                ino: f.ino.clone(),
                size: f.size,
                seconds: f.seconds,
            })
            .collect();
        // A file the server replaced is no longer the one on the card.
        if let Some(old) = &old {
            for (i, was) in old.files.iter().enumerate() {
                if !files.iter().any(|f| f.ino == was.ino && f.name == was.name) {
                    if let Some(path) = old.file_path(i) {
                        let _ = fs::remove_file(path);
                    }
                }
            }
        }
        let complete = old.as_ref().is_some_and(|b| b.complete && b.files == files);
        self.manifest.books.insert(
            item.to_owned(),
            Book {
                title: resolved.title.clone(),
                author: resolved.author.clone(),
                narrator: resolved.narrator.clone(),
                series: resolved.series.clone(),
                sequence: resolved.sequence.clone(),
                author_id: resolved.author_id.clone(),
                series_id: resolved.series_id.clone(),
                seconds: resolved.seconds,
                library_id: resolved.library_id.clone(),
                root,
                folder,
                files,
                chapters: resolved.chapters.clone(),
                complete,
            },
        );
        self.save();
        self.announce_index();
    }
}

/// The words of an out-of-space write error.
fn full(why: &str) -> bool {
    let lower = why.to_ascii_lowercase();
    lower.contains("no space") || lower.contains("quota")
}
