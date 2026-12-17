//! Playing Navidrome songs: the stream cache, the downloads that fill it and the pipe that
//! feeds a song to the decoder while it downloads.
//!
//! Every song is fetched by one download job (`curl` through `Client::download_file`) into
//! `<cache>/<id>.<ext>.part`, renamed when complete. A song that is not complete yet plays
//! through a pipe: a feeder thread follows the growing `.part` file and writes it to the pipe,
//! so the download never waits for the decoder and the next song can fill the cache while this
//! one plays. A complete file opens like any local one (seekable, gapless). Jobs are shared:
//! the prefetch of a song and the stream of the same song are one download, and a job nobody
//! needs any more is cancelled and its `.part` deleted.

use crate::navidrome::StreamQuality;
use crate::subsonic::{Client, Error, StreamOptions};
use reborn_core::Track;
use std::collections::HashMap;
use std::fs;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

/// Words shown when a song needs the network and there is none.
pub const WIFI_NEEDED: &str = "Connect to Wi-Fi to stream";
/// Words shown when the Wi-Fi went away under a streaming song.
pub const WIFI_LOST: &str = "Wi-Fi lost. Streaming stopped";
/// Words shown when a song that is still loading is sought in.
pub const SEEK_REFUSED: &str = "Seek works once the song has loaded";
/// Cover size asked for the Now Playing picture.
const COVER_SIZE: u32 = 256;
/// How long a start waits for Wi-Fi that is on its way back.
const RECOVERY_WAIT: Duration = Duration::from_secs(10);
const FEED_POLL: Duration = Duration::from_millis(15);
const WAIT_POLL: Duration = Duration::from_millis(50);
/// Containers that need to seek to be read (the index sits at the end): they are
/// downloaded whole before they play.
pub(crate) const SEEKING_FORMATS: [&str; 6] = ["m4a", "m4b", "mp4", "alac", "mov", "m4r"];

// ------------------------------------------------------------ network state

/// What the player knows about Wi-Fi, as far as a start is concerned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Network {
    Online,
    /// Off, or not connected.
    Offline,
    /// Connecting, or switched back on after an idle power-down: a start waits a little.
    Recovering,
}

static NETWORK: AtomicU8 = AtomicU8::new(0);

pub fn set_network(state: Network) {
    NETWORK.store(
        match state {
            Network::Online => 0,
            Network::Offline => 1,
            Network::Recovering => 2,
        },
        Ordering::Relaxed,
    );
}

pub fn network() -> Network {
    match NETWORK.load(Ordering::Relaxed) {
        1 => Network::Offline,
        2 => Network::Recovering,
        _ => Network::Online,
    }
}

// ---------------------------------------------------------------- the setup

/// The account, the quality and the cache that decide how a song plays.
#[derive(Clone, Debug)]
pub struct Setup {
    pub client: Client,
    pub quality: StreamQuality,
    pub cache_dir: PathBuf,
    pub cap_bytes: u64,
}

static SETUP: Mutex<Option<Setup>> = Mutex::new(None);

/// The player's current setup, set by the application when the account or a setting changes
/// (`None`: signed out). The decoder thread reads it when a Navidrome song opens.
pub fn configure(setup: Option<Setup>) {
    if let Ok(mut slot) = SETUP.lock() {
        *slot = setup;
    }
}

pub fn setup() -> Option<Setup> {
    SETUP.lock().ok().and_then(|slot| slot.clone())
}

// --------------------------------------------------------------------- songs

/// The part of a queue entry the cache needs: the server's id and the original's extension.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Song {
    pub cover_art: Option<String>,
    pub id: String,
    pub suffix: String,
}

impl Song {
    /// `None` for anything but a Navidrome song.
    pub fn of(track: &Track) -> Option<Song> {
        track.is_navidrome().then(|| Song {
            cover_art: track.navidrome_cover.clone(),
            id: track.path.to_string_lossy().into_owned(),
            suffix: track.codec.clone(),
        })
    }
}

/// An id as a file name: the id itself when it is plain, else its bytes in hex.
pub(crate) fn file_stem(id: &str) -> String {
    let plain = !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    // Hex doubles the length. Leave room for a cover hash, extension and .part
    // under the filesystem's 255-byte component limit, including long book URLs.
    if id.len() > 100 {
        format!(
            "long_{}",
            crate::lastfm::hex(&crate::lastfm::md5(id.as_bytes()))
        )
    } else if plain {
        id.to_owned()
    } else {
        let hex: String = id.bytes().map(|b| format!("{b:02x}")).collect();
        format!("x{hex}")
    }
}

/// The id a cache file belongs to: its name up to the first dot.
fn stem_of(name: &str) -> &str {
    name.split('.').next().unwrap_or(name)
}

pub(crate) fn part_of(dest: &Path) -> PathBuf {
    let mut name = dest.as_os_str().to_os_string();
    name.push(".part");
    PathBuf::from(name)
}

/// What a seek in the song playing does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seek {
    /// The file is complete: seek as in any file.
    Free,
    /// A transcoded stream starts again at the new place.
    Restart,
    /// Not possible yet.
    Refuse,
}

impl Setup {
    fn extension(&self, song: &Song) -> String {
        match self.quality.transcode() {
            Some((format, _)) => format.to_owned(),
            None => {
                let suffix: String = song
                    .suffix
                    .chars()
                    .filter(char::is_ascii_alphanumeric)
                    .take(5)
                    .collect();
                if suffix.is_empty() {
                    "bin".to_owned()
                } else {
                    suffix.to_ascii_lowercase()
                }
            }
        }
    }

    /// Where the complete song is (or will be) in the cache.
    pub fn cache_path(&self, song: &Song) -> PathBuf {
        let stem = file_stem(&song.id);
        let extension = self.extension(song);
        // Older caches keyed only by extension may contain a different bitrate or a transcode.
        let name = match self.quality.transcode() {
            Some((_, rate)) => format!("{stem}.{rate}.{extension}"),
            None if matches!(extension.as_str(), "mp3" | "opus") => {
                format!("{stem}.raw.{extension}")
            }
            None => format!("{stem}.{extension}"),
        };
        self.cache_dir.join(name)
    }

    /// The song is whole on the player: synced to Internal Storage, or in the cache.
    pub fn is_cached(&self, song: &Song) -> bool {
        self.synced_file(song).is_some()
            || fs::metadata(self.cache_path(song)).is_ok_and(|m| m.is_file() && m.len() > 0)
    }

    /// The song's file when it was synced to the player (faster than any stream, and offline).
    pub fn synced_file(&self, song: &Song) -> Option<PathBuf> {
        crate::navidrome_sync::local_path(&song.id)
    }

    /// The Now Playing picture of the song, once it has been fetched.
    pub fn cover_path(&self, song: &Song) -> Option<PathBuf> {
        let path = self.cover_dest(song)?;
        path.is_file().then_some(path)
    }

    /// What a seek does now: free in a complete file; in a song still arriving it restarts
    /// the stream when the server transcodes it and is refused when it sends the original.
    pub fn seek_policy(&self, song: &Song) -> Seek {
        if self.is_cached(song) {
            Seek::Free
        } else if self.quality.transcode().is_some() {
            Seek::Restart
        } else {
            Seek::Refuse
        }
    }

    fn stream_options(&self, offset: Option<u32>) -> StreamOptions {
        let (format, max_bit_rate) = match self.quality.transcode() {
            Some((format, rate)) => (Some(format.to_owned()), Some(rate)),
            None => (Some("raw".to_owned()), None),
        };
        StreamOptions {
            format,
            max_bit_rate,
            time_offset: offset.filter(|_| self.quality.transcode().is_some()),
        }
    }

    /// Whether the song has to arrive whole before it plays: its container needs to seek.
    fn needs_whole(&self, song: &Song) -> bool {
        self.quality.transcode().is_none()
            && SEEKING_FORMATS
                .iter()
                .any(|f| song.suffix.eq_ignore_ascii_case(f))
    }

    /// Delete cache files until the cache fits its cap; never the songs playing or arriving.
    pub fn trim(&self) -> u64 {
        evict(&self.cache_dir, self.cap_bytes)
    }
}

// ------------------------------------------------------------------ the cache

static PROTECTED: Mutex<Option<HashMap<String, usize>>> = Mutex::new(None);

/// A song the cache must keep while this lives (it plays or arrives).
pub struct Protect(String);

impl Protect {
    pub(crate) fn new(id: &str) -> Protect {
        let stem = file_stem(id);
        if let Ok(mut map) = PROTECTED.lock() {
            *map.get_or_insert_with(HashMap::new)
                .entry(stem.clone())
                .or_insert(0) += 1;
        }
        Protect(stem)
    }
}

impl Drop for Protect {
    fn drop(&mut self) {
        if let Ok(mut map) = PROTECTED.lock() {
            if let Some(map) = map.as_mut() {
                if let Some(count) = map.get_mut(&self.0) {
                    *count -= 1;
                    if *count == 0 {
                        map.remove(&self.0);
                    }
                }
            }
        }
    }
}

fn protected(stem: &str) -> bool {
    PROTECTED
        .lock()
        .ok()
        .is_some_and(|map| map.as_ref().is_some_and(|m| m.contains_key(stem)))
}

/// The files of one song in the cache: audio, cover, leftovers.
struct Group {
    stem: String,
    files: Vec<PathBuf>,
    bytes: u64,
    newest: SystemTime,
}

fn groups(dir: &Path) -> Vec<Group> {
    let Ok(entries) = fs::read_dir(dir) else {
        return vec![];
    };
    let mut by_stem: HashMap<String, Group> = HashMap::new();
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let stem = stem_of(&name).to_owned();
        let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        let group = by_stem.entry(stem.clone()).or_insert_with(|| Group {
            stem,
            files: vec![],
            bytes: 0,
            newest: SystemTime::UNIX_EPOCH,
        });
        group.files.push(entry.path());
        group.bytes += meta.len();
        group.newest = group.newest.max(modified);
    }
    by_stem.into_values().collect()
}

/// Remove the least recently used songs until `dir` holds at most `cap` bytes. A song in
/// use is kept, even when the cache stays over its cap. Returns the bytes freed.
pub fn evict(dir: &Path, cap: u64) -> u64 {
    let mut all = groups(dir);
    let mut total: u64 = all.iter().map(|g| g.bytes).sum();
    all.sort_by_key(|g| g.newest);
    let mut freed = 0;
    for group in all {
        if total <= cap {
            break;
        }
        if protected(&group.stem) {
            continue;
        }
        let mut removed = 0;
        for file in &group.files {
            if fs::remove_file(file).is_ok() {
                removed = group.bytes;
            }
        }
        total = total.saturating_sub(removed);
        freed += removed;
    }
    freed
}

/// Delete every song that is not in use; the bytes freed.
pub fn clear(dir: &Path) -> u64 {
    evict(dir, 0)
}

/// Delete what an earlier run left half-written. Before anything is fetched.
pub fn sweep(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.ends_with(".part") || name.ends_with(".tmp") {
            let _ = fs::remove_file(entry.path());
        }
    }
}

pub(crate) fn touch(path: &Path) {
    if let Ok(file) = fs::File::open(path) {
        let _ = file.set_modified(SystemTime::now());
    }
}

// ----------------------------------------------------------------- download jobs

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    Running,
    Done,
    Failed(String),
}

/// One song being fetched.
struct Job {
    dest: PathBuf,
    phase: Mutex<Phase>,
    cancel: AtomicBool,
    bytes: AtomicU64,
    /// Streams and prefetches that need the job; it stops when the last lets go.
    users: AtomicUsize,
    /// A whole song that stays in the cache; a stream restarted at an offset does not.
    cacheable: bool,
    /// The previous writer has exited and its partial file has been cleared.
    ready: AtomicBool,
    /// The fetching thread has ended and left its files.
    exited: AtomicBool,
    _protect: Protect,
}

impl Job {
    fn writer_finished(self: &Arc<Self>) {
        self.exited.store(true, Ordering::Release);
        let mut jobs = JOBS.lock().unwrap_or_else(|e| e.into_inner());
        if self.users.load(Ordering::Acquire) == 0 {
            jobs.retain(|job| !Arc::ptr_eq(job, self));
        }
    }

    fn phase(&self) -> Phase {
        self.phase
            .lock()
            .map(|p| p.clone())
            .unwrap_or(Phase::Failed("lock".into()))
    }

    /// Set the end of a running job; a job that already ended keeps its word.
    fn finish(&self, phase: Phase) {
        if let Ok(mut slot) = self.phase.lock() {
            if *slot == Phase::Running {
                *slot = phase;
            }
        }
    }
}

static JOBS: Mutex<Vec<Arc<Job>>> = Mutex::new(Vec::new());
static OFFSETS: AtomicU64 = AtomicU64::new(0);

/// A hold on a job. Dropping the last one cancels a job that is still running.
pub struct Lease {
    job: Arc<Job>,
}

impl Drop for Lease {
    fn drop(&mut self) {
        // Serialize the last release with Attach joining a prefetch. A new
        // listener must never inherit a job that is about to be cancelled.
        let mut jobs = JOBS.lock().unwrap_or_else(|e| e.into_inner());
        if self.job.users.fetch_sub(1, Ordering::AcqRel) == 1 {
            if self.job.phase() == Phase::Running {
                self.job.cancel.store(true, Ordering::Relaxed);
                self.job.finish(Phase::Failed("cancelled".into()));
            }
            if !self.job.cacheable {
                let _ = fs::remove_file(&self.job.dest);
                let _ = fs::remove_file(part_of(&self.job.dest));
            }
            // A replacement must still see this writer until cleanup is done.
            if self.job.exited.load(Ordering::Acquire) {
                jobs.retain(|j| !Arc::ptr_eq(j, &self.job));
            }
        }
    }
}

impl Lease {
    pub(crate) fn phase(&self) -> Phase {
        self.job.phase()
    }
}

/// Whether a download is running: Wi-Fi has to stay on.
pub fn busy() -> bool {
    JOBS.lock()
        .ok()
        .is_some_and(|jobs| jobs.iter().any(|j| j.phase() == Phase::Running))
}

/// Wi-Fi is gone: every download that is still running ends, and the songs that stream
/// from them end with it. Whether any was running.
pub fn network_lost() -> bool {
    let jobs: Vec<Arc<Job>> = JOBS.lock().map(|j| j.clone()).unwrap_or_default();
    let mut any = false;
    for job in jobs {
        if job.phase() == Phase::Running {
            any = true;
            job.cancel.store(true, Ordering::Relaxed);
            job.finish(Phase::Failed(WIFI_LOST.into()));
        }
    }
    any
}

/// How a job fetches its file: write `dest` (as `<dest>.part`, renamed when whole), give the
/// bytes so far to the closure, stop early when the flag is set.
pub(crate) type Fetch =
    Arc<dyn Fn(&Path, &AtomicBool, &mut dyn FnMut(u64)) -> Result<(), Fetched> + Send + Sync>;

/// Why a fetch ended without the file.
pub(crate) enum Fetched {
    Cancelled,
    Failed(String),
}

/// One file to fetch into the cache.
pub(crate) struct Attach {
    /// What the cache calls the file (its stem and what keeps it from eviction).
    pub id: String,
    pub dest: PathBuf,
    /// A whole file that stays in the cache; a stream restarted at an offset does not.
    pub cacheable: bool,
    /// The fetch can resume where it stopped, so a drop is retried even after bytes arrived.
    pub resumable: bool,
    pub fetch: Fetch,
    pub cache_dir: PathBuf,
    pub cap_bytes: u64,
    pub thread: &'static str,
}

impl Attach {
    /// Join the download of the file, or start it.
    pub(crate) fn run(self) -> Lease {
        let Attach {
            id,
            dest,
            cacheable,
            resumable,
            fetch,
            cache_dir,
            cap_bytes,
            thread: name,
        } = self;
        let mut jobs = JOBS.lock().unwrap_or_else(|e| e.into_inner());
        let shared = jobs.iter().find(|j| {
            cacheable && j.cacheable && j.dest == dest && !matches!(j.phase(), Phase::Failed(_))
        });
        if let Some(job) = shared {
            job.users.fetch_add(1, Ordering::AcqRel);
            return Lease { job: job.clone() };
        }
        // An earlier job for the same file may still be removing its leftovers.
        let before: Vec<Arc<Job>> = jobs.iter().filter(|j| j.dest == dest).cloned().collect();
        let job = Arc::new(Job {
            dest,
            phase: Mutex::new(Phase::Running),
            cancel: AtomicBool::new(false),
            bytes: AtomicU64::new(0),
            users: AtomicUsize::new(1),
            cacheable,
            ready: AtomicBool::new(false),
            exited: AtomicBool::new(false),
            _protect: Protect::new(&id),
        });
        jobs.push(job.clone());
        drop(jobs);
        let worker = job.clone();
        let spawned = thread::Builder::new().name(name.into()).spawn(move || {
            let started = Instant::now();
            while before.iter().any(|j| !j.exited.load(Ordering::Acquire)) {
                if worker.cancel.load(Ordering::Relaxed)
                    || started.elapsed() >= Duration::from_secs(5)
                {
                    worker.finish(Phase::Failed("Previous download still closing".into()));
                    worker.writer_finished();
                    return;
                }
                thread::sleep(Duration::from_millis(10));
            }
            run_download(&worker, &fetch, resumable, &cache_dir, cap_bytes);
            worker.writer_finished();
        });
        if spawned.is_err() {
            job.finish(Phase::Failed("The download could not start".into()));
            job.writer_finished();
        }
        Lease { job }
    }
}

impl Setup {
    /// Join the download of the whole song, or start it. `offset`: seconds into the song a
    /// transcoded stream starts at; such a stream is not kept.
    fn attach(&self, song: &Song, offset: Option<u32>) -> Lease {
        let cacheable = offset.is_none();
        let dest = if cacheable {
            self.cache_path(song)
        } else {
            let n = OFFSETS.fetch_add(1, Ordering::Relaxed);
            self.cache_dir
                .join(format!("{}.at{n}.tmp", file_stem(&song.id)))
        };
        let client = self.client.clone();
        let url = client.stream_url(&song.id, &self.stream_options(offset));
        let fetch: Fetch = Arc::new(move |dest, cancel, progress| {
            match client.download_file(&url, dest, cancel, progress) {
                Ok(_) => Ok(()),
                Err(Error::Cancelled) => Err(Fetched::Cancelled),
                Err(error) => Err(Fetched::Failed(error.to_string())),
            }
        });
        Attach {
            id: song.id.clone(),
            dest,
            cacheable,
            resumable: self.quality.transcode().is_none(),
            fetch,
            cache_dir: self.cache_dir.clone(),
            cap_bytes: self.cap_bytes,
            thread: "navidrome-fetch",
        }
        .run()
    }
}

/// Fetch the file, once more after a drop. A resumable fetch continues where it stopped; a
/// transcoded stream can only start over, which a song already being heard cannot.
fn run_download(job: &Job, fetch: &Fetch, resumable: bool, dir: &Path, cap: u64) {
    let part = part_of(&job.dest);
    if job.cancel.load(Ordering::Relaxed) {
        return;
    }
    if let Some(parent) = job.dest.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::remove_file(&part);
    job.ready.store(true, Ordering::Release);
    let mut retried = false;
    loop {
        let result = fetch(&job.dest, &job.cancel, &mut |n| {
            job.bytes.store(n, Ordering::Relaxed)
        });
        match result {
            Ok(()) => {
                job.finish(Phase::Done);
                if job.cacheable {
                    evict(dir, cap);
                }
                return;
            }
            Err(Fetched::Cancelled) => break,
            Err(Fetched::Failed(why)) => {
                let seen = job.bytes.load(Ordering::Relaxed);
                if !retried && (resumable || seen == 0) && !job.cancel.load(Ordering::Relaxed) {
                    retried = true;
                    thread::sleep(Duration::from_secs(1));
                    continue;
                }
                job.finish(Phase::Failed(why));
                break;
            }
        }
    }
    job.finish(Phase::Failed("cancelled".into()));
    let _ = fs::remove_file(&part);
}

// -------------------------------------------------------------------- the pipe

/// A song arriving, as a pipe for `Decoder::open_stream`. Dropping it lets go of the
/// download (which stops when nothing else needs it).
pub struct Stream {
    /// Closed first on drop: a feeder blocked writing into a full pipe wakes up on EPIPE.
    read: Option<io::PipeReader>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    lease: Lease,
}

impl Stream {
    pub(crate) fn start(lease: Lease) -> io::Result<Stream> {
        let (read, write) = io::pipe()?;
        let stop = Arc::new(AtomicBool::new(false));
        let (job, flag) = (lease.job.clone(), stop.clone());
        let worker = thread::Builder::new()
            .name("navidrome-feed".into())
            .spawn(move || feed(&job, write, &flag))?;
        Ok(Stream {
            read: Some(read),
            stop,
            worker: Some(worker),
            lease,
        })
    }

    /// The read end for `Decoder::open_stream`.
    pub fn reader(&self) -> Option<BorrowedFd<'_>> {
        self.read.as_ref().map(|read| read.as_fd())
    }

    /// Why the download ended early, when it did.
    pub fn failure(&self) -> Option<String> {
        match self.lease.phase() {
            Phase::Failed(why) => Some(why),
            Phase::Running | Phase::Done => None,
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        drop(self.read.take());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Copy the song from its file, as far as it has arrived, into the pipe; end it when the
/// download is done and everything was copied, or has failed.
fn feed(job: &Job, mut pipe: io::PipeWriter, stop: &AtomicBool) {
    let part = part_of(&job.dest);
    let mut source: Option<fs::File> = None;
    let mut buffer = vec![0u8; 32 * 1024];
    // The download already writes a file. Use that file as the reserve rather
    // than allocating another buffer. This also covers Audiobookshelf pipes.
    let started = Instant::now();
    let mut priming = true;
    while !stop.load(Ordering::SeqCst) {
        // Opening the previous .part before unlink would leave this reader
        // attached to the wrong inode for the entire replacement stream.
        if !job.ready.load(Ordering::Acquire) {
            if matches!(job.phase(), Phase::Failed(_)) {
                return;
            }
            thread::sleep(FEED_POLL);
            continue;
        }
        if source.is_none() {
            source = fs::File::open(&part)
                .or_else(|_| fs::File::open(&job.dest))
                .ok();
        }
        // The phase before the read: what the job wrote before it said so is read below.
        let phase = job.phase();
        if priming && phase == Phase::Running && started.elapsed() < Duration::from_millis(600) {
            let ready = source
                .as_ref()
                .and_then(|f| f.metadata().ok())
                .is_some_and(|m| m.len() >= 64 * 1024);
            if !ready {
                thread::sleep(FEED_POLL);
                continue;
            }
        }
        priming = false;
        let read = match source.as_mut() {
            Some(file) => file.read(&mut buffer).unwrap_or(0),
            None => 0,
        };
        if read > 0 {
            if pipe.write_all(&buffer[..read]).is_err() {
                return;
            }
            continue;
        }
        match phase {
            Phase::Running => thread::sleep(FEED_POLL),
            Phase::Done | Phase::Failed(_) => return,
        }
    }
}

// --------------------------------------------------------------------- opening

/// A seekable byte source for range-backed streams.
pub trait SeekRead: std::io::Read + std::io::Seek + Send {}
impl<T: std::io::Read + std::io::Seek + Send> SeekRead for T {}

/// A song ready to decode.
pub enum Opened {
    /// A complete file: seekable, as any local song.
    File {
        path: PathBuf,
        keep: Protect,
        disposable: bool,
    },
    /// A song still arriving. `base_ms`: where in the song it starts (a transcoded stream
    /// restarted at a seek); the decoder's own positions count from there.
    Pipe { stream: Stream, base_ms: u64 },
    /// A seekable HTTP range-backed stream (for large files / mid-file resume without
    /// downloading the whole file first).
    Seekable {
        hint: String,
        reader: Box<dyn SeekRead>,
        keep: Protect,
    },
}

/// Why a song would not open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenError(pub String);

impl std::fmt::Display for OpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Wait for the whole file, then open it as a file.
pub(crate) fn whole(
    path: PathBuf,
    lease: &Lease,
    keep: Protect,
    cancelled: &dyn Fn() -> bool,
) -> Result<Opened, OpenError> {
    loop {
        match lease.phase() {
            Phase::Done => {
                return Ok(Opened::File {
                    path,
                    keep,
                    disposable: true,
                })
            }
            Phase::Failed(why) => return Err(OpenError(why)),
            Phase::Running => {}
        }
        if cancelled() {
            return Err(OpenError("cancelled".into()));
        }
        thread::sleep(WAIT_POLL);
    }
}

/// Wait for Wi-Fi that is on its way back; refuse a start while it is off.
pub(crate) fn await_network(cancelled: &dyn Fn() -> bool) -> Result<(), OpenError> {
    let mut waited = Duration::ZERO;
    loop {
        match network() {
            Network::Online => return Ok(()),
            Network::Offline => return Err(OpenError(WIFI_NEEDED.into())),
            Network::Recovering if waited >= RECOVERY_WAIT => {
                return Err(OpenError(WIFI_NEEDED.into()))
            }
            Network::Recovering => {}
        }
        if cancelled() {
            return Err(OpenError("cancelled".into()));
        }
        thread::sleep(WAIT_POLL);
        waited += WAIT_POLL;
    }
}

impl Setup {
    /// Open `song` to play from `position_ms`. `cancelled` says the start was replaced.
    pub fn open(
        &self,
        song: &Song,
        position_ms: u64,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Opened, OpenError> {
        let keep = Protect::new(&song.id);
        if let Some(path) = self.synced_file(song) {
            return Ok(Opened::File {
                path,
                keep,
                disposable: false,
            });
        }
        if self.is_cached(song) {
            let path = self.cache_path(song);
            touch(&path);
            return Ok(Opened::File {
                path,
                keep,
                disposable: true,
            });
        }
        await_network(cancelled)?;
        self.fetch_cover(song);
        let seconds = u32::try_from(position_ms / 1000).unwrap_or(u32::MAX);
        // When the target format matches the source, Navidrome may send the original
        // and silently ignore timeOffset. Seek locally once that file is complete.
        let converts = self.quality.transcode().is_some_and(|(format, _)| {
            !song.suffix.is_empty() && !format.eq_ignore_ascii_case(&song.suffix)
        });
        if position_ms >= 1000 && converts {
            let lease = self.attach(song, Some(seconds));
            let stream = Stream::start(lease).map_err(|e| OpenError(e.to_string()))?;
            return Ok(Opened::Pipe {
                stream,
                base_ms: u64::from(seconds) * 1000,
            });
        }
        let lease = self.attach(song, None);
        if position_ms > 0 || self.needs_whole(song) {
            return whole(self.cache_path(song), &lease, keep, cancelled);
        }
        let stream = Stream::start(lease).map_err(|e| OpenError(e.to_string()))?;
        Ok(Opened::Pipe { stream, base_ms: 0 })
    }

    fn cover_dest(&self, song: &Song) -> Option<PathBuf> {
        let art = song.cover_art.as_deref()?;
        let hash = crate::lastfm::hex(&crate::lastfm::md5(art.as_bytes()));
        Some(
            self.cache_dir
                .join(format!("{}.{hash}.cover", file_stem(&song.id))),
        )
    }

    /// Fetch the cover for Now Playing in the background; the song's own tags are used when
    /// it has no picture here.
    fn fetch_cover(&self, song: &Song) {
        let (Some(id), Some(dest)) = (&song.cover_art, self.cover_dest(song)) else {
            return;
        };
        if dest.exists() || part_of(&dest).exists() {
            return;
        }
        let client = self.client.clone();
        let url = client.cover_art_url(id, Some(COVER_SIZE));
        let _ = thread::Builder::new()
            .name("navidrome-cover".into())
            .spawn(move || {
                let stop = AtomicBool::new(false);
                let _ = client.download_file(&url, &dest, &stop, &mut |_| {});
            });
    }

    /// Start filling the cache with a song that plays soon. `None` when it is there already
    /// or the network is not. Dropping the handle cancels the fetch (when no stream needs it).
    pub fn prefetch(&self, song: &Song) -> Option<Prefetch> {
        if self.is_cached(song) || network() != Network::Online {
            return None;
        }
        self.fetch_cover(song);
        Some(Prefetch {
            id: song.id.clone(),
            lease: self.attach(song, None),
        })
    }
}

/// A song being fetched ahead of its turn.
pub struct Prefetch {
    id: String,
    lease: Lease,
}

impl Prefetch {
    pub(crate) fn new(id: String, lease: Lease) -> Prefetch {
        Prefetch { id, lease }
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    /// The fetch ended, with or without success; no use keeping the handle.
    pub fn finished(&self) -> bool {
        self.lease.phase() != Phase::Running
    }
}

/// The jobs, the protected files and the network state are the process's: the tests of every
/// stream module that use them take turns.
#[cfg(test)]
pub(crate) static TEST_TURN: Mutex<()> = Mutex::new(());

#[cfg(test)]
mod tests;
