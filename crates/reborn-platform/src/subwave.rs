//! SUB/WAVE stations (github.com/perminder-klair/subwave): the saved stations, the
//! `SubWave.json` import and what the station's own `/api/now-playing` says is on.
//!
//! `<root>/state/subwave.json` (mode 0600) keeps each station's address, name, stream format and
//! password. The password is the stream's own (`?auth=`): it lives only there. The station that
//! appears in My Stations and in the queue has the plain `<url>/stream.<format>` address; the
//! password is added when the stream starts (`playable_url`) and never leaves this module otherwise.

use crate::endpoints::{self, Endpoints, ImportNet, Net};
use crate::radio;
use reborn_core::RadioStation;
use serde::{Deserialize, Deserializer, Serialize};
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub mod api;

/// The file a listener copies to a storage to add a station.
pub const IMPORT_FILE: &str = "SubWave.json";
/// The state file under `<root>`.
pub const STATE_FILE: &str = "state/subwave.json";
/// An import file larger than this is not ours.
const IMPORT_MAX_BYTES: u64 = 16 * 1024;
/// Stations the state keeps.
const MAX_STATIONS: usize = 20;
/// A password longer than this is not a password.
const PASSWORD_MAX: usize = 256;

/// The stream formats a station can offer (`/stream.<ext>`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    #[default]
    Mp3,
    Opus,
    Aac,
    Flac,
}

impl Format {
    pub fn extension(self) -> &'static str {
        match self {
            Format::Mp3 => "mp3",
            Format::Opus => "opus",
            Format::Aac => "aac",
            Format::Flac => "flac",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Format::Mp3 => "MP3",
            Format::Opus => "Opus",
            Format::Aac => "AAC",
            Format::Flac => "FLAC",
        }
    }

    fn parse(text: &str) -> Option<Format> {
        [Format::Mp3, Format::Opus, Format::Aac, Format::Flac]
            .into_iter()
            .find(|f| f.extension().eq_ignore_ascii_case(text.trim()))
    }
}

/// One saved station.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Saved {
    /// The station's address without a path: `https://radio.example.com`.
    pub url: String,
    pub password: String,
    pub name: String,
    #[serde(default)]
    pub format: Format,
    /// Local address, backup addresses and custom headers; `url` stays the station's identity
    /// and is always its first external address.
    #[serde(flatten)]
    pub net: Endpoints,
}

// Written by hand so that a `{:?}` of a station can never print the password.
impl std::fmt::Debug for Saved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Saved")
            .field("url", &self.url)
            .field("name", &self.name)
            .field("format", &self.format)
            .finish_non_exhaustive()
    }
}

impl Saved {
    /// The settings in use: the typed ones, or the `url` of an old file.
    pub fn endpoints(&self) -> Endpoints {
        self.net.or_legacy(&self.url, None)
    }

    /// The name this station's address memory is kept under (one per station).
    fn service(&self) -> String {
        format!("subwave:{}", self.url)
    }

    /// How this station is reached: its addresses, the one that answered last and its headers.
    pub fn net(&self) -> Net {
        Net::for_service(&self.service(), self.endpoints())
    }

    /// The address this station last answered on, if it has since the player started.
    pub fn current_address(&self) -> Option<String> {
        endpoints::current_address(&self.service())
    }

    /// Replace the networking settings. `url` becomes the first external address (and so the
    /// station's identity); settings with no valid address are refused and nothing changes.
    pub fn set_endpoints(&mut self, net: Endpoints) -> Result<(), String> {
        net.validate()?;
        let mut clean = net.clone();
        for address in clean.external.iter_mut() {
            *address = check_address(address)?;
        }
        if let Some(local) = clean.local.as_mut() {
            local.url = check_address(&local.url)?;
        }
        let (url, _) = clean.legacy_pair();
        if url.is_empty() {
            return Err("the station needs an address".into());
        }
        self.url = url;
        // Only the `url` is stored next to them: a second external address is kept typed.
        self.net = clean.for_state_url_only();
        Ok(())
    }

    /// The address the station is known by, with no password in it. It is the station's
    /// identity (the queue and the default station name it), so it never follows the address
    /// that happens to answer.
    pub fn stream_url(&self) -> String {
        format!("{}/stream.{}", self.url, self.format.extension())
    }

    /// The address the stream is fetched from, with the password: on the address to try first.
    pub(crate) fn play_url(&self) -> String {
        let url = format!("{}/stream.{}", self.net().first(), self.format.extension());
        if self.password.is_empty() {
            url
        } else {
            format!("{url}?auth={}", encode(&self.password))
        }
    }

    /// Relay only audio to a cast receiver. Keep the stream password and headers on stdin.
    pub(crate) fn open_relay(&self) -> io::Result<std::process::Child> {
        use crate::subsonic;
        let config = subsonic::url_config(&self.play_url(), &self.net().headers());
        let mut command = subsonic::curl_command_no_redirects(&subsonic::curl());
        command
            .args(["--fail", "--speed-limit", "1", "--speed-time", "15"])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        subsonic::spawn_with_config(&mut command, &config)
    }

    /// A private station needs the player to relay the stream to the receiver.
    pub fn needs_relay(&self) -> bool {
        !self.password.is_empty() || !self.net.headers.is_empty()
    }

    /// What the station's own feed answers to on the selected address.
    pub fn api_url(&self) -> String {
        format!("{}/api/now-playing", self.net().first())
    }

    /// The cover of the song with this id (a public address: no password), on the address
    /// to try first.
    pub fn cover_url(&self, id: &str) -> String {
        format!("{}/api/cover/{}", self.net().first(), encode(id))
    }

    /// The station as My Stations lists it.
    pub fn station(&self) -> RadioStation {
        RadioStation {
            name: self.name.clone(),
            url: self.stream_url(),
            codec: self.format.label().into(),
            homepage: self.url.clone(),
            subwave: true,
            ..RadioStation::default()
        }
    }
}

/// The saved stations.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub stations: Vec<Saved>,
    /// The name sent with a song request (at most [`api::REQUEST_NAME_MAX`] characters); empty
    /// asks anonymously. Files from before it was added have none.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub requester: String,
    /// Stream URL of the default station to auto-connect on opening SubWave.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_url: Option<String>,
}

impl State {
    /// The saved state; a missing or unreadable file is no stations.
    pub fn load(path: &Path) -> State {
        fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// Write `.tmp` (mode 0600), then rename, so a power cut never leaves half a file.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        let _ = fs::remove_file(&tmp);
        {
            let mut file = OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&tmp)?;
            file.write_all(&serde_json::to_vec(self).map_err(io::Error::other)?)?;
            file.sync_all()?;
        }
        fs::rename(tmp, path)
    }

    /// The saved station whose plain stream address this is.
    pub fn find(&self, stream_url: &str) -> Option<&Saved> {
        self.stations.iter().find(|s| s.stream_url() == stream_url)
    }

    /// Set the requester name: trimmed, control characters dropped, cut at the station's limit.
    pub fn set_requester(&mut self, name: &str) {
        self.requester = name
            .chars()
            .filter(|c| !c.is_control())
            .collect::<String>()
            .trim()
            .chars()
            .take(api::REQUEST_NAME_MAX)
            .collect();
    }

    /// The stations as My Stations lists them.
    pub fn stations(&self) -> Vec<RadioStation> {
        self.stations.iter().map(Saved::station).collect()
    }

    /// The default station (or the first saved station if none is marked default).
    pub fn default_station(&self) -> Option<&Saved> {
        self.default_url
            .as_deref()
            .and_then(|url| self.find(url))
            .or_else(|| self.stations.first())
    }

    /// Mark a saved station as the default auto-connect station.
    pub fn set_default(&mut self, stream_url: &str) -> bool {
        if self.find(stream_url).is_some() {
            self.default_url = Some(stream_url.to_owned());
            true
        } else {
            false
        }
    }

    /// Add a station, or replace the one with the same address.
    fn add(&mut self, saved: Saved) -> Result<(), String> {
        let stream = saved.stream_url();
        match self.stations.iter().position(|s| s.url == saved.url) {
            Some(at) => self.stations[at] = saved,
            None if self.stations.len() >= MAX_STATIONS => {
                return Err(format!("{MAX_STATIONS} SubWave stations are saved already"))
            }
            None => self.stations.push(saved),
        }
        if self.default_url.is_none() {
            self.default_url = Some(stream);
        }
        Ok(())
    }

    /// Forget the station with this plain stream address, and its password.
    pub fn remove(&mut self, stream_url: &str) -> bool {
        let before = self.stations.len();
        self.stations.retain(|s| s.stream_url() != stream_url);
        if self.default_url.as_deref() == Some(stream_url) {
            self.default_url = self.stations.first().map(Saved::stream_url);
        }
        self.stations.len() != before
    }

    /// Add or update a station entered by hand (matching Web Setup's SubWave card), returning its
    /// display name.
    pub fn add_manual(&mut self, name: &str, url: &str, password: &str) -> Result<String, String> {
        let url = check_address(url)?;
        if password.len() > PASSWORD_MAX {
            return Err("the password is too long".into());
        }
        if password.chars().any(char::is_control) {
            return Err("the password has characters that can't be used".into());
        }
        let name = Some(name.trim()).filter(|n| !n.is_empty()).map_or_else(
            || reborn_core::redact::host_of(&url).to_owned(),
            |n| {
                reborn_core::redact::url_secrets(n)
                    .chars()
                    .take(80)
                    .collect()
            },
        );
        self.add(Saved {
            url,
            password: password.to_owned(),
            name: name.clone(),
            format: Format::default(),
            net: Endpoints::default(),
        })?;
        Ok(name)
    }
}

// ------------------------------------------------------------------ playing

static STATE_PATH: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Where the player keeps its stations, for the stream to find the password (`None`: nowhere).
pub fn configure(path: Option<PathBuf>) {
    if let Ok(mut slot) = STATE_PATH.lock() {
        *slot = path;
    }
}

/// The saved station behind this plain stream address, read from disk.
pub fn saved(stream_url: &str) -> Option<Saved> {
    let path = STATE_PATH.lock().ok()?.clone()?;
    State::load(&path).find(stream_url).cloned()
}

/// The address to fetch for a station of the queue: a saved SUB/WAVE station gets its password
/// (`?auth=`), every other address stays as it is.
pub fn playable_url(url: &str) -> String {
    saved(url).map_or_else(|| url.to_owned(), |station| station.play_url())
}

/// The custom headers (`Name: value` lines) of the saved station `url` belongs to, if it is
/// one of its addresses: for the code that fetches the stream and the covers through `curl`.
pub fn headers_for(url: &str) -> Vec<String> {
    let Some(path) = STATE_PATH.lock().ok().and_then(|slot| slot.clone()) else {
        return Vec::new();
    };
    State::load(&path)
        .stations
        .iter()
        .filter(|station| !station.net.headers.is_empty())
        .find(|station| {
            station.net().all().iter().any(|base| {
                url.strip_prefix(base.as_str()).is_some_and(|rest| {
                    let path = rest.split('?').next().unwrap_or_default();
                    path == format!("/stream.{}", station.format.extension())
                        || path.starts_with("/api/cover/")
                })
            })
        })
        .map(|station| station.net().headers())
        .unwrap_or_default()
}

/// Percent-encode everything but the unreserved characters of RFC 3986.
fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

// ------------------------------------------------------------------- import

/// `SubWave.json` as the listener wrote it.
#[derive(Deserialize)]
struct ImportFile {
    url: String,
    #[serde(default)]
    password: String,
    name: Option<String>,
    format: Option<String>,
    /// The optional `local`, `external`, `auto_switch` and `headers`.
    #[serde(flatten)]
    net: ImportNet,
}

/// What the import found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Imported {
    /// No file on any storage.
    NoFile,
    /// Saved; `left_file` is set when the file could not be deleted.
    Saved { name: String, left_file: bool },
    /// The file is unusable (and stays, so it can be fixed); the text is for the screen.
    Bad(String),
}

/// Look for `SubWave.json` at the root of each storage, in order. The first one found is
/// imported: the station joins `state`, the state is saved to `state_path`, and only after that
/// succeeded is the file deleted through `remove`.
pub fn import(
    roots: &[PathBuf],
    state: &mut State,
    state_path: &Path,
    remove: impl Fn(&Path) -> io::Result<()>,
) -> Imported {
    let Some(file) = roots.iter().find_map(|root| find_file(root)) else {
        return Imported::NoFile;
    };
    let saved = match read_import(&file) {
        Ok(saved) => saved,
        Err(why) => return Imported::Bad(format!("{IMPORT_FILE}: {why}")),
    };
    let name = saved.name.clone();
    let previous = state.clone();
    if let Err(why) = state.add(saved) {
        return Imported::Bad(why);
    }
    if let Err(e) = state.save(state_path) {
        *state = previous;
        return Imported::Bad(format!("Couldn't save the station: {e}"));
    }
    Imported::Saved {
        name,
        left_file: remove(&file).is_err(),
    }
}

/// The import file in `root` (any letter case: the cards are FAT).
fn find_file(root: &Path) -> Option<PathBuf> {
    fs::read_dir(root)
        .ok()?
        .flatten()
        .find(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .eq_ignore_ascii_case(IMPORT_FILE)
                && entry.file_type().is_ok_and(|kind| kind.is_file())
        })
        .map(|entry| entry.path())
}

fn read_import(path: &Path) -> Result<Saved, String> {
    let size = fs::metadata(path).map_err(|e| e.to_string())?.len();
    if size > IMPORT_MAX_BYTES {
        return Err("the file is too large".into());
    }
    let bytes = fs::read(path).map_err(|e| e.to_string())?;
    let file: ImportFile = serde_json::from_slice(&bytes)
        .map_err(|_| "expected {\"url\", \"password\", \"name\", \"format\"}".to_string())?;
    let mut net = file.net.checked(&file.url, None)?;
    // Every address is held to the same rules as the station's own.
    for address in net.external.iter_mut() {
        *address = check_address(address)?;
    }
    if let Some(local) = net.local.as_mut() {
        local.url = check_address(&local.url)?;
    }
    let (url, _) = net.legacy_pair();
    if url.is_empty() {
        return Err(ADDRESS_RULE.into());
    }
    if file.password.len() > PASSWORD_MAX {
        return Err("the password is too long".into());
    }
    if file.password.chars().any(char::is_control) {
        return Err("the password has characters that can't be used".into());
    }
    let format = match file
        .format
        .as_deref()
        .map(str::trim)
        .filter(|f| !f.is_empty())
    {
        None => Format::default(),
        Some(text) => {
            Format::parse(text).ok_or_else(|| "format must be mp3, opus, aac or flac".to_owned())?
        }
    };
    let name = file
        .name
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map_or_else(
            || reborn_core::redact::host_of(&url).to_owned(),
            |n| {
                reborn_core::redact::url_secrets(n)
                    .chars()
                    .take(80)
                    .collect()
            },
        );
    Ok(Saved {
        url,
        password: file.password,
        name,
        format,
        net: net.for_state_url_only(),
    })
}

const ADDRESS_RULE: &str = "the address must be the station's http(s) address";

/// `address` as a station address (no trailing slash), or why it is not one.
fn check_address(address: &str) -> Result<String, String> {
    let url = address.trim().trim_end_matches('/').to_owned();
    let lower = url.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://"))
        || url.len() > 512
        || url.contains(|c: char| c.is_control() || c.is_whitespace() || c == '?' || c == '#')
    {
        return Err(ADDRESS_RULE.into());
    }
    let authority = url.split_once("://").map_or("", |(_, rest)| rest);
    if authority.split('/').next().unwrap_or("").contains('@') {
        return Err("the address can't hold a user name; use \"password\"".into());
    }
    Ok(url)
}

// -------------------------------------------------------------- now playing

/// A string field that is a string, and nothing otherwise (a number, a list, null).
fn text<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Text {
        Text(String),
        Other(serde::de::IgnoredAny),
    }
    Ok(match Option::<Text>::deserialize(d)? {
        Some(Text::Text(text)) => Some(text.trim().to_owned()).filter(|t| !t.is_empty()),
        _ => None,
    })
}

/// A field of the shape `T`, and nothing otherwise (another type, null).
fn tolerant<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Maybe<T> {
        Value(T),
        Other(serde::de::IgnoredAny),
    }
    Ok(match Option::<Maybe<T>>::deserialize(d)? {
        Some(Maybe::Value(value)) => Some(value),
        _ => None,
    })
}

/// A moment as a number of epoch milliseconds: a number (milliseconds, or seconds when it is
/// too small to be milliseconds) or an RFC 3339 text; anything else is no moment.
fn started<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Moment {
        Number(f64),
        Text(String),
        Other(serde::de::IgnoredAny),
    }
    Ok(match Option::<Moment>::deserialize(d)? {
        Some(Moment::Number(n)) => epoch_ms(n),
        Some(Moment::Text(text)) => text
            .trim()
            .parse::<f64>()
            .ok()
            .and_then(epoch_ms)
            .or_else(|| rfc3339_ms(text.trim())),
        _ => None,
    })
}

/// Seconds below 100 billion are taken for seconds (that is year 5138 in milliseconds).
fn epoch_ms(n: f64) -> Option<u64> {
    if !n.is_finite() || n <= 0. {
        return None;
    }
    let ms = if n < 1e11 { n * 1000. } else { n };
    Some(ms as u64)
}

/// `2026-12-08T10:15:30.250Z` (or with a `+hh:mm` zone) as epoch milliseconds.
pub(crate) fn rfc3339_ms(text: &str) -> Option<u64> {
    let (date, time) = text.split_once(['T', 't', ' '])?;
    let mut d = date.split('-').map(|p| p.parse::<i64>().ok());
    let (year, month, day) = (d.next()??, d.next()??, d.next()??);
    if d.next().is_some()
        || !(1970..=9999).contains(&year)
        || !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
    {
        return None;
    }
    let zone_at = time.find(['Z', 'z', '+', '-']);
    let (clock, zone) = zone_at.map_or((time, ""), |at| time.split_at(at));
    let mut t = clock.split(':');
    let hours: i64 = t.next()?.parse().ok()?;
    let minutes: i64 = t.next()?.parse().ok()?;
    let seconds: f64 = t.next().unwrap_or("0").parse().ok()?;
    if t.next().is_some() || hours > 23 || minutes > 59 || !(0. ..61.).contains(&seconds) {
        return None;
    }
    let offset_minutes = match zone.as_bytes().first() {
        None | Some(b'Z' | b'z') => 0,
        Some(sign) => {
            let (h, m) = zone[1..].split_once(':').unwrap_or((&zone[1..], "0"));
            let minutes = h.parse::<i64>().ok()? * 60 + m.parse::<i64>().ok()?;
            if *sign == b'-' {
                -minutes
            } else {
                minutes
            }
        }
    };
    // Days from 1970-01-01 (Howard Hinnant's civil-date algorithm).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86_400 + hours * 3600 + (minutes - offset_minutes) * 60;
    let ms = secs as f64 * 1000. + seconds * 1000.;
    (ms > 0.).then_some(ms as u64)
}

/// `/api/now-playing`: every field is optional and unknown fields are ignored.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Feed {
    #[serde(rename = "nowPlaying", deserialize_with = "tolerant")]
    now_playing: Option<FeedSong>,
    #[serde(deserialize_with = "tolerant")]
    dj: Option<FeedName>,
    #[serde(rename = "activeShow", deserialize_with = "tolerant")]
    active_show: Option<FeedName>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct FeedSong {
    #[serde(deserialize_with = "text")]
    title: Option<String>,
    #[serde(deserialize_with = "text")]
    artist: Option<String>,
    #[serde(deserialize_with = "text")]
    album: Option<String>,
    /// The id the station's cover proxy (`/api/cover/<id>`) answers to; jingles have none.
    #[serde(deserialize_with = "text")]
    subsonic_id: Option<String>,
    /// When the song went on air (epoch milliseconds, seconds or an RFC 3339 text).
    #[serde(rename = "startedAt", deserialize_with = "started")]
    started_at: Option<u64>,
    /// SubWave's own name for when the song went on air (epoch seconds).
    #[serde(deserialize_with = "started")]
    timestamp: Option<u64>,
    /// The song's length in seconds.
    #[serde(deserialize_with = "tolerant")]
    duration: Option<f64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct FeedName {
    #[serde(deserialize_with = "text")]
    name: Option<String>,
}

/// What a station's feed says is on the air.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OnAir {
    Song {
        title: String,
        artist: String,
        album: String,
        /// The cover's address on the station.
        cover: Option<String>,
        /// The id the lyrics and the cover are asked by; jingles have none.
        song_id: Option<String>,
        /// When the song went on air, in milliseconds since 1970, when the feed says.
        started_at_ms: Option<u64>,
        /// The song's length in milliseconds, when the feed says.
        duration_ms: Option<u64>,
    },
    /// The DJ talks (a segment, a jingle): there is no song.
    Segment { dj: String, show: String },
}

/// Read a feed's reply for `station`. `None`: the feed shows nothing to show (the player then
/// goes by the stream's own titles); `Err`: the reply is not a feed.
pub fn parse_feed(station: &Saved, body: &[u8]) -> Result<Option<OnAir>, String> {
    let feed: Feed =
        serde_json::from_slice(body).map_err(|_| "the station's feed is unreadable".to_owned())?;
    let name = |n: Option<FeedName>| n.and_then(|n| n.name).unwrap_or_default();
    let (dj, show) = (name(feed.dj), name(feed.active_show));
    let song = feed.now_playing.unwrap_or_default();
    let (title, artist) = (
        song.title.unwrap_or_default(),
        song.artist.unwrap_or_default(),
    );
    // Jingles and station ids have no library id (and no artist); a song has both.
    let is_song = !(title.is_empty() && artist.is_empty())
        && (song.subsonic_id.is_some() || !artist.is_empty());
    Ok(if is_song {
        Some(OnAir::Song {
            title,
            artist,
            album: song.album.unwrap_or_default(),
            cover: song.subsonic_id.as_deref().map(|id| station.cover_url(id)),
            song_id: song.subsonic_id,
            started_at_ms: song.started_at.or(song.timestamp),
            duration_ms: song
                .duration
                .filter(|d| d.is_finite() && *d > 0.)
                .map(|d| (d * 1000.) as u64),
        })
    } else if !dj.is_empty() {
        Some(OnAir::Segment { dj, show })
    } else {
        None
    })
}

/// Ask the station's feed what is on.
pub fn now_playing(station: &Saved) -> Result<Option<OnAir>, String> {
    parse_feed(
        station,
        &radio::fetch_with_headers(&station.api_url(), &station.net().headers())?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("reborn-subwave-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    fn remover(path: &Path) -> io::Result<()> {
        fs::remove_file(path)
    }

    const GOOD: &str = r#"{"url":"https://radio.example.com/","password":"p@ss word&1"}"#;

    fn station() -> Saved {
        Saved {
            url: "https://radio.example.com".into(),
            password: "p@ss word&1".into(),
            name: "radio.example.com".into(),
            format: Format::Mp3,
            net: Endpoints::default(),
        }
    }

    #[test]
    fn a_good_file_saves_the_station_and_is_deleted_after_it() {
        let root = scratch("good");
        let state_path = root.join("state/subwave.json");
        let file = root.join(IMPORT_FILE);
        fs::write(&file, GOOD).expect("import file");
        let mut state = State::default();
        let outcome = import(
            std::slice::from_ref(&root),
            &mut state,
            &state_path,
            remover,
        );
        assert_eq!(
            outcome,
            Imported::Saved {
                name: "radio.example.com".into(),
                left_file: false
            }
        );
        assert!(!file.exists(), "the import file is deleted");
        assert_eq!(State::load(&state_path), state);
        let saved = &state.stations[0];
        assert_eq!(saved.stream_url(), "https://radio.example.com/stream.mp3");
        assert_eq!(
            saved.play_url(),
            "https://radio.example.com/stream.mp3?auth=p%40ss%20word%261"
        );
        let listed = saved.station();
        assert!(listed.subwave && !listed.url.contains("auth") && !listed.url.contains("p%40"));
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&state_path)
            .expect("state")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn the_password_is_only_in_the_state_file() {
        let root = scratch("only");
        let state_path = root.join("state/subwave.json");
        fs::write(root.join(IMPORT_FILE), GOOD).expect("import file");
        let mut state = State::default();
        import(
            std::slice::from_ref(&root),
            &mut state,
            &state_path,
            remover,
        );
        let mut holders = vec![];
        let mut dirs = vec![root.clone()];
        while let Some(dir) = dirs.pop() {
            for entry in fs::read_dir(&dir).expect("dir").flatten() {
                let path = entry.path();
                if path.is_dir() {
                    dirs.push(path);
                } else if fs::read(&path)
                    .is_ok_and(|b| String::from_utf8_lossy(&b).contains("p@ss"))
                {
                    holders.push(path);
                }
            }
        }
        assert_eq!(holders, vec![state_path]);
        assert!(!format!("{:?}", state.stations[0]).contains("p@ss"));
    }

    #[test]
    fn name_format_and_the_same_address_again() {
        let root = scratch("again");
        let state_path = root.join("state/subwave.json");
        let mut state = State::default();
        let body =
            r#"{"url":"http://box.local:8000","password":"a","name":"Late Night","format":"OPUS"}"#;
        fs::write(root.join("subwave.JSON"), body).expect("file");
        let outcome = import(
            std::slice::from_ref(&root),
            &mut state,
            &state_path,
            remover,
        );
        assert!(matches!(outcome, Imported::Saved { .. }), "{outcome:?}");
        assert_eq!(state.stations[0].name, "Late Night");
        assert_eq!(
            state.stations[0].stream_url(),
            "http://box.local:8000/stream.opus"
        );
        let body = r#"{"url":"http://box.local:8000/","password":"b","format":"flac"}"#;
        fs::write(root.join(IMPORT_FILE), body).expect("file");
        import(
            std::slice::from_ref(&root),
            &mut state,
            &state_path,
            remover,
        );
        assert_eq!(
            state.stations.len(),
            1,
            "the same address replaces the station"
        );
        assert_eq!(state.stations[0].password, "b");
        assert_eq!(state.stations[0].format, Format::Flac);
    }

    #[test]
    fn public_stations_need_no_password_in_the_file_or_on_the_player() {
        let root = scratch("public");
        let path = root.join(IMPORT_FILE);
        fs::write(&path, r#"{"url":"https://x.example"}"#).unwrap();
        let station = read_import(&path).unwrap();
        assert_eq!(station.play_url(), "https://x.example/stream.mp3");
        assert!(!station.needs_relay());
        let mut state = State::default();
        state.add_manual("", "https://x.example", "").unwrap();
        assert_eq!(state.stations[0].play_url(), station.play_url());
    }

    #[test]
    fn a_bad_file_stays_and_changes_nothing() {
        let root = scratch("bad");
        let state_path = root.join("state/subwave.json");
        for body in [
            "not json",
            r#"{"url":"ftp://x","password":"a"}"#,
            r#"{"url":"https://u:p@x.example","password":"a"}"#,
            r#"{"url":"https://x.example/?auth=a","password":"a"}"#,
            r#"{"url":"https://x.example","password":"a","format":"wav"}"#,
        ] {
            let file = root.join(IMPORT_FILE);
            fs::write(&file, body).expect("file");
            let mut state = State::default();
            let outcome = import(
                std::slice::from_ref(&root),
                &mut state,
                &state_path,
                remover,
            );
            assert!(matches!(outcome, Imported::Bad(_)), "{body}: {outcome:?}");
            assert!(file.exists() && state.stations.is_empty() && !state_path.exists());
        }
    }

    #[test]
    fn a_failed_save_keeps_the_file_and_the_old_stations() {
        let root = scratch("failed");
        let blocked = root.join("blocker");
        fs::write(&blocked, "x").expect("file");
        let file = root.join(IMPORT_FILE);
        fs::write(&file, GOOD).expect("file");
        let mut state = State::default();
        let outcome = import(
            std::slice::from_ref(&root),
            &mut state,
            &blocked.join("state/subwave.json"),
            remover,
        );
        assert!(matches!(outcome, Imported::Bad(_)));
        assert!(file.exists() && state.stations.is_empty());
    }

    #[test]
    fn removing_a_station_forgets_its_password_and_the_stream_gets_it_only_while_saved() {
        let root = scratch("remove");
        let state_path = root.join("state/subwave.json");
        configure(Some(state_path.clone()));
        let mut state = State::default();
        state.add(station()).expect("room");
        state.save(&state_path).expect("save");
        let plain = station().stream_url();
        assert!(playable_url(&plain).contains("?auth=p%40ss"));
        assert_eq!(
            playable_url("https://other.example/live"),
            "https://other.example/live"
        );
        assert!(state.remove(&plain) && !state.remove(&plain));
        state.save(&state_path).expect("save");
        assert_eq!(playable_url(&plain), plain, "no password once removed");
        assert!(!fs::read_to_string(&state_path)
            .expect("state")
            .contains("p@ss"));
        configure(None);
    }

    #[test]
    fn the_feed_gives_the_song_the_cover_and_the_dj() {
        let body = br#"{"nowPlaying":{"title":"Springtime","artist":"Hannes","album":"Spring",
            "subsonic_id":"0cT Z","duration":170,"bpm":89.1,"genres":["ambient"],
            "startedAt":1720000000000},
            "dj":{"name":"Indigo"},"activeShow":{"name":"Deep Field"},"context":{"x":1}}"#;
        let on_air = parse_feed(&station(), body).expect("feed");
        assert_eq!(
            on_air,
            Some(OnAir::Song {
                title: "Springtime".into(),
                artist: "Hannes".into(),
                album: "Spring".into(),
                cover: Some("https://radio.example.com/api/cover/0cT%20Z".into()),
                song_id: Some("0cT Z".into()),
                started_at_ms: Some(1_720_000_000_000),
                duration_ms: Some(170_000),
            })
        );
        // SubWave names the start `timestamp`, in seconds.
        let subwave = br#"{"nowPlaying":{"title":"Baby","artist":"Breakbot","subsonic_id":"7K",
            "timestamp":1796805839,"duration":410}}"#;
        assert!(matches!(
            parse_feed(&station(), subwave),
            Ok(Some(OnAir::Song {
                started_at_ms: Some(1_796_805_839_000),
                duration_ms: Some(410_000),
                ..
            }))
        ));
        let jingle = br#"{"nowPlaying":{"title":"station id"},"dj":{"name":"Indigo"},
            "activeShow":{"name":"Deep Field"}}"#;
        assert_eq!(
            parse_feed(&station(), jingle).expect("feed"),
            Some(OnAir::Segment {
                dj: "Indigo".into(),
                show: "Deep Field".into()
            })
        );
        let talk = br#"{"nowPlaying":null,"dj":{"name":"Indigo"}}"#;
        assert!(matches!(
            parse_feed(&station(), talk),
            Ok(Some(OnAir::Segment { .. }))
        ));
    }

    #[test]
    fn the_start_of_a_song_is_read_as_milliseconds_seconds_or_a_date() {
        let at = |started: &str| {
            let body =
                format!(r#"{{"nowPlaying":{{"title":"T","artist":"A","startedAt":{started}}}}}"#);
            match parse_feed(&station(), body.as_bytes()) {
                Ok(Some(OnAir::Song { started_at_ms, .. })) => started_at_ms,
                _ => None,
            }
        };
        assert_eq!(at("1720000000000"), Some(1_720_000_000_000));
        assert_eq!(at("1720000000"), Some(1_720_000_000_000));
        assert_eq!(at("\"1720000000123\""), Some(1_720_000_000_123));
        assert_eq!(at("\"2024-07-03T09:46:40.000Z\""), Some(1_720_000_000_000));
        assert_eq!(
            at("\"2024-07-03T11:46:40.5+02:00\""),
            Some(1_720_000_000_500)
        );
        assert_eq!(at("\"yesterday\""), None);
        assert_eq!(at("null"), None);
        assert_eq!(at("-5"), None);
        assert_eq!(at("[1]"), None);
        // A year outside 1970..=9999 is no start (and cannot overflow the day count).
        assert_eq!(at("\"1969-12-31T23:59:59Z\""), None);
        assert_eq!(at("\"10000-01-01T00:00:00Z\""), None);
        assert_eq!(at("\"9223372036854775807-01-01T00:00:00Z\""), None);
    }

    #[test]
    fn the_requester_name_is_trimmed_cut_and_kept_in_the_file() {
        let root = scratch("requester");
        let path = root.join("state/subwave.json");
        let mut state = State::default();
        state.set_requester("  Joe\u{7}  ");
        assert_eq!(state.requester, "Joe");
        state.set_requester(&"é".repeat(60));
        assert_eq!(state.requester.chars().count(), api::REQUEST_NAME_MAX);
        state.set_requester("Joe");
        state.save(&path).expect("save");
        assert_eq!(State::load(&path).requester, "Joe");
        // A file from before the name existed still loads, and an empty name is not written.
        fs::write(&path, br#"{"stations":[]}"#).expect("old file");
        assert_eq!(State::load(&path), State::default());
        assert!(
            !String::from_utf8_lossy(&serde_json::to_vec(&State::default()).expect("json"))
                .contains("requester")
        );
    }

    #[test]
    fn a_feed_with_odd_types_or_nothing_in_it_is_tolerated() {
        let odd = br#"{"nowPlaying":{"title":"T","artist":7,"album":null,"subsonic_id":["x"]},
            "dj":5,"extra":{"deep":[1,2]}}"#;
        // A title without an artist or an id is a jingle, and there is no DJ to name: nothing.
        assert_eq!(parse_feed(&station(), odd), Ok(None));
        assert_eq!(parse_feed(&station(), b"{}"), Ok(None));
        assert!(parse_feed(&station(), b"<html>").is_err());
        assert!(parse_feed(&station(), b"3").is_err());
    }

    #[test]
    fn the_formats_are_named_as_the_station_names_them() {
        for (text, format) in [
            ("mp3", Format::Mp3),
            (" Opus ", Format::Opus),
            ("AAC", Format::Aac),
            ("flac", Format::Flac),
        ] {
            assert_eq!(Format::parse(text), Some(format));
        }
        assert_eq!(Format::parse("ogg"), None);
        assert_eq!(Format::Flac.extension(), "flac");
    }
}
