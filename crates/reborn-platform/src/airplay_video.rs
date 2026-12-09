//! AirPlay 1 & AirPlay 2 video casting client.
//!
//! - AirPlay 1: plain HTTP `POST /play`, `/rate`, `/scrub`, `/stop`, `GET /playback-info` on
//!   port 7000 (or the advertised `_airplay._tcp` port).
//! - AirPlay 2: HAP-authenticated & encrypted control connection via
//!   `raop::airplay2::session::open_control`, sending binary-plist `/play` and `/scrub` /
//!   `/rate` / `/stop` / `/playback-info`.

use crate::raop::airplay2::{self, bplist, Pairing};
use crate::raop::rtsp::Client;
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
    hap: Option<Client>,
}

impl AirPlayVideo {
    pub fn connect(
        mode: Mode,
        address: Ipv4Addr,
        port: u16,
        pairing: Option<&Pairing>,
    ) -> Result<Self, String> {
        let hap = match mode {
            Mode::AirPlay1 => None,
            Mode::AirPlay2 => {
                let client = airplay2::session::open_control(address, port, pairing)
                    .map_err(|e| e.text())?;
                Some(client)
            }
        };
        Ok(Self {
            mode,
            address,
            port,
            hap,
        })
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
                let plist = bplist::encode(&bplist::Value::Dict(vec![
                    (
                        "Content-Location".into(),
                        bplist::Value::String(url.to_owned()),
                    ),
                    ("Start-Position".into(), bplist::Value::Real(start_fraction)),
                    ("rate".into(), bplist::Value::Real(1.0)),
                ]));
                self.hap_request(
                    "POST",
                    "/play",
                    Some(("application/x-apple-binary-plist", &plist)),
                )?;
            }
        }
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

    pub fn playback_info(&mut self) -> Result<PlaybackInfo, String> {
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
        let req = crate::raop::rtsp::Request {
            method,
            uri: path,
            headers: Vec::new(),
            body: body.map(|(ctype, b)| (ctype, b.to_vec())),
        };
        let reply = client
            .call(req)
            .map_err(|e| format!("AirPlay 2 error: {e}"))?;
        if reply.status >= 400 {
            return Err(format!("AirPlay 2 HTTP {}", reply.status));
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
        let mut stream =
            TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT).map_err(|e| e.to_string())?;
        let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
        let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
        let mut req = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}:{}\r\nUser-Agent: MediaControl/1.0\r\n",
            self.address, self.port
        );
        if let Some((ctype, bytes)) = body {
            req.push_str(&format!(
                "Content-Type: {ctype}\r\nContent-Length: {}\r\n\r\n",
                bytes.len()
            ));
            stream
                .write_all(req.as_bytes())
                .map_err(|e| e.to_string())?;
            stream.write_all(bytes).map_err(|e| e.to_string())?;
        } else {
            req.push_str("Content-Length: 0\r\n\r\n");
            stream
                .write_all(req.as_bytes())
                .map_err(|e| e.to_string())?;
        }
        let mut raw = Vec::new();
        let _ = stream.read_to_end(&mut raw);
        let sep = raw.windows(4).position(|w| w == b"\r\n\r\n");
        Ok(sep.map_or(raw.clone(), |i| raw[i + 4..].to_vec()))
    }
}

/// Parse XML/text `/playback-info` (`position`, `duration`, `rate`) into `PlaybackInfo`.
pub fn parse_playback_info(raw: &[u8]) -> PlaybackInfo {
    let text = String::from_utf8_lossy(raw);
    let position_s = plist_real(&text, "position").unwrap_or(0.0);
    let duration_s = plist_real(&text, "duration").unwrap_or(0.0);
    let rate = plist_real(&text, "rate").unwrap_or(1.0);
    let ready = text.contains("<key>readyToPlay</key>");
    PlaybackInfo {
        position_ms: (position_s.max(0.0) * 1000.0) as u64,
        duration_ms: (duration_s.max(0.0) * 1000.0) as u64,
        paused: rate == 0.0,
        active: ready || duration_s > 0.0 || position_s > 0.0,
    }
}

fn plist_real(xml: &str, key: &str) -> Option<f64> {
    let needle = format!("<key>{key}</key>");
    let start = xml.find(&needle)? + needle.len();
    let rest = &xml[start..];
    let open = rest.find("<real>")? + 6;
    let close = rest[open..].find("</real>")?;
    rest[open..open + close].trim().parse::<f64>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
