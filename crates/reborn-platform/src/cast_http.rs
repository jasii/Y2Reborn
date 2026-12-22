//! The little web server that gives a Chromecast the local songs.
//!
//! A receiver fetches the song itself, so a file on the player needs an address on the Wi-Fi.
//! The server listens on the Wi-Fi address with a port the system picks, only while a
//! Chromecast is the target, and serves nothing but the songs it was told about (the one
//! playing and the one after it) under `/<token>/<entry>.<extension>`. The token is 128 random
//! bits made when the server starts, so the address cannot be guessed from the network. Every
//! other request, other method or path gets a 404.
//!
//! A Navidrome song (and its cover) is not given to the receiver as the server's address, which
//! carries the account's sign-in: the receiver gets an address of this server too, and the
//! bytes are fetched here with curl and passed on (whole, without `Content-Length`, no ranges).
//! A transcoded one can start part of the way in: `?t=<seconds>` on its address asks the server
//! for the stream from there (Subsonic `timeOffset`), which is how a seek works on a source
//! that has no ranges.
//!
//! GET and HEAD, one `Range` (206, or 416 when it lies outside the file), `Content-Type` from
//! the extension, `Content-Length`, `Accept-Ranges`. One request per connection. At most
//! [`MAX_CONNECTIONS`] are served at once; a fifth is told to come back (503).
use crate::cast_formats::Playable;
use crate::subsonic::Client;
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Connections served at the same time.
pub const MAX_CONNECTIONS: usize = 4;

/// The request head may be no longer than this.
const MAX_HEAD: usize = 8192;

/// How long a whole request head may take to arrive, and a response to be taken.
const HEAD_DEADLINE: Duration = Duration::from_secs(10);
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a connection turned away (503) may take, and how many may be at it at once.
const BUSY_DEADLINE: Duration = Duration::from_secs(1);
const MAX_TURNED_AWAY: usize = 8;

/// The query parameter of a served address that starts a Navidrome stream this many seconds in.
pub const OFFSET_PARAM: &str = "t";

/// A cover is served under its song's entry with this bit set.
pub const COVER: u64 = 1 << 63;

/// What a cover is served as: the server resizes to JPEG.
pub const COVER_PLAYABLE: Playable = Playable {
    content_type: "image/jpeg",
    extension: "jpg",
};

/// The size of one piece of a file sent.
const CHUNK: usize = 64 * 1024;

/// Open a bounded, generated representation at a byte offset on the serving thread.
pub type OpenRange = Arc<dyn Fn(u64, u64) -> io::Result<Box<dyn Read>> + Send + Sync>;

/// Where the bytes of a served song come from.
#[derive(Clone)]
pub enum Source {
    Cover(Arc<dyn Fn() -> Option<Arc<[u8]>> + Send + Sync>),
    /// A file of the player.
    File(PathBuf),
    /// Keep a cache entry alive until the receiver and any in-flight GETs release it.
    Cached {
        path: PathBuf,
        keep: Arc<crate::navidrome_stream::Protect>,
    },
    /// Decoded locally on each GET. HEAD and invalid ranges never open a decoder.
    Generated {
        len: u64,
        open: OpenRange,
    },
    /// A Navidrome address, fetched here: it carries the sign-in and never leaves the player.
    Stream {
        client: Box<Client>,
        url: String,
    },
    /// Live, account-bound PCM. Only the selected receiver may attach.
    Spotify(std::net::IpAddr, crate::spotify::Relay),
    /// A live station whose credentials must stay on this player.
    Station(Box<crate::subwave::Saved>),
    /// An Audiobookshelf stream path, fetched here with the server's bearer token.
    AbsStream {
        client: Box<crate::audiobookshelf::Client>,
        address: String,
    },
}

impl std::fmt::Debug for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Source::Cover(_) => f.write_str("Cover"),
            Source::Generated { len, .. } => f.debug_tuple("Generated").field(len).finish(),
            Source::File(path) | Source::Cached { path, .. } => {
                f.debug_tuple("File").field(path).finish()
            }
            Source::Stream { .. }
            | Source::AbsStream { .. }
            | Source::Station(_)
            | Source::Spotify(..) => f.write_str("Stream(<redacted>)"),
        }
    }
}

/// A song the server gives out.
#[derive(Debug, Clone)]
pub struct Served {
    pub source: Source,
    pub playable: Playable,
}

impl Served {
    /// Decode and encode on the HTTP thread, once per queued cover.
    pub fn cover(
        side: usize,
        pixels: impl Fn() -> Option<Vec<u8>> + Send + Sync + 'static,
    ) -> Self {
        let cache = std::sync::OnceLock::new();
        Self {
            playable: Playable {
                content_type: "image/png",
                extension: "png",
            },
            source: Source::Cover(Arc::new(move || {
                cache
                    .get_or_init(|| {
                        let rgba = pixels()?;
                        if side == 0 || side > 1024 || rgba.len() != 4 * side * side {
                            return None;
                        }
                        crate::raop::png(&rgba, side).ok().map(Arc::<[u8]>::from)
                    })
                    .clone()
            })),
        }
    }

    pub fn file(path: PathBuf, playable: Playable) -> Served {
        Served {
            source: Source::File(path),
            playable,
        }
    }

    pub fn cached(path: PathBuf, id: &str, playable: Playable) -> Option<Served> {
        let keep = Arc::new(crate::navidrome_stream::Protect::new(id));
        if !std::fs::metadata(&path).is_ok_and(|meta| meta.is_file() && meta.len() > 0) {
            return None;
        }
        crate::navidrome_stream::touch(&path);
        Some(Served {
            source: Source::Cached { path, keep },
            playable,
        })
    }

    pub fn stream(client: Client, url: String, playable: Playable) -> Served {
        Served {
            source: Source::Stream {
                client: Box::new(client),
                url,
            },
            playable,
        }
    }

    pub fn abs_stream(
        client: crate::audiobookshelf::Client,
        address: String,
        playable: Playable,
    ) -> Served {
        Served {
            source: Source::AbsStream {
                client: Box::new(client),
                address,
            },
            playable,
        }
    }

    /// Whether the song is a server stream (a file has byte ranges of its own).
    pub fn is_stream(&self) -> bool {
        matches!(
            self.source,
            Source::Stream { .. }
                | Source::AbsStream { .. }
                | Source::Station(_)
                | Source::Spotify(..)
        )
    }

    /// Whether the song can be started part of the way in with `?t=`: a Navidrome stream the
    /// server transcodes (`timeOffset` is for transcoded streams only).
    pub fn offset_seekable(&self) -> bool {
        match &self.source {
            Source::File(_)
            | Source::Cached { .. }
            | Source::Cover(_)
            | Source::Generated { .. }
            | Source::AbsStream { .. }
            | Source::Station(_)
            | Source::Spotify(..) => false,
            Source::Stream { url, .. } => transcoded(url),
        }
    }

    /// Whether the stream supports HTTP `Range` seeking by the Chromecast receiver.
    pub fn range_seekable(&self) -> bool {
        match &self.source {
            Source::File(_)
            | Source::Cached { .. }
            | Source::Cover(_)
            | Source::Generated { .. }
            | Source::AbsStream { .. } => true,
            Source::Station(_) | Source::Spotify(..) => false,
            Source::Stream { url, .. } => !transcoded(url),
        }
    }
}

/// Whether the stream address asks for a format other than the original.
fn transcoded(url: &str) -> bool {
    let query = url.split_once('?').map_or("", |(_, query)| query);
    query
        .split('&')
        .find_map(|pair| pair.strip_prefix("format="))
        .is_some_and(|format| !format.is_empty() && format != "raw")
}

/// `url` asking the server to start `seconds` in.
fn with_time_offset(url: &str, seconds: u32) -> String {
    let separator = if url.contains('?') { '&' } else { '?' };
    format!("{url}{separator}timeOffset={seconds}")
}

struct Link {
    id: String,
    value: std::sync::OnceLock<Option<crate::subsonic::cast_share::Share>>,
}

struct Resource {
    delivered: std::sync::atomic::AtomicU32,
    link: Option<Link>,
    song: Served,
    len: std::sync::OnceLock<u64>,
}
type Files = Arc<Mutex<HashMap<u64, Arc<Resource>>>>;

/// A running server. Dropping it stops it.
pub struct Server {
    address: SocketAddr,
    token: String,
    files: Files,
    live: Arc<std::sync::atomic::AtomicBool>,
    stop: UnixStream,
    accept: Option<JoinHandle<()>>,
}

impl Server {
    /// Activity on a Y2-hosted live stream. Zero until the first payload write.
    pub fn live_writes(&self, entry: u64) -> Option<u32> {
        let files = self.files.lock().ok()?;
        let resource = files.get(&entry)?;
        matches!(
            resource.song.source,
            Source::Station(_) | Source::Spotify(..)
        )
        .then(|| {
            resource
                .delivered
                .load(std::sync::atomic::Ordering::Relaxed)
        })
    }

    /// Listen on `host` (the Wi-Fi address) and a port the system picks.
    pub fn start(host: Ipv4Addr) -> io::Result<Server> {
        Self::listen(host, crate::share::random_hex(16)?, Arc::default())
    }

    /// Reopen on a changed Wi-Fi address, keeping the same protected paths and sources.
    /// Bind first so a failure leaves the old listener intact.
    pub fn rebind(&mut self, host: Ipv4Addr) -> io::Result<()> {
        if self.address.ip() != host {
            *self = Self::listen(host, self.token.clone(), Arc::clone(&self.files))?;
        }
        Ok(())
    }

    fn listen(host: Ipv4Addr, token: String, files: Files) -> io::Result<Server> {
        let listener = TcpListener::bind((host, 0))?;
        listener.set_nonblocking(true)?;
        let address = listener.local_addr()?;
        let (stop, wake) = UnixStream::pair()?;
        wake.set_nonblocking(true)?;
        let live = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let shared = Shared {
            live: live.clone(),
            token: token.clone(),
            files: Arc::clone(&files),
            active: Arc::new(AtomicUsize::new(0)),
            turned_away: Arc::new(AtomicUsize::new(0)),
        };
        let accept = std::thread::Builder::new()
            .name("cast-http".into())
            .spawn(move || accept_loop(&listener, &shared, &wake))?;
        Ok(Server {
            live,
            address,
            token,
            files,
            stop,
            accept: Some(accept),
        })
    }

    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// The address the receiver fetches the song of queue entry `entry` at.
    pub fn url(&self, entry: u64, playable: &Playable) -> String {
        format!(
            "http://{}/{}/{}.{}",
            self.address, self.token, entry, playable.extension
        )
    }

    /// Give out `song` as the queue entry `entry`.
    pub fn add(&self, entry: u64, song: Served) {
        self.add_song(entry, song, None);
    }

    /// Resolve a public link lazily on the HTTP worker, only if requested.
    pub fn add_song(&self, entry: u64, song: Served, share_id: Option<&str>) {
        let link = share_id.map(|id| Link {
            id: id.into(),
            value: Default::default(),
        });
        if let Ok(mut files) = self.files.lock() {
            if let Some(old) = files.get(&entry) {
                if let (
                    Some(a),
                    Some(b),
                    Source::Stream { url: x, .. },
                    Source::Stream { url: y, .. },
                ) = (&old.link, &link, &old.song.source, &song.source)
                {
                    if a.id == b.id && x == y {
                        return;
                    }
                }
            }
            files.insert(
                entry,
                Arc::new(Resource {
                    delivered: Default::default(),
                    link,
                    song,
                    len: Default::default(),
                }),
            );
        }
    }

    pub fn clear_links(&self) {
        if let Ok(mut files) = self.files.lock() {
            files.retain(|_, r| r.link.is_none());
        }
    }

    /// None until the first receiver request. False means local relay fallback.
    pub fn link_result(&self, entry: u64) -> Option<bool> {
        let files = self.files.lock().ok()?;
        Some(files.get(&entry)?.link.as_ref()?.value.get()?.is_some())
    }

    /// Whether the song of `entry` is a server stream (not a file of the player).
    pub fn is_stream(&self, entry: u64) -> bool {
        self.files
            .lock()
            .ok()
            .and_then(|files| files.get(&entry).map(|r| r.song.is_stream()))
            .unwrap_or(false)
    }

    /// Whether the song of `entry` can be started part of the way in (see
    /// [`Served::offset_seekable`]).
    pub fn offset_seekable(&self, entry: u64) -> bool {
        self.files
            .lock()
            .ok()
            .and_then(|files| files.get(&entry).map(|r| r.song.offset_seekable()))
            .unwrap_or(false)
    }

    /// Whether `entry` supports HTTP `Range` seeking by the Chromecast receiver.
    pub fn range_seekable(&self, entry: u64) -> bool {
        self.files
            .lock()
            .ok()
            .and_then(|files| files.get(&entry).map(|r| r.song.range_seekable()))
            .unwrap_or(false)
    }

    /// Keep only the entries in `keep`: the song playing and the one after it.
    pub fn retain(&self, keep: &[u64]) {
        if let Ok(mut files) = self.files.lock() {
            files.retain(|entry, _| keep.contains(&(entry & !COVER)));
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.live.store(false, Ordering::Release);
        let _ = self.stop.shutdown(std::net::Shutdown::Write);
        if let Some(accept) = self.accept.take() {
            let _ = accept.join();
        }
    }
}

#[derive(Clone)]
struct Shared {
    live: Arc<std::sync::atomic::AtomicBool>,
    token: String,
    files: Files,
    active: Arc<AtomicUsize>,
    turned_away: Arc<AtomicUsize>,
}

/// Counts a connection in and out.
struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

// Sleep through long transfers. Closing the control socket wakes even an
// idle listener immediately on disconnect or a Wi-Fi address change.
fn accept_loop(listener: &TcpListener, shared: &Shared, mut wake: &UnixStream) {
    loop {
        let fds = [listener.as_fd(), wake.as_fd()];
        match crate::native::wait_readable(fds.into_iter(), Duration::MAX) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(_) => return,
        }
        use io::ErrorKind::{Interrupted, WouldBlock};
        match wake.read(&mut [0]) {
            Err(e) if matches!(e.kind(), WouldBlock | Interrupted) => {
                // No shutdown signal. Check the listening socket.
            }
            _ => return,
        }
        match listener.accept() {
            Ok((stream, _)) => connection(stream, shared),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                ) => {}
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}

/// Hand a connection to its own thread, or turn it away when four are busy. The accept loop
/// never waits for either.
fn connection(stream: TcpStream, shared: &Shared) {
    let _ = stream.set_nonblocking(false);
    if shared.active.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
        shared.active.fetch_sub(1, Ordering::SeqCst);
        turn_away(stream, shared);
        return;
    }
    let slot = Slot(Arc::clone(&shared.active));
    let shared = shared.clone();
    // A thread that cannot start drops its closure, and the slot with it.
    let _ = std::thread::Builder::new()
        .name("cast-http-conn".into())
        .spawn(move || {
            let _slot = slot;
            let _ = serve(stream, &shared);
        });
}

/// Say 503 from a short-lived thread of its own; past [`MAX_TURNED_AWAY`] at once the
/// connection is just closed.
fn turn_away(mut stream: TcpStream, shared: &Shared) {
    if shared.turned_away.fetch_add(1, Ordering::SeqCst) >= MAX_TURNED_AWAY {
        shared.turned_away.fetch_sub(1, Ordering::SeqCst);
        return;
    }
    let slot = Slot(Arc::clone(&shared.turned_away));
    let _ = std::thread::Builder::new()
        .name("cast-http-busy".into())
        .spawn(move || {
            let _slot = slot;
            let deadline = Instant::now() + BUSY_DEADLINE;
            let _ = stream.set_write_timeout(Some(BUSY_DEADLINE));
            let _ = write_head(
                &mut stream,
                "503 Service Unavailable",
                &[("Retry-After", "1")],
            );
            // Read what the client sent before closing, or the close resets the connection
            // and the answer is lost.
            let _ = stream.shutdown(std::net::Shutdown::Write);
            let _ = read_head(&mut stream, deadline);
        });
}

/// What was asked, after parsing.
#[derive(Debug, PartialEq, Eq)]
struct Request {
    options: bool,
    head_only: bool,
    entry: u64,
    extension: String,
    token: String,
    range: Option<String>,
    /// Seconds into the stream, from `?t=`.
    offset: Option<u32>,
}

/// Read the head of the request, up to the blank line, all of it before `deadline`.
fn read_head(stream: &mut TcpStream, deadline: Instant) -> io::Result<String> {
    let mut data = Vec::with_capacity(512);
    let mut byte = [0u8; 1];
    while data.len() < MAX_HEAD && !data.ends_with(b"\r\n\r\n") {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "head too slow"));
        }
        stream.set_read_timeout(Some(left))?;
        match stream.read(&mut byte) {
            Ok(0) => break,
            Ok(_) => data.extend_from_slice(&byte),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    if !data.ends_with(b"\r\n\r\n") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "no complete head",
        ));
    }
    String::from_utf8(data).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "not text"))
}

/// The request in `head`, or `None` for anything the server does not answer.
fn parse(head: &str) -> Option<Request> {
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let method = first.next()?;
    let target = first.next()?;
    let version = first.next()?;
    if first.next().is_some() || !version.starts_with("HTTP/1.") {
        return None;
    }
    let head_only = match method {
        "GET" => false,
        "HEAD" | "OPTIONS" => true,
        _ => return None,
    };
    let path = target.split(['?', '#']).next()?;
    let offset = target
        .split_once('?')
        .map(|(_, query)| query.split('#').next().unwrap_or(""))
        .and_then(|query| {
            query
                .split('&')
                .find_map(|pair| pair.strip_prefix(OFFSET_PARAM)?.strip_prefix('='))
        })
        .and_then(|seconds| seconds.parse::<u32>().ok());
    let mut parts = path.strip_prefix('/')?.split('/');
    let (token, name) = (parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    let (entry, extension) = name.split_once('.')?;
    let range = lines
        .filter_map(|line| line.split_once(':'))
        .find(|(key, _)| key.trim().eq_ignore_ascii_case("range"))
        .map(|(_, value)| value.trim().to_owned());
    Some(Request {
        options: method == "OPTIONS",
        head_only,
        entry: entry.parse().ok()?,
        extension: extension.to_owned(),
        token: token.to_owned(),
        range,
        offset,
    })
}

/// Which bytes of a file the `Range` header asks for.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Span {
    /// The whole file (no header, or one that is not a single byte range).
    Whole,
    /// `start..=end`, inside the file.
    Part { start: u64, end: u64 },
    /// Outside the file: 416.
    Unsatisfiable,
}

/// The first and last byte asked for, or `None` when it lies outside a file of `len` bytes.
type Bounds = Option<(u64, u64)>;

pub(crate) fn span(header: Option<&str>, len: u64) -> Span {
    let Some(spec) = header.and_then(|h| h.strip_prefix("bytes=")) else {
        return Span::Whole;
    };
    // Several ranges are answered with the whole file, which the standard allows.
    let Some((first, last)) = spec.trim().split_once('-').filter(|_| !spec.contains(',')) else {
        return Span::Whole;
    };
    let (first, last) = (first.trim(), last.trim());
    let bounds: Option<Bounds> = match (first.is_empty(), last.is_empty()) {
        // The last N bytes.
        (true, false) => last
            .parse::<u64>()
            .ok()
            .map(|n| (n > 0 && len > 0).then(|| (len.saturating_sub(n), len - 1))),
        (false, true) => first
            .parse::<u64>()
            .ok()
            .map(|start| (start < len).then(|| (start, len - 1))),
        (false, false) => match (first.parse::<u64>(), last.parse::<u64>()) {
            (Ok(start), Ok(end)) if start <= end => {
                Some((start < len).then(|| (start, end.min(len - 1))))
            }
            _ => None,
        },
        (true, true) => None,
    };
    match bounds {
        None => Span::Whole,
        Some(None) => Span::Unsatisfiable,
        Some(Some((start, end))) => Span::Part { start, end },
    }
}

fn write_head(stream: &mut TcpStream, status: &str, headers: &[(&str, &str)]) -> io::Result<()> {
    let mut head = format!("HTTP/1.1 {status}\r\nConnection: close\r\n");
    for (key, value) in headers {
        head.push_str(&format!("{key}: {value}\r\n"));
    }
    head.push_str("Access-Control-Allow-Origin: *\r\nContent-Length: 0\r\n\r\n");
    stream.write_all(head.as_bytes())
}

fn not_found(stream: &mut TcpStream) -> io::Result<()> {
    write_head(stream, "404 Not Found", &[])
}

fn serve(mut stream: TcpStream, shared: &Shared) -> io::Result<()> {
    stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
    let Ok(head) = read_head(&mut stream, Instant::now() + HEAD_DEADLINE) else {
        return not_found(&mut stream);
    };
    let Some(request) = parse(&head) else {
        return not_found(&mut stream);
    };
    let song = shared
        .files
        .lock()
        .ok()
        .and_then(|files| files.get(&request.entry).cloned());
    let found = song.filter(|song| {
        request.token == shared.token && song.song.playable.extension == request.extension
    });
    let Some(resource) = found else {
        return not_found(&mut stream);
    };
    if request.options {
        return write_head(
            &mut stream,
            "204 No Content",
            &[
                ("Access-Control-Allow-Methods", "GET, HEAD, OPTIONS"),
                ("Access-Control-Allow-Headers", "Range, Content-Type"),
            ],
        );
    }
    let song = &resource.song;
    match &song.source {
        Source::Cover(load) => {
            let Some(data) = load() else {
                return not_found(&mut stream);
            };
            serve_sized(
                stream,
                &request,
                data.len() as u64,
                song.playable.content_type,
                |start, _| {
                    let mut cursor = io::Cursor::new(data);
                    cursor.set_position(start);
                    Ok(cursor)
                },
            )
        }
        Source::Generated { len, open } => serve_sized(
            stream,
            &request,
            *len,
            song.playable.content_type,
            |start, count| open(start, count),
        ),
        Source::File(path) | Source::Cached { path, .. } => {
            serve_file(stream, &request, path, song.playable.content_type)
        }
        Source::Stream { client, url } => {
            if !transcoded(url) {
                if let Some(link) = &resource.link {
                    if let Some(share) = link.value.get_or_init(|| {
                        crate::subsonic::cast_share::Share::create(client, &link.id)
                    }) {
                        return write_head(
                            &mut stream,
                            "302 Found",
                            &[("Location", &share.url), ("Cache-Control", "no-store")],
                        );
                    }
                }
                return serve_range_stream(
                    stream,
                    &request,
                    song.playable.content_type,
                    &resource.len,
                    |start, end| client.fetch_range(url, start, end).ok().flatten(),
                    |range| client.open_cast_stream(url, range).ok(),
                );
            }
            let url = match request.offset {
                Some(seconds) if seconds > 0 => with_time_offset(url, seconds),
                _ => url.clone(),
            };
            serve_stream(
                stream,
                &request,
                || client.open_stream(&url).ok(),
                song.playable.content_type,
                None,
            )
        }
        Source::Spotify(peer, relay) => {
            serve_spotify(stream, &request, shared, &resource, *peer, relay)
        }
        Source::Station(station) => serve_stream(
            stream,
            &request,
            || station.open_relay().ok(),
            song.playable.content_type,
            Some(&resource),
        ),
        Source::AbsStream { client, address } => serve_range_stream(
            stream,
            &request,
            song.playable.content_type,
            &resource.len,
            |start, end| client.fetch_range(address, start, end).ok().flatten(),
            |range| client.open_cast_stream(address, range).ok(),
        ),
    }
}

fn serve_range_stream(
    mut stream: TcpStream,
    request: &Request,
    content_type: &str,
    cached: &std::sync::OnceLock<u64>,
    fetch_range: impl Fn(u64, u64) -> Option<(Vec<u8>, u64)>,
    open: impl FnOnce(Option<(u64, u64)>) -> Option<Child>,
) -> io::Result<()> {
    let len = if let Some(len) = cached.get() {
        *len
    } else if let Ok((_, len)) = range_chunk(&fetch_range, 0, 0, None) {
        *cached.get_or_init(|| len)
    } else if matches!(request.range.as_deref(), None | Some("bytes=0-")) {
        return serve_stream(stream, request, || open(None), content_type, None);
    } else {
        return unavailable(&mut stream);
    };
    let (status, start, count, range) = match span(request.range.as_deref(), len) {
        Span::Whole => ("200 OK", 0, len, None),
        Span::Part { start, end } => (
            "206 Partial Content",
            start,
            end - start + 1,
            Some(format!("bytes {start}-{end}/{len}")),
        ),
        Span::Unsatisfiable => {
            let value = format!("bytes */{len}");
            return write_head(
                &mut stream,
                "416 Range Not Satisfiable",
                &[("Content-Range", &value)],
            );
        }
    };
    let mut head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {count}\r\n\
         Accept-Ranges: bytes\r\nConnection: close\r\nAccess-Control-Allow-Origin: *\r\n\
         Access-Control-Expose-Headers: Content-Length, Content-Range, Accept-Ranges\r\n"
    );
    if let Some(range) = range {
        head.push_str(&format!("Content-Range: {range}\r\n"));
    }
    head.push_str("\r\n");
    if request.head_only || count == 0 {
        return stream.write_all(head.as_bytes());
    }
    let mut pos = start;
    let end = start + count - 1;
    // Use one upstream connection for a long read. If it stops, resume at
    // the first missing byte with the bounded range retries below.
    if count > RANGE_CHUNK {
        if let Some(child) = open(Some((start, end))) {
            let mut fetch = Fetch(child);
            if let Some(body) = fetch.0.stdout.take() {
                pos += forward_range(&mut stream, body, &head, start, end, len)?;
            }
        }
    }
    while pos <= end {
        let chunk_end = pos.saturating_add(RANGE_CHUNK - 1).min(end);
        let result = range_chunk(&fetch_range, pos, chunk_end, Some(len));
        if pos == start {
            if result.is_err() {
                return unavailable(&mut stream);
            }
            stream.write_all(head.as_bytes())?;
        }
        let (bytes, _) = result?;
        stream.write_all(&bytes)?;
        pos += bytes.len() as u64;
    }
    Ok(())
}

const RANGE_CHUNK: u64 = 512 * 1024;

/// Accept only the exact range and length established by the probe. Never
/// forward upstream headers. Count only bytes written to the receiver.
fn forward_range(
    out: &mut impl Write,
    input: impl Read,
    head: &str,
    start: u64,
    end: u64,
    len: u64,
) -> io::Result<u64> {
    use std::io::{BufRead, BufReader};
    let mut reader = BufReader::with_capacity(CHUNK, input);
    let mut headers = Vec::new();
    let mut limited = reader.by_ref().take(32 * 1024);
    while !headers.ends_with(b"\r\n\r\n") {
        if limited.read_until(b'\n', &mut headers).unwrap_or(0) == 0 {
            return Ok(0);
        }
    }
    let text = String::from_utf8_lossy(&headers);
    let mut lines = text.lines();
    if lines
        .next()
        .and_then(|line| line.split_ascii_whitespace().nth(1))
        != Some("206")
    {
        return Ok(0);
    }
    let expected = format!("bytes {start}-{end}/{len}");
    let mut ranges = lines.filter_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("Content-Range")
            .then_some(value.trim())
    });
    if !ranges
        .next()
        .is_some_and(|v| v.eq_ignore_ascii_case(&expected))
        || ranges.next().is_some()
    {
        return Ok(0);
    }
    let mut sent = 0;
    let count = end - start + 1;
    while sent < count {
        let Ok(bytes) = reader.fill_buf() else { break };
        if bytes.is_empty() {
            break;
        }
        let n = (count - sent).min(bytes.len() as u64) as usize;
        if sent == 0 {
            out.write_all(head.as_bytes())?;
        }
        out.write_all(&bytes[..n])?;
        reader.consume(n);
        sent += n as u64;
    }
    Ok(sent)
}

fn unavailable(stream: &mut TcpStream) -> io::Result<()> {
    write_head(stream, "503 Service Unavailable", &[("Retry-After", "1")])
}

fn range_chunk(
    fetch: &impl Fn(u64, u64) -> Option<(Vec<u8>, u64)>,
    start: u64,
    end: u64,
    expected: Option<u64>,
) -> io::Result<(Vec<u8>, u64)> {
    let began = Instant::now();
    for delay in [0, 100, 250] {
        if began.elapsed() > Duration::from_secs(4) {
            break;
        }
        std::thread::sleep(Duration::from_millis(delay));
        if let Some((data, len)) = fetch(start, end) {
            if expected.is_some_and(|old| old != len) {
                return Err(io::ErrorKind::InvalidData.into());
            }
            if end < len && data.len() as u64 == end - start + 1 {
                return Ok((data, len));
            }
        }
    }
    Err(io::ErrorKind::UnexpectedEof.into())
}

/// A file of the player, with ranges.
fn serve_file(
    mut stream: TcpStream,
    request: &Request,
    path: &Path,
    content_type: &str,
) -> io::Result<()> {
    let Ok(mut file) = File::open(path) else {
        return not_found(&mut stream);
    };
    let len = file.metadata()?.len();
    serve_sized(stream, request, len, content_type, |start, _| {
        file.seek(SeekFrom::Start(start))?;
        Ok(file)
    })
}

fn serve_sized<R: Read>(
    mut stream: TcpStream,
    request: &Request,
    len: u64,
    content_type: &str,
    open: impl FnOnce(u64, u64) -> io::Result<R>,
) -> io::Result<()> {
    let (status, start, count, range) = match span(request.range.as_deref(), len) {
        Span::Whole => ("200 OK", 0, len, None),
        Span::Part { start, end } => (
            "206 Partial Content",
            start,
            end - start + 1,
            Some(format!("bytes {start}-{end}/{len}")),
        ),
        Span::Unsatisfiable => {
            let value = format!("bytes */{len}");
            return write_head(
                &mut stream,
                "416 Range Not Satisfiable",
                &[("Content-Range", &value)],
            );
        }
    };
    let mut head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {count}\r\n\
         Accept-Ranges: bytes\r\nConnection: close\r\nAccess-Control-Allow-Origin: *\r\n\
         Access-Control-Expose-Headers: Content-Length, Content-Range, Accept-Ranges\r\n"
    );
    if let Some(range) = range {
        head.push_str(&format!("Content-Range: {range}\r\n"));
    }
    head.push_str("\r\n");
    if request.head_only || count == 0 {
        return stream.write_all(head.as_bytes());
    }
    let Ok(mut file) = open(start, count) else {
        return write_head(&mut stream, "500 Internal Server Error", &[]);
    };
    stream.write_all(head.as_bytes())?;
    let mut left = count;
    let mut buffer = vec![0u8; CHUNK];
    while left > 0 {
        let want = usize::try_from(left).map_or(CHUNK, |n| n.min(CHUNK));
        let read = match file.read(&mut buffer[..want]) {
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        if read == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        stream.write_all(&buffer[..read])?;
        left -= read as u64;
    }
    stream.flush()
}

/// Ends the curl of a passed-on stream with the connection.
struct Fetch(Child);

impl Drop for Fetch {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Never send a Spotify URI or credentials to the receiver.
fn serve_spotify(
    mut stream: TcpStream,
    request: &Request,
    shared: &Shared,
    resource: &Arc<Resource>,
    peer: std::net::IpAddr,
    relay: &crate::spotify::Relay,
) -> io::Result<()> {
    use rustix::event::{poll, PollFd, PollFlags, Timespec};
    if stream.peer_addr()?.ip() != peer {
        return not_found(&mut stream);
    }
    let head = live_head("audio/wav");
    if request.head_only {
        return stream.write_all(head.as_bytes());
    }
    // Check and attach under the same lock so a retired entry can't take
    // sound away from the next receiver. Never hold it during network I/O.
    let current = |files: &HashMap<u64, Arc<Resource>>| {
        shared.live.load(Ordering::Acquire)
            && files
                .get(&request.entry)
                .is_some_and(|r| Arc::ptr_eq(r, resource))
    };
    let mut audio = {
        let files = shared.files.lock().map_err(|_| io::ErrorKind::BrokenPipe)?;
        if !current(&files) {
            return Err(io::ErrorKind::NotConnected.into());
        }
        relay.open()?
    };
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    stream.write_all(head.as_bytes())?;
    // The receiver can request audio much faster than real time. Keep
    // at most half a second of lead and reset the clock after a pause.
    let mut due = Instant::now();
    let mut buf = [0u8; 8192];
    let timeout = Timespec {
        tv_sec: 0,
        tv_nsec: 250_000_000,
    };
    loop {
        if !shared.files.lock().is_ok_and(|files| current(&files)) {
            return Ok(());
        }
        if poll(&mut [PollFd::new(&audio, PollFlags::IN)], Some(&timeout))? == 0 {
            continue;
        }
        let n = audio.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        stream.write_all(&buf[..n])?;
        resource
            .delivered
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let now = Instant::now();
        due = due.max(now) + Duration::from_secs_f64(n as f64 / (crate::spotify::RATE * 4) as f64);
        if let Some(wait) = due.checked_duration_since(now + Duration::from_millis(500)) {
            std::thread::sleep(wait);
        }
    }
}

fn live_head(content_type: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nAccept-Ranges: none\r\n\
         Connection: close\r\nAccess-Control-Allow-Origin: *\r\n\r\n"
    )
}

fn serve_stream(
    mut stream: TcpStream,
    request: &Request,
    open: impl FnOnce() -> Option<std::process::Child>,
    content_type: &str,
    activity: Option<&Resource>,
) -> io::Result<()> {
    let head = live_head(content_type);
    if request.head_only {
        return stream.write_all(head.as_bytes());
    }
    let Some(child) = open() else {
        return write_head(&mut stream, "502 Bad Gateway", &[]);
    };
    let mut fetch = Fetch(child);
    let Some(mut body) = fetch.0.stdout.take() else {
        return write_head(&mut stream, "502 Bad Gateway", &[]);
    };
    let mut buffer = vec![0u8; CHUNK];
    let mut sent_head = false;
    loop {
        let incoming = if sent_head {
            body.read(&mut buffer)
        } else {
            crate::radio::prime(&mut body, &mut buffer, 0)
        };
        let read = match incoming {
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        if read == 0 {
            break;
        }
        if !sent_head {
            // The head goes out with the first bytes: a server that fails sends none.
            stream.write_all(head.as_bytes())?;
            sent_head = true;
        }
        stream.write_all(&buffer[..read])?;
        if let Some(resource) = activity {
            resource
                .delivered
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }
    if !sent_head {
        return write_head(&mut stream, "502 Bad Gateway", &[]);
    }
    stream.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Shutdown;

    const BODY: &[u8] = b"0123456789abcdefghij";

    fn song(name: &str, body: &[u8]) -> Served {
        // Tests run side by side: every song gets a file of its own.
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "cast-http-{}-{}-{name}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::write(&path, body).unwrap();
        Served::file(
            path,
            Playable {
                content_type: "audio/mpeg",
                extension: "mp3",
            },
        )
    }

    #[test]
    fn preflight_requires_a_served_url() {
        let server = server();
        let (headers, body) = ask(
            &server,
            &format!("OPTIONS {} HTTP/1.1\r\n\r\n", path(&server, "7.mp3")),
        );
        assert!(
            headers.contains("204 No Content")
                && headers.contains("Allow-Headers: Range")
                && body.is_empty()
        );
        assert!(ask(&server, "OPTIONS /wrong/7.mp3 HTTP/1.1\r\n\r\n")
            .0
            .contains("404"));
    }

    #[test]
    fn continuous_ranges_keep_the_resume_byte_and_hide_upstream_headers() {
        for (data, count, expected) in [("ab", 2, "TVab"), ("abcde", 4, "TVabcd"), ("", 0, "")] {
            let upstream = format!(
                "HTTP/2 206\r\nContent-Range: bytes 7-10/12\r\nX-Private: secret\r\n\r\n{data}"
            );
            let mut out = Vec::new();
            assert_eq!(
                forward_range(&mut out, upstream.as_bytes(), "TV", 7, 10, 12).unwrap(),
                count
            );
            assert_eq!(out, expected.as_bytes());
        }
        for status in [
            "200 OK",
            "206\r\nContent-Range: bytes 7-10/13",
            "206\r\nContent-Range: bytes 0-3/12",
            "206",
        ] {
            let upstream = format!("HTTP/1.1 {status}\r\n\r\nabcd");
            let mut out = Vec::new();
            assert_eq!(
                forward_range(&mut out, upstream.as_bytes(), "TV", 7, 10, 12).unwrap(),
                0
            );
            assert!(out.is_empty());
        }
    }

    #[test]
    fn range_retries_only_the_missing_chunk_and_rejects_changed_lengths() {
        let calls = std::cell::Cell::new(0);
        let fetch = |a, b| {
            assert_eq!((a, b), (17, 18));
            calls.set(calls.get() + 1);
            match calls.get() {
                1 => None,
                2 => Some((vec![9], 32)),
                _ => Some((vec![9, 8], 32)),
            }
        };
        assert_eq!(range_chunk(&fetch, 17, 18, Some(32)).unwrap().0, [9, 8]);
        assert_eq!(
            range_chunk(&fetch, 17, 18, Some(33)).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(calls.get(), 4);
    }

    fn server() -> Server {
        let server = Server::start(Ipv4Addr::LOCALHOST).unwrap();
        server.add(7, song("seven", BODY));
        server
    }

    /// Send `request` and read everything back: the head, then the body.
    fn ask(server: &Server, request: &str) -> (String, Vec<u8>) {
        let mut stream = TcpStream::connect(server.address()).unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut all = Vec::new();
        stream.read_to_end(&mut all).unwrap();
        let split = all.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        (
            String::from_utf8_lossy(&all[..split]).into_owned(),
            all[split..].to_vec(),
        )
    }

    fn get(server: &Server, path: &str, extra: &str) -> (String, Vec<u8>) {
        ask(
            server,
            &format!("GET {path} HTTP/1.1\r\nHost: x\r\n{extra}\r\n"),
        )
    }

    fn path(server: &Server, name: &str) -> String {
        format!("/{}/{name}", server.token)
    }

    fn status(head: &str) -> &str {
        head.lines().next().unwrap_or("")
    }

    #[test]
    fn generated_audio_opens_only_the_requested_range() {
        let server = server();
        let opens = Arc::new(AtomicUsize::new(0));
        let calls = opens.clone();
        let open: OpenRange = Arc::new(move |start, count| {
            assert_eq!((start, count), (5, 3));
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(io::Cursor::new(b"abcde")))
        });
        server.add(
            8,
            Served {
                source: Source::Generated { len: 12, open },
                playable: crate::cast_formats::playable_of("audio/wav"),
            },
        );
        let url = path(&server, "8.wav");
        let (head, body) = ask(&server, &format!("HEAD {url} HTTP/1.1\r\nHost: x\r\n\r\n"));
        assert!(head.contains("Content-Length: 12\r\n"));
        assert!(body.is_empty());
        let (head, _) = get(&server, &url, "Range: bytes=12-\r\n");
        assert!(head.contains("416"));
        assert_eq!(opens.load(Ordering::SeqCst), 0);
        let (head, body) = get(&server, &url, "Range: bytes=5-7\r\n");
        assert!(head.contains("Content-Range: bytes 5-7/12\r\n"));
        assert_eq!(body, b"abc");
        assert_eq!(opens.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_song_is_served_whole_with_its_type_and_length() {
        let server = server();
        let (head, body) = get(&server, &path(&server, "7.mp3"), "");
        assert_eq!(status(&head), "HTTP/1.1 200 OK");
        assert!(head.contains("Content-Type: audio/mpeg\r\n"));
        assert!(head.contains("Content-Length: 20\r\n"));
        assert!(head.contains("Accept-Ranges: bytes\r\n"));
        assert_eq!(body, BODY);
    }

    #[test]
    fn head_has_the_headers_and_no_body() {
        let server = server();
        let request = format!("HEAD {} HTTP/1.1\r\n\r\n", path(&server, "7.mp3"));
        let (head, body) = ask(&server, &request);
        assert_eq!(status(&head), "HTTP/1.1 200 OK");
        assert!(head.contains("Content-Length: 20\r\n"));
        assert!(body.is_empty());
    }

    #[test]
    fn a_range_gets_206_with_the_bytes_and_content_range() {
        let server = server();
        let p = path(&server, "7.mp3");
        let (head, body) = get(&server, &p, "Range: bytes=5-9\r\n");
        assert_eq!(status(&head), "HTTP/1.1 206 Partial Content");
        assert!(head.contains("Content-Range: bytes 5-9/20\r\n"));
        assert!(head.contains("Content-Length: 5\r\n"));
        assert_eq!(body, b"56789");
        let (head, body) = get(&server, &p, "Range: bytes=15-\r\n");
        assert!(head.contains("Content-Range: bytes 15-19/20\r\n"));
        assert_eq!(body, b"fghij");
        let (head, body) = get(&server, &p, "Range: bytes=-4\r\n");
        assert!(head.contains("Content-Range: bytes 16-19/20\r\n"));
        assert_eq!(body, b"ghij");
        // An end past the file is the end of the file.
        let (head, body) = get(&server, &p, "range: bytes=18-99\r\n");
        assert!(head.contains("Content-Range: bytes 18-19/20\r\n"));
        assert_eq!(body, b"ij");
    }

    #[test]
    fn a_range_outside_the_file_gets_416_with_the_length() {
        let server = server();
        let p = path(&server, "7.mp3");
        for range in ["bytes=20-", "bytes=25-30", "bytes=-0"] {
            let (head, body) = get(&server, &p, &format!("Range: {range}\r\n"));
            assert_eq!(
                status(&head),
                "HTTP/1.1 416 Range Not Satisfiable",
                "{range}"
            );
            assert!(head.contains("Content-Range: bytes */20\r\n"), "{range}");
            assert!(body.is_empty());
        }
    }

    #[test]
    fn ranges_that_are_not_a_single_byte_range_get_the_whole_file() {
        let server = server();
        let p = path(&server, "7.mp3");
        for range in [
            "bytes=0-4,10-14",
            "items=0-4",
            "bytes=9-3",
            "bytes=x-y",
            "bytes=5",
        ] {
            let (head, body) = get(&server, &p, &format!("Range: {range}\r\n"));
            assert_eq!(status(&head), "HTTP/1.1 200 OK", "{range}");
            assert_eq!(body, BODY, "{range}");
        }
    }

    #[test]
    fn the_span_of_a_range() {
        assert_eq!(span(None, 10), Span::Whole);
        assert_eq!(span(Some("bytes=0-0"), 10), Span::Part { start: 0, end: 0 });
        assert_eq!(
            span(Some("bytes=-100"), 10),
            Span::Part { start: 0, end: 9 }
        );
        assert_eq!(span(Some("bytes=10-"), 10), Span::Unsatisfiable);
        assert_eq!(span(Some("bytes=0-"), 0), Span::Unsatisfiable);
        assert_eq!(span(Some("bytes=-5"), 0), Span::Unsatisfiable);
    }

    #[test]
    fn a_wrong_token_entry_extension_method_or_path_is_a_404() {
        let server = server();
        let token = server.token.clone();
        let wrong = "0".repeat(32);
        for target in [
            format!("/{wrong}/7.mp3"),
            format!("/{token}/8.mp3"),
            format!("/{token}/7.flac"),
            format!("/{token}/7"),
            format!("/{token}/../7.mp3"),
            format!("/{token}/7.mp3/extra"),
            format!("/{token}/x.mp3"),
            "/".to_owned(),
            "/etc/passwd".to_owned(),
            format!("/{token}"),
        ] {
            let (head, body) = get(&server, &target, "");
            assert_eq!(status(&head), "HTTP/1.1 404 Not Found", "{target}");
            assert!(body.is_empty());
        }
        let post = format!("POST {} HTTP/1.1\r\n\r\n", path(&server, "7.mp3"));
        assert_eq!(status(&ask(&server, &post).0), "HTTP/1.1 404 Not Found");
        let (head, _) = ask(&server, "garbage\r\n\r\n");
        assert_eq!(status(&head), "HTTP/1.1 404 Not Found");
    }

    #[test]
    fn only_the_songs_kept_are_served_and_a_gone_file_is_a_404() {
        let server = server();
        let other = song("eight", b"zz");
        let Source::File(other_path) = other.source.clone() else {
            unreachable!("a file");
        };
        server.add(8, other);
        let (head, _) = get(&server, &path(&server, "8.mp3"), "");
        assert_eq!(status(&head), "HTTP/1.1 200 OK");
        std::fs::remove_file(&other_path).unwrap();
        let (head, _) = get(&server, &path(&server, "8.mp3"), "");
        assert_eq!(status(&head), "HTTP/1.1 404 Not Found");
        server.retain(&[8]);
        let (head, _) = get(&server, &path(&server, "7.mp3"), "");
        assert_eq!(status(&head), "HTTP/1.1 404 Not Found");
    }

    #[test]
    fn the_url_names_the_address_the_token_the_entry_and_the_extension() {
        let server = server();
        let playable = Playable {
            content_type: "audio/mpeg",
            extension: "mp3",
        };
        let url = server.url(7, &playable);
        assert_eq!(
            url,
            format!("http://{}/{}/7.mp3", server.address(), server.token)
        );
        assert_eq!(server.token.len(), 32);
        assert!(server.token.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_ne!(
            Server::start(Ipv4Addr::LOCALHOST).unwrap().token,
            server.token
        );
    }

    #[test]
    fn a_fifth_connection_is_turned_away_while_four_are_open() {
        let server = server();
        // Four connections that have sent nothing keep four threads busy.
        let held: Vec<TcpStream> = (0..MAX_CONNECTIONS)
            .map(|_| TcpStream::connect(server.address()).unwrap())
            .collect();
        std::thread::sleep(Duration::from_millis(300));
        let (head, _) = get(&server, &path(&server, "7.mp3"), "");
        assert_eq!(status(&head), "HTTP/1.1 503 Service Unavailable");
        for stream in &held {
            let _ = stream.shutdown(Shutdown::Both);
        }
        drop(held);
        std::thread::sleep(Duration::from_millis(300));
        let (head, _) = get(&server, &path(&server, "7.mp3"), "");
        assert_eq!(status(&head), "HTTP/1.1 200 OK");
    }

    #[test]
    fn rebinding_preserves_served_paths_and_files() {
        let mut server = server();
        let url = path(&server, "7.mp3");
        let old = server.address();
        server.rebind(Ipv4Addr::LOCALHOST).unwrap();
        assert_eq!(server.address(), old);
        let host = Ipv4Addr::new(127, 0, 0, 2);
        server.rebind(host).unwrap();
        assert_eq!(server.address().ip(), host);
        assert_eq!(get(&server, &url, "").1, BODY);
    }

    #[test]
    fn private_station_is_live_and_its_password_stays_off_the_receiver() {
        let server = server();
        let station = crate::subwave::Saved {
            url: "https://station.example".into(),
            password: "secret-station-password".into(),
            ..Default::default()
        };
        let playable = crate::cast_formats::playable_of("audio/mpeg");
        let served = Served {
            source: Source::Station(Box::new(station)),
            playable,
        };
        assert!(!served.range_seekable() && !served.offset_seekable());
        assert!(!format!("{served:?}").contains("secret-station-password"));
        server.add(23, served);
        let url = server.url(23, &playable);
        assert!(!url.contains("station.example") && !url.contains("auth="));
        let path = url
            .strip_prefix(&format!("http://{}", server.address()))
            .unwrap();
        let (head, body) = ask(&server, &format!("HEAD {path} HTTP/1.1\r\n\r\n"));
        assert!(head.contains("200 OK") && head.contains("Accept-Ranges: none"));
        assert!(body.is_empty());
    }

    /// A client whose curl is a script that prints `AUDIO` and records its arguments.
    fn fake_client(name: &str, script: &str) -> (Client, PathBuf) {
        let dir = crate::curl_exchange::test_support::sandbox(&format!("cast-http-{name}"));
        let script = script.replace("{dir}", &dir.to_string_lossy());
        let program = crate::curl_exchange::test_support::fake_curl(&dir, &script);
        let client = Client::new("http://music.example", "joe", "slt123", "tok456")
            .unwrap()
            .with_curl(&program);
        (client, dir)
    }

    fn client_of() -> Client {
        Client::new("http://m", "joe", "s", "tok456").unwrap()
    }

    #[test]
    fn public_song_reuses_one_link_for_ranges_and_revokes_on_retirement() {
        use crate::curl_exchange::test_support::{fake_curl, sandbox};
        let dir = sandbox("cast-song-link");
        let script = r#"
        input=$(cat)
        case "$input" in
          *"/rest/ping?"*) printf '{"subsonic-response":{"status":"ok","type":"navidrome"}}200' ;;
          *"/rest/createShare?"*"downloadable=false"*)
            echo create >> '{dir}/calls'
            ms=$(echo "$input" | sed -n 's/.*expires=\([0-9]*\).*/\1/p')
            expiry=$(date -u -d "@$((ms / 1000))" +%FT%TZ)
            printf '{"subsonic-response":{"status":"ok","shares":{"share":['
            printf '{"id":"temporary","expires":"%s","entry":[{"id":"song"}]}' "$expiry"
            printf ']}}}200' ;;
          *"/share/temporary/m3u"*) printf 'https://music.example/nav/share/s/a.b.c\n200' ;;
          *"/rest/deleteShare?"*"id=temporary"*) echo delete >> '{dir}/calls';printf '200' ;;
          *) exit 1 ;;
        esac
        "#
        .replace("{dir}", &dir.to_string_lossy());
        let client = Client::new("https://music.example/nav", "joe", "salt", "token")
            .unwrap()
            .with_curl(&fake_curl(&dir, &script));
        let url = client.stream_url("song", &crate::subsonic::StreamOptions::default());
        let server = server();
        let playable = crate::cast_formats::playable_of("audio/mpeg");
        for range in ["", "Range: bytes=20-\r\n"] {
            server.add_song(
                4,
                Served::stream(client.clone(), url.clone(), playable),
                Some("song"),
            );
            let (head, _) = get(&server, &path(&server, "4.mp3"), range);
            assert!(
                head.contains("Location: https://music.example/nav/share/s/a.b.c\r\n"),
                "{head}"
            );
            assert!(!head.contains("joe"));
            assert_eq!(server.link_result(4), Some(true));
        }
        server.clear_links();
        let calls = dir.join("calls");
        for _ in 0..100 {
            if std::fs::read_to_string(&calls).unwrap().contains("delete") {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(std::fs::read_to_string(calls).unwrap(), "create\ndelete\n");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_long_navidrome_read_uses_one_transfer_after_the_length_probe() {
        let (client, dir) = fake_client(
            "continuous",
            r#"
            cat >/dev/null
            echo call >> '{dir}/calls'
            case " $* " in
                *" --range 5-1048580 "*)
                    printf 'HTTP/1.1 206 Partial Content\r\n'
                    printf 'Content-Range: bytes 5-1048580/1048581\r\n\r\n'
                    head -c 1048576 /dev/zero ;;
                *)
                    printf 'HTTP/1.1 206 Partial Content\r\n'
                    printf 'Content-Range: bytes 0-0/1048581\r\n\r\nx\n206' ;;
            esac
        "#,
        );
        let server = server();
        let url = client.stream_url("song", &crate::subsonic::StreamOptions::default());
        let playable = crate::cast_formats::playable_of("audio/mpeg");
        server.add(11, Served::stream(client, url, playable));
        let target = path(&server, &format!("11.{}", playable.extension));
        let (head, body) = get(&server, &target, "Range: bytes=5-\r\n");
        assert_eq!(status(&head), "HTTP/1.1 206 Partial Content");
        assert_eq!(body.len(), 1048576);
        assert_eq!(
            std::fs::read_to_string(dir.join("calls"))
                .unwrap()
                .lines()
                .count(),
            2
        );
    }

    #[test]
    fn a_navidrome_song_is_passed_on_and_its_sign_in_never_reaches_the_receiver() {
        let (client, dir) = fake_client(
            "pass",
            "printf '%s\\n' \"$@\" > '{dir}/args'\ncat >> '{dir}/args'\nprintf AUDIO",
        );
        let server = server();
        let upstream = client.stream_url("al-1", &crate::subsonic::StreamOptions::default());
        assert!(upstream.contains("u=joe"));
        let playable = Playable {
            content_type: "audio/mpeg",
            extension: "mp3",
        };
        server.add(9, Served::stream(client, upstream.clone(), playable));
        let url = server.url(9, &playable);
        for param in ["u=", "t=", "s=", "p=", "joe", "tok456", "slt123"] {
            assert!(!url.contains(param), "{param} in {url}");
        }
        let target = path(&server, "9.mp3");
        let (head, body) = get(&server, &target, "Range: bytes=2-\r\n");
        assert_eq!(status(&head), "HTTP/1.1 503 Service Unavailable");
        assert!(body.is_empty());
        let (head, body) = get(&server, &target, "");
        assert_eq!(status(&head), "HTTP/1.1 200 OK");
        assert!(head.contains("Content-Type: audio/mpeg\r\n"));
        assert_eq!(body, b"AUDIO");
        let recorded = std::fs::read_to_string(dir.join("args")).unwrap();
        assert!(recorded.contains(&upstream));
        let request = format!("HEAD {target} HTTP/1.1\r\n\r\n");
        let (head, body) = ask(&server, &request);
        assert_eq!(status(&head), "HTTP/1.1 200 OK");
        assert!(body.is_empty());
        let shown = format!("{:?}", Served::stream(client_of(), upstream, playable));
        assert!(
            !shown.contains("tok456") && !shown.contains("joe"),
            "{shown}"
        );
    }

    #[test]
    fn a_transcoded_stream_starts_at_the_time_offset_asked_for() {
        let (client, dir) = fake_client("offset", "cat >> '{dir}/args'\nprintf AUDIO");
        let server = server();
        let playable = Playable {
            content_type: "audio/mpeg",
            extension: "mp3",
        };
        let transcoded_url = "http://music.example/rest/stream?id=a&format=mp3&maxBitRate=192";
        server.add(
            9,
            Served::stream(client.clone(), transcoded_url.into(), playable),
        );
        server.add(
            10,
            Served::stream(
                client,
                "http://music.example/rest/stream?id=b&format=raw".into(),
                playable,
            ),
        );
        assert!(server.offset_seekable(9));
        assert!(!server.offset_seekable(10), "the original has no offset");
        assert!(!server.offset_seekable(7), "a file has ranges instead");
        let (head, body) = get(&server, &format!("/{}/9.mp3?t=75", server.token), "");
        assert_eq!(status(&head), "HTTP/1.1 200 OK");
        assert_eq!(body, b"AUDIO");
        let recorded = std::fs::read_to_string(dir.join("args")).unwrap();
        assert!(recorded.contains("&timeOffset=75"), "{recorded}");
        std::fs::remove_file(dir.join("args")).unwrap();
        // No offset for the original, and none when it is not asked for.
        get(&server, &format!("/{}/10.mp3?t=75", server.token), "");
        get(&server, &format!("/{}/9.mp3", server.token), "");
        let recorded = std::fs::read_to_string(dir.join("args")).unwrap();
        assert!(!recorded.contains("timeOffset"), "{recorded}");
    }

    #[test]
    fn a_failing_upstream_is_a_502_and_a_cover_follows_its_song() {
        let (client, _) = fake_client("fail", "exit 22");
        let server = server();
        server.add(
            COVER | 9,
            Served::stream(client, "http://music.example/x".into(), COVER_PLAYABLE),
        );
        let (head, _) = get(&server, &format!("/{}/{}.jpg", server.token, COVER | 9), "");
        assert_eq!(status(&head), "HTTP/1.1 502 Bad Gateway");
        server.retain(&[9]);
        assert_eq!(server.files.lock().unwrap().len(), 1);
        server.retain(&[]);
        assert!(server.files.lock().unwrap().is_empty());
    }

    #[test]
    fn a_head_that_trickles_in_is_given_up_at_the_deadline() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut accepted, _) = listener.accept().unwrap();
        let writer = std::thread::spawn(move || {
            for _ in 0..30 {
                if client.write_all(b"G").is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        let started = Instant::now();
        let result = read_head(&mut accepted, started + Duration::from_millis(300));
        assert!(result.is_err());
        assert!(started.elapsed() < Duration::from_secs(1));
        let _ = writer.join();
    }

    #[test]
    fn dropping_the_server_closes_the_port() {
        let server = server();
        let address = server.address();
        drop(server);
        assert!(TcpStream::connect(address).is_err());
    }
}
