//! Subsonic / Navidrome client: request building, typed replies and downloads.
//!
//! The server speaks the Subsonic 1.16.1 JSON API with token authentication:
//! every request carries `u` (user), `s` (a random salt) and `t`
//! (`md5(password + salt)`), so the password itself is neither sent nor kept.
//! As in [`crate::radio`], the network side is the spawned `curl` (TLS with
//! certificate checks, redirects, timeouts); this module only builds URLs,
//! reads the JSON and manages downloads. Nothing here logs or returns the
//! token: every error text goes through [`redact`].

mod library;

use crate::endpoints::{Endpoints, Net};
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

/// Identifies Navidrome entries in the play queue (`Track::source_id`).
pub const SOURCE_ID: &str = reborn_core::NAVIDROME_SOURCE;
/// The service name of Navidrome's networking settings (`endpoints::current_address`).
pub const SERVICE: &str = "navidrome";
/// The Subsonic API level this client speaks.
pub const API_VERSION: &str = "1.16.1";
/// The `c` parameter every request carries.
pub const CLIENT_NAME: &str = "reborn-y2";
const CURL: &str = "/usr/bin/curl";
const USER_AGENT: &str = concat!("Y2Reborn/", env!("CARGO_PKG_VERSION"));
/// A JSON reply larger than this is refused (a big library's artist index is a few MB).
pub const JSON_MAX_BYTES: usize = 32_000_000;
/// A track download slower than `STALL_BYTES_PER_SECOND` for this long is given up.
const STALL_SECONDS: u32 = 30;
const STALL_BYTES_PER_SECOND: u32 = 1024;
const POLL: Duration = Duration::from_millis(100);
/// Error replies that came with an HTTP 200 are small; larger files are audio.
const ERROR_BODY_MAX: u64 = 65_536;

pub(crate) fn curl() -> String {
    std::env::var("REBORN_CURL").unwrap_or_else(|_| CURL.into())
}

// ------------------------------------------------------------------ errors

/// Why a request failed. [`Display`](std::fmt::Display) gives text fit for the screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The server address is not an http(s) URL.
    InvalidUrl,
    /// Subsonic code 40 (and 41): the user name or password is wrong.
    WrongCredentials,
    /// Subsonic code 50: the user may not do this.
    NotAuthorized,
    /// Subsonic code 70: the item does not exist.
    NotFound,
    /// Any other `status: failed` reply.
    Api { code: i32, message: String },
    /// curl exit 6: the host name did not resolve.
    Dns,
    /// curl exit 7: nothing listens there, or the network is down.
    Connect,
    /// curl exit 28: the server did not answer in time, or a download stalled.
    Timeout,
    /// The certificate or TLS handshake was refused.
    Tls,
    /// A non-success HTTP status (curl `--fail`).
    Http(u16),
    /// The reply exceeded [`JSON_MAX_BYTES`].
    TooLarge,
    /// The reply was not the JSON we expected.
    BadResponse(String),
    /// curl is missing or could not start.
    Tool(String),
    /// curl failed in another way (exit code, redacted detail).
    Curl { code: i32, detail: String },
    /// Reading or writing a local file failed.
    Io(String),
    /// The caller cancelled; a partial download stays resumable.
    Cancelled,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::InvalidUrl => f.write_str("Not a valid server address."),
            Error::WrongCredentials => f.write_str("Wrong user name or password."),
            Error::NotAuthorized => f.write_str("This user is not allowed to do that."),
            Error::NotFound => f.write_str("Not found on the server."),
            Error::Api { code, message } => write!(f, "The server said: {message} ({code})"),
            Error::Dns => f.write_str("Couldn't find the server. Check Wi-Fi."),
            Error::Connect => f.write_str("Couldn't connect to the server."),
            Error::Timeout => f.write_str("The server didn't answer."),
            Error::Tls => f.write_str("The server's certificate isn't trusted."),
            Error::Http(status) => write!(f, "The server refused the request ({status})."),
            Error::TooLarge => f.write_str("The server's reply is too large."),
            Error::BadResponse(why) => write!(f, "Not a Navidrome server reply: {why}"),
            Error::Tool(why) => write!(f, "Network tool unavailable: {why}"),
            Error::Curl { code, detail } => write!(f, "The request failed (curl {code}) {detail}"),
            Error::Io(why) => write!(f, "Storage error: {why}"),
            Error::Cancelled => f.write_str("Cancelled."),
        }
    }
}

impl std::error::Error for Error {}

impl Error {
    /// The server could not be reached (dns, connect, timeout, tls): another address may work.
    /// An answer from the server, even an error, is not a network failure.
    pub fn is_network(&self) -> bool {
        matches!(
            self,
            Error::Dns | Error::Connect | Error::Timeout | Error::Tls
        )
    }
}

fn api_error(code: i32, message: &str) -> Error {
    match code {
        40 | 41 => Error::WrongCredentials,
        50 => Error::NotAuthorized,
        70 => Error::NotFound,
        _ => Error::Api {
            code,
            message: redact(message),
        },
    }
}

pub(crate) fn curl_error(code: Option<i32>, stderr: &str) -> Error {
    let detail = redact(stderr.trim());
    match code {
        Some(6) => Error::Dns,
        Some(7) => Error::Connect,
        Some(28) => Error::Timeout,
        Some(35) | Some(51) | Some(58) | Some(59) | Some(60) | Some(77) => Error::Tls,
        Some(63) => Error::TooLarge,
        Some(22) => Error::Http(http_status(&detail)),
        Some(code) => Error::Curl { code, detail },
        None => Error::Tool("curl was stopped".into()),
    }
}

/// The status number in curl's "The requested URL returned error: 404".
fn http_status(detail: &str) -> u16 {
    detail
        .rsplit_once("error: ")
        .map(|(_, tail)| {
            tail.chars()
                .take_while(char::is_ascii_digit)
                .collect::<String>()
        })
        .and_then(|digits| digits.parse().ok())
        .unwrap_or(0)
}

pub(crate) fn io_error(error: io::Error) -> Error {
    Error::Io(error.to_string())
}

/// Hide the values of the `t`, `s` and `p` query parameters (token, salt, password) and of the
/// Plex, Jellyfin/Emby and Immich credential parameters. The one-letter keys match exactly;
/// the longer ones in any letter case.
pub fn redact(text: &str) -> String {
    const SECRET_KEYS: [&str; 8] = [
        "t=",
        "s=",
        "p=",
        "X-Plex-Token=",
        "X-Emby-Token=",
        "api_key=",
        "apiKey=",
        "Token=",
    ];
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(position) = rest.find(['?', '&']) {
        let (before, from_mark) = rest.split_at(position);
        out.push_str(before);
        let (mark, after) = from_mark.split_at(1);
        out.push_str(mark);
        let hit = SECRET_KEYS.iter().find(|key| {
            after.get(..key.len()).is_some_and(|head| {
                if key.len() == 2 {
                    head == **key
                } else {
                    head.eq_ignore_ascii_case(key)
                }
            })
        });
        match hit {
            Some(key) => {
                out.push_str(key);
                out.push_str("<redacted>");
                let value = &after[key.len()..];
                let end = value
                    .find(|c: char| matches!(c, '&' | '"' | '\'' | ')' | '>') || c.is_whitespace())
                    .unwrap_or(value.len());
                rest = &value[end..];
            }
            None => rest = after,
        }
    }
    out.push_str(rest);
    out
}

// ------------------------------------------------------------ credentials

/// What is kept on disk for an account: never the password.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Credentials {
    pub url: String,
    pub user: String,
    pub salt: String,
    pub token: String,
    /// Local address, further external addresses and custom headers; `url` stays for older
    /// builds and is always the first external address.
    #[serde(flatten)]
    pub net: Endpoints,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Credentials { .. }")
    }
}

/// `md5(password + salt)` as lowercase hex: the Subsonic `t` parameter.
pub fn derive_token(password: &str, salt: &str) -> String {
    let mut data = Vec::with_capacity(password.len() + salt.len());
    data.extend_from_slice(password.as_bytes());
    data.extend_from_slice(salt.as_bytes());
    crate::lastfm::hex(&crate::lastfm::md5(&data))
}

/// A fresh random salt (16 hex characters from the kernel's random source).
pub fn random_salt() -> Result<String, Error> {
    let mut bytes = [0u8; 8];
    File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .map_err(io_error)?;
    Ok(crate::lastfm::hex(&bytes))
}

impl Credentials {
    /// Turn a typed or imported password into salt and token.
    pub fn from_password(url: &str, user: &str, password: &str) -> Result<Credentials, Error> {
        let salt = random_salt()?;
        let token = derive_token(password, &salt);
        Ok(Credentials {
            url: url.to_string(),
            user: user.to_string(),
            salt,
            token,
            net: Endpoints::default(),
        })
    }

    /// [`from_password`](Self::from_password) for settings with a local address, backup
    /// addresses and custom headers.
    pub fn from_password_with(
        net: Endpoints,
        user: &str,
        password: &str,
    ) -> Result<Credentials, Error> {
        let mut credentials = Credentials::from_password("", user, password)?;
        credentials.set_endpoints(net)?;
        Ok(credentials)
    }

    /// The settings in use: the typed ones, or the `url` of an old file.
    pub fn endpoints(&self) -> Endpoints {
        self.net.or_legacy(&self.url, None)
    }

    /// Replace the networking settings. `url` becomes the first external address; settings with
    /// no valid address are refused and nothing changes.
    pub fn set_endpoints(&mut self, net: Endpoints) -> Result<(), Error> {
        let (url, _) = net.legacy_pair();
        let all = net.all();
        if url.is_empty() || !all.iter().all(|address| http_url(address)) {
            return Err(Error::InvalidUrl);
        }
        self.url = url;
        // Only the `url` is stored next to them: a second external address is kept typed.
        self.net = net.for_state_url_only();
        Ok(())
    }

    /// Replace the primary address (the first external one), keeping every other setting.
    pub fn set_url(&mut self, url: &str) -> Result<(), Error> {
        let mut net = self.endpoints();
        let second = net.external.get(1).cloned();
        net.set_legacy(url, second.as_deref());
        if net.external.first().map(String::as_str)
            != Some(crate::endpoints::trim_url(url).as_str())
        {
            return Err(Error::InvalidUrl);
        }
        self.set_endpoints(net)
    }
}

// ----------------------------------------------------------------- records

/// The server's answer to `ping`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ServerInfo {
    /// Subsonic API level.
    pub version: String,
    /// Server product ("navidrome").
    #[serde(rename = "type")]
    pub product: String,
    pub server_version: String,
    pub open_subsonic: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Artist {
    pub starred: Option<String>,
    pub id: String,
    pub name: String,
    pub album_count: u32,
    pub cover_art: Option<String>,
}

/// An artist with their albums (`getArtist`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ArtistDetail {
    pub id: String,
    pub name: String,
    pub album_count: u32,
    pub cover_art: Option<String>,
    pub album: Vec<Album>,
}

/// One letter group of the artist index.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct ArtistIndex {
    pub name: String,
    pub artist: Vec<Artist>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Artists {
    pub ignored_articles: String,
    pub index: Vec<ArtistIndex>,
}

impl Album {
    // Keep track-specific pictures. Some servers only return the album's cover.
    fn inherit_cover(&mut self) {
        let Some(cover) = self.cover_art.as_ref().filter(|id| !id.trim().is_empty()) else {
            return;
        };
        for song in &mut self.song {
            if song
                .cover_art
                .as_deref()
                .is_none_or(|id| id.trim().is_empty())
            {
                song.cover_art = Some(cover.clone());
            }
        }
    }
}

/// An album; `song` is filled by `getAlbum` only.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Album {
    pub starred: Option<String>,
    pub id: String,
    pub name: String,
    pub artist: String,
    pub artist_id: Option<String>,
    pub cover_art: Option<String>,
    pub song_count: u32,
    /// Seconds.
    pub duration: u32,
    pub year: Option<i32>,
    pub genre: Option<String>,
    pub created: Option<String>,
    pub play_count: u32,
    pub song: Vec<Song>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Song {
    pub starred: Option<String>,
    pub id: String,
    pub title: String,
    pub album: String,
    pub album_id: Option<String>,
    pub artist: String,
    pub artist_id: Option<String>,
    pub track: Option<u32>,
    pub disc_number: Option<u32>,
    pub year: Option<i32>,
    pub genre: Option<String>,
    pub cover_art: Option<String>,
    /// Bytes of the original file.
    pub size: u64,
    pub content_type: Option<String>,
    /// File extension of the original ("flac", "mp3").
    pub suffix: Option<String>,
    /// Seconds.
    pub duration: u32,
    /// Kilobits per second.
    pub bit_rate: Option<u32>,
    pub bit_depth: Option<u32>,
    pub sampling_rate: Option<u32>,
    pub channel_count: Option<u32>,
    /// Path under the server's music folder.
    pub path: Option<String>,
    pub play_count: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Playlist {
    pub id: String,
    pub name: String,
    pub comment: Option<String>,
    pub owner: Option<String>,
    pub public: bool,
    pub song_count: u32,
    /// Seconds.
    pub duration: u32,
    pub created: Option<String>,
    pub changed: Option<String>,
    pub cover_art: Option<String>,
    /// The tracks; filled by `getPlaylist` only.
    pub entry: Vec<Song>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct SearchResult {
    pub artist: Vec<Artist>,
    pub album: Vec<Album>,
    pub song: Vec<Song>,
}

// ----------------------------------------------------------------- options

/// Sort orders of `getAlbumList2`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlbumList {
    Random,
    Newest,
    Frequent,
    Recent,
    AlphabeticalByName,
    AlphabeticalByArtist,
    Starred,
}

impl AlbumList {
    fn as_str(self) -> &'static str {
        match self {
            AlbumList::Random => "random",
            AlbumList::Newest => "newest",
            AlbumList::Frequent => "frequent",
            AlbumList::Recent => "recent",
            AlbumList::AlphabeticalByName => "alphabeticalByName",
            AlbumList::AlphabeticalByArtist => "alphabeticalByArtist",
            AlbumList::Starred => "starred",
        }
    }
}

/// How many of each kind `search3` returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchLimits {
    pub artists: u32,
    pub albums: u32,
    pub songs: u32,
}

impl Default for SearchLimits {
    fn default() -> Self {
        SearchLimits {
            artists: 20,
            albums: 20,
            songs: 40,
        }
    }
}

/// Transcoding and start offset of a `stream` request; all `None` uses server defaults.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StreamOptions {
    /// "opus", "mp3", ... ("raw" for the original).
    pub format: Option<String>,
    /// Kilobits per second ceiling (0 or `None`: the server's default).
    pub max_bit_rate: Option<u32>,
    /// Start this many seconds in (transcoded streams only).
    pub time_offset: Option<u32>,
}

// -------------------------------------------------------------------- URLs

/// Percent-encode everything except the RFC 3986 unreserved characters.
pub(crate) fn encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(byte as char)
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

pub(crate) fn http_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    (lower.starts_with("http://") || lower.starts_with("https://"))
        && url.len() <= 2048
        && !url.chars().any(|c| c.is_control() || c.is_whitespace())
}

// ------------------------------------------------------------------ client

/// A Navidrome account: the server's addresses plus salted-token credentials.
#[derive(Clone)]
pub struct Client {
    net: Net,
    user: String,
    salt: String,
    token: String,
    curl: String,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("net", &self.net)
            .finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[derive(Default)]
struct Status {
    status: String,
    error: Option<ApiError>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ApiError {
    code: i32,
    message: String,
}

#[derive(Deserialize)]
struct Envelope<T> {
    #[serde(rename = "subsonic-response")]
    response: T,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct StatusEnvelope {
    #[serde(rename = "subsonic-response")]
    response: Status,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[derive(Default)]
struct ArtistsBody {
    artists: Artists,
}
#[derive(Deserialize, Default)]
#[serde(default)]
struct ArtistBody {
    artist: ArtistDetail,
}
#[derive(Deserialize, Default)]
#[serde(default)]
struct AlbumBody {
    album: Album,
}
#[derive(Deserialize, Default)]
#[serde(default)]
struct AlbumListBody {
    #[serde(rename = "albumList2")]
    album_list: AlbumListInner,
}
#[derive(Deserialize, Default)]
#[serde(default)]
struct AlbumListInner {
    album: Vec<Album>,
}
#[derive(Deserialize, Default)]
#[serde(default)]
struct PlaylistsBody {
    playlists: PlaylistsInner,
}
#[derive(Deserialize, Default)]
#[serde(default)]
struct PlaylistsInner {
    playlist: Vec<Playlist>,
}
#[derive(Deserialize, Default)]
#[serde(default)]
struct PlaylistBody {
    playlist: Playlist,
}
#[derive(Deserialize, Default)]
#[serde(default)]
struct SearchBody {
    #[serde(rename = "searchResult3")]
    result: SearchResult,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct PingBody {
    version: String,
    #[serde(rename = "type")]
    product: String,
    server_version: String,
    open_subsonic: bool,
}

/// Check the reply's `status` and map `failed` to an [`Error`]; the payload is not read.
fn check_status(body: &[u8]) -> Result<(), Error> {
    let envelope: StatusEnvelope =
        serde_json::from_slice(body).map_err(|e| Error::BadResponse(e.to_string()))?;
    let status = envelope.response;
    match status.status.as_str() {
        "ok" => Ok(()),
        "failed" => {
            let error = status.error.unwrap_or_default();
            Err(api_error(error.code, &error.message))
        }
        other => Err(Error::BadResponse(format!("status \"{}\"", redact(other)))),
    }
}

/// Parse a reply: `status: failed` becomes an error, otherwise the payload `T`.
fn parse_reply<T: for<'de> Deserialize<'de>>(body: &[u8]) -> Result<T, Error> {
    check_status(body)?;
    let envelope: Envelope<T> =
        serde_json::from_slice(body).map_err(|e| Error::BadResponse(e.to_string()))?;
    Ok(envelope.response)
}

#[path = "cast_share.rs"]
pub(crate) mod cast_share;

impl Client {
    /// An account from its stored parts. `url` is the server root, e.g. `https://music.example`.
    pub fn new(url: &str, user: &str, salt: &str, token: &str) -> Result<Client, Error> {
        Client::with_endpoints(Endpoints::from_legacy(url, None), user, salt, token)
    }

    /// An account reached through `endpoints` (local address, external list, custom headers).
    pub fn with_endpoints(
        endpoints: Endpoints,
        user: &str,
        salt: &str,
        token: &str,
    ) -> Result<Client, Error> {
        let net = Net::for_service(SERVICE, endpoints);
        let valid = !net.endpoints().external.is_empty()
            && net.all().iter().all(|address| http_url(address));
        if !valid || user.is_empty() || salt.is_empty() || token.is_empty() {
            return Err(Error::InvalidUrl);
        }
        Ok(Client {
            net,
            user: user.to_string(),
            salt: salt.to_string(),
            token: token.to_string(),
            curl: curl(),
        })
    }

    pub fn from_credentials(credentials: &Credentials) -> Result<Client, Error> {
        Client::with_endpoints(
            credentials.endpoints(),
            &credentials.user,
            &credentials.salt,
            &credentials.token,
        )
    }

    /// The addresses, the remembered one and the custom headers.
    pub fn net(&self) -> &Net {
        &self.net
    }

    /// The address that answered last, else the one a request would try first.
    pub fn base(&self) -> String {
        self.net.current().unwrap_or_else(|| self.net.first())
    }

    pub(crate) fn for_setup(
        ep: Endpoints,
        user: &str,
        password: &str,
        curl: &str,
    ) -> Result<Client, Error> {
        let salt = random_salt()?;
        let token = derive_token(password, &salt);
        let mut client = Self::with_endpoints(ep.clone(), user, &salt, &token)?;
        client.net = Net::new(ep);
        Ok(client.with_curl(curl))
    }

    /// Select the curl program for a new client.
    pub(crate) fn with_curl(mut self, program: &str) -> Client {
        self.curl = program.to_string();
        self
    }

    /// Where the Wi-Fi name comes from (tests).
    #[cfg(test)]
    pub(crate) fn with_ssid(mut self, ssid: crate::endpoints::SsidFn) -> Client {
        self.net = self.net.with_ssid(ssid);
        self
    }

    /// `redact` plus this account's own salt and token, and the values of its custom headers,
    /// wherever they appear.
    fn scrub(&self, text: &str) -> String {
        let mut text = redact(text)
            .replace(&self.token, "<redacted>")
            .replace(&self.salt, "<redacted>");
        for header in &self.net.endpoints().headers {
            if !header.value.is_empty() {
                text = text.replace(&header.value, "<redacted>");
            }
        }
        text
    }

    fn scrub_error(&self, error: Error) -> Error {
        match error {
            Error::Api { code, message } => Error::Api {
                code,
                message: self.scrub(&message),
            },
            Error::BadResponse(why) => Error::BadResponse(self.scrub(&why)),
            Error::Curl { code, detail } => Error::Curl {
                code,
                detail: self.scrub(&detail),
            },
            Error::Tool(why) => Error::Tool(self.scrub(&why)),
            Error::Io(why) => Error::Io(self.scrub(&why)),
            other @ (Error::InvalidUrl
            | Error::WrongCredentials
            | Error::NotAuthorized
            | Error::NotFound
            | Error::Dns
            | Error::Connect
            | Error::Timeout
            | Error::Tls
            | Error::Http(_)
            | Error::TooLarge
            | Error::Cancelled) => other,
        }
    }

    /// `url_at` the first address to try: for the URLs handed to the player and the downloader.
    fn url(&self, endpoint: &str, params: &[(&str, String)]) -> String {
        self.url_at(&self.net.first(), endpoint, params)
    }

    /// `<base>/rest/<endpoint>?u=..&t=..&s=..&v=..&c=..&f=json&<params>`.
    fn url_at(&self, base: &str, endpoint: &str, params: &[(&str, String)]) -> String {
        let mut url = format!(
            "{base}/rest/{endpoint}?u={}&t={}&s={}&v={API_VERSION}&c={CLIENT_NAME}&f=json",
            encode(&self.user),
            encode(&self.token),
            encode(&self.salt),
        );
        for (key, value) in params {
            url.push('&');
            url.push_str(key);
            url.push('=');
            url.push_str(&encode(value));
        }
        url
    }

    /// A call that returns JSON. A server that cannot be reached (dns, connect, timeout, tls)
    /// hands the call to the next address; any answer, an error too, ends it.
    fn call<T: for<'de> Deserialize<'de>>(
        &self,
        endpoint: &str,
        params: &[(&str, String)],
    ) -> Result<T, Error> {
        let send = || self.call_once(endpoint, params);
        if endpoint == "ping" || endpoint.starts_with("get") || endpoint.starts_with("search") {
            return crate::connection_retry::run(send, |result| {
                result
                    .as_ref()
                    .is_err_and(crate::connection_retry::temporary)
            });
        }
        send()
    }

    fn call_once<T: for<'de> Deserialize<'de>>(
        &self,
        endpoint: &str,
        params: &[(&str, String)],
    ) -> Result<T, Error> {
        let headers = self.net.headers();
        let mut unreachable = None;
        for base in self.net.bases() {
            let url = self.url_at(&base, endpoint, params);
            match fetch_json(&self.curl, &url, &headers) {
                Ok(body) => {
                    self.net.good(&base);
                    return parse_reply(&body).map_err(|e| self.scrub_error(e));
                }
                Err(error) if error.is_network() => unreachable = Some(error),
                Err(error) => return Err(self.scrub_error(error)),
            }
        }
        Err(unreachable.unwrap_or(Error::InvalidUrl))
    }

    /// The custom headers for `url`, when it is one of this server's addresses: they are meant
    /// for it and for no other host.
    fn headers_for(&self, url: &str) -> Vec<String> {
        let ours = self.net.all().iter().any(|base| {
            url.strip_prefix(base.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
        });
        if ours {
            self.net.headers()
        } else {
            Vec::new()
        }
    }

    // ---- calls

    /// Check the server and the credentials.
    pub fn ping(&self) -> Result<ServerInfo, Error> {
        let body: PingBody = self.call("ping", &[])?;
        Ok(ServerInfo {
            version: body.version,
            product: body.product,
            server_version: body.server_version,
            open_subsonic: body.open_subsonic,
        })
    }

    pub fn artists(&self) -> Result<Artists, Error> {
        // Navidrome reports 70 for an empty artist index. Keep 70 as NotFound for item requests.
        match self.call::<ArtistsBody>("getArtists", &[]) {
            Ok(body) => Ok(body.artists),
            Err(Error::NotFound) => Ok(Artists::default()),
            Err(error) => Err(error),
        }
    }

    pub fn artist(&self, id: &str) -> Result<ArtistDetail, Error> {
        Ok(self
            .call::<ArtistBody>("getArtist", &[("id", id.into())])?
            .artist)
    }

    /// An album with its tracks.
    pub fn album(&self, id: &str) -> Result<Album, Error> {
        let mut album = self
            .call::<AlbumBody>("getAlbum", &[("id", id.into())])?
            .album;
        album.inherit_cover();
        Ok(album)
    }

    /// `size` albums (the server allows up to 500) from `offset`.
    pub fn album_list(&self, kind: AlbumList, size: u32, offset: u32) -> Result<Vec<Album>, Error> {
        let params = [
            ("type", kind.as_str().to_string()),
            ("size", size.min(500).to_string()),
            ("offset", offset.to_string()),
        ];
        Ok(self
            .call::<AlbumListBody>("getAlbumList2", &params)?
            .album_list
            .album)
    }

    pub fn playlists(&self) -> Result<Vec<Playlist>, Error> {
        Ok(self
            .call::<PlaylistsBody>("getPlaylists", &[])?
            .playlists
            .playlist)
    }

    /// A playlist with its tracks.
    pub fn playlist(&self, id: &str) -> Result<Playlist, Error> {
        Ok(self
            .call::<PlaylistBody>("getPlaylist", &[("id", id.into())])?
            .playlist)
    }

    pub fn search(&self, query: &str, limits: SearchLimits) -> Result<SearchResult, Error> {
        let params = [
            ("query", query.to_string()),
            ("artistCount", limits.artists.to_string()),
            ("albumCount", limits.albums.to_string()),
            ("songCount", limits.songs.to_string()),
        ];
        Ok(self.call::<SearchBody>("search3", &params)?.result)
    }

    /// Read genre labels without fetching every album on the player.
    pub fn genres(&self) -> Result<Vec<String>, Error> {
        #[derive(Deserialize)]
        struct Genre {
            value: String,
        }
        #[derive(Deserialize, Default)]
        struct Genres {
            #[serde(default)]
            genre: Vec<Genre>,
        }
        #[derive(Deserialize)]
        struct Reply {
            #[serde(default)]
            genres: Genres,
        }
        Ok(self
            .call::<Reply>("getGenres", &[])?
            .genres
            .genre
            .into_iter()
            .map(|g| g.value)
            .collect())
    }

    pub fn tracks(&self, genre: &str, offset: u32, count: u32) -> Result<Vec<Song>, Error> {
        if genre.is_empty() {
            return Ok(self
                .call::<SearchBody>(
                    "search3",
                    &[
                        ("query", String::new()),
                        ("artistCount", "0".into()),
                        ("albumCount", "0".into()),
                        ("songOffset", offset.to_string()),
                        ("songCount", count.to_string()),
                    ],
                )?
                .result
                .song);
        }
        #[derive(Deserialize)]
        struct Reply {
            #[serde(rename = "songsByGenre", default)]
            songs: SearchResult,
        }
        Ok(self
            .call::<Reply>(
                "getSongsByGenre",
                &[
                    ("genre", genre.into()),
                    ("offset", offset.to_string()),
                    ("count", count.to_string()),
                ],
            )?
            .songs
            .song)
    }
    pub fn random_tracks(&self) -> Result<Vec<Song>, Error> {
        #[derive(Deserialize)]
        struct Reply {
            #[serde(rename = "randomSongs", default)]
            songs: SearchResult,
        }
        Ok(self
            .call::<Reply>("getRandomSongs", &[("size", "500".into())])?
            .songs
            .song)
    }

    /// Report a play. `submission = false` is a "now playing" notice; `time_ms` is the
    /// Unix time in milliseconds the play started.
    pub fn scrobble(&self, id: &str, time_ms: Option<u64>, submission: bool) -> Result<(), Error> {
        let mut params = vec![
            ("id", id.to_string()),
            ("submission", submission.to_string()),
        ];
        if let Some(time) = time_ms {
            params.push(("time", time.to_string()));
        }
        self.call::<PingBody>("scrobble", &params).map(|_| ())
    }

    // ---- URLs for the player and the downloader (not fetched here)

    /// `stream` URL: the original, or a transcode when `options` ask for one.
    pub fn stream_url(&self, id: &str, options: &StreamOptions) -> String {
        let mut params = vec![("id", id.to_string())];
        if let Some(format) = &options.format {
            params.push(("format", format.clone()));
        }
        if let Some(rate) = options.max_bit_rate {
            params.push(("maxBitRate", rate.to_string()));
        }
        if let Some(offset) = options.time_offset {
            params.push(("timeOffset", offset.to_string()));
        }
        self.url("stream", &params)
    }

    /// `download` URL: the original file, never transcoded.
    pub fn download_url(&self, id: &str) -> String {
        // Otherwise Navidrome's AutoTranscodeDownload can silently change the file format.
        self.url("download", &[("id", id.into()), ("format", "raw".into())])
    }

    /// `getCoverArt` URL, scaled to at most `size` pixels when given.
    pub fn cover_art_url(&self, id: &str, size: Option<u32>) -> String {
        let mut params = vec![("id", id.to_string())];
        if let Some(size) = size {
            params.push(("size", size.to_string()));
        }
        self.url("getCoverArt", &params)
    }

    /// Start curl on a [`stream_url`](Self::stream_url) or
    /// [`cover_art_url`](Self::cover_art_url): the body comes out of the child's stdout. The
    /// address (and the sign-in in it) stays inside the player; the caller kills the child when
    /// it is done with it.
    pub fn open_stream(&self, url: &str) -> Result<Child, Error> {
        self.open_cast_stream(url, None)
    }

    pub(crate) fn open_cast_stream(
        &self,
        url: &str,
        range: Option<(u64, u64)>,
    ) -> Result<Child, Error> {
        if !http_url(url) {
            return Err(Error::InvalidUrl);
        }
        let mut command = curl_command(&self.curl);
        if let Some((start, end)) = range {
            command
                .arg("--include")
                .arg("--range")
                .arg(format!("{start}-{end}"));
        }
        command
            .arg("--fail")
            .args(["--speed-limit", &STALL_BYTES_PER_SECOND.to_string()])
            .args(["--speed-time", &STALL_SECONDS.to_string()])
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let config = url_config(url, &self.headers_for(url));
        spawn_with_config(&mut command, &config).map_err(|e| Error::Tool(e.to_string()))
    }

    /// Fetch a [`stream_url`](Self::stream_url) or [`download_url`](Self::download_url) to
    /// `dest`: written as `<dest>.part` (resumed when one is left over), then renamed.
    /// `cancel` stops it early and keeps the partial file; `progress` gets the bytes so far.
    /// Returns the file's size.
    pub fn download_file(
        &self,
        url: &str,
        dest: &Path,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(u64),
    ) -> Result<u64, Error> {
        download(
            &self.curl,
            url,
            &self.headers_for(url),
            dest,
            cancel,
            progress,
        )
        .map_err(|e| self.scrub_error(e))
    }

    /// Fetch a byte range (`bytes=start-end_inclusive`). Returns `Ok(Some((bytes, total_len)))`
    /// when the server answers `206 Partial Content` with a `Content-Range` total length, or
    /// `Ok(None)` when the server does not support range requests.
    pub fn fetch_range(
        &self,
        url: &str,
        start: u64,
        end_inclusive: u64,
    ) -> Result<Option<(Vec<u8>, u64)>, Error> {
        if !http_url(url) {
            return Err(Error::InvalidUrl);
        }
        let mut command = curl_command(&self.curl);
        let span = end_inclusive.saturating_sub(start).saturating_add(1);
        let max_bytes = usize::try_from(span)
            .unwrap_or(1024 * 1024)
            .saturating_add(32 * 1024);
        command
            .arg("--include")
            .args(["--max-time", "20"])
            .args(["--write-out", "\n%{http_code}"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut headers = self.headers_for(url);
        headers.push(format!("Range: bytes={start}-{end_inclusive}"));
        let config = url_config(url, &headers);
        let mut child =
            spawn_with_config(&mut command, &config).map_err(|e| Error::Tool(e.to_string()))?;
        let mut out = Vec::new();
        if let Some(stdout) = child.stdout.take() {
            let read = stdout.take(max_bytes as u64 + 16).read_to_end(&mut out);
            if let Err(e) = read {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Error::Io(e.to_string()));
            }
        }
        if out.len() > max_bytes + 8 {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(None);
        }
        let stderr = read_stderr(&mut child);
        let status = child.wait().map_err(|e| Error::Io(e.to_string()))?;
        if !status.success() {
            return Err(self.scrub_error(curl_error(status.code(), &stderr)));
        }
        let split = out.iter().rposition(|b| *b == b'\n');
        let (raw_body, code) = split.map_or((&out[..], &[][..]), |at| (&out[..at], &out[at + 1..]));
        let status = String::from_utf8_lossy(code)
            .trim()
            .parse::<u16>()
            .map_err(|_| Error::BadResponse("no HTTP status".into()))?;
        if status != 206 {
            return Ok(None);
        }
        let (body, content_range) = split_headers(raw_body);
        let Some(total) = content_range.as_deref().and_then(parse_content_range_total) else {
            return Ok(None);
        };
        let expected = format!("bytes {start}-{end_inclusive}/{total}");
        if end_inclusive >= total
            || body.len() as u64 != span
            || !content_range.is_some_and(|v| v.eq_ignore_ascii_case(&expected))
        {
            return Ok(None);
        }
        Ok(Some((body, total)))
    }
}

pub(crate) fn split_headers(raw: &[u8]) -> (Vec<u8>, Option<String>) {
    let mut rest = raw;
    let mut content_range = None;
    while let Some(sep) = rest.windows(4).position(|w| w == b"\r\n\r\n") {
        let head = String::from_utf8_lossy(&rest[..sep]);
        let is_redirect = head
            .lines()
            .next()
            .is_some_and(|status| status.starts_with("HTTP/") && status.contains(" 3"));
        content_range = head.lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("content-range")
                .then(|| value.trim().to_owned())
        });
        rest = &rest[sep + 4..];
        if !is_redirect {
            break;
        }
    }
    (rest.to_vec(), content_range)
}

pub(crate) fn parse_content_range_total(header: &str) -> Option<u64> {
    let (_, total) = header.split_once('/')?;
    let total = total.trim();
    if total == "*" {
        return None;
    }
    total.parse::<u64>().ok().filter(|&n| n > 0)
}

// -------------------------------------------------------------------- curl

/// The player's curl for http(s) only: redirects (at most five), no other protocol.
pub(crate) fn curl_command(program: &str) -> Command {
    let mut command = curl_base(program);
    command.args(["--location", "--max-redirs", "5"]);
    command
}

/// The player's curl for http(s) only, following no redirect: for a call that carries a
/// credential header which must not leave the host it was meant for.
pub(crate) fn curl_command_no_redirects(program: &str) -> Command {
    curl_base(program)
}

fn curl_base(program: &str) -> Command {
    let mut command = Command::new(program);
    command
        .args(["--silent", "--show-error"])
        .args(["--proto", "=http,https", "--proto-redir", "=http,https"])
        .args(["--user-agent", USER_AGENT, "--connect-timeout", "10"]);
    command
}

/// `value` as a curl config string: `\\`, `"` and control characters escaped.
fn quoted(value: &str) -> String {
    let mut out = String::from("\"");
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

/// One curl config line, `key = "value"` (`url`, `header`, `data`).
pub(crate) fn config_line(key: &str, value: &str) -> String {
    format!("{key} = {}\n", quoted(value))
}

/// The curl config for `url` and the custom `headers` (`Name: value` lines): the address
/// carries the sign-in and a header is a secret, so they go to curl on stdin (`--config -`),
/// never on the command line where any local process could read them.
pub(crate) fn url_config(url: &str, headers: &[String]) -> String {
    let mut config = config_line("url", url);
    for header in headers {
        config.push_str(&config_line("header", header));
    }
    config
}

/// Start `command` with `config` (lines from [`config_line`]) on stdin: the address, headers
/// and body that hold a secret stay off the command line.
pub(crate) fn spawn_with_config(command: &mut Command, config: &str) -> io::Result<Child> {
    command.args(["--config", "-"]).stdin(Stdio::piped());
    // A program written a moment ago can still be open for writing in a thread that forked at that
    // instant: exec says "Text file busy" (ETXTBSY) until that child execs. Try again shortly.
    let mut tries = 0;
    let mut child = loop {
        match command.spawn() {
            Err(e) if e.raw_os_error() == Some(26) && tries < 50 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            other => break other?,
        }
    };
    if let Some(mut stdin) = child.stdin.take() {
        // A curl that exits early closes the pipe; its exit status tells the story.
        let _ = stdin.write_all(config.as_bytes());
    }
    Ok(child)
}

pub(crate) fn read_stderr(child: &mut Child) -> String {
    let mut text = Vec::new();
    if let Some(stderr) = child.stderr.take() {
        // A curl error line is short; the cap only guards against a runaway.
        let _ = stderr.take(8192).read_to_end(&mut text);
    }
    String::from_utf8_lossy(&text).into_owned()
}

/// GET a JSON reply, bounded in size and time.
fn fetch_json(program: &str, url: &str, headers: &[String]) -> Result<Vec<u8>, Error> {
    let mut command = curl_command(program);
    command
        .args(["--fail", "--max-time", "20"])
        .args(["--max-filesize", &JSON_MAX_BYTES.to_string()])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = spawn_with_config(&mut command, &url_config(url, headers))
        .map_err(|e| Error::Tool(e.to_string()))?;
    let mut body = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        // `--max-filesize` needs a Content-Length; this cap holds for chunked replies too.
        let read = stdout
            .take(JSON_MAX_BYTES as u64 + 1)
            .read_to_end(&mut body);
        if let Err(e) = read {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io_error(e));
        }
    }
    if body.len() > JSON_MAX_BYTES {
        let _ = child.kill();
        let _ = child.wait();
        return Err(Error::TooLarge);
    }
    let stderr = read_stderr(&mut child);
    let status = child.wait().map_err(io_error)?;
    if status.success() {
        Ok(body)
    } else {
        Err(curl_error(status.code(), &stderr))
    }
}

fn part_path(dest: &Path) -> PathBuf {
    let mut name = dest.as_os_str().to_os_string();
    name.push(".part");
    PathBuf::from(name)
}

/// Whether the failed download should start over instead of resuming: the server
/// refused the range (416, or curl's "no byte ranges" exit 33).
fn restart_wanted(error: &Error) -> bool {
    matches!(error, Error::Http(416) | Error::Curl { code: 33, .. })
}

fn download(
    program: &str,
    url: &str,
    headers: &[String],
    dest: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> Result<u64, Error> {
    if !http_url(url) {
        return Err(Error::InvalidUrl);
    }
    download_with_config(program, &url_config(url, headers), dest, cancel, progress)
}

/// [`download`] for a curl config that holds the address and any credential header.
pub(crate) fn download_with_config(
    program: &str,
    config: &str,
    dest: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> Result<u64, Error> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(io_error)?;
    }
    let part = part_path(dest);
    let mut outcome = download_once(program, config, &part, cancel, progress);
    if matches!(&outcome, Err(error) if restart_wanted(error)) {
        let _ = fs::remove_file(&part);
        outcome = download_once(program, config, &part, cancel, progress);
    }
    let content_type = outcome?;
    if let Some(error) = error_reply(&part, &content_type) {
        let _ = fs::remove_file(&part);
        return Err(error);
    }
    fs::rename(&part, dest).map_err(io_error)?;
    fs::metadata(dest).map(|m| m.len()).map_err(io_error)
}

/// One curl run into `part`, resuming what is there. Returns the reply's content type.
fn download_once(
    program: &str,
    config: &str,
    part: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> Result<String, Error> {
    let mut command = curl_command(program);
    command
        .arg("--fail")
        .args(["--speed-limit", &STALL_BYTES_PER_SECOND.to_string()])
        .args(["--speed-time", &STALL_SECONDS.to_string()])
        .args(["--continue-at", "-", "--write-out", "%{content_type}"])
        .arg("--output")
        .arg(part)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child =
        spawn_with_config(&mut command, config).map_err(|e| Error::Tool(e.to_string()))?;
    let status = loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Error::Cancelled);
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(io_error(e));
            }
        }
        progress(fs::metadata(part).map(|m| m.len()).unwrap_or(0));
        thread::sleep(POLL);
    };
    let stderr = read_stderr(&mut child);
    if !status.success() {
        return Err(curl_error(status.code(), &stderr));
    }
    progress(fs::metadata(part).map(|m| m.len()).unwrap_or(0));
    let mut content_type = String::new();
    if let Some(mut stdout) = child.stdout.take() {
        let mut bytes = Vec::new();
        let _ = stdout.read_to_end(&mut bytes);
        content_type = String::from_utf8_lossy(&bytes).trim().to_ascii_lowercase();
    }
    Ok(content_type)
}

/// A server that fails a `stream`/`download` still answers 200 with a JSON or XML body.
fn error_reply(part: &Path, content_type: &str) -> Option<Error> {
    let looks_like_error = content_type.contains("json") || content_type.contains("xml");
    let small = fs::metadata(part)
        .map(|m| m.len() <= ERROR_BODY_MAX)
        .unwrap_or(false);
    if !(looks_like_error && small) {
        return None;
    }
    let body = fs::read(part).ok()?;
    match check_status(&body) {
        Err(error) => Some(error),
        Ok(()) => Some(Error::BadResponse(
            "expected audio, got a text reply".into(),
        )),
    }
}

#[cfg(test)]
mod tests;
