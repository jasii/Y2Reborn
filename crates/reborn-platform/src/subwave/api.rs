//! The SUB/WAVE listener API (`<station>/api/...`): typed replies and the calls.
//!
//! As in [`crate::subsonic`], the network side is the spawned `curl`. The station password goes
//! in the `x-station-auth` header for lyrics, and the header reaches curl through the config
//! on stdin (`--config -`), never the command line, the address or a log. Replies are read
//! tolerantly: unknown fields are ignored and optional ones may be missing. Every failure is an
//! [`Error`] the screen can answer with the right words.

use super::{encode, text, tolerant, Saved};
use crate::subsonic;
use serde::Deserialize;
use std::process::{Command, Stdio};

/// A reply larger than this is refused (a song's lyrics are a few tens of KB).
const MAX_BYTES: u32 = 2_000_000;
/// The longest request text the station takes.
pub const REQUEST_TEXT_MAX: usize = 280;
/// The longest requester name the station takes.
pub const REQUEST_NAME_MAX: usize = 40;
/// A server text shown on screen is cut here.
const MESSAGE_MAX: usize = 160;
/// Wait asked for when the station says "later" without saying when.
const RETRY_DEFAULT_SECONDS: u64 = 10;
/// A wait longer than this is shown as this.
const RETRY_MAX_SECONDS: u64 = 3600;

// ------------------------------------------------------------------ errors

/// Why a call did not give its reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// 403: the station has this feature (likes, lyrics) switched off.
    Off,
    /// 409: the track is no longer on air; `song_id` is what is on air now, when the station says.
    Gone { song_id: Option<String> },
    /// 429, or 503 for lyrics: try again after `secs`. `message` is the station's own text.
    RetryAfter { secs: u64, message: Option<String> },
    /// 401: the station password is wrong.
    Unauthorized,
    /// 503: requests are closed, or nobody is listening.
    Closed { message: String },
    /// Any other refusal (400, 404, 5xx), with the station's text.
    Rejected { message: String },
    /// curl could not reach the station or its reply was not the API's.
    Network(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Off => f.write_str("The station has this switched off."),
            Error::Gone { .. } => f.write_str("That song is no longer on air."),
            Error::RetryAfter {
                message: Some(message),
                ..
            } => f.write_str(message),
            Error::RetryAfter { secs, .. } => write!(f, "Try again in {secs}s."),
            Error::Unauthorized => f.write_str("Wrong station password."),
            Error::Closed { message } | Error::Rejected { message } => f.write_str(message),
            Error::Network(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for Error {}

// ------------------------------------------------------------------- types

/// `/api/state`: what a player needs before it asks for anything else.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct StationState {
    pub privacy: Privacy,
    pub lyrics: LyricsSwitch,
    pub requests: RequestsSwitch,
}

impl StationState {
    /// Listener requests are open. A station from before the field publishes none, which means
    /// open; its own `POST /request` then answers for itself.
    pub fn requests_open(&self) -> bool {
        self.requests.open.unwrap_or(true)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Privacy {
    #[serde(rename = "privatePlayer")]
    pub private_player: bool,
    #[serde(rename = "listenerAuth")]
    pub listener_auth: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct LyricsSwitch {
    pub enabled: bool,
}

/// `/state` `requests`: `{ open: false, reason, message }` while requests are closed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct RequestsSwitch {
    #[serde(deserialize_with = "tolerant")]
    pub open: Option<bool>,
    /// The line to show in place of the request form while closed.
    #[serde(deserialize_with = "text")]
    pub message: Option<String>,
}

/// `GET /api/like`: whether likes are on, and the state of the song on air.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct LikeStatus {
    pub enabled: bool,
    /// The song on air; `None` when nothing likeable plays (a jingle).
    #[serde(rename = "songId", deserialize_with = "text")]
    pub song_id: Option<String>,
    pub liked: bool,
    pub count: u64,
}

/// `POST /api/like`: the like was recorded (or already was).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct LikeAck {
    pub ok: bool,
    #[serde(rename = "songId", deserialize_with = "text")]
    pub song_id: Option<String>,
    pub liked: bool,
    #[serde(rename = "alreadyLiked")]
    pub already_liked: bool,
    pub count: u64,
}

/// One lyric line; `start_ms` is `None` in unsynced lyrics.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct LyricLine {
    #[serde(rename = "startMs")]
    pub start_ms: Option<i64>,
    pub text: String,
}

/// `GET /api/lyrics/current`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Lyrics {
    #[serde(rename = "songId", deserialize_with = "text")]
    pub song_id: Option<String>,
    pub synced: bool,
    /// The station's timing correction for the song, added to the line times.
    #[serde(rename = "offsetMs")]
    pub offset_ms: i64,
    pub lines: Vec<LyricLine>,
    #[serde(deserialize_with = "text")]
    pub source: Option<String>,
    /// A lookup for this song is still running: ask again soon.
    pub pending: bool,
}

/// A successful request may be accepted immediately or supply an id for polling.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct RequestAck {
    #[serde(deserialize_with = "text")]
    pub message: Option<String>,
    pub success: bool,
    #[serde(rename = "requestId", deserialize_with = "text")]
    pub request_id: Option<String>,
    pub status: String,
}

/// The track a request matched.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct RequestTrack {
    #[serde(deserialize_with = "text")]
    pub title: Option<String>,
    #[serde(deserialize_with = "text")]
    pub artist: Option<String>,
}

/// `GET /api/request/<id>`. A request the station no longer knows (`404`) is
/// `status == "unknown"`: the caller stops polling.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct RequestStatus {
    /// `pending`, `resolved`, `failed` or `unknown`.
    pub status: String,
    pub success: bool,
    #[serde(deserialize_with = "text")]
    pub ack: Option<String>,
    #[serde(deserialize_with = "tolerant")]
    pub track: Option<RequestTrack>,
    #[serde(rename = "queuePosition", deserialize_with = "tolerant")]
    pub queue_position: Option<u32>,
    #[serde(deserialize_with = "text")]
    pub outcome: Option<String>,
    #[serde(deserialize_with = "text")]
    pub message: Option<String>,
}

impl RequestStatus {
    /// The poll can stop: the request is settled or gone.
    pub fn is_final(&self) -> bool {
        self.status != "pending"
    }
}

/// The body of an error reply: the station's text and wait, whichever it sent.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Failure {
    #[serde(deserialize_with = "text")]
    error: Option<String>,
    #[serde(deserialize_with = "text")]
    message: Option<String>,
    #[serde(rename = "songId", deserialize_with = "text")]
    song_id: Option<String>,
    #[serde(rename = "retryAfter", deserialize_with = "tolerant")]
    retry_after: Option<u64>,
}

// ------------------------------------------------------------------ client

/// One saved station's API.
pub struct Client {
    base: String,
    password: String,
    headers: Vec<String>,
    curl: String,
}

/// Which call a reply answers: the same status means different things to each.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Call {
    Read,
    Lyrics,
    Post,
    RequestStatus,
}

impl Client {
    pub fn new(station: &Saved) -> Client {
        Client {
            base: format!("{}/api", station.net().first()),
            headers: station.net().headers(),
            password: station.password.clone(),
            curl: subsonic::curl(),
        }
    }

    /// Run curl through another program (tests).
    #[cfg(test)]
    pub(crate) fn with_curl(mut self, program: &str) -> Client {
        self.curl = program.to_string();
        self
    }

    /// `GET /state` (public).
    pub fn state(&self) -> Result<StationState, Error> {
        self.get("state", Call::Read)
    }

    /// `GET /like`: `enabled: false` when the station has likes off.
    pub fn like_status(&self) -> Result<LikeStatus, Error> {
        self.get("like", Call::Read)
    }

    /// `POST /like` for the song the screen shows. [`Error::Gone`] when it is not on air any more.
    pub fn like(&self, song_id: &str) -> Result<LikeAck, Error> {
        let body = serde_json::json!({ "songId": song_id }).to_string();
        self.post("like", &body)
    }

    /// `GET /lyrics/current` for `song_id` (the song on air when `None`).
    pub fn lyrics(&self, song_id: Option<&str>) -> Result<Lyrics, Error> {
        let path = match song_id {
            Some(id) => format!("lyrics/current?songId={}", encode(id)),
            None => "lyrics/current".to_owned(),
        };
        let lyrics: Lyrics = self.get(&path, Call::Lyrics)?;
        if song_id.is_some() && lyrics.song_id.as_deref() != song_id {
            return Err(Error::Gone {
                song_id: lyrics.song_id,
            });
        }
        Ok(lyrics)
    }

    /// `POST /request`: ask for a song. `text` is 1..=280 characters, `name` at most 40.
    pub fn request(&self, text: &str, name: &str) -> Result<RequestAck, Error> {
        let (text, name) = (text.trim(), name.trim());
        if text.is_empty() || text.chars().count() > REQUEST_TEXT_MAX {
            return Err(Error::Rejected {
                message: format!("A request is 1 to {REQUEST_TEXT_MAX} characters."),
            });
        }
        if name.chars().count() > REQUEST_NAME_MAX {
            return Err(Error::Rejected {
                message: format!("A name is at most {REQUEST_NAME_MAX} characters."),
            });
        }
        let body = serde_json::json!({ "text": text, "name": name }).to_string();
        self.post("request", &body)
    }

    /// `GET /request/<id>`: where a request stands. A `404` is `Ok` with status `unknown`.
    pub fn request_status(&self, id: &str) -> Result<RequestStatus, Error> {
        self.get(&format!("request/{}", encode(id)), Call::RequestStatus)
    }

    fn get<T: for<'de> Deserialize<'de>>(&self, path: &str, call: Call) -> Result<T, Error> {
        let config = self.config(path, None);
        self.run(&config, call)
    }

    fn post<T: for<'de> Deserialize<'de>>(&self, path: &str, body: &str) -> Result<T, Error> {
        let config = self.config(path, Some(body));
        self.run(&config, Call::Post)
    }

    /// The curl config for one call: address, the password header, and a JSON body for a POST.
    fn config(&self, path: &str, body: Option<&str>) -> String {
        let mut config = subsonic::url_config(&format!("{}/{path}", self.base), &self.headers);
        if path.starts_with("lyrics/") && !self.password.is_empty() {
            config.push_str(&subsonic::config_line(
                "header",
                &format!("x-station-auth: {}", self.password),
            ));
        }
        if let Some(body) = body {
            config.push_str(&subsonic::config_line(
                "header",
                "Content-Type: application/json",
            ));
            config.push_str(&subsonic::config_line("data", body));
        }
        config
    }

    fn run<T: for<'de> Deserialize<'de>>(&self, config: &str, call: Call) -> Result<T, Error> {
        let (status, raw) = self.exchange(config)?;
        let (body, retry_after) = split_response(&raw);
        if status == 404 && call == Call::RequestStatus {
            return serde_json::from_str(r#"{"status":"unknown"}"#)
                .map_err(|e| Error::Network(e.to_string()));
        }
        if (200..300).contains(&status) {
            return serde_json::from_slice(body)
                .map_err(|_| Error::Network("The station's reply was unreadable.".into()));
        }
        Err(failure(status, body, call, retry_after))
    }

    /// Run curl; the HTTP status and the body. Any status is a reply: only a curl failure is an
    /// error here.
    fn exchange(&self, config: &str) -> Result<(u16, Vec<u8>), Error> {
        let mut command = subsonic::curl_command_no_redirects(&self.curl);
        command
            .args(["--max-time", "20", "--max-filesize", &MAX_BYTES.to_string()])
            .args(["--dump-header", "-"])
            .args(["--write-out", "\n%{http_code}"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = spawn(&mut command, config)?;
        let output = child
            .wait_with_output()
            .map_err(|e| Error::Network(self.scrub(&e.to_string())))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let why = subsonic::curl_error(output.status.code(), &stderr).to_string();
            return Err(Error::Network(self.scrub(&why)));
        }
        let split = output.stdout.iter().rposition(|b| *b == b'\n');
        let (body, code) = split.map_or((&output.stdout[..], &[][..]), |at| {
            (&output.stdout[..at], &output.stdout[at + 1..])
        });
        let status = String::from_utf8_lossy(code)
            .trim()
            .parse::<u16>()
            .map_err(|_| Error::Network("The station did not answer.".into()))?;
        Ok((status, body.to_vec()))
    }

    /// `text` without this station's password, wherever it appears.
    fn scrub(&self, text: &str) -> String {
        if self.password.is_empty() {
            text.to_owned()
        } else {
            text.replace(&self.password, "<redacted>")
        }
    }
}

fn spawn(command: &mut Command, config: &str) -> Result<std::process::Child, Error> {
    subsonic::spawn_with_config(command, config)
        .map_err(|e| Error::Network(format!("Network tool unavailable: {e}")))
}

/// A server text fit for the screen: no control characters, bounded.
fn tidy(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control())
        .take(MESSAGE_MAX)
        .collect::<String>()
        .trim()
        .to_owned()
}

/// Keep Retry-After from the final HTTP response, skipping proxy or interim headers.
fn split_response(mut raw: &[u8]) -> (&[u8], Option<u64>) {
    let mut wait = None;
    while raw.starts_with(b"HTTP/") {
        let Some(end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
            break;
        };
        wait = String::from_utf8_lossy(&raw[..end])
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                if name.eq_ignore_ascii_case("retry-after") {
                    value.trim().parse::<u64>().ok().filter(|n| *n > 0)
                } else {
                    None
                }
            });
        raw = &raw[end + 4..];
    }
    (raw, wait)
}

/// The error for a non-2xx reply.
fn failure(status: u16, body: &[u8], call: Call, retry_after: Option<u64>) -> Error {
    let reply: Failure = serde_json::from_slice(body).unwrap_or_default();
    let message = reply
        .message
        .or(reply.error)
        .map(|m| tidy(&m))
        .filter(|m| !m.is_empty());
    let wait = |secs: Option<u64>| {
        secs.filter(|n| *n > 0)
            .max(retry_after)
            .unwrap_or(RETRY_DEFAULT_SECONDS)
            .min(RETRY_MAX_SECONDS)
    };
    match status {
        401 => Error::Unauthorized,
        403 => Error::Off,
        409 => Error::Gone {
            song_id: reply.song_id,
        },
        429 => Error::RetryAfter {
            secs: wait(reply.retry_after),
            message,
        },
        503 if call == Call::Lyrics => Error::RetryAfter {
            secs: wait(reply.retry_after),
            message: None,
        },
        503 => Error::Closed {
            message: message.unwrap_or_else(|| "The station is not taking requests.".into()),
        },
        _ => Error::Rejected {
            message: message.unwrap_or_else(|| format!("The station refused it ({status}).")),
        },
    }
}

#[cfg(test)]
mod tests;
