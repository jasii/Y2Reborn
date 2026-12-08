//! The little web server that gives a Chromecast the local songs.
//!
//! A receiver fetches the song itself, so a file on the player needs an address on the Wi-Fi.
//! The server listens on the Wi-Fi address with a port the system picks, only while a
//! Chromecast is the target, and serves nothing but the songs it was told about (the one
//! playing and the one after it) under `/<token>/<entry>.<extension>`. The token is 128 random
//! bits made when the server starts, so the address cannot be guessed from the network. Every
//! other request, other method or path gets a 404.
//!
//! GET and HEAD, one `Range` (206, or 416 when it lies outside the file), `Content-Type` from
//! the extension, `Content-Length`, `Accept-Ranges`. One request per connection. At most
//! [`MAX_CONNECTIONS`] are served at once; a fifth is told to come back (503).
use crate::cast_formats::Playable;
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// Connections served at the same time.
pub const MAX_CONNECTIONS: usize = 4;

/// The request head may be no longer than this.
const MAX_HEAD: usize = 8192;

/// How long a request may take to arrive, and a response to be taken.
const READ_TIMEOUT: Duration = Duration::from_secs(5);
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);

/// How often the accept loop looks at the stop flag.
const ACCEPT_POLL: Duration = Duration::from_millis(25);

/// The size of one piece of a file sent.
const CHUNK: usize = 64 * 1024;

/// A song the server gives out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Served {
    pub path: PathBuf,
    pub playable: Playable,
}

type Files = Arc<Mutex<HashMap<u64, Served>>>;

/// A running server. Dropping it stops it.
pub struct Server {
    address: SocketAddr,
    token: String,
    files: Files,
    stop: Arc<AtomicBool>,
    accept: Option<JoinHandle<()>>,
}

impl Server {
    /// Listen on `host` (the Wi-Fi address) and a port the system picks.
    pub fn start(host: Ipv4Addr) -> io::Result<Server> {
        let listener = TcpListener::bind((host, 0))?;
        listener.set_nonblocking(true)?;
        let address = listener.local_addr()?;
        let token = crate::share::random_hex(16)?;
        let files: Files = Arc::default();
        let stop = Arc::new(AtomicBool::new(false));
        let shared = Shared {
            token: token.clone(),
            files: Arc::clone(&files),
            active: Arc::new(AtomicUsize::new(0)),
        };
        let flag = Arc::clone(&stop);
        let accept = std::thread::Builder::new()
            .name("cast-http".into())
            .spawn(move || accept_loop(&listener, &shared, &flag))?;
        Ok(Server {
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
        if let Ok(mut files) = self.files.lock() {
            files.insert(entry, song);
        }
    }

    /// Keep only the entries in `keep`: the song playing and the one after it.
    pub fn retain(&self, keep: &[u64]) {
        if let Ok(mut files) = self.files.lock() {
            files.retain(|entry, _| keep.contains(entry));
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(accept) = self.accept.take() {
            let _ = accept.join();
        }
    }
}

#[derive(Clone)]
struct Shared {
    token: String,
    files: Files,
    active: Arc<AtomicUsize>,
}

/// Counts a connection in and out.
struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn accept_loop(listener: &TcpListener, shared: &Shared, stop: &AtomicBool) {
    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _)) => connection(stream, shared),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => std::thread::sleep(ACCEPT_POLL),
        }
    }
}

/// Hand a connection to its own thread, or turn it away when four are busy.
fn connection(mut stream: TcpStream, shared: &Shared) {
    let _ = stream.set_nonblocking(false);
    if shared.active.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
        shared.active.fetch_sub(1, Ordering::SeqCst);
        let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
        let _ = write_head(
            &mut stream,
            "503 Service Unavailable",
            &[("Retry-After", "1")],
        );
        // Read what the client sent before closing, or the close resets the connection and
        // the answer is lost.
        let _ = stream.shutdown(std::net::Shutdown::Write);
        let _ = stream.set_read_timeout(Some(Duration::from_millis(100)));
        let _ = read_head(&mut stream);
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

/// What was asked, after parsing.
#[derive(Debug, PartialEq, Eq)]
struct Request {
    head_only: bool,
    entry: u64,
    extension: String,
    token: String,
    range: Option<String>,
}

/// Read the head of the request, up to the blank line.
fn read_head(stream: &mut TcpStream) -> io::Result<String> {
    let mut data = Vec::with_capacity(512);
    let mut byte = [0u8; 1];
    while data.len() < MAX_HEAD && !data.ends_with(b"\r\n\r\n") {
        if stream.read(&mut byte)? == 0 {
            break;
        }
        data.extend_from_slice(&byte);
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
        "HEAD" => true,
        _ => return None,
    };
    let path = target.split(['?', '#']).next()?;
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
        head_only,
        entry: entry.parse().ok()?,
        extension: extension.to_owned(),
        token: token.to_owned(),
        range,
    })
}

/// Which bytes of a file the `Range` header asks for.
#[derive(Debug, PartialEq, Eq)]
enum Span {
    /// The whole file (no header, or one that is not a single byte range).
    Whole,
    /// `start..=end`, inside the file.
    Part { start: u64, end: u64 },
    /// Outside the file: 416.
    Unsatisfiable,
}

/// The first and last byte asked for, or `None` when it lies outside a file of `len` bytes.
type Bounds = Option<(u64, u64)>;

fn span(header: Option<&str>, len: u64) -> Span {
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
    head.push_str("Content-Length: 0\r\n\r\n");
    stream.write_all(head.as_bytes())
}

fn not_found(stream: &mut TcpStream) -> io::Result<()> {
    write_head(stream, "404 Not Found", &[])
}

fn serve(mut stream: TcpStream, shared: &Shared) -> io::Result<()> {
    stream.set_read_timeout(Some(READ_TIMEOUT))?;
    stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
    let Ok(head) = read_head(&mut stream) else {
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
        request.token == shared.token && song.playable.extension == request.extension
    });
    let Some(song) = found else {
        return not_found(&mut stream);
    };
    let Ok(mut file) = File::open(&song.path) else {
        return not_found(&mut stream);
    };
    let len = file.metadata()?.len();
    let content_type = song.playable.content_type;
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
    stream.write_all(head.as_bytes())?;
    if request.head_only || count == 0 {
        return Ok(());
    }
    file.seek(SeekFrom::Start(start))?;
    let mut left = count;
    let mut buffer = vec![0u8; CHUNK];
    while left > 0 {
        let want = usize::try_from(left).map_or(CHUNK, |n| n.min(CHUNK));
        let read = file.read(&mut buffer[..want])?;
        if read == 0 {
            break;
        }
        stream.write_all(&buffer[..read])?;
        left -= read as u64;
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
        Served {
            path,
            playable: Playable {
                content_type: "audio/mpeg",
                extension: "mp3",
            },
        }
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
        let other_path = other.path.clone();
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
    fn dropping_the_server_closes_the_port() {
        let server = server();
        let address = server.address();
        drop(server);
        assert!(TcpStream::connect(address).is_err());
    }
}
