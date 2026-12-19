//! AirPlay 1 & AirPlay 2 video casting client.
//!
//! - AirPlay 1: plain HTTP `POST /play`, `/rate`, `/scrub`, `/stop`, `GET /playback-info` on
//!   port 7000 (or the advertised `_airplay._tcp` port).
//! - AirPlay 2 uses encrypted HAP control for binary-plist /play or a
//!   type 130 remote-control queue (see remote). JPEG uses PUT /photo.

mod remote;
use crate::raop::airplay2::session::VideoControl;
use crate::raop::airplay2::{self, bplist, Pairing};
pub(crate) use remote::{terminal_for, Terminal};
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
    pub has_position: bool,
    pub has_rate: bool,
    pub seek_ack_ms: Option<u64>,
    pub duration_ms: u64,
    pub paused: bool,
    pub active: bool,
    pub loading: bool,
    pub failed: bool,
    pub error_code: Option<i64>,
    pub ended: bool,
    pub stopped: bool,
    pub empty: bool,
}

pub struct AirPlayVideo {
    mode: Mode,
    address: Ipv4Addr,
    port: u16,
    hap: Option<VideoControl>,
    session_id: String,
    started: bool,
    remote: Option<remote::Remote>,
    cached_photo: Option<([u8; 32], String)>,
    cache_disabled: bool,
    screen_reason: Option<String>,
    photo_status: Option<(u16, u16)>,
}

// tvOS can accept /play without fetching the URL (pyatv #2846).
// A v2-only TV (including LG) always uses the queue, even with a stale profile.
fn queue_first(features: u64, apple: bool, preference: Option<bool>) -> bool {
    let modern = features & (1 << 49) != 0;
    let legacy = features & 1 != 0;
    (modern && !legacy)
        || ((modern || (apple && features & (1 << 38) != 0)) && preference.unwrap_or(apple))
}

impl AirPlayVideo {
    /// A worker may miss the UI's normal status poll during a slow operation.
    pub fn keep_alive(&mut self) -> Result<(), String> {
        if let Some(c) = &mut self.hap {
            c.feedback().map_err(|e| e.text())?;
        }
        Ok(())
    }

    pub fn uses_queue(&self) -> bool {
        self.remote.is_some()
    }

    pub fn is_apple_tv(&self) -> bool {
        self.hap
            .as_ref()
            .is_some_and(|c| c.info.model.starts_with("AppleTV"))
    }

    pub fn play_movie(
        &mut self,
        url: &str,
        start_ms: u64,
        duration_ms: u64,
        hints: &crate::cast_discovery::VideoHints,
    ) -> Result<(), String> {
        self.start_url(url, start_ms, duration_ms, hints, true)
    }

    /// Upgrade an idle legacy session without re-pairing or sending a late /stop.
    pub fn upgrade_movie(&mut self, url: &str, start: u64, duration: u64) -> Result<(), String> {
        self.start_remote(url, start, duration)
    }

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
            remote: None,
            cached_photo: None,
            cache_disabled: false,
            screen_reason: None,
            photo_status: None,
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
            && self.remote.is_none()
            && self
                .hap
                .as_mut()
                .is_none_or(|control| control.feedback().is_ok())
    }

    pub fn play(&mut self, url: &str, start_ms: u64, duration_ms: u64) -> Result<(), String> {
        self.play_discovered(url, start_ms, duration_ms, &Default::default())
    }

    /// Prefer live receiver information and fill missing fields from DNS-SD.
    pub fn play_discovered(
        &mut self,
        url: &str,
        start_ms: u64,
        duration_ms: u64,
        hints: &crate::cast_discovery::VideoHints,
    ) -> Result<(), String> {
        self.start_url(url, start_ms, duration_ms, hints, false)
    }

    fn start_url(
        &mut self,
        url: &str,
        start_ms: u64,
        duration_ms: u64,
        hints: &crate::cast_discovery::VideoHints,
        movie: bool,
    ) -> Result<(), String> {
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
                    self.session_id.clone_from(&control.id);
                }
                if control.info.device_id.is_empty() {
                    control.info.device_id = hints.device_id.clone().unwrap_or_default();
                }
                if !control.info.has(49) && !control.info.has(0) {
                    control.info.features |= hints.features & ((1 << 49) | 1);
                }
                let apple = movie && (hints.apple_tv || control.info.model.starts_with("AppleTV"));
                let features = control.info.features
                    | if apple {
                        hints.features & ((1 << 49) | (1 << 38))
                    } else {
                        0
                    };
                if queue_first(
                    features,
                    apple,
                    if movie { hints.prefer_queue } else { None },
                ) {
                    if features & 1 == 0 {
                        return self.start_remote(url, start_ms, duration_ms);
                    }
                    if !control.info.device_id.is_empty() && control.client().has_events() {
                        if let Some(remote) =
                            remote::Remote::start(control, url, start_ms, duration_ms)?
                        {
                            self.remote = Some(remote);
                            self.started = true;
                            return Ok(());
                        }
                    }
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
                let response = self.hap_exchange(
                    "POST",
                    "/play",
                    Some(("application/x-apple-binary-plist", &plist)),
                    true,
                )?;
                // Only an explicit unsupported endpoint permits a second start.
                if matches!(response.status, 404 | 405 | 501) {
                    return self.start_remote(url, start_ms, duration_ms);
                }
                check_status("/play", response)?;
                self.set_rate(true)?;
            }
        }
        self.started = true;
        Ok(())
    }

    pub fn set_rate(&mut self, playing: bool) -> Result<(), String> {
        if let Some(remote) = &mut self.remote {
            return remote.rate(self.hap.as_mut().ok_or("AirPlay session closed")?, playing);
        }
        let rate = if playing { "1.000000" } else { "0.000000" };
        let path = format!("/rate?value={rate}");
        self.send("POST", &path, None)?;
        Ok(())
    }

    pub fn scrub(&mut self, position_ms: u64) -> Result<(), String> {
        if let Some(remote) = &mut self.remote {
            return remote.seek(
                self.hap.as_mut().ok_or("AirPlay session closed")?,
                position_ms,
            );
        }
        let secs = position_ms as f64 / 1000.0;
        let path = format!("/scrub?position={secs:.3}");
        self.send("POST", &path, None)?;
        Ok(())
    }

    pub fn stop(&mut self) -> Result<(), String> {
        if self.remote.take().is_some() || self.mirroring() {
            self.hap = None;
            self.started = false;
            return Ok(());
        }
        self.send("POST", "/stop", None)?;
        Ok(())
    }

    pub fn photo_status(&self) -> Option<(u16, u16)> {
        self.photo_status
    }

    pub fn mirroring(&self) -> bool {
        self.hap.as_ref().is_some_and(VideoControl::mirroring)
    }

    pub fn photo_flags(&self, hints: &crate::cast_discovery::VideoHints) -> u64 {
        hints.features | self.hap.as_ref().map_or(0, |c| c.info.features)
    }
    pub fn screen_reason(&self) -> Option<&str> {
        self.screen_reason.as_deref()
    }
    /// A legacy photo refusal alone never opts a speaker or a third-party TV into screen mode.
    pub fn can_mirror_photo(&self, hints: &crate::cast_discovery::VideoHints) -> bool {
        self.hap.as_ref().is_some_and(|control| {
            (hints.apple_tv
                || self.is_apple_tv()
                || hints.photo_mode == crate::cast_discovery::PhotoMode::Mirror)
                && (control.info.has(7) || hints.features & (1 << 7) != 0)
        })
    }

    /// False means a fresh control connection is ready for the movie fallback.
    /// Do not replay an authentication or access failure as a movie.
    pub fn mirror_photo(
        &mut self,
        config: &[u8],
        size: (u32, u32),
        idr: &[u8],
        pairing: Option<&Pairing>,
    ) -> Result<bool, String> {
        let control = self.hap.as_mut().ok_or("No paired screen session")?;
        let result = control.send_screen(config, size, idr);
        self.screen_result(result, pairing, "Screen setup failed")
    }

    pub fn probe_screen(&mut self, pairing: Option<&Pairing>) -> Result<Option<bool>, String> {
        let result = self
            .hap
            .as_mut()
            .ok_or("No screen session")?
            .screen_heartbeat(true);
        match result {
            Ok(refresh) => Ok(Some(refresh)),
            Err(e) => self
                .screen_result(Err(e), pairing, "Screen dropped")
                .map(|_| None),
        }
    }

    fn screen_result(
        &mut self,
        result: Result<(), airplay2::Error>,
        pairing: Option<&Pairing>,
        stage: &str,
    ) -> Result<bool, String> {
        use airplay2::Error;
        let reason = match result {
            Ok(()) => return Ok(true),
            Err(
                e @ (Error::Busy
                | Error::Unpaired
                | Error::PinNeeded
                | Error::WrongPin
                | Error::PairingRefused
                | Error::Refused {
                    status: 401 | 403 | 470,
                    ..
                }),
            ) => return Err(e.text()),
            Err(Error::Refused { status, .. }) => format!("Screen {status}"),
            Err(_) => stage.into(),
        };
        // SETUP may have committed the old session to screen mode.
        self.hap = None;
        let status = self.photo_status;
        *self = Self::connect(self.mode, self.address, self.port, pairing)?;
        self.photo_status = status;
        self.screen_reason = Some(reason);
        Ok(false)
    }

    pub fn refresh_photo(
        &mut self,
        config: &[u8],
        size: (u32, u32),
        idr: &[u8],
    ) -> Result<(), String> {
        self.hap
            .as_mut()
            .ok_or("No screen session")?
            .send_screen(config, size, idr)
            .map_err(|e| e.text())
    }

    pub fn screen_heartbeat(&mut self, feedback: bool) -> Result<bool, String> {
        self.hap
            .as_mut()
            .ok_or("No screen session")?
            .screen_heartbeat(feedback)
            .map_err(|e| e.text())
    }

    /// Display a JPEG photo on an AirPlay 1 or 2 receiver (`PUT /photo`).
    pub fn show_photo(&mut self, jpeg: &[u8]) -> Result<(), String> {
        if self.try_photo(jpeg)? {
            Ok(())
        } else {
            Err("AirPlay receiver declined photos".into())
        }
    }

    /// False means the endpoint or image format was explicitly refused.
    pub fn try_photo(&mut self, jpeg: &[u8]) -> Result<bool, String> {
        if let Some((_, key)) = self
            .cached_photo
            .take()
            .filter(|(digest, _)| *digest == openssl::sha::sha256(jpeg))
        {
            let code = self.photo_request(&[], &key, Some("displayCached"), true)?;
            if (200..300).contains(&code) {
                return Ok(true);
            }
            if !matches!(code, 404 | 405 | 412 | 501) {
                return Err(format!("Photo cache refused ({code})"));
            }
            self.cache_disabled = true;
        }
        let key = airplay2::pairing::uuid().map_err(|e| e.text())?;
        let http = self.photo_request(jpeg, &key, None, true)?;
        let code = if self.mode == Mode::AirPlay2 && matches!(http, 404 | 405 | 501) {
            self.photo_request(jpeg, &key, None, false)?
        } else {
            http
        };
        self.photo_status = Some((http, code));
        match code {
            200..=299 => Ok(true),
            404 | 405 | 413 | 415 | 501 => Ok(false),
            _ => Err(format!("AirPlay /photo refused ({code})")),
        }
    }

    /// One pending asset per session. A failed optimization must not end the current slide.
    pub fn preload_photo(&mut self, jpeg: &[u8], flags: u64) {
        const CACHE: u64 = (1 << 1) | (1 << 13);
        if self.cache_disabled || flags & CACHE != CACHE || jpeg.is_empty() {
            return;
        }
        let Ok(key) = airplay2::pairing::uuid() else {
            return;
        };
        if matches!(
            self.photo_request(jpeg, &key, Some("cacheOnly"), true),
            Ok(200..=299)
        ) {
            self.cached_photo = Some((openssl::sha::sha256(jpeg), key));
        } else {
            self.cached_photo = None;
            self.cache_disabled = true;
        }
    }

    fn photo_request(
        &mut self,
        jpeg: &[u8],
        key: &str,
        action: Option<&'static str>,
        http: bool,
    ) -> Result<u16, String> {
        let mut headers = vec![("X-Apple-AssetKey", key.to_owned())];
        if action != Some("cacheOnly") {
            headers.push(("X-Apple-Transition", "None".into()));
        }
        if let Some(value) = action {
            headers.push(("X-Apple-AssetAction", value.into()));
        }
        let body = (!jpeg.is_empty()).then_some(("image/jpeg", jpeg));
        if self.mode == Mode::AirPlay2 {
            self.hap_request("PUT", "/photo", body, http, headers)
                .map(|response| response.status)
        } else {
            let addr = SocketAddr::from((self.address, self.port));
            plain_request(addr, &self.session_id, "PUT", "/photo", body, headers).map(|r| r.0)
        }
    }

    /// Reopen control after a missed poll. Never repeat /play or a transport command.
    pub fn refresh_playback_info(
        &mut self,
        pairing: Option<&Pairing>,
    ) -> Result<PlaybackInfo, String> {
        if self.remote.is_some() {
            // A type 130 stream belongs to the original connection.
            return self.playback_info();
        }
        if let Some(control) = self.hap.as_mut() {
            control
                .reconnect(self.port, pairing)
                .map_err(|e| e.text())?;
        }
        self.playback_info()
    }

    pub fn playback_info(&mut self) -> Result<PlaybackInfo, String> {
        if let Some(remote) = &mut self.remote {
            let control = self.hap.as_mut().ok_or("AirPlay session closed")?;
            let finished = |end: Terminal| {
                Ok(PlaybackInfo {
                    ended: end == Terminal::Ended,
                    stopped: end == Terminal::Stopped,
                    failed: end == Terminal::Failed,
                    ..Default::default()
                })
            };
            if let Some(end) = control.client().terminal() {
                return finished(end);
            }
            let result = control
                .feedback()
                .map_err(|e| e.text())
                .and_then(|_| remote.poll(control));
            return control.client().terminal().map_or(result, finished);
        }
        let body = match self.mode {
            Mode::AirPlay1 => self.http_plain("GET", "/playback-info", None)?,
            Mode::AirPlay2 => check_status("/playback-info", self.paired_status()?)?,
        };
        Ok(parse_playback_info(&body))
    }

    fn paired_status(&mut self) -> Result<crate::raop::rtsp::Response, String> {
        self.keep_alive()?;
        self.hap_exchange("GET", "/playback-info", None, true)
    }

    /// Only for an unconfirmed Apple TV /play. Some tvOS releases accept
    /// the load but refuse status. None permits one queue attempt.
    pub fn probe_movie(&mut self) -> Result<Option<PlaybackInfo>, String> {
        if self.mode != Mode::AirPlay2 || self.uses_queue() {
            return self.playback_info().map(Some);
        }
        let reply = self.paired_status()?;
        if matches!(reply.status, 403 | 500) {
            return Ok(None);
        }
        Ok(Some(parse_playback_info(&check_status(
            "/playback-info",
            reply,
        )?)))
    }

    fn send(
        &mut self,
        method: &str,
        path: &str,
        body: Option<(&str, &[u8])>,
    ) -> Result<Vec<u8>, String> {
        match self.mode {
            Mode::AirPlay1 => self.http_plain(method, path, body),
            Mode::AirPlay2 => check_status(path, self.hap_exchange(method, path, body, false)?),
        }
    }

    fn start_remote(&mut self, url: &str, start: u64, duration: u64) -> Result<(), String> {
        let control = self.hap.as_mut().ok_or("AirPlay session closed")?;
        self.remote = Some(
            remote::Remote::start(control, url, start, duration)?
                .ok_or("AirPlay play queue unsupported")?,
        );
        self.started = true;
        Ok(())
    }

    fn hap_exchange(
        &mut self,
        method: &str,
        path: &str,
        body: Option<(&str, &[u8])>,
        http: bool,
    ) -> Result<crate::raop::rtsp::Response, String> {
        self.hap_request(method, path, body, http, Vec::new())
    }
    fn hap_request(
        &mut self,
        method: &str,
        path: &str,
        body: Option<(&str, &[u8])>,
        http: bool,
        mut headers: Vec<(&'static str, String)>,
    ) -> Result<crate::raop::rtsp::Response, String> {
        let client = self.hap.as_mut().ok_or("AirPlay 2 session closed")?;
        headers.push(("X-Apple-Session-ID", client.id.clone()));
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
        Ok(reply)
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

fn check_status(path: &str, reply: crate::raop::rtsp::Response) -> Result<Vec<u8>, String> {
    let stage = path.split('?').next().unwrap_or("video");
    if !(200..300).contains(&reply.status) {
        return Err(format!("AirPlay 2 {stage} refused ({})", reply.status));
    }
    Ok(reply.body)
}

/// Largest AirPlay 1 reply body read.
const MAX_REPLY_BYTES: usize = 8 * 1024 * 1024;

/// One AirPlay 1 HTTP request on its own connection (`Connection: close`). The status line is
/// checked (only 2xx succeeds, as on the AirPlay 2 path) and the body is read by
/// `Content-Length`, or to the end of the connection when the reply has none.
fn plain_exchange(
    addr: SocketAddr,
    session_id: &str,
    method: &str,
    path: &str,
    body: Option<(&str, &[u8])>,
) -> Result<Vec<u8>, String> {
    let (status, bytes) = plain_request(addr, session_id, method, path, body, Vec::new())?;
    if !(200..300).contains(&status) {
        return Err(format!("AirPlay HTTP {status}"));
    }
    Ok(bytes)
}
fn plain_request(
    addr: SocketAddr,
    session_id: &str,
    method: &str,
    path: &str,
    body: Option<(&str, &[u8])>,
    headers: Vec<(&'static str, String)>,
) -> Result<(u16, Vec<u8>), String> {
    let mut stream =
        TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT).map_err(|e| e.to_string())?;
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {}\r\nUser-Agent: MediaControl/1.0\r\n\
         X-Apple-Session-ID: {session_id}\r\nConnection: close\r\n",
        addr
    );
    for (name, value) in headers {
        req.push_str(&format!("{name}: {value}\r\n"));
    }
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
    if !(200..300).contains(&status) {
        return Ok((status, Vec::new()));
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
    Ok((status, body))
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
    let position = number("position").filter(|p| *p >= 0.0);
    let position_s = position.unwrap_or_default();
    let duration_s = number("duration").unwrap_or(0.0);
    let rate = number("rate");
    let ready = match binary {
        Some(ref dict) => dict.get("readyToPlay").and_then(bplist::Value::as_bool),
        None => text
            .split_once("<key>readyToPlay</key>")
            .and_then(|(_, value)| {
                let value = value.trim_start();
                if value.starts_with("<true") {
                    Some(true)
                } else if value.starts_with("<false") {
                    Some(false)
                } else {
                    None
                }
            }),
    };
    let string = |key: &str| {
        if let Some(v) = binary.as_ref() {
            return v.get(key).and_then(bplist::Value::as_str);
        }
        let (_, tail) = text.split_once(&format!("<key>{key}</key>"))?;
        Some(
            tail.trim_start()
                .strip_prefix("<string>")?
                .split_once("</string>")?
                .0,
        )
    };
    let state = string("playbackState").or_else(|| string("state"));
    // Only surface the numeric code. Receiver error descriptions may include a signed URL.
    let error = binary.as_ref().and_then(|dict| dict.get("error"));
    let xml_error = text.split_once("<key>error</key>").and_then(|(_, rest)| {
        rest.trim_start()
            .strip_prefix("<dict>")
            .and_then(|s| s.split_once("</dict>"))
            .map(|(s, _)| s)
    });
    let error_code = error
        .and_then(|e| e.get("code"))
        .and_then(bplist::Value::as_int)
        .or_else(|| {
            xml_error
                .and_then(|s| plist_real(s, "code"))
                .map(|n| n as i64)
        });
    let failed = matches!(state, Some("failed" | "error"))
        || matches!(error, Some(bplist::Value::Dict(_)))
        || xml_error.is_some();
    let stopped = state == Some("stopped") || failed;
    let ended = stopped && string("reason") == Some("ended");
    let empty = matches!(&binary,Some(bplist::Value::Dict(items)) if items.is_empty())
        || text.split_once("<dict").is_some_and(|(_, tail)| {
            let tail = tail.trim_start();
            tail.starts_with("/>")
                || tail
                    .strip_prefix('>')
                    .is_some_and(|inner| inner.trim_start().starts_with("</dict>"))
        });
    PlaybackInfo {
        position_ms: (position_s.max(0.0) * 1000.0) as u64,
        duration_ms: (duration_s.max(0.0) * 1000.0) as u64,
        has_position: position.is_some(),
        has_rate: rate.is_some() || matches!(state, Some("playing" | "paused")),
        paused: state == Some("paused") || rate == Some(0.0),
        seek_ack_ms: None,
        ended,
        stopped: stopped && !ended,
        empty,
        failed,
        error_code,
        loading: !stopped
            && (ready == Some(false) || matches!(state, Some("loading" | "buffering"))),
        active: !stopped
            && ready != Some(false)
            && !matches!(state, Some("loading" | "buffering"))
            && (ready == Some(true)
                || position.is_some()
                || (duration_s > 0.0 && rate.is_some())
                || matches!(state, Some("playing" | "paused"))),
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
    fn binary_video_error_is_not_buffering_or_completion() {
        let status = bplist::Value::dict(vec![
            ("readyToPlay", bplist::Value::Bool(false)),
            (
                "error",
                bplist::Value::dict(vec![("code", bplist::Value::Int(-11850))]),
            ),
        ]);
        let info = parse_playback_info(&bplist::encode(&status));
        assert_eq!(info.error_code, Some(-11850));
        assert!(info.failed && !info.loading && !info.ended && !info.active);
    }

    #[test]
    fn legacy_completion_requires_a_reason() {
        for (reason, ended) in [("ended", true), ("interrupted", false)] {
            let xml = format!(
                "<key>state</key><string>stopped</string>\
                 <key>reason</key><string>{reason}</string>"
            );
            let status = parse_playback_info(xml.as_bytes());
            assert_eq!((status.ended, status.stopped), (ended, !ended));
        }
        assert!(!parse_playback_info(b"<dict/>").ended);
        assert!(!parse_playback_info(b"invalid").empty);
        assert!(!parse_playback_info(b"<dict><key>metadata</key><dict/></dict>").empty);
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
    fn redirect_is_not_a_photo_acknowledgement() {
        let (addr, handle) = serve_once(b"HTTP/1.1 302 Found\r\nContent-Length: 0\r\n\r\n");
        assert_eq!(
            plain_exchange(addr, "session", "PUT", "/photo", None),
            Err("AirPlay HTTP 302".into())
        );
        handle.join().unwrap();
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

#[test]
fn movie_route_respects_lg_and_apple_capabilities() {
    let queue = 1 << 49;
    assert!(queue_first(queue, false, Some(false)));
    assert!(queue_first(queue | 1, true, None));
    assert!(!queue_first(queue | 1, false, None));
    assert!(!queue_first(queue | 1, true, Some(false)));
    assert!(!queue_first(1, true, Some(true)));
    assert!(queue_first(1 | (1 << 38), true, None));
}
