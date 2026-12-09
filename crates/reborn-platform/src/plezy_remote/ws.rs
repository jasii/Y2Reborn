//! Minimal RFC 6455 WebSocket client for Plezy's `/ws` route: masked client frames,
//! unfragmented or continued server frames, no extensions (Plezy turns compression off).

use super::Error;
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

const GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
/// Largest message accepted; Plezy's commands are a few hundred bytes.
const MAX_MESSAGE: usize = 64 * 1024;
const MAX_HEADER: usize = 8 * 1024;
const OP_CONT: u8 = 0;
const OP_TEXT: u8 = 1;
const OP_BINARY: u8 = 2;
const OP_CLOSE: u8 = 8;
const OP_PING: u8 = 9;
const OP_PONG: u8 = 10;

#[derive(Debug, PartialEq, Eq)]
pub enum Message {
    Text(String),
    Binary(Vec<u8>),
    /// The peer closed, with its close code when it gave one.
    Close(Option<u16>),
}

/// One raw frame parsed from the front of a buffer.
#[derive(Debug, PartialEq, Eq)]
pub struct Frame {
    pub fin: bool,
    pub opcode: u8,
    pub payload: Vec<u8>,
}

pub struct WebSocket {
    stream: TcpStream,
    buf: Vec<u8>,
    partial: Option<(u8, Vec<u8>)>,
}

fn net(e: std::io::Error) -> Error {
    Error::Network(e.to_string())
}

/// `Sec-WebSocket-Accept` for a key.
pub fn accept_for(key: &str) -> String {
    let digest = openssl::sha::sha1(format!("{key}{GUID}").as_bytes());
    openssl::base64::encode_block(&digest)
}

/// A masked client frame.
pub fn encode_frame(opcode: u8, payload: &[u8], mask: [u8; 4]) -> Vec<u8> {
    let mut out = vec![0x80 | opcode];
    let len = payload.len();
    if len < 126 {
        out.push(0x80 | len as u8);
    } else if let Ok(short) = u16::try_from(len) {
        out.push(0x80 | 126);
        out.extend_from_slice(&short.to_be_bytes());
    } else {
        out.push(0x80 | 127);
        out.extend_from_slice(&(len as u64).to_be_bytes());
    }
    out.extend_from_slice(&mask);
    out.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    out
}

/// Parse one frame from the front of `buf`: `Ok(None)` when more bytes are needed.
pub fn parse_frame(buf: &[u8]) -> Result<Option<(Frame, usize)>, Error> {
    if buf.len() < 2 {
        return Ok(None);
    }
    let fin = buf[0] & 0x80 != 0;
    let opcode = buf[0] & 0x0f;
    let masked = buf[1] & 0x80 != 0;
    let (len, mut at) = match buf[1] & 0x7f {
        126 => match buf.get(2..4) {
            Some(b) => (usize::from(u16::from_be_bytes([b[0], b[1]])), 4),
            None => return Ok(None),
        },
        127 => match buf.get(2..10) {
            Some(b) => {
                let mut raw = [0u8; 8];
                raw.copy_from_slice(b);
                (
                    usize::try_from(u64::from_be_bytes(raw)).unwrap_or(usize::MAX),
                    10,
                )
            }
            None => return Ok(None),
        },
        n => (usize::from(n), 2),
    };
    if len > MAX_MESSAGE {
        return Err(Error::Protocol("WebSocket frame too large".into()));
    }
    let mut mask = [0u8; 4];
    if masked {
        let Some(m) = buf.get(at..at + 4) else {
            return Ok(None);
        };
        mask.copy_from_slice(m);
        at += 4;
    }
    let Some(body) = buf.get(at..at + len) else {
        return Ok(None);
    };
    let payload = if masked {
        body.iter()
            .enumerate()
            .map(|(i, b)| b ^ mask[i % 4])
            .collect()
    } else {
        body.to_vec()
    };
    Ok(Some((
        Frame {
            fin,
            opcode,
            payload,
        },
        at + len,
    )))
}

/// Status code and `Sec-WebSocket-Accept` of an HTTP upgrade reply head.
pub fn parse_upgrade_reply(head: &str) -> (u16, Option<String>) {
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    let accept = lines.find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.trim()
            .eq_ignore_ascii_case("sec-websocket-accept")
            .then(|| v.trim().to_owned())
    });
    (status, accept)
}

fn random4() -> Result<[u8; 4], Error> {
    let mut m = [0u8; 4];
    openssl::rand::rand_bytes(&mut m).map_err(|e| Error::Crypto(e.to_string()))?;
    Ok(m)
}

impl WebSocket {
    /// Connect to `ws://addr/ws` and finish the upgrade.
    pub fn connect(addr: SocketAddr, timeout: Duration) -> Result<Self, Error> {
        let stream = TcpStream::connect_timeout(&addr, timeout).map_err(net)?;
        stream.set_read_timeout(Some(timeout)).map_err(net)?;
        stream.set_write_timeout(Some(timeout)).map_err(net)?;
        let _ = stream.set_nodelay(true);
        let mut key_raw = [0u8; 16];
        openssl::rand::rand_bytes(&mut key_raw).map_err(|e| Error::Crypto(e.to_string()))?;
        let key = openssl::base64::encode_block(&key_raw);
        let request = format!(
            "GET /ws HTTP/1.1\r\nHost: {addr}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
        );
        let mut ws = Self {
            stream,
            buf: Vec::new(),
            partial: None,
        };
        ws.stream.write_all(request.as_bytes()).map_err(net)?;
        let head = ws.read_head(timeout)?;
        let (status, accept) = parse_upgrade_reply(&head);
        match status {
            101 => {}
            429 => return Err(Error::LockedOut),
            0 => return Err(Error::Protocol("not an HTTP reply".into())),
            other => return Err(Error::Protocol(format!("WebSocket upgrade HTTP {other}"))),
        }
        if accept.as_deref() != Some(accept_for(&key).as_str()) {
            return Err(Error::Protocol("bad Sec-WebSocket-Accept".into()));
        }
        Ok(ws)
    }

    fn read_head(&mut self, timeout: Duration) -> Result<String, Error> {
        let deadline = Instant::now() + timeout;
        let mut chunk = [0u8; 1024];
        loop {
            if let Some(end) = self.buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&self.buf[..end]).into_owned();
                self.buf.drain(..end + 4);
                return Ok(head);
            }
            if self.buf.len() > MAX_HEADER || Instant::now() > deadline {
                return Err(Error::Protocol("no WebSocket upgrade reply".into()));
            }
            let n = self.stream.read(&mut chunk).map_err(net)?;
            if n == 0 {
                return Err(Error::Closed);
            }
            self.buf.extend_from_slice(&chunk[..n]);
        }
    }

    pub fn set_read_timeout(&self, timeout: Duration) -> Result<(), Error> {
        self.stream.set_read_timeout(Some(timeout)).map_err(net)
    }

    fn send(&mut self, opcode: u8, payload: &[u8]) -> Result<(), Error> {
        let frame = encode_frame(opcode, payload, random4()?);
        self.stream.write_all(&frame).map_err(net)
    }

    pub fn send_text(&mut self, text: &str) -> Result<(), Error> {
        self.send(OP_TEXT, text.as_bytes())
    }

    pub fn send_binary(&mut self, data: &[u8]) -> Result<(), Error> {
        self.send(OP_BINARY, data)
    }

    pub fn close(&mut self) {
        let _ = self.send(OP_CLOSE, &1000u16.to_be_bytes());
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }

    /// The next whole message, or `Ok(None)` when none arrived within the read timeout.
    /// Pings are answered here.
    pub fn recv(&mut self) -> Result<Option<Message>, Error> {
        loop {
            while let Some((frame, used)) = parse_frame(&self.buf)? {
                self.buf.drain(..used);
                if let Some(message) = self.take_frame(frame)? {
                    return Ok(Some(message));
                }
            }
            let mut chunk = [0u8; 4096];
            match self.stream.read(&mut chunk) {
                Ok(0) => return Ok(Some(Message::Close(None))),
                Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                    return Ok(None)
                }
                Err(e) => return Err(net(e)),
            }
        }
    }

    fn take_frame(&mut self, frame: Frame) -> Result<Option<Message>, Error> {
        match frame.opcode {
            OP_PING => {
                self.send(OP_PONG, &frame.payload)?;
                Ok(None)
            }
            OP_PONG => Ok(None),
            OP_CLOSE => {
                let code = frame
                    .payload
                    .get(..2)
                    .map(|b| u16::from_be_bytes([b[0], b[1]]));
                Ok(Some(Message::Close(code)))
            }
            OP_TEXT | OP_BINARY if frame.fin => Ok(Some(finish(frame.opcode, frame.payload))),
            OP_TEXT | OP_BINARY => {
                self.partial = Some((frame.opcode, frame.payload));
                Ok(None)
            }
            OP_CONT => {
                let Some((opcode, mut data)) = self.partial.take() else {
                    return Err(Error::Protocol(
                        "WebSocket continuation without start".into(),
                    ));
                };
                data.extend_from_slice(&frame.payload);
                if data.len() > MAX_MESSAGE {
                    return Err(Error::Protocol("WebSocket message too large".into()));
                }
                if frame.fin {
                    Ok(Some(finish(opcode, data)))
                } else {
                    self.partial = Some((opcode, data));
                    Ok(None)
                }
            }
            other => Err(Error::Protocol(format!("WebSocket opcode {other}"))),
        }
    }
}

fn finish(opcode: u8, data: Vec<u8>) -> Message {
    if opcode == OP_TEXT {
        Message::Text(String::from_utf8_lossy(&data).into_owned())
    } else {
        Message::Binary(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accept_matches_rfc6455_example() {
        assert_eq!(
            accept_for("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[test]
    fn frames_round_trip_with_mask_and_lengths() {
        for len in [0usize, 5, 125, 126, 300, 70_000 / 2] {
            let payload: Vec<u8> = (0..len).map(|i| i as u8).collect();
            let raw = encode_frame(OP_BINARY, &payload, [1, 2, 3, 4]);
            let (frame, used) = parse_frame(&raw).expect("parse").expect("whole");
            assert_eq!(used, raw.len());
            assert!(frame.fin);
            assert_eq!(frame.opcode, OP_BINARY);
            assert_eq!(frame.payload, payload);
            assert_eq!(parse_frame(&raw[..raw.len() - 1]).expect("parse"), None);
        }
    }

    #[test]
    fn parses_unmasked_server_close() {
        let raw = [0x88, 0x02, 0x0f, 0xa3];
        let (frame, used) = parse_frame(&raw).expect("parse").expect("whole");
        assert_eq!((frame.opcode, used), (OP_CLOSE, 4));
        assert_eq!(frame.payload, vec![0x0f, 0xa3]);
    }

    #[test]
    fn reads_upgrade_reply() {
        let head = "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\
sec-websocket-accept: abc=";
        assert_eq!(parse_upgrade_reply(head), (101, Some("abc=".into())));
        assert_eq!(parse_upgrade_reply("HTTP/1.1 429 Too Many"), (429, None));
    }
}
