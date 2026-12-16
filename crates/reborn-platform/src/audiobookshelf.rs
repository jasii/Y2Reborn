//! Audiobookshelf client: request building, sign-in with token refresh, and typed replies.
//!
//! The network side is the spawned `curl`, as in [`crate::subsonic`]: the address, the bearer
//! token and any body go to curl as a config on stdin (never on the command line, where any local
//! process could read them). The password is sent once, to `/login`, and never kept: the client
//! holds the access and refresh tokens only. Nothing here logs or returns a token: every error
//! text is scrubbed of them.
//!
//! The server is Audiobookshelf 2.26 or newer (refresh tokens). A call that gets `401` refreshes
//! the access token once and retries; if that fails too, the error is [`Error::SignInAgain`].
//! `429` backs the client off for a while. When an alternate address is configured, it is tried
//! when the main one cannot be reached, and the one that worked is used first from then on.

mod lists;
mod records;

pub use lists::PlaylistEntry;
pub use records::*;

use crate::endpoints::{Endpoints, Net};
use crate::subsonic;
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::Path;
use std::process::{Child, Stdio};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Identifies Audiobookshelf entries in the play queue (`Track::source_id`).
pub const SOURCE_ID: &str = "audiobookshelf";
/// The client name the server records for play sessions.
pub const CLIENT_NAME: &str = "Reborn Y2";
/// The oldest server this client speaks to (the first with refresh tokens).
pub const MIN_SERVER_VERSION: (u32, u32, u32) = (2, 26, 0);
/// The audio types FFmpeg in the image decodes, sent with a play request so the server picks
/// direct play.
pub const SUPPORTED_MIME_TYPES: [&str; 9] = [
    "audio/mpeg",
    "audio/mp4",
    "audio/x-m4a",
    "audio/flac",
    "audio/ogg",
    "audio/opus",
    "audio/aac",
    "audio/x-aiff",
    "audio/webm",
];

const TIMEOUT_SECONDS: u32 = 20;
const PLAY_TIMEOUT_SECONDS: u32 = 30;
/// A cover or author picture larger than this is refused.
pub const IMAGE_MAX_BYTES: usize = 4_000_000;
/// How long a `429` keeps the client from calling the server.
const RATE_LIMIT_BACKOFF: Duration = Duration::from_secs(30);
const STALL_SECONDS: u32 = 30;
const STALL_BYTES_PER_SECOND: u32 = 1024;

// ------------------------------------------------------------------ errors

/// Why a call failed. [`Display`](std::fmt::Display) gives text fit for the screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The server address is not an http(s) URL.
    InvalidUrl,
    /// `/login` refused the user name or password.
    WrongCredentials,
    /// The tokens no longer work (refresh failed or the refresh token was revoked).
    SignInAgain,
    /// `403`: the user may not do this.
    NotAuthorized,
    /// `404`: the item does not exist (any more).
    NotFound,
    /// `429`: too many requests; try again after this many seconds.
    RateLimited { retry_in: u32 },
    /// The server is older than [`MIN_SERVER_VERSION`] (`found` is empty when it sent none).
    ServerTooOld { found: String },
    /// The server allows only OpenID sign-in, which needs a browser.
    LocalSignInOff,
    /// Nothing answered at this address (not found, refused, or no network).
    Unreachable { address: String },
    /// The server did not answer in time.
    Timeout { address: String },
    /// The certificate or TLS handshake was refused.
    Tls { address: String },
    /// Another non-success HTTP status.
    Http(u16),
    /// The reply exceeded its size limit.
    TooLarge,
    /// The reply was not what an Audiobookshelf server sends.
    BadResponse(String),
    /// curl is missing or could not start.
    Tool(String),
    /// curl failed in another way (exit code, scrubbed detail).
    Curl { code: i32, detail: String },
    /// Reading or writing a local file failed.
    Io(String),
    /// The caller cancelled; a partial download stays resumable.
    Cancelled,
}

impl Error {
    /// The address could not be reached, in time or securely: another address may work.
    fn is_network(&self) -> bool {
        matches!(
            self,
            Error::Unreachable { .. } | Error::Timeout { .. } | Error::Tls { .. }
        )
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::InvalidUrl => f.write_str("Not a valid server address."),
            Error::WrongCredentials => f.write_str("Wrong user name or password."),
            Error::SignInAgain => f.write_str("Sign in again."),
            Error::NotAuthorized => f.write_str("This user is not allowed to do that."),
            Error::NotFound => f.write_str("Not found on the server."),
            Error::RateLimited { retry_in } => {
                write!(f, "Too many requests. Try again in {retry_in} s.")
            }
            Error::ServerTooOld { found } if found.is_empty() => write!(
                f,
                "Audiobookshelf {} or newer is needed.",
                version_text(MIN_SERVER_VERSION)
            ),
            Error::ServerTooOld { found } => write!(
                f,
                "Audiobookshelf {found} is too old; {} or newer is needed.",
                version_text(MIN_SERVER_VERSION)
            ),
            Error::LocalSignInOff => f.write_str("This server allows only single sign-on."),
            Error::Unreachable { address } => write!(f, "Couldn't reach {address}."),
            Error::Timeout { address } => write!(f, "{address} didn't answer."),
            Error::Tls { address } => write!(f, "The certificate of {address} isn't trusted."),
            Error::Http(status) => write!(f, "The server refused the request ({status})."),
            Error::TooLarge => f.write_str("The server's reply is too large."),
            Error::BadResponse(why) => write!(f, "Not an Audiobookshelf server reply: {why}"),
            Error::Tool(why) => write!(f, "Network tool unavailable: {why}"),
            Error::Curl { code, detail } => write!(f, "The request failed (curl {code}) {detail}"),
            Error::Io(why) => write!(f, "Storage error: {why}"),
            Error::Cancelled => f.write_str("Cancelled."),
        }
    }
}

impl std::error::Error for Error {}

fn version_text((major, minor, patch): (u32, u32, u32)) -> String {
    format!("{major}.{minor}.{patch}")
}

/// `"2.26.1"`, `"v2.26.1"`, `"2.27.0-beta.1"` as numbers; `None` for anything else.
pub fn parse_version(text: &str) -> Option<(u32, u32, u32)> {
    let text = text.trim().trim_start_matches('v');
    let core = text.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next().map_or(Some(0), |p| p.parse().ok())?;
    Some((major, minor, patch))
}

impl ServerStatus {
    /// Whether this is an Audiobookshelf server that can sign a user in with a password and is
    /// new enough ([`MIN_SERVER_VERSION`]).
    pub fn check_supported(&self) -> Result<(), Error> {
        if self
            .app
            .as_deref()
            .is_some_and(|app| !app.eq_ignore_ascii_case("audiobookshelf"))
        {
            return Err(Error::BadResponse("not an Audiobookshelf server".into()));
        }
        let Some(version) = self.server_version.as_deref() else {
            return Err(Error::BadResponse("no server version".into()));
        };
        match parse_version(version) {
            Some(found) if found >= MIN_SERVER_VERSION => {}
            _ => {
                return Err(Error::ServerTooOld {
                    found: version.trim().to_owned(),
                })
            }
        }
        if !self.supports_local() {
            return Err(Error::LocalSignInOff);
        }
        Ok(())
    }
}

// ------------------------------------------------------------ credentials

/// What is kept on disk for an account: the tokens, never the password.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Credentials {
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alt_url: Option<String>,
    pub user: String,
    pub user_id: String,
    pub access: String,
    pub refresh: String,
    /// Local address, external list and custom headers; `url`/`alt_url` stay for older builds.
    #[serde(flatten)]
    pub net: Endpoints,
}

impl Credentials {
    /// The settings in use: the typed ones, or the legacy pair of an old file.
    pub fn endpoints(&self) -> Endpoints {
        self.net.or_legacy(&self.url, self.alt_url.as_deref())
    }
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials")
            .field("url", &self.url)
            .field("user", &self.user)
            .finish_non_exhaustive()
    }
}

// ----------------------------------------------------------------- options

/// Paging of a list call (`limit` 0 or absent: the server's default of all).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Paging {
    pub limit: Option<u32>,
    /// Zero-based.
    pub page: Option<u32>,
    pub descending: bool,
}

/// Sort orders of the item list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemSort {
    Title,
    AuthorName,
    AuthorNameLastFirst,
    PublishedYear,
    AddedAt,
    Size,
    Duration,
    UpdatedAt,
    Progress,
    ProgressFinishedAt,
    Random,
    /// Podcasts: the show's author.
    PodcastAuthor,
    /// Podcasts: number of episodes.
    NumEpisodes,
}

impl ItemSort {
    pub fn as_str(self) -> &'static str {
        match self {
            ItemSort::Title => "media.metadata.title",
            ItemSort::AuthorName => "media.metadata.authorName",
            ItemSort::AuthorNameLastFirst => "media.metadata.authorNameLF",
            ItemSort::PublishedYear => "media.metadata.publishedYear",
            ItemSort::AddedAt => "addedAt",
            ItemSort::Size => "size",
            ItemSort::Duration => "media.duration",
            ItemSort::UpdatedAt => "updatedAt",
            ItemSort::Progress => "progress",
            ItemSort::ProgressFinishedAt => "progress.finishedAt",
            ItemSort::Random => "random",
            ItemSort::PodcastAuthor => "media.metadata.author",
            ItemSort::NumEpisodes => "media.numTracks",
        }
    }
}

/// Sort orders of the series list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeriesSort {
    Name,
    NumBooks,
    AddedAt,
    LastBookAdded,
    LastBookUpdated,
    TotalDuration,
    Random,
}

impl SeriesSort {
    pub fn as_str(self) -> &'static str {
        match self {
            SeriesSort::Name => "name",
            SeriesSort::NumBooks => "numBooks",
            SeriesSort::AddedAt => "addedAt",
            SeriesSort::LastBookAdded => "lastBookAdded",
            SeriesSort::LastBookUpdated => "lastBookUpdated",
            SeriesSort::TotalDuration => "totalDuration",
            SeriesSort::Random => "random",
        }
    }
}

/// Sort orders of the author list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthorSort {
    Name,
    NumBooks,
    AddedAt,
}

impl AuthorSort {
    pub fn as_str(self) -> &'static str {
        match self {
            AuthorSort::Name => "name",
            AuthorSort::NumBooks => "numBooks",
            AuthorSort::AddedAt => "addedAt",
        }
    }
}

/// A filter of the item list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Filter {
    InProgress,
    NotStarted,
    NotFinished,
    Finished,
    /// Books of the author with this id.
    Author(String),
    /// Books of the series with this id.
    Series(String),
    Narrator(String),
    Genre(String),
    Tag(String),
}

impl Filter {
    /// The server's `group.value` text: names and ids are percent-encoded, then base64.
    pub fn to_query(&self) -> String {
        let (group, value) = match self {
            Filter::InProgress => return "progress.in-progress".into(),
            Filter::NotStarted => return "progress.not-started".into(),
            Filter::NotFinished => return "progress.not-finished".into(),
            Filter::Finished => return "progress.finished".into(),
            Filter::Author(id) => ("authors", id),
            Filter::Series(id) => ("series", id),
            Filter::Narrator(name) => ("narrators", name),
            Filter::Genre(name) => ("genres", name),
            Filter::Tag(name) => ("tags", name),
        };
        format!("{group}.{}", base64(subsonic::encode(value).as_bytes()))
    }
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |acc, (i, b)| acc | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The item list's options.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ItemsQuery {
    pub paging: Paging,
    pub sort: Option<ItemSort>,
    pub filter: Option<Filter>,
    /// Fold the books of a series into one entry.
    pub collapse_series: bool,
    /// Podcast libraries: count the episodes the user has not finished.
    pub episode_counts: bool,
}

/// Changes to a user's progress in an item; absent fields stay as they are.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgressUpdate {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_time: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration: Option<f64>,
    /// 0.0 to 1.0; worked out from the two above when absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_finished: Option<bool>,
}

impl ProgressUpdate {
    pub fn finished(finished: bool) -> ProgressUpdate {
        ProgressUpdate {
            is_finished: Some(finished),
            ..ProgressUpdate::default()
        }
    }

    /// Place and total in seconds; the share and the finished flag follow.
    pub fn at(current_time: f64, duration: f64) -> ProgressUpdate {
        let progress = (duration > 0.).then(|| (current_time / duration).clamp(0., 1.));
        ProgressUpdate {
            current_time: Some(current_time),
            duration: Some(duration),
            progress,
            is_finished: progress.map(|p| p >= 1.),
        }
    }
}

/// What a running play session reports to `sync` and `close`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncPoint {
    /// Seconds listened since the last report.
    pub time_listened: f64,
    /// Seconds into the whole book.
    pub current_time: f64,
}

// ------------------------------------------------------------------ client

struct Session {
    user: String,
    user_id: String,
    access: String,
    refresh: String,
}

struct Inner {
    /// The addresses to try, in order, and the one that answered last.
    net: Net,
    session: Mutex<Session>,
    /// Serialises token refreshes: a second caller finds the new token already in place.
    refresh_lock: Mutex<()>,
    /// Last file whose initial range the playback decoder opened successfully.
    seekable_file: Mutex<Option<String>>,
    /// No calls before this moment (after a `429`).
    blocked_until: Mutex<Option<Instant>>,
    curl: String,
}

/// An Audiobookshelf account: server address(es) and the user's tokens. Cheap to clone; clones
/// share the tokens, so a refresh made by one is seen by all.
#[derive(Clone)]
pub struct Client {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("base", &self.base())
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Auth {
    Bearer,
    None,
}

struct Request {
    method: &'static str,
    path: String,
    body: Option<String>,
    headers: Vec<(&'static str, String)>,
    auth: Auth,
    timeout: u32,
    max_bytes: usize,
    /// The call is the sign-in: a `401` means wrong credentials, not an expired token.
    login: bool,
    include_headers: bool,
}

impl Request {
    fn new(method: &'static str, path: String) -> Request {
        Request {
            method,
            path,
            body: None,
            headers: Vec::new(),
            auth: Auth::Bearer,
            timeout: TIMEOUT_SECONDS,
            max_bytes: subsonic::JSON_MAX_BYTES,
            login: false,
            include_headers: false,
        }
    }

    fn json(mut self, body: &impl Serialize) -> Result<Request, Error> {
        let text = serde_json::to_string(body).map_err(|e| Error::BadResponse(e.to_string()))?;
        self.headers
            .push(("Content-Type", "application/json".to_owned()));
        self.body = Some(text);
        Ok(self)
    }
}

struct Reply {
    status: u16,
    body: Vec<u8>,
    content_range: Option<String>,
}

fn split_headers(raw: &[u8]) -> (Vec<u8>, Option<String>) {
    let Some(sep) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return (raw.to_vec(), None);
    };
    let head = String::from_utf8_lossy(&raw[..sep]);
    let content_range = head.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.trim()
            .eq_ignore_ascii_case("content-range")
            .then(|| value.trim().to_owned())
    });
    (raw[sep + 4..].to_vec(), content_range)
}

fn parse_content_range_total(header: &str) -> Option<u64> {
    let (_, total) = header.split_once('/')?;
    let total = total.trim();
    if total == "*" {
        return None;
    }
    total.parse::<u64>().ok().filter(|&n| n > 0)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A path with a query string: values percent-encoded.
fn with_query(path: &str, params: &[(&str, String)]) -> String {
    let mut out = path.to_owned();
    for (i, (key, value)) in params.iter().enumerate() {
        out.push(if i == 0 { '?' } else { '&' });
        out.push_str(key);
        out.push('=');
        out.push_str(&subsonic::encode(value));
    }
    out
}

fn paging_params(paging: Paging, params: &mut Vec<(&'static str, String)>) {
    if let Some(limit) = paging.limit {
        params.push(("limit", limit.to_string()));
    }
    if let Some(page) = paging.page {
        params.push(("page", page.to_string()));
    }
    if paging.descending {
        params.push(("desc", "1".into()));
    }
}

fn clean_base(url: &str) -> Result<String, Error> {
    let base = url.trim().trim_end_matches('/');
    if subsonic::http_url(base) {
        Ok(base.to_owned())
    } else {
        Err(Error::InvalidUrl)
    }
}

/// An error from [`subsonic`]'s curl handling, as ours, naming `address`.
fn from_curl(error: subsonic::Error, address: &str) -> Error {
    let address = address.to_owned();
    match error {
        subsonic::Error::Dns | subsonic::Error::Connect => Error::Unreachable { address },
        subsonic::Error::Timeout => Error::Timeout { address },
        subsonic::Error::Tls => Error::Tls { address },
        subsonic::Error::Http(status) => Error::Http(status),
        subsonic::Error::TooLarge => Error::TooLarge,
        subsonic::Error::Tool(why) => Error::Tool(why),
        subsonic::Error::Curl { code, detail } => Error::Curl { code, detail },
        subsonic::Error::Io(why) => Error::Io(why),
        subsonic::Error::Cancelled => Error::Cancelled,
        subsonic::Error::InvalidUrl => Error::InvalidUrl,
        other => Error::BadResponse(other.to_string()),
    }
}

impl Client {
    /// An account that is not signed in yet: [`status`](Self::status) and
    /// [`login`](Self::login) work.
    pub fn new(url: &str, alt_url: Option<&str>) -> Result<Client, Error> {
        if let Some(alt) = alt_url.map(str::trim).filter(|a| !a.is_empty()) {
            clean_base(alt)?;
        }
        clean_base(url)?;
        Client::with_endpoints(Endpoints::from_legacy(url, alt_url))
    }

    /// [`new`](Self::new) for settings with a local address and custom headers. Every address
    /// is checked here, before the network is.
    pub fn with_endpoints(endpoints: Endpoints) -> Result<Client, Error> {
        Self::build(endpoints, |ep| Net::for_service("audiobookshelf", ep))
    }

    pub(crate) fn for_setup(endpoints: Endpoints, curl: &str) -> Result<Client, Error> {
        Ok(Self::build(endpoints, Net::new)?.with_curl(curl))
    }

    fn build(
        mut endpoints: Endpoints,
        network: impl FnOnce(Endpoints) -> Net,
    ) -> Result<Client, Error> {
        for url in endpoints.external.iter_mut() {
            *url = clean_base(url)?;
        }
        if let Some(local) = endpoints.local.as_mut() {
            local.url = clean_base(&local.url)?;
        }
        let net = network(endpoints);
        if net.is_empty() {
            return Err(Error::InvalidUrl);
        }
        Ok(Client {
            inner: Arc::new(Inner {
                net,
                session: Mutex::new(Session {
                    user: String::new(),
                    user_id: String::new(),
                    access: String::new(),
                    refresh: String::new(),
                }),
                refresh_lock: Mutex::new(()),
                seekable_file: Mutex::new(None),
                blocked_until: Mutex::new(None),
                curl: subsonic::curl(),
            }),
        })
    }

    /// An account from its stored parts.
    pub fn from_credentials(credentials: &Credentials) -> Result<Client, Error> {
        let client = Client::with_endpoints(credentials.endpoints())?;
        {
            let mut session = lock(&client.inner.session);
            session.user = credentials.user.clone();
            session.user_id = credentials.user_id.clone();
            session.access = credentials.access.clone();
            session.refresh = credentials.refresh.clone();
        }
        Ok(client)
    }

    /// Select the curl program for a new client.
    pub(crate) fn with_curl(mut self, program: &str) -> Client {
        // A new client is not shared yet, so this always finds the inner state.
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.curl = program.to_owned();
        }
        self
    }

    /// Name the Wi-Fi network from `ssid` instead of the supplicant (tests).
    #[cfg(test)]
    pub(crate) fn with_ssid(mut self, ssid: crate::endpoints::SsidFn) -> Client {
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.net = inner.net.clone().with_ssid(ssid);
        }
        self
    }

    /// The tokens as they are now (a refresh changes them): save these after a call.
    pub fn credentials(&self) -> Credentials {
        let session = lock(&self.inner.session);
        let all = self.inner.net.endpoints();
        let (url, alt_url) = all.legacy_pair();
        let net = all.for_state();
        Credentials {
            url,
            alt_url,
            net,
            user: session.user.clone(),
            user_id: session.user_id.clone(),
            access: session.access.clone(),
            refresh: session.refresh.clone(),
        }
    }

    /// A worker can finish after another call has already rotated the account tokens.
    /// Return only real changes, together with the token they replace.
    pub fn refreshed_since(&self, mut previous: Credentials) -> Option<(String, Credentials)> {
        let session = lock(&self.inner.session);
        if previous.access == session.access && previous.refresh == session.refresh {
            return None;
        }
        let before = std::mem::replace(&mut previous.access, session.access.clone());
        previous.refresh.clone_from(&session.refresh);
        Some((before, previous))
    }

    /// Keep a long-lived download client in step with this account's renewed session.
    pub fn adopt_tokens(&self, current: &Credentials) {
        let mut session = lock(&self.inner.session);
        if session.user_id == current.user_id && session.user == current.user {
            session.access.clone_from(&current.access);
            session.refresh.clone_from(&current.refresh);
        }
    }

    pub fn user_id(&self) -> String {
        lock(&self.inner.session).user_id.clone()
    }

    /// The address that answered last (or the main one).
    pub fn base(&self) -> String {
        let net = &self.inner.net;
        net.current().unwrap_or_else(|| net.first())
    }

    /// Open sessions authorize the receiver for this book without account tokens.
    /// Keep this URL in memory only. A receiver cannot supply custom headers.
    pub fn receiver_track(&self, session: &str, index: u32) -> Option<String> {
        if index == 0
            || session.is_empty()
            || !session
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
            || !self.inner.net.headers().is_empty()
        {
            return None;
        }
        let base = self.base();
        if base.contains(['@', '?', '#']) || !self.inner.net.all().contains(&base) {
            return None;
        }
        Some(format!("{base}/public/session/{session}/track/{index}"))
    }

    fn access(&self) -> String {
        lock(&self.inner.session).access.clone()
    }

    /// `text` without this account's tokens or `extra` secrets, wherever they appear.
    fn scrub(&self, text: &str, extra: &[&str]) -> String {
        let session = lock(&self.inner.session);
        let mut text = text.to_owned();
        for secret in [session.access.as_str(), session.refresh.as_str()]
            .into_iter()
            .chain(extra.iter().copied())
        {
            if !secret.is_empty() {
                text = text.replace(secret, "<redacted>");
            }
        }
        text
    }

    fn scrub_error(&self, error: Error, extra: &[&str]) -> Error {
        match error {
            Error::BadResponse(why) => Error::BadResponse(self.scrub(&why, extra)),
            Error::Curl { code, detail } => Error::Curl {
                code,
                detail: self.scrub(&detail, extra),
            },
            Error::Tool(why) => Error::Tool(self.scrub(&why, extra)),
            Error::Io(why) => Error::Io(self.scrub(&why, extra)),
            other => other,
        }
    }

    // ---- transport

    /// The curl config for one call to `base`.
    fn config(&self, base: &str, request: &Request, access: &str) -> String {
        let mut config = subsonic::config_line("url", &format!("{base}{}", request.path));
        if request.method != "GET" {
            config.push_str(&subsonic::config_line("request", request.method));
        }
        if request.auth == Auth::Bearer {
            config.push_str(&subsonic::config_line(
                "header",
                &format!("Authorization: Bearer {access}"),
            ));
        }
        for (name, value) in &request.headers {
            config.push_str(&subsonic::config_line(
                "header",
                &format!("{name}: {value}"),
            ));
        }
        for header in self.inner.net.headers() {
            config.push_str(&subsonic::config_line("header", &header));
        }
        if let Some(body) = &request.body {
            config.push_str(&subsonic::config_line("data-raw", body));
        }
        config
    }

    /// One run of curl against `base`: the HTTP status and body, whatever the status.
    fn exchange(&self, base: &str, request: &Request, access: &str) -> Result<Reply, Error> {
        let config = self.config(base, request, access);
        let mut command = subsonic::curl_command_no_redirects(&self.inner.curl);
        if request.include_headers {
            command.arg("--include");
        }
        command
            .args(["--max-time", &request.timeout.to_string()])
            .args(["--write-out", "\n%{http_code}"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = subsonic::spawn_with_config(&mut command, &config)
            .map_err(|e| Error::Tool(e.to_string()))?;
        let mut out = Vec::new();
        if let Some(stdout) = child.stdout.take() {
            let read = stdout
                .take(request.max_bytes as u64 + 16)
                .read_to_end(&mut out);
            if let Err(e) = read {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Error::Io(e.to_string()));
            }
        }
        if out.len() > request.max_bytes + 8 {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Error::TooLarge);
        }
        let stderr = subsonic::read_stderr(&mut child);
        let status = child.wait().map_err(|e| Error::Io(e.to_string()))?;
        if !status.success() {
            return Err(from_curl(
                subsonic::curl_error(status.code(), &stderr),
                base,
            ));
        }
        let split = out.iter().rposition(|b| *b == b'\n');
        let (raw_body, code) = split.map_or((&out[..], &[][..]), |at| (&out[..at], &out[at + 1..]));
        let status = String::from_utf8_lossy(code)
            .trim()
            .parse::<u16>()
            .map_err(|_| Error::BadResponse("no HTTP status".into()))?;
        let (body, content_range) = if request.include_headers {
            split_headers(raw_body)
        } else {
            (raw_body.to_vec(), None)
        };
        Ok(Reply {
            status,
            body,
            content_range,
        })
    }

    /// One call, with the alternate address tried when the main one cannot be reached.
    fn attempt(&self, request: &Request, access: &str) -> Result<Reply, Error> {
        // Retry an individual setup step, so a failed library read never
        // repeats an already successful login. Keep range and session writes
        // on their own retry paths. Try alternate addresses before waiting.
        let send = || self.attempt_once(request, access);
        if !matches!(
            request.path.as_str(),
            "/status" | "/login" | "/api/authorize" | "/api/me" | "/api/libraries"
        ) {
            return send();
        }
        crate::connection_retry::run(send, |result| match result {
            Ok(reply) => crate::connection_retry::status(reply.status),
            Err(Error::Unreachable { .. } | Error::Timeout { .. }) => true,
            Err(Error::Curl { code, .. }) => crate::connection_retry::curl(*code),
            _ => false,
        })
    }

    fn attempt_once(&self, request: &Request, access: &str) -> Result<Reply, Error> {
        let bases = self.inner.net.bases();
        let mut failure: Option<Error> = None;
        for (step, base) in bases.iter().enumerate() {
            match self.exchange(base, request, access) {
                Ok(reply) => {
                    self.inner.net.good(base);
                    return Ok(reply);
                }
                Err(error) if error.is_network() && step + 1 < bases.len() => {
                    failure.get_or_insert(error);
                }
                Err(error) => return Err(Self::name_both(&bases, error, failure)),
            }
        }
        Err(failure.unwrap_or(Error::Unreachable {
            address: bases.first().cloned().unwrap_or_default(),
        }))
    }

    /// With two addresses tried, a network error names both.
    fn name_both(bases: &[String], last: Error, first: Option<Error>) -> Error {
        if first.is_none() {
            return last;
        }
        let address = bases.join(" and ");
        match last {
            Error::Unreachable { .. } => Error::Unreachable { address },
            Error::Timeout { .. } => Error::Timeout { address },
            Error::Tls { .. } => Error::Tls { address },
            other => other,
        }
    }

    fn check_backoff(&self) -> Result<(), Error> {
        let mut blocked = lock(&self.inner.blocked_until);
        if let Some(until) = *blocked {
            let now = Instant::now();
            if until > now {
                let wait = (until - now).as_secs_f64().ceil() as u32;
                return Err(Error::RateLimited { retry_in: wait });
            }
            *blocked = None;
        }
        Ok(())
    }

    fn rate_limited(&self) -> Error {
        *lock(&self.inner.blocked_until) = Some(Instant::now() + RATE_LIMIT_BACKOFF);
        Error::RateLimited {
            retry_in: RATE_LIMIT_BACKOFF.as_secs() as u32,
        }
    }

    /// The error for a reply that is not a success, if it is not.
    fn status_error(&self, reply: &Reply, request: &Request) -> Option<Error> {
        match reply.status {
            200..=299 => None,
            401 if request.login => Some(Error::WrongCredentials),
            401 => Some(Error::SignInAgain),
            403 => Some(Error::NotAuthorized),
            404 => Some(Error::NotFound),
            429 => Some(self.rate_limited()),
            status => Some(Error::Http(status)),
        }
    }

    /// Trade the refresh token for new tokens. A caller whose token was already replaced by
    /// another one does nothing.
    fn refresh(&self, stale_access: &str) -> Result<(), Error> {
        let _turn = lock(&self.inner.refresh_lock);
        let refresh = {
            let session = lock(&self.inner.session);
            if session.access != stale_access {
                return Ok(());
            }
            session.refresh.clone()
        };
        if refresh.is_empty() {
            return Err(Error::SignInAgain);
        }
        let mut request = Request::new("POST", "/auth/refresh".into());
        request.auth = Auth::None;
        request.headers.push(("x-refresh-token", refresh));
        let reply = self
            .attempt(&request, "")
            .map_err(|e| self.scrub_error(e, &[]))?;
        match reply.status {
            200..=299 => {}
            401 | 403 => return Err(Error::SignInAgain),
            429 => return Err(self.rate_limited()),
            status => return Err(Error::Http(status)),
        }
        let renewed: Refreshed = parse(&reply.body)?;
        match (renewed.user.access_token, renewed.user.refresh_token) {
            (Some(access), Some(refresh)) if !access.is_empty() && !refresh.is_empty() => {
                let mut session = lock(&self.inner.session);
                session.access = access;
                session.refresh = refresh;
                Ok(())
            }
            _ => Err(Error::SignInAgain),
        }
    }

    /// Send a call: the alternate address on a network failure, one token refresh on `401`,
    /// status codes as errors.
    fn send(&self, request: &Request) -> Result<Reply, Error> {
        self.check_backoff()?;
        let used = self.access();
        if request.auth == Auth::Bearer && used.is_empty() {
            return Err(Error::SignInAgain);
        }
        let mut reply = self
            .attempt(request, &used)
            .map_err(|e| self.scrub_error(e, &[]))?;
        if reply.status == 401 && request.auth == Auth::Bearer && !request.login {
            self.refresh(&used)?;
            reply = self
                .attempt(request, &self.access())
                .map_err(|e| self.scrub_error(e, &[]))?;
        }
        match self.status_error(&reply, request) {
            Some(error) => Err(error),
            None => Ok(reply),
        }
    }

    fn get_json<T: for<'de> Deserialize<'de>>(&self, path: String) -> Result<T, Error> {
        let reply = self.send(&Request::new("GET", path))?;
        parse(&reply.body).map_err(|e| self.scrub_error(e, &[]))
    }

    /// A call whose reply body is not read.
    fn run(&self, request: Request) -> Result<(), Error> {
        self.send(&request).map(|_| ())
    }

    fn json_call<T: for<'de> Deserialize<'de>>(&self, request: Request) -> Result<T, Error> {
        let reply = self.send(&request)?;
        parse(&reply.body).map_err(|e| self.scrub_error(e, &[]))
    }

    // ---- status and sign-in

    /// `GET /status`: no sign-in needed. Use [`ServerStatus::check_supported`] on the result.
    pub fn status(&self) -> Result<ServerStatus, Error> {
        let mut request = Request::new("GET", "/status".into());
        request.auth = Auth::None;
        self.json_call(request)
    }

    /// Check the server, then sign in with `user` and `password`; the client keeps the tokens
    /// and not the password.
    pub fn login(&self, user: &str, password: &str) -> Result<Authorize, Error> {
        self.status()?.check_supported()?;
        let mut request = Request::new("POST", "/login".into());
        request.auth = Auth::None;
        request.login = true;
        request.headers.push(("x-return-tokens", "true".to_owned()));
        let request =
            request.json(&serde_json::json!({ "username": user, "password": password }))?;
        let reply = self
            .send(&request)
            .map_err(|e| self.scrub_error(e, &[password]))?;
        let authorized: Authorize =
            parse(&reply.body).map_err(|e| self.scrub_error(e, &[password]))?;
        let (Some(access), Some(refresh)) = (
            authorized.user.access_token.clone(),
            authorized.user.refresh_token.clone(),
        ) else {
            return Err(Error::ServerTooOld {
                found: authorized
                    .server_settings
                    .version
                    .clone()
                    .unwrap_or_default(),
            });
        };
        let mut session = lock(&self.inner.session);
        session.user = if authorized.user.username.is_empty() {
            user.to_owned()
        } else {
            authorized.user.username.clone()
        };
        session.user_id = authorized.user.id.clone();
        session.access = access;
        session.refresh = refresh;
        Ok(authorized)
    }

    /// Check the server and sign in: a ready client and the server's answer.
    pub fn sign_in(
        url: &str,
        alt_url: Option<&str>,
        user: &str,
        password: &str,
    ) -> Result<(Client, Authorize), Error> {
        Client::sign_in_with(Endpoints::from_legacy(url, alt_url), user, password)
    }

    /// `sign_in` for settings with a local address and custom headers.
    pub fn sign_in_with(
        endpoints: Endpoints,
        user: &str,
        password: &str,
    ) -> Result<(Client, Authorize), Error> {
        let client = Client::with_endpoints(endpoints)?;
        let authorized = client.login(user, password)?;
        Ok((client, authorized))
    }

    /// `POST /api/authorize`: the signed-in user as the server sees them (a token check).
    pub fn authorize(&self) -> Result<Authorize, Error> {
        self.json_call(Request::new("POST", "/api/authorize".into()))
    }

    /// `GET /api/me`: the user with their progress and bookmarks.
    pub fn me(&self) -> Result<User, Error> {
        self.get_json("/api/me".into())
    }

    /// The oldest supported servers expose progress on /api/me only.
    pub fn browsing_progress(&self) -> Result<Vec<MediaProgress>, Error> {
        self.get_json::<records::ProgressList>("/api/me".into())
            .map(|r| r.rows)
    }

    // ---- libraries and browsing

    pub fn libraries(&self) -> Result<Vec<Library>, Error> {
        Ok(self
            .get_json::<Libraries>("/api/libraries".into())?
            .libraries)
    }

    /// Continue Listening, Recently Added, Continue Series, Discover, ...
    pub fn personalized(&self, library: &str) -> Result<Vec<Section>, Error> {
        self.json_call(Self::shelves_request(library))
    }

    fn shelves_request(library: &str) -> Request {
        let mut request = Request::new(
            "GET",
            format!("/api/libraries/{}/personalized", subsonic::encode(library)),
        );
        // The server assembles every home section for this request.
        request.timeout = 30;
        request
    }

    /// Only decode the requested shelf. Other shelves can contain unrelated
    /// metadata, e.g. series with a different book schema.
    pub fn personalized_shelf(&self, library: &str, id: &str) -> Result<Option<Shelf>, Error> {
        let reply = self.send(&Self::shelves_request(library))?;
        selected_shelf(&reply.body, id).map_err(|e| self.scrub_error(e, &[]))
    }

    pub fn items(&self, library: &str, query: &ItemsQuery) -> Result<Page<LibraryItem>, Error> {
        let mut params = vec![("minified", "1".to_owned())];
        paging_params(query.paging, &mut params);
        if let Some(sort) = query.sort {
            params.push(("sort", sort.as_str().into()));
        }
        if query.collapse_series {
            params.push(("collapseseries", "1".into()));
        }
        if let Some(filter) = &query.filter {
            params.push(("filter", filter.to_query()));
        }
        if query.episode_counts {
            params.push(("include", "numEpisodesIncomplete".into()));
        }
        self.get_json(with_query(
            &format!("/api/libraries/{}/items", subsonic::encode(library)),
            &params,
        ))
    }

    /// A book or podcast with files, chapters and (podcasts) episodes.
    pub fn item(&self, id: &str) -> Result<LibraryItem, Error> {
        self.get_json(with_query(
            &format!("/api/items/{}", subsonic::encode(id)),
            &[("expanded", "1".into())],
        ))
    }

    pub fn series(
        &self,
        library: &str,
        paging: Paging,
        sort: Option<SeriesSort>,
        filter: Option<&Filter>,
    ) -> Result<Page<Series>, Error> {
        let mut params = Vec::new();
        paging_params(paging, &mut params);
        if let Some(sort) = sort {
            params.push(("sort", sort.as_str().into()));
        }
        if let Some(filter) = filter {
            params.push(("filter", filter.to_query()));
        }
        self.get_json(with_query(
            &format!("/api/libraries/{}/series", subsonic::encode(library)),
            &params,
        ))
    }

    pub fn authors(
        &self,
        library: &str,
        paging: Paging,
        sort: Option<AuthorSort>,
    ) -> Result<Page<Author>, Error> {
        let mut params = vec![("minified", "1".to_owned())];
        paging_params(paging, &mut params);
        if let Some(sort) = sort {
            params.push(("sort", sort.as_str().into()));
        }
        self.get_json(with_query(
            &format!("/api/libraries/{}/authors", subsonic::encode(library)),
            &params,
        ))
    }

    /// An author with their books and series.
    pub fn author(&self, id: &str) -> Result<AuthorDetail, Error> {
        self.get_json(with_query(
            &format!("/api/authors/{}", subsonic::encode(id)),
            &[("include", "items,series".into())],
        ))
    }

    pub fn narrators(&self, library: &str) -> Result<Vec<Narrator>, Error> {
        Ok(self
            .get_json::<Narrators>(format!(
                "/api/libraries/{}/narrators",
                subsonic::encode(library)
            ))?
            .narrators)
    }

    pub fn collections(&self, library: &str, paging: Paging) -> Result<Page<Collection>, Error> {
        let mut params = Vec::new();
        paging_params(paging, &mut params);
        self.get_json(with_query(
            &format!("/api/libraries/{}/collections", subsonic::encode(library)),
            &params,
        ))
    }

    pub fn collection(&self, id: &str) -> Result<Collection, Error> {
        self.get_json(format!("/api/collections/{}", subsonic::encode(id)))
    }

    pub fn playlists(&self, library: &str) -> Result<Vec<Playlist>, Error> {
        Ok(self
            .get_json::<Playlists>(format!(
                "/api/libraries/{}/playlists",
                subsonic::encode(library)
            ))?
            .results)
    }

    pub fn playlist(&self, id: &str) -> Result<Playlist, Error> {
        self.get_json(format!("/api/playlists/{}", subsonic::encode(id)))
    }

    pub fn search(&self, library: &str, query: &str, limit: u32) -> Result<SearchResults, Error> {
        self.get_json(with_query(
            &format!("/api/libraries/{}/search", subsonic::encode(library)),
            &[("q", query.to_owned()), ("limit", limit.to_string())],
        ))
    }

    /// The newest episodes across the podcasts of a library.
    pub fn recent_episodes(
        &self,
        library: &str,
        limit: u32,
        page: u32,
    ) -> Result<RecentEpisodes, Error> {
        self.get_json(with_query(
            &format!(
                "/api/libraries/{}/recent-episodes",
                subsonic::encode(library)
            ),
            &[("limit", limit.to_string()), ("page", page.to_string())],
        ))
    }

    // ---- play sessions

    /// Start a play session for a book, or for one episode of a podcast: direct play of the
    /// files, the chapters and the place to resume.
    pub fn play(
        &self,
        item: &str,
        episode: Option<&str>,
        device: &DeviceInfo,
    ) -> Result<PlaySession, Error> {
        let mut path = format!("/api/items/{}/play", subsonic::encode(item));
        if let Some(episode) = episode {
            path.push('/');
            path.push_str(&subsonic::encode(episode));
        }
        let mut request = Request::new("POST", path);
        request.timeout = PLAY_TIMEOUT_SECONDS;
        let body = serde_json::json!({
            "forceDirectPlay": true,
            "forceTranscode": false,
            "supportedMimeTypes": SUPPORTED_MIME_TYPES,
            "mediaPlayer": "reborn",
            "deviceInfo": device,
        });
        self.json_call(request.json(&body)?)
    }

    /// Report listening progress of a play session.
    pub fn sync_session(&self, session: &str, point: SyncPoint) -> Result<(), Error> {
        let request = Request::new(
            "POST",
            format!("/api/session/{}/sync", subsonic::encode(session)),
        )
        .json(&point)?;
        self.run(request)
    }

    /// End a play session, with a last report when there is one.
    pub fn close_session(&self, session: &str, last: Option<SyncPoint>) -> Result<(), Error> {
        let request = Request::new(
            "POST",
            format!("/api/session/{}/close", subsonic::encode(session)),
        );
        match last {
            Some(point) => self.run(request.json(&point)?),
            None => self.run(request),
        }
    }

    /// Send listening done without the server (several sessions at once).
    pub fn sync_local_sessions(
        &self,
        sessions: &[LocalSession],
        device: &DeviceInfo,
    ) -> Result<Vec<LocalSessionResult>, Error> {
        let request = Request::new("POST", "/api/session/local-all".into())
            .json(&serde_json::json!({ "sessions": sessions, "deviceInfo": device }))?;
        Ok(self.json_call::<LocalSessionResults>(request)?.results)
    }

    // ---- progress and bookmarks

    fn progress_path(item: &str, episode: Option<&str>) -> String {
        let mut path = format!("/api/me/progress/{}", subsonic::encode(item));
        if let Some(episode) = episode {
            path.push('/');
            path.push_str(&subsonic::encode(episode));
        }
        path
    }

    /// The user's progress in an item; `None` when there is none yet.
    pub fn progress(
        &self,
        item: &str,
        episode: Option<&str>,
    ) -> Result<Option<MediaProgress>, Error> {
        match self.get_json(Client::progress_path(item, episode)) {
            Ok(progress) => Ok(Some(progress)),
            Err(Error::NotFound) => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub fn update_progress(
        &self,
        item: &str,
        episode: Option<&str>,
        update: &ProgressUpdate,
    ) -> Result<(), Error> {
        self.run(Request::new("PATCH", Client::progress_path(item, episode)).json(update)?)
    }

    /// Forget the user's progress by its id (`MediaProgress::id`).
    pub fn reset_progress(&self, progress_id: &str) -> Result<(), Error> {
        self.run(Request::new(
            "DELETE",
            format!("/api/me/progress/{}", subsonic::encode(progress_id)),
        ))
    }

    /// Take an item off Continue Listening, by progress id.
    pub fn hide_from_continue_listening(&self, progress_id: &str) -> Result<(), Error> {
        self.run(Request::new(
            "GET",
            format!(
                "/api/me/progress/{}/remove-from-continue-listening",
                subsonic::encode(progress_id)
            ),
        ))
    }

    fn bookmark_path(item: &str) -> String {
        format!("/api/me/item/{}/bookmark", subsonic::encode(item))
    }

    /// Add a bookmark at a whole second.
    pub fn add_bookmark(&self, item: &str, time: u32, title: &str) -> Result<Bookmark, Error> {
        let request = Request::new("POST", Client::bookmark_path(item))
            .json(&serde_json::json!({ "time": time, "title": title }))?;
        self.json_call(request)
    }

    /// Rename the bookmark at `time`.
    pub fn rename_bookmark(&self, item: &str, time: u32, title: &str) -> Result<Bookmark, Error> {
        let request = Request::new("PATCH", Client::bookmark_path(item))
            .json(&serde_json::json!({ "time": time, "title": title }))?;
        self.json_call(request)
    }

    pub fn delete_bookmark(&self, item: &str, time: u32) -> Result<(), Error> {
        self.run(Request::new(
            "DELETE",
            format!("{}/{time}", Client::bookmark_path(item)),
        ))
    }

    pub fn listening_stats(&self) -> Result<ListeningStats, Error> {
        self.get_json("/api/me/listening-stats".into())
    }

    // ---- addresses of files (for the player, the downloader and the cover cache)

    /// Server-relative address of an item's cover, scaled to `width` pixels when given. JPEG.
    pub fn cover_path(item: &str, width: Option<u32>) -> String {
        let mut params = vec![("format", "jpeg".to_owned())];
        if let Some(width) = width {
            params.push(("width", width.to_string()));
        }
        with_query(
            &format!("/api/items/{}/cover", subsonic::encode(item)),
            &params,
        )
    }

    /// Server-relative address of an author's picture.
    pub fn author_image_path(author: &str, width: Option<u32>) -> String {
        let mut params = vec![("format", "jpeg".to_owned())];
        if let Some(width) = width {
            params.push(("width", width.to_string()));
        }
        with_query(
            &format!("/api/authors/{}/image", subsonic::encode(author)),
            &params,
        )
    }

    /// Server-relative address of one audio file of an item, for a download.
    pub fn file_download_path(item: &str, ino: &str) -> String {
        format!(
            "/api/items/{}/file/{}/download",
            subsonic::encode(item),
            subsonic::encode(ino)
        )
    }

    /// The full address of a server-relative `path` (a track's `content_url`), on the address
    /// that answered last. An absolute address is accepted only when it is on this server, so a
    /// token never goes anywhere else.
    pub fn absolute(&self, path: &str) -> Result<String, Error> {
        if path.starts_with('/') {
            let url = format!("{}{path}", self.base());
            return if subsonic::http_url(&url) {
                Ok(url)
            } else {
                Err(Error::InvalidUrl)
            };
        }
        let on_this_server = self.inner.net.all().iter().any(|base| {
            path.strip_prefix(base.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
        });
        if on_this_server && subsonic::http_url(path) {
            Ok(path.to_owned())
        } else {
            Err(Error::InvalidUrl)
        }
    }

    /// Fetch a small file (cover, author picture) with the sign-in.
    pub fn fetch_image(&self, path: &str) -> Result<Vec<u8>, Error> {
        let mut request = Request::new("GET", path.to_owned());
        request.max_bytes = IMAGE_MAX_BYTES;
        Ok(self.send(&request)?.body)
    }

    pub(crate) fn mark_seekable(&self, path: &str) {
        *lock(&self.inner.seekable_file) = Some(path.to_owned());
    }

    pub(crate) fn is_seekable(&self, path: &str) -> bool {
        lock(&self.inner.seekable_file).as_deref() == Some(path)
    }

    /// Fetch a byte range (`bytes=start-end_inclusive`). Returns `Ok(Some((bytes, total_len)))`
    /// when the server answers `206 Partial Content` with a `Content-Range` total length, or
    /// `Ok(None)` when the server does not support range requests.
    pub fn fetch_range(
        &self,
        path: &str,
        start: u64,
        end_inclusive: u64,
    ) -> Result<Option<(Vec<u8>, u64)>, Error> {
        // Use the selected endpoint once, even for absolute same-server track URLs.
        let url = self.absolute(path)?;
        let relative = if path.starts_with('/') {
            path
        } else {
            self.inner
                .net
                .all()
                .iter()
                .filter_map(|base| url.strip_prefix(base.as_str()))
                .filter(|rest| rest.starts_with('/'))
                .min_by_key(|rest| rest.len())
                .ok_or(Error::InvalidUrl)?
        };
        let mut request = Request::new("GET", relative.to_owned());
        request
            .headers
            .push(("Range", format!("bytes={start}-{end_inclusive}")));
        request.include_headers = true;
        let span = end_inclusive.saturating_sub(start).saturating_add(1);
        request.max_bytes = usize::try_from(span)
            .unwrap_or(1024 * 1024)
            .saturating_add(32 * 1024);
        let reply = self.send(&request)?;
        if reply.status == 200 {
            return Ok(None);
        }
        let header = reply.content_range.as_deref().unwrap_or_default();
        let invalid = || Error::BadResponse("Invalid audio byte range".into());
        let total = parse_content_range_total(header).ok_or_else(invalid)?;
        let end = end_inclusive.min(total - 1);
        if reply.status != 206
            || start > end
            || !header.eq_ignore_ascii_case(&format!("bytes {start}-{end}/{total}"))
            || reply.body.len() as u64 != end - start + 1
        {
            return Err(invalid());
        }
        Ok(Some((reply.body, total)))
    }

    /// The curl config for a streamed or downloaded file at server-relative `path`.
    fn file_config(&self, path: &str, access: &str) -> Result<String, Error> {
        let url = self.absolute(path)?;
        let mut config = subsonic::config_line("url", &url);
        config.push_str(&subsonic::config_line(
            "header",
            &format!("Authorization: Bearer {access}"),
        ));
        for header in self.inner.net.headers() {
            config.push_str(&subsonic::config_line("header", &header));
        }
        Ok(config)
    }

    /// Start curl on a file (a track's `content_url`): the body comes out of the child's stdout.
    /// The sign-in stays inside the config on its stdin; the caller kills the child when done.
    pub fn open_stream(&self, path: &str) -> Result<Child, Error> {
        self.open_cast_stream(path, None)
    }

    pub(crate) fn open_cast_stream(
        &self,
        path: &str,
        range: Option<(u64, u64)>,
    ) -> Result<Child, Error> {
        self.check_backoff()?;
        let config = self.file_config(path, &self.access())?;
        let mut command = subsonic::curl_command_no_redirects(&self.inner.curl);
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
        subsonic::spawn_with_config(&mut command, &config).map_err(|e| Error::Tool(e.to_string()))
    }

    /// Fetch a file (see [`file_download_path`](Self::file_download_path)) to `dest`: written as
    /// `<dest>.part` (resumed when one is left over), then renamed. `cancel` stops it early and
    /// keeps the partial file; `progress` gets the bytes so far. One token refresh on `401`.
    /// Returns the file's size.
    pub fn download_file(
        &self,
        path: &str,
        dest: &Path,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(u64),
    ) -> Result<u64, Error> {
        self.check_backoff()?;
        let used = self.access();
        let mut outcome = self.download_once(path, &used, dest, cancel, progress);
        if matches!(outcome, Err(Error::Http(401))) {
            self.refresh(&used)?;
            outcome = self.download_once(path, &self.access(), dest, cancel, progress);
        }
        match outcome {
            Err(Error::Http(401)) => Err(Error::SignInAgain),
            Err(Error::Http(429)) => Err(self.rate_limited()),
            Err(Error::Http(403)) => Err(Error::NotAuthorized),
            Err(Error::Http(404)) => Err(Error::NotFound),
            other => other,
        }
    }

    fn download_once(
        &self,
        path: &str,
        access: &str,
        dest: &Path,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(u64),
    ) -> Result<u64, Error> {
        let config = self.file_config(path, access)?;
        let base = self.base();
        subsonic::download_with_config(&self.inner.curl, &config, dest, cancel, progress)
            .map_err(|e| self.scrub_error(from_curl(e, &base), &[]))
    }
}

/// Borrow each section and decode only the requested shelf's entities.
fn selected_shelf(body: &[u8], id: &str) -> Result<Option<Shelf>, Error> {
    #[derive(Deserialize)]
    struct Header {
        id: String,
    }
    let sections: Vec<&serde_json::value::RawValue> =
        serde_json::from_slice(body).map_err(|e| Error::BadResponse(e.to_string()))?;
    for raw in sections {
        let bytes = raw.get().as_bytes();
        if parse::<Header>(bytes)?.id == id {
            let section = parse::<Section>(bytes)?;
            if matches!(section.shelf, Shelf::Unknown) {
                return Err(Error::BadResponse("Unsupported shelf type".into()));
            }
            return Ok(Some(section.shelf));
        }
    }
    // The server omits empty shelves.
    Ok(None)
}

/// A reply body as `T`.
fn parse<T: for<'de> Deserialize<'de>>(body: &[u8]) -> Result<T, Error> {
    serde_json::from_slice(body).map_err(|e| Error::BadResponse(e.to_string()))
}

#[cfg(test)]
mod tests;
