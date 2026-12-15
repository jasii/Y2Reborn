//! AirPlay 1 & AirPlay 2 video casting client.
//!
//! - AirPlay 1: plain HTTP `POST /play`, `/rate`, `/scrub`, `/stop`, `GET /playback-info` on
//!   port 7000 (or the advertised `_airplay._tcp` port).
//! - AirPlay 2: HAP-authenticated & encrypted control connection via
//!   `raop::airplay2::session::video_control`, sending binary-plist `/play` and `/scrub` /
//!   `/rate` / `/stop` / `/playback-info`.

use crate::raop::airplay2::session::VideoControl;
use crate::raop::airplay2::{self, bplist, Pairing};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::Duration;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const IO_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    AirPlay1,
    AirPlay2,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlaybackInfo {
    pub position_ms: u64,
    pub duration_ms: u64,
    pub paused: bool,
    pub active: bool,
}

pub struct AirPlayVideo {
    mode: Mode,
    address: Ipv4Addr,
    port: u16,
    hap: Option<VideoControl>,
    session_id: String,
    started: bool,
}

impl AirPlayVideo {
    pub fn connect(
        mode: Mode,
        address: Ipv4Addr,
        port: u16,
        pairing: Option<&Pairing>,
    ) -> Result<Self, String> {
        Self::try_connect(mode, address, port, pairing).map_err(|e| e.text())
    }

    /// Preserve pairing challenges until the caller can offer a PIN keyboard.
    pub fn try_connect(
        mode: Mode,
        address: Ipv4Addr,
        port: u16,
        pairing: Option<&Pairing>,
    ) -> Result<Self, airplay2::Error> {
        let hap = match mode {
            Mode::AirPlay1 => None,
            Mode::AirPlay2 => Some(airplay2::session::video_control(address, port, pairing)?),
        };
        let session_id = match &hap {
            Some(control) => control.id.clone(),
            None => airplay2::pairing::uuid()?,
        };
        Ok(Self {
            session_id,
            started: false,
            mode,
            address,
            port,
            hap,
        })
    }

    /// Whether this connection is to the receiver described by the arguments.
    pub fn is_for(&self, mode: Mode, address: Ipv4Addr, port: u16) -> bool {
        self.mode == mode && self.address == address && self.port == port
    }

    /// Probe an existing encrypted session before replacing a film. A failed
    /// probe can safely reconnect because no new /play has been sent.
    pub fn ready_for_replacement(&mut self) -> bool {
        self.started
            && self
                .hap
                .as_mut()
                .is_none_or(|control| control.feedback().is_ok())
    }

    pub fn play(&mut self, url: &str, start_ms: u64, duration_ms: u64) -> Result<(), String> {
        let start_fraction = if duration_ms > 0 {
            (start_ms as f64 / duration_ms as f64).clamp(0.0, 0.99)
        } else {
            0.0
        };
        match self.mode {
            Mode::AirPlay1 => {
                let body =
                    format!("Content-Location: {url}\nStart-Position: {start_fraction:.6}\n");
                self.http_plain("POST", "/play", Some(("text/parameters", body.as_bytes())))?;
            }
            Mode::AirPlay2 => {
                let control = self.hap.as_mut().ok_or("AirPlay 2 session closed")?;
                if !self.started {
                    control.begin().map_err(|e| e.text())?;
                }
                let plist = bplist::encode(&bplist::Value::Dict(vec![
                    (
                        "Content-Location".into(),
                        bplist::Value::String(url.to_owned()),
                    ),
                    (
                        "Start-Position-Seconds".into(),
                        bplist::Value::Real(start_ms as f64 / 1000.0),
                    ),
                    ("uuid".into(), bplist::Value::text(&control.id)),
                    ("streamType".into(), bplist::Value::Int(1)),
                    ("mediaType".into(), bplist::Value::text("file")),
                    ("rate".into(), bplist::Value::Real(1.0)),
                ]));
                self.hap_request(
                    "POST",
                    "/play",
                    Some(("application/x-apple-binary-plist", &plist)),
                )?;
                self.set_rate(true)?;
            }
        }
        self.started = true;
        Ok(())
    }

    pub fn set_rate(&mut self, playing: bool) -> Result<(), String> {
        let rate = if playing { "1.000000" } else { "0.000000" };
        let path = format!("/rate?value={rate}");
        self.send("POST", &path, None)?;
        Ok(())
    }

    pub fn scrub(&mut self, position_ms: u64) -> Result<(), String> {
        let secs = position_ms as f64 / 1000.0;
        let path = format!("/scrub?position={secs:.3}");
        self.send("POST", &path, None)?;
        Ok(())
    }

    pub fn stop(&mut self) -> Result<(), String> {
        self.send("POST", "/stop", None)?;
        Ok(())
    }

    /// Display a JPEG photo on an AirPlay 1 or 2 receiver (`PUT /photo`).
    pub fn show_photo(&mut self, jpeg: &[u8]) -> Result<(), String> {
        self.send("PUT", "/photo", Some(("image/jpeg", jpeg)))?;
        Ok(())
    }

    /// Reopen control after a missed poll. Never repeat /play or a transport command.
    pub fn refresh_playback_info(
        &mut self,
        pairing: Option<&Pairing>,
    ) -> Result<PlaybackInfo, String> {
        if let Some(control) = self.hap.as_mut() {
            control
                .reconnect(self.port, pairing)
                .map_err(|e| e.text())?;
        }
        self.playback_info()
    }

    pub fn playback_info(&mut self) -> Result<PlaybackInfo, String> {
        if let Some(control) = self.hap.as_mut() {
            control.feedback().map_err(|e| e.text())?;
        }
        let body = self.send("GET", "/playback-info", None)?;
        Ok(parse_playback_info(&body))
    }

    fn send(
        &mut self,
        method: &str,
        path: &str,
        body: Option<(&str, &[u8])>,
    ) -> Result<Vec<u8>, String> {
        match self.mode {
            Mode::AirPlay1 => self.http_plain(method, path, body),
            Mode::AirPlay2 => self.hap_request(method, path, body),
        }
    }

    fn hap_request(
        &mut self,
        method: &str,
        path: &str,
        body: Option<(&str, &[u8])>,
    ) -> Result<Vec<u8>, String> {
        let client = self
            .hap
            .as_mut()
            .ok_or_else(|| "AirPlay 2 session closed".to_owned())?;
        let http = matches!(path, "/play" | "/playback-info");
        let mut headers = vec![("X-Apple-Session-ID", client.id.clone())];
        if http {
            headers.push(("Host", format!("{}:{}", self.address, self.port)));
            headers.push(("X-Apple-ProtocolVersion", "1".into()));
            headers.push(("X-Apple-Stream-ID", "1".into()));
        }
        let req = crate::raop::rtsp::Request {
            method,
            uri: path,
            headers,
            body: body.map(|(ctype, b)| (ctype, b.to_vec())),
        };
        let stage = path.split('?').next().unwrap_or("video");
        let reply = if http {
            client.client().http(req)
        } else {
            client.client().call(req)
        }
        .map_err(|e| format!("AirPlay 2 {stage}: {e}"))?;
        if !(200..300).contains(&reply.status) {
            return Err(format!("AirPlay 2 {stage} refused ({})", reply.status));
        }
        Ok(reply.body)
    }

    fn http_plain(
        &self,
        method: &str,
        path: &str,
        body: Option<(&str, &[u8])>,
    ) -> Result<Vec<u8>, String> {
        let addr = SocketAddr::new(std::net::IpAddr::V4(self.address), self.port);
        plain_exchange(addr, &self.session_id, method, path, body)
    }
}

/// Largest AirPlay 1 reply body read.
const MAX_REPLY_BYTES: usize = 8 * 1024 * 1024;

/// One AirPlay 1 HTTP request on its own connection (`Connection: close`). The status line is
/// checked (400 and up is an error, as on the AirPlay 2 path) and the body is read by
/// `Content-Length`, or to the end of the connection when the reply has none.
fn plain_exchange(
    addr: SocketAddr,
    session_id: &str,
    method: &str,
    path: &str,
    body: Option<(&str, &[u8])>,
) -> Result<Vec<u8>, String> {
    let mut stream =
        TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT).map_err(|e| e.to_string())?;
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {}\r\nUser-Agent: MediaControl/1.0\r\n\
         X-Apple-Session-ID: {session_id}\r\nConnection: close\r\n",
        addr
    );
    let payload = body.map_or(&[][..], |(_, bytes)| bytes);
    if let Some((ctype, _)) = body {
        req.push_str(&format!("Content-Type: {ctype}\r\n"));
    }
    req.push_str(&format!("Content-Length: {}\r\n\r\n", payload.len()));
    stream
        .write_all(req.as_bytes())
        .map_err(|e| e.to_string())?;
    stream.write_all(payload).map_err(|e| e.to_string())?;

    let mut raw = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(at) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            break at;
        }
        if raw.len() > 16 * 1024 {
            return Err("AirPlay reply header too long".into());
        }
        match stream.read(&mut chunk) {
            Ok(0) => return Err("AirPlay closed the connection without a reply".into()),
            Ok(n) => raw.extend_from_slice(&chunk[..n]),
            Err(e) => return Err(e.to_string()),
        }
    };
    let head = String::from_utf8_lossy(&raw[..head_end]).into_owned();
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| "AirPlay reply has no status line".to_owned())?;
    if status >= 400 {
        return Err(format!("AirPlay HTTP {status}"));
    }
    let length = head.lines().skip(1).find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.trim()
            .eq_ignore_ascii_case("content-length")
            .then(|| value.trim().parse::<usize>().ok())
            .flatten()
    });
    let mut body = raw[head_end + 4..].to_vec();
    let want = length.unwrap_or(MAX_REPLY_BYTES).min(MAX_REPLY_BYTES);
    while body.len() < want {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => body.extend_from_slice(&chunk[..n]),
            // A reply that promised a length must arrive whole; without one, the
            // connection's end (or a stall) closes the body.
            Err(e) if length.is_some() => return Err(e.to_string()),
            Err(_) => break,
        }
    }
    if length.is_some_and(|l| body.len() < l) {
        return Err("AirPlay reply body cut short".into());
    }
    body.truncate(want);
    Ok(body)
}

/// AirPlay receivers return either XML or a binary property list.
pub fn parse_playback_info(raw: &[u8]) -> PlaybackInfo {
    let binary = raw
        .starts_with(b"bplist00")
        .then(|| bplist::decode(raw).ok())
        .flatten();
    let text = String::from_utf8_lossy(if binary.is_some() { &[] } else { raw });
    let number = |key: &str| match binary.as_ref().and_then(|dict| dict.get(key)) {
        Some(bplist::Value::Int(n)) => Some(*n as f64),
        Some(bplist::Value::Real(n)) if n.is_finite() => Some(*n),
        _ => plist_real(&text, key).filter(|n| n.is_finite()),
    };
    let position_s = number("position").unwrap_or(0.0);
    let duration_s = number("duration").unwrap_or(0.0);
    let rate = number("rate").unwrap_or(1.0);
    let ready = match binary {
        Some(ref dict) => dict.get("readyToPlay").and_then(bplist::Value::as_bool) == Some(true),
        None => text
            .split_once("<key>readyToPlay</key>")
            .is_some_and(|(_, value)| value.trim_start().starts_with("<true")),
    };
    PlaybackInfo {
        position_ms: (position_s.max(0.0) * 1000.0) as u64,
        duration_ms: (duration_s.max(0.0) * 1000.0) as u64,
        paused: rate == 0.0,
        active: ready || duration_s > 0.0 || position_s > 0.0,
    }
}

/// The `<real>` or `<integer>` value that comes right after `<key>key</key>`; a later key's
/// value is never taken for this one.
fn plist_real(xml: &str, key: &str) -> Option<f64> {
    let needle = format!("<key>{key}</key>");
    let start = xml.find(&needle)? + needle.len();
    let rest = xml[start..].trim_start();
    let (tag, after) = if let Some(after) = rest.strip_prefix("<real>") {
        ("</real>", after)
    } else {
        ("</integer>", rest.strip_prefix("<integer>")?)
    };
    let close = after.find(tag)?;
    after[..close].trim().parse::<f64>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_video_status_preserves_pause_and_false_ready_is_inactive() {
        let status = bplist::Value::dict(vec![
            ("position", bplist::Value::Real(12.25)),
            ("duration", bplist::Value::Int(600)),
            ("rate", bplist::Value::Int(0)),
        ]);
        let info = parse_playback_info(&bplist::encode(&status));
        assert!(info.paused && info.active);
        assert_eq!(info.position_ms, 12_250);
        assert_eq!(info.duration_ms, 600_000);
        assert!(!parse_playback_info(b"<key>readyToPlay</key><false/>").active);
    }

    #[test]
    fn parses_airplay_playback_info_plist() {
        let xml = br#"<?xml version="1.0" encoding="UTF-8"?>
        <plist version="1.0"><dict>
            <key>duration</key><real>5400.5</real>
            <key>position</key><real>123.25</real>
            <key>rate</key><real>1.0</real>
            <key>readyToPlay</key><true/>
        </dict></plist>"#;
        let info = parse_playback_info(xml);
        assert_eq!(info.duration_ms, 5_400_500);
        assert_eq!(info.position_ms, 123_250);
        assert!(!info.paused);
        assert!(info.active);
    }

    #[test]
    fn plist_real_reads_the_value_right_after_its_key() {
        let xml = "<dict><key>position</key><true/><key>duration</key><real>9.5</real>\
                   <key>rate</key><integer>0</integer></dict>";
        assert_eq!(
            plist_real(xml, "position"),
            None,
            "not the next key's value"
        );
        assert_eq!(plist_real(xml, "duration"), Some(9.5));
        assert_eq!(plist_real(xml, "rate"), Some(0.0));
        let info = parse_playback_info(xml.as_bytes());
        assert!(info.paused);
        assert_eq!(info.duration_ms, 9500);
    }

    fn serve_once(reply: &'static [u8]) -> (SocketAddr, std::thread::JoinHandle<String>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut seen = Vec::new();
            let mut buf = [0u8; 1024];
            while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = stream.read(&mut buf).expect("read");
                seen.extend_from_slice(&buf[..n]);
            }
            stream.write_all(reply).expect("write");
            // Keep the connection open: a client that waits for EOF would stall.
            std::thread::sleep(Duration::from_millis(1500));
            String::from_utf8_lossy(&seen).into_owned()
        });
        (addr, handle)
    }

    #[test]
    fn plain_exchange_stops_at_content_length_and_asks_for_close() {
        let (addr, handle) = serve_once(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello");
        let started = std::time::Instant::now();
        let body = plain_exchange(addr, "test-id", "GET", "/playback-info", None).expect("reply");
        assert_eq!(body, b"hello");
        assert!(started.elapsed() < Duration::from_millis(1200));
        let request = handle.join().expect("server");
        assert!(request.contains("Connection: close\r\n"), "{request}");
    }

    #[test]
    fn plain_exchange_fails_on_http_error_status() {
        let (addr, handle) = serve_once(b"HTTP/1.1 500 Oops\r\nContent-Length: 4\r\n\r\nbody");
        let err = plain_exchange(
            addr,
            "test-id",
            "POST",
            "/play",
            Some(("text/parameters", b"x")),
        );
        assert_eq!(err, Err("AirPlay HTTP 500".to_owned()));
        let _ = handle.join();
    }
}
