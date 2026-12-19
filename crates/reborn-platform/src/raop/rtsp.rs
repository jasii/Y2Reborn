//! RTSP as RAOP speaks it: text requests with a `CSeq`, answered one by one on the same TCP
//! connection.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

/// How long a receiver may take to answer a request.
pub const ANSWER_TIME: Duration = Duration::from_secs(3);

/// The largest answer body accepted.
const MAX_BODY: usize = 64 * 1024;

/// The longest line of an answer, and the most header lines.
const MAX_LINE: usize = 8 * 1024;
const MAX_HEADERS: usize = 64;

/// A request, without its `CSeq` and `Session` (the client adds them).
pub struct Request<'a> {
    pub method: &'a str,
    pub uri: &'a str,
    pub headers: Vec<(&'a str, String)>,
    /// The content type and the body.
    pub body: Option<(&'a str, Vec<u8>)>,
}

/// An answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub reason: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    /// A header's value, whatever the case of its name.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// A request as the bytes that go out.
pub fn encode(request: &Request<'_>, cseq: u32, session: Option<&str>) -> Vec<u8> {
    encode_as(request, cseq, session, "RTSP/1.0")
}

fn encode_as(request: &Request<'_>, cseq: u32, session: Option<&str>, protocol: &str) -> Vec<u8> {
    let mut text = format!(
        "{} {} {protocol}\r\nCSeq: {cseq}\r\n",
        request.method, request.uri
    );
    if let Some(session) = session {
        text.push_str(&format!("Session: {session}\r\n"));
    }
    for (name, value) in &request.headers {
        text.push_str(&format!("{name}: {value}\r\n"));
    }
    if let Some((kind, body)) = &request.body {
        text.push_str(&format!(
            "Content-Type: {kind}\r\nContent-Length: {}\r\n",
            body.len()
        ));
    }
    text.push_str("\r\n");
    let mut bytes = text.into_bytes();
    if let Some((_, body)) = &request.body {
        bytes.extend_from_slice(body);
    }
    bytes
}

fn bad(text: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, text.to_owned())
}

/// One line of at most [`MAX_LINE`] bytes (0 at the end of the stream).
fn read_line(reader: &mut impl BufRead, line: &mut String) -> io::Result<usize> {
    let read = reader.by_ref().take(MAX_LINE as u64).read_line(line)?;
    if read == MAX_LINE && !line.ends_with('\n') {
        return Err(bad("a line of the answer is too long"));
    }
    Ok(read)
}

/// The next answer from `reader`: the status line, the headers and a body of `Content-Length`.
pub fn read_response(reader: &mut impl BufRead) -> io::Result<Response> {
    let mut line = String::new();
    if read_line(reader, &mut line)? == 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    let mut parts = line.trim_end().splitn(3, ' ');
    let protocol = parts.next().unwrap_or("");
    if !protocol.starts_with("RTSP/") && !protocol.starts_with("HTTP/") {
        return Err(bad("not an RTSP answer"));
    }
    let status: u16 = parts
        .next()
        .and_then(|code| code.parse().ok())
        .ok_or_else(|| bad("no status code"))?;
    let reason = parts.next().unwrap_or("").to_owned();
    let (headers, body) = read_payload(reader)?;
    Ok(Response {
        status,
        reason,
        headers,
        body,
    })
}

type Payload = (Vec<(String, String)>, Vec<u8>);

fn read_payload(reader: &mut impl BufRead) -> io::Result<Payload> {
    let mut line = String::new();
    let mut headers = Vec::new();
    let mut lines = 0;
    loop {
        line.clear();
        if read_line(reader, &mut line)? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let text = line.trim_end();
        if text.is_empty() {
            break;
        }
        lines += 1;
        if lines > MAX_HEADERS {
            return Err(bad("too many headers"));
        }
        if let Some((name, value)) = text.split_once(':') {
            headers.push((name.trim().to_owned(), value.trim().to_owned()));
        }
    }
    let length = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.parse::<usize>().ok())
        .unwrap_or(0);
    if length > MAX_BODY {
        return Err(bad("answer body too large"));
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    Ok((headers, body))
}

/// The two directions of an encrypted connection, made from the TCP stream.
pub struct Halves {
    pub reader: Box<dyn Read + Send>,
    pub writer: Box<dyn Write + Send>,
}

#[derive(Default)]
struct VideoEvents {
    screen: std::sync::OnceLock<()>,
    item: std::sync::OnceLock<String>,
    terminal: std::sync::OnceLock<crate::airplay_video::Terminal>,
}

/// Acknowledge notifications without interpreting their contents as player commands.
fn answer_event(
    reader: &mut impl BufRead,
    writer: &mut impl Write,
    terminal: &VideoEvents,
) -> io::Result<Option<Vec<u8>>> {
    let mut line = String::new();
    read_line(reader, &mut line)?;
    let protocol = match line.split_whitespace().last() {
        Some(p @ ("RTSP/1.0" | "HTTP/1.1" | "HTTP/1.0")) => p,
        _ => return Err(bad("invalid event request")),
    };
    let (headers, body) = read_payload(reader)?;
    let mut reply = format!("{protocol} 200 OK\r\n");
    if let Some((_, server)) = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("Server"))
    {
        if server.bytes().all(|b| b.is_ascii_graphic() || b == b' ') {
            reply.push_str(&format!("Server: {server}\r\n"));
        }
    }
    if let Some((_, value)) = headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("CSeq")) {
        let seq = value
            .parse::<u32>()
            .map_err(|_| bad("invalid event sequence"))?;
        reply.push_str(&format!("CSeq: {seq}\r\n"));
    }
    if protocol.starts_with("HTTP/") {
        reply.push_str("Content-Length: 0\r\n");
    }
    reply.push_str("\r\n");
    // Record the first terminal event before ACK. The TV can close both sockets
    // immediately after it, even when the ordinary status queue is full.
    if line.starts_with("POST /command ") {
        if let Some(outcome) = terminal
            .item
            .get()
            .and_then(|id| crate::airplay_video::terminal_for(&body, id))
        {
            let _ = terminal.terminal.set(outcome);
        }
    }
    writer.write_all(reply.as_bytes())?;
    Ok(((line.starts_with("POST /command ")
        || (terminal.screen.get().is_some() && line.starts_with("POST /event ")))
        && !body.is_empty())
    .then_some(body))
}

impl Drop for Client {
    fn drop(&mut self) {
        if let Some((socket, _)) = self.events.take() {
            let _ = socket.shutdown(std::net::Shutdown::Both);
        }
    }
}

/// The connection to a receiver.
pub struct Client {
    tcp: TcpStream,
    events: Option<(TcpStream, std::thread::JoinHandle<()>)>,
    terminal: std::sync::Arc<VideoEvents>,
    notifications: Option<std::sync::mpsc::Receiver<Vec<u8>>>,
    writer: Box<dyn Write + Send>,
    reader: BufReader<Box<dyn Read + Send>>,
    cseq: u32,
    session: Option<String>,
    /// Headers every request carries.
    common: Vec<(&'static str, String)>,
}

impl Client {
    pub fn new(stream: TcpStream, common: Vec<(&'static str, String)>) -> io::Result<Client> {
        stream.set_read_timeout(Some(ANSWER_TIME))?;
        stream.set_write_timeout(Some(ANSWER_TIME))?;
        stream.set_nodelay(true)?;
        Ok(Client {
            reader: BufReader::new(Box::new(stream.try_clone()?)),
            writer: Box::new(stream.try_clone()?),
            tcp: stream,
            events: None,
            terminal: Default::default(),
            notifications: None,
            cseq: 0,
            session: None,
            common,
        })
    }

    /// Carry on over `halves` (wrapped around a clone of the TCP stream, see
    /// [`Client::stream`]): the next requests and answers go through them. Nothing may be waiting
    /// unread: it was read before the keys were agreed.
    pub fn switch(&mut self, halves: Halves) -> io::Result<()> {
        if !self.reader.buffer().is_empty() {
            return Err(bad("data arrived before the keys were agreed"));
        }
        self.reader = BufReader::new(halves.reader);
        self.writer = halves.writer;
        Ok(())
    }

    /// A clone of the TCP stream, for the layer that encrypts it.
    pub fn stream(&self) -> io::Result<TcpStream> {
        self.tcp.try_clone()
    }

    /// The session the receiver named in a SETUP answer; later requests carry it.
    pub fn set_session(&mut self, session: &str) {
        let id = session.split(';').next().unwrap_or(session).trim();
        self.session = Some(id.to_owned());
    }

    /// Send `request` and read its answer.
    pub fn call(&mut self, request: Request<'_>) -> io::Result<Response> {
        self.exchange(request, "RTSP/1.0")
    }

    pub(crate) fn http(&mut self, request: Request<'_>) -> io::Result<Response> {
        self.exchange(request, "HTTP/1.1")
    }

    fn exchange(&mut self, mut request: Request<'_>, protocol: &str) -> io::Result<Response> {
        if self
            .events
            .as_ref()
            .is_some_and(|(_, worker)| worker.is_finished())
            && !matches!(request.method, "TEARDOWN")
            && request.uri != "/stop"
        {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionReset,
                "event channel closed",
            ));
        }
        for (name, value) in &self.common {
            request.headers.push((name, value.clone()));
        }
        self.cseq += 1;
        let bytes = encode_as(&request, self.cseq, self.session.as_deref(), protocol);
        let result = self
            .writer
            .write_all(&bytes)
            .and_then(|_| read_response(&mut self.reader));
        result.map_err(|error| {
            use io::ErrorKind::{TimedOut, WouldBlock};
            let stage = match request.uri {
                "/pair-setup" => "pairing",
                "/pair-verify" => "pair verification",
                "/info" => "receiver info",
                "/feedback" => "feedback",
                "/play" => "video start",
                "/playback-info" => "video status",
                _ => request.method,
            };
            if matches!(error.kind(), TimedOut | WouldBlock) {
                io::Error::new(TimedOut, format!("{stage} timed out"))
            } else {
                io::Error::new(error.kind(), format!("{stage}: {error}"))
            }
        })
    }

    /// AirPlay 2 receivers can send encrypted requests back on a second socket.
    pub(super) fn listen_for_events(
        &mut self,
        tcp: TcpStream,
        mut halves: Halves,
    ) -> io::Result<()> {
        tcp.set_write_timeout(Some(ANSWER_TIME))?;
        let (tx, rx) = std::sync::mpsc::sync_channel(12);
        self.notifications = Some(rx);
        let terminal = self.terminal.clone();
        let worker = std::thread::Builder::new()
            .name("raop-events".into())
            .spawn(move || {
                let mut reader = BufReader::new(halves.reader);
                while let Ok(event) = answer_event(&mut reader, &mut halves.writer, &terminal) {
                    if let Some(data) = event {
                        let _ = tx.try_send(data);
                    }
                }
            })?;
        self.events = Some((tcp, worker));
        Ok(())
    }

    pub(crate) fn has_events(&self) -> bool {
        self.events
            .as_ref()
            .is_some_and(|(_, worker)| !worker.is_finished())
    }

    pub(crate) fn expect_video(&self, item: &str) {
        let _ = self.terminal.item.set(item.to_owned());
    }

    pub(crate) fn terminal(&self) -> Option<crate::airplay_video::Terminal> {
        self.terminal.terminal.get().copied()
    }

    pub(crate) fn watch_screen(&self) {
        let _ = self.terminal.screen.set(());
    }

    pub(crate) fn notification(&self, wait: Duration) -> Option<Vec<u8>> {
        self.notifications.as_ref()?.recv_timeout(wait).ok()
    }

    /// Whether the receiver still holds the connection open (it has not hung up).
    pub fn alive(&self) -> bool {
        if self.tcp.set_nonblocking(true).is_err() {
            return false;
        }
        let seen = self.tcp.peek(&mut [0u8; 1]);
        let _ = self.tcp.set_nonblocking(false);
        match seen {
            Ok(0) => false,
            Ok(_) => true,
            Err(error) => error.kind() == io::ErrorKind::WouldBlock,
        }
    }

    /// Close the connection.
    pub fn shutdown(&self) {
        let _ = self.tcp.shutdown(std::net::Shutdown::Both);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closed_event_socket_is_reported_before_another_command() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let mut client = Client::new(TcpStream::connect(addr).unwrap(), vec![]).unwrap();
        let _control = listener.accept().unwrap();
        let events = TcpStream::connect(addr).unwrap();
        let halves = Halves {
            reader: Box::new(events.try_clone().unwrap()),
            writer: Box::new(events.try_clone().unwrap()),
        };
        client.listen_for_events(events, halves).unwrap();
        drop(listener.accept().unwrap());
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !client.events.as_ref().unwrap().1.is_finished() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        let error = client.call(request(None)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::ConnectionReset);
        assert_eq!(error.to_string(), "event channel closed");
    }

    #[test]
    fn event_replies_echo_server_and_sequence_without_rtsp_latency_headers() {
        let mut events = &b"POST /command RTSP/1.0\r\nServer: TV/1\r\nCSeq: 7\r\n\r\n\
            POST /event HTTP/1.1\r\nCSeq: 8\r\n\r\n"[..];
        let mut replies = Vec::new();
        super::answer_event(&mut events, &mut replies, &Default::default()).unwrap();
        super::answer_event(&mut events, &mut replies, &Default::default()).unwrap();
        assert_eq!(
            replies,
            b"RTSP/1.0 200 OK\r\nServer: TV/1\r\nCSeq: 7\r\n\r\n\
            HTTP/1.1 200 OK\r\nCSeq: 8\r\nContent-Length: 0\r\n\r\n"
        );
    }

    fn request<'a>(body: Option<(&'a str, Vec<u8>)>) -> Request<'a> {
        Request {
            method: "SET_PARAMETER",
            uri: "rtsp://10.0.0.2/1",
            headers: vec![("User-Agent", "Reborn".into())],
            body,
        }
    }

    #[test]
    fn a_request_has_its_cseq_session_headers_and_body() {
        let body = Some(("text/parameters", b"volume: -20.000000\r\n".to_vec()));
        let bytes = encode(&request(body), 5, Some("1"));
        assert_eq!(
            String::from_utf8_lossy(&bytes),
            "SET_PARAMETER rtsp://10.0.0.2/1 RTSP/1.0\r\nCSeq: 5\r\nSession: 1\r\n\
             User-Agent: Reborn\r\nContent-Type: text/parameters\r\nContent-Length: 20\r\n\r\n\
             volume: -20.000000\r\n"
        );
        let plain = encode(&request(None), 1, None);
        assert!(plain.ends_with(b"User-Agent: Reborn\r\n\r\n"));
    }

    #[test]
    fn an_answer_is_read_with_headers_and_body() {
        let text = "RTSP/1.0 200 OK\r\ncseq: 2\r\nTransport: RTP/AVP/UDP;server_port=6000\r\n\
                    Content-Length: 3\r\n\r\nabcRTSP/1.0 453 Not Enough\r\n\r\n";
        let mut reader = BufReader::new(text.as_bytes());
        let first = read_response(&mut reader).unwrap();
        assert_eq!((first.status, first.reason.as_str()), (200, "OK"));
        assert_eq!(first.header("CSeq"), Some("2"));
        assert_eq!(
            first.header("transport"),
            Some("RTP/AVP/UDP;server_port=6000")
        );
        assert_eq!(first.body, b"abc");
        let second = read_response(&mut reader).unwrap();
        assert_eq!((second.status, second.reason.as_str()), (453, "Not Enough"));
        assert!(read_response(&mut reader).is_err());
    }

    #[test]
    fn nonsense_and_oversized_answers_are_refused() {
        let mut junk = BufReader::new("hello\r\n\r\n".as_bytes());
        assert!(read_response(&mut junk).is_err());
        let big = format!(
            "RTSP/1.0 200 OK\r\nContent-Length: {}\r\n\r\n",
            MAX_BODY + 1
        );
        assert!(read_response(&mut BufReader::new(big.as_bytes())).is_err());
        let short = "RTSP/1.0 200 OK\r\nContent-Length: 9\r\n\r\nabc";
        assert!(read_response(&mut BufReader::new(short.as_bytes())).is_err());
    }

    #[test]
    fn a_runaway_line_or_a_flood_of_header_lines_is_refused() {
        // A line that never ends: refused at the limit instead of read to the end.
        let endless = format!("RTSP/1.0 200 OK\r\nX: {}", "a".repeat(MAX_LINE * 4));
        assert!(read_response(&mut BufReader::new(endless.as_bytes())).is_err());
        let status_line = "a".repeat(MAX_LINE * 2);
        assert!(read_response(&mut BufReader::new(status_line.as_bytes())).is_err());
        // Lines with no colon count too.
        let flood = format!(
            "RTSP/1.0 200 OK\r\n{}\r\n",
            "junk\r\n".repeat(MAX_HEADERS + 1)
        );
        assert!(read_response(&mut BufReader::new(flood.as_bytes())).is_err());
        let fine = format!("RTSP/1.0 200 OK\r\n{}\r\n", "X: 1\r\n".repeat(MAX_HEADERS));
        assert!(read_response(&mut BufReader::new(fine.as_bytes())).is_ok());
    }
}
