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
    let mut text = format!(
        "{} {} RTSP/1.0\r\nCSeq: {cseq}\r\n",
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
    Ok(Response {
        status,
        reason,
        headers,
        body,
    })
}

/// The two directions of an encrypted connection, made from the TCP stream.
pub struct Halves {
    pub reader: Box<dyn Read + Send>,
    pub writer: Box<dyn Write + Send>,
}

/// The connection to a receiver.
pub struct Client {
    tcp: TcpStream,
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
    pub fn call(&mut self, mut request: Request<'_>) -> io::Result<Response> {
        for (name, value) in &self.common {
            request.headers.push((name, value.clone()));
        }
        self.cseq += 1;
        let bytes = encode(&request, self.cseq, self.session.as_deref());
        self.writer.write_all(&bytes)?;
        read_response(&mut self.reader)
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
