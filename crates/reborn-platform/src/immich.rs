//! Immich HTTP client and `Immich.json` account import.

use crate::curl_exchange;
use crate::endpoints::{Endpoints, ImportNet, Net};
use crate::subsonic;
use reborn_core::video_cast::{ImmichAlbum, ImmichAsset};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

pub const IMPORT_FILE: &str = "Immich.json";
pub const STATE_FILE: &str = "state/immich.json";
/// Album photos are searched this many at a time, up to `ALBUM_PAGES` pages.
const ALBUM_PAGE: u32 = 250;
const ALBUM_PAGES: u32 = 8;
const TIMEOUT_SECONDS: u32 = 15;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApiKeyAccess {
    ReadOnly,
    ReadWrite,
    Unknown,
}

#[derive(Deserialize)]
struct ApiKeyMe {
    #[serde(default)]
    permissions: Vec<String>,
}

pub fn classify_api_key_permissions(permissions: &[String]) -> ApiKeyAccess {
    if permissions.is_empty() {
        return ApiKeyAccess::Unknown;
    }
    let read_only = permissions.iter().all(|p| {
        let lower = p.to_ascii_lowercase();
        lower.ends_with(".read") || lower.ends_with(".view") || lower.ends_with(".download")
    });
    if read_only {
        ApiKeyAccess::ReadOnly
    } else {
        ApiKeyAccess::ReadWrite
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Network(String),
    Http(u16),
    BadResponse(String),
    SignInRequired,
    Io(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Network(s) => f.write_str(s),
            Self::Http(code) => write!(f, "Immich HTTP {code}"),
            Self::BadResponse(s) => write!(f, "Immich bad response: {s}"),
            Self::SignInRequired => f.write_str("Sign in to Immich first"),
            Self::Io(s) => f.write_str(s),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Credentials {
    pub url: String,
    #[serde(default)]
    pub alt_url: Option<String>,
    pub api_key: String,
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

#[derive(Deserialize)]
struct ImportSpec {
    url: String,
    #[serde(default)]
    alt_url: Option<String>,
    api_key: String,
    #[serde(flatten)]
    net: ImportNet,
}

#[derive(Clone)]
pub struct Client {
    net: Net,
    api_key: String,
    curl: String,
}

impl Client {
    pub fn from_credentials(creds: &Credentials) -> Result<Self, Error> {
        let net = Net::for_service("immich", creds.endpoints());
        if net.is_empty() || creds.api_key.is_empty() {
            return Err(Error::SignInRequired);
        }
        Ok(Self {
            net,
            api_key: creds.api_key.clone(),
            curl: "curl".to_owned(),
        })
    }

    pub(crate) fn for_setup(ep: Endpoints, api_key: &str, curl: &str) -> Self {
        Self {
            net: Net::new(ep),
            api_key: api_key.to_owned(),
            curl: curl.to_owned(),
        }
    }

    pub fn with_curl(mut self, curl: &str) -> Self {
        self.curl = curl.to_owned();
        self
    }

    fn send_raw(
        &self,
        method: &str,
        path: &str,
        body: Option<&str>,
        max_bytes: usize,
    ) -> Result<Vec<u8>, Error> {
        let mut last_err = Error::Network("no server URL".into());
        let headers = self
            .net
            .with_headers(vec![format!("x-api-key: {}", self.api_key)]);
        let bases = self.net.bases();
        let check = method == "GET" && matches!(path, "/api/albums" | "/api/api-keys/me");
        for (index, base) in bases.iter().enumerate() {
            let url = format!("{base}{path}");
            let last = index + 1 == bases.len();
            let exchange = if check && last {
                curl_exchange::check
            } else {
                curl_exchange::request
            };
            let reply = exchange(
                &self.curl,
                method,
                &url,
                &headers,
                body,
                max_bytes,
                TIMEOUT_SECONDS,
            );
            let (http, bytes) = match reply {
                Ok(reply) => reply,
                Err(subsonic::Error::TooLarge) => {
                    return Err(Error::BadResponse("reply too large".into()));
                }
                Err(subsonic::Error::Io(s) | subsonic::Error::Tool(s)) => {
                    last_err = Error::Io(s);
                    continue;
                }
                Err(e) => {
                    last_err = Error::Network(e.to_string());
                    continue;
                }
            };
            if check && !last && crate::connection_retry::status(http) {
                continue;
            }
            if http == 401 {
                return Err(Error::SignInRequired);
            }
            if !(200..300).contains(&http) {
                return Err(Error::Http(http));
            }
            self.net.good(base);
            return Ok(bytes);
        }
        Err(last_err)
    }

    pub fn albums(&self) -> Result<Vec<ImmichAlbum>, Error> {
        let raw = self.send_raw("GET", "/api/albums", None, subsonic::JSON_MAX_BYTES)?;
        let records: Vec<AlbumRecord> =
            serde_json::from_slice(&raw).map_err(|e| Error::BadResponse(e.to_string()))?;
        Ok(records
            .into_iter()
            .map(|a| ImmichAlbum {
                id: a.id,
                name: a.album_name,
                count: a.asset_count,
                thumb_id: a.album_thumbnail_asset_id,
            })
            .collect())
    }

    /// An album's photos. Immich 2+ no longer lists them in `GET /api/albums/{id}`, so they are
    /// searched by album, a page at a time; an older server's inline list is used when present.
    pub fn album_assets(&self, album_id: &str) -> Result<Vec<ImmichAsset>, Error> {
        let path = format!("/api/albums/{}", encode_component(album_id));
        let raw = self.send_raw("GET", &path, None, subsonic::JSON_MAX_BYTES)?;
        let record: AlbumDetailRecord =
            serde_json::from_slice(&raw).map_err(|e| Error::BadResponse(e.to_string()))?;
        if !record.assets.is_empty() {
            return Ok(record
                .assets
                .into_iter()
                .filter(|a| {
                    a.asset_type.eq_ignore_ascii_case("IMAGE")
                        || a.asset_type.eq_ignore_ascii_case("VIDEO")
                })
                .map(AssetRecord::into_asset)
                .collect());
        }
        let mut photos = Vec::new();
        for page in 1..=ALBUM_PAGES {
            let body = serde_json::json!({
                "albumIds": [album_id],
                "size": ALBUM_PAGE,
                "page": page,
                "withExif": false,
            })
            .to_string();
            let batch = self.search_metadata(&body)?;
            let last = batch.len() < ALBUM_PAGE as usize;
            photos.extend(batch);
            if last {
                break;
            }
        }
        Ok(photos)
    }

    pub fn recent_photos(&self, limit: u32) -> Result<Vec<ImmichAsset>, Error> {
        self.recent_photos_page(limit, 1)
    }

    pub fn recent_photos_page(&self, limit: u32, page: u32) -> Result<Vec<ImmichAsset>, Error> {
        let body = serde_json::json!({
            "type": "IMAGE",
            "size": limit,
            "page": page.max(1),
            "withExif": false,
        })
        .to_string();
        self.search_metadata(&body)
    }

    pub fn favorites(&self, limit: u32) -> Result<Vec<ImmichAsset>, Error> {
        self.favorites_page(limit, 1)
    }

    pub fn favorites_page(&self, limit: u32, page: u32) -> Result<Vec<ImmichAsset>, Error> {
        let body = serde_json::json!({
            "type": "IMAGE",
            "isFavorite": true,
            "size": limit,
            "page": page.max(1),
            "withExif": false,
        })
        .to_string();
        self.search_metadata(&body)
    }

    fn search_metadata(&self, body: &str) -> Result<Vec<ImmichAsset>, Error> {
        let raw = self.send_raw(
            "POST",
            "/api/search/metadata",
            Some(body),
            subsonic::JSON_MAX_BYTES,
        )?;
        let parsed: SearchWrap =
            serde_json::from_slice(&raw).map_err(|e| Error::BadResponse(e.to_string()))?;
        Ok(parsed
            .assets
            .items
            .into_iter()
            .map(AssetRecord::into_asset)
            .collect())
    }

    pub fn recent_videos(&self, limit: u32) -> Result<Vec<ImmichAsset>, Error> {
        self.recent_videos_page(limit, 1)
    }

    pub fn recent_videos_page(&self, limit: u32, page: u32) -> Result<Vec<ImmichAsset>, Error> {
        let body = serde_json::json!({
            "type": "VIDEO",
            "size": limit,
            "page": page.max(1),
            "withExif": false,
        })
        .to_string();
        self.search_metadata(&body)
    }

    /// Fetch JPEG preview bytes (`size=preview`) for AirPlay `/photo`, Chromecast, or screensaver.
    pub fn fetch_preview(&self, asset_id: &str) -> Result<Vec<u8>, Error> {
        let path = format!(
            "/api/assets/{}/thumbnail?size=preview",
            encode_component(asset_id)
        );
        self.send_raw("GET", &path, None, 4 * 1024 * 1024)
    }

    /// Fetch small JPEG thumbnail bytes (`size=thumbnail`) for UI lists.
    pub fn fetch_thumb(&self, asset_id: &str) -> Result<Vec<u8>, Error> {
        let path = format!(
            "/api/assets/{}/thumbnail?size=thumbnail",
            encode_component(asset_id)
        );
        self.send_raw("GET", &path, None, 1024 * 1024)
    }

    /// Check whether the configured Immich API key is read-only or has write permissions.
    pub fn check_api_key_access(&self) -> ApiKeyAccess {
        let Ok(raw) = self.send_raw("GET", "/api/api-keys/me", None, subsonic::JSON_MAX_BYTES)
        else {
            return ApiKeyAccess::Unknown;
        };
        let Ok(me) = serde_json::from_slice::<ApiKeyMe>(&raw) else {
            return ApiKeyAccess::Unknown;
        };
        classify_api_key_permissions(&me.permissions)
    }

    /// Preview URL for Chromecast (`CC1AD845`) in Direct mode.
    pub fn cast_url(&self, asset_id: &str) -> String {
        format!(
            "{}/api/assets/{}/thumbnail?size=preview&apiKey={}",
            self.net.first(),
            encode_component(asset_id),
            encode_component(&self.api_key)
        )
    }

    /// Playback video URL for Chromecast (`CC1AD845`) in Direct mode.
    pub fn cast_video_url(&self, asset_id: &str) -> String {
        format!(
            "{}/api/assets/{}/video/playback?apiKey={}",
            self.net.first(),
            encode_component(asset_id),
            encode_component(&self.api_key)
        )
    }

    /// Upstream video URL and auth/custom headers for [`PhotoHost::publish_video`].
    pub fn relay_video_source(&self, asset_id: &str) -> RelayVideo {
        RelayVideo {
            url: format!(
                "{}/api/assets/{}/video/playback",
                self.net.first(),
                encode_component(asset_id)
            ),
            headers: self
                .net
                .with_headers(vec![format!("x-api-key: {}", self.api_key)]),
        }
    }

    /// Download `/api/assets/<id>/video/playback` to `dest` for local playback on the Y2.
    pub fn download_video(&self, asset_id: &str, dest: &Path) -> Result<u64, Error> {
        let path = format!("/api/assets/{}/video/playback", encode_component(asset_id));
        let headers = self
            .net
            .with_headers(vec![format!("x-api-key: {}", self.api_key)]);
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let mut last_err = Error::Network("no Immich URL".into());
        for base in self.net.bases() {
            let url = format!("{base}{path}");
            let mut config = subsonic::config_line("url", &url);
            for h in &headers {
                config.push_str(&subsonic::config_line("header", h));
            }
            match subsonic::download_with_config(&self.curl, &config, dest, &cancel, &mut |_| {}) {
                Ok(bytes) => {
                    self.net.good(&base);
                    return Ok(bytes);
                }
                Err(e) => {
                    let retry = matches!(
                        e,
                        subsonic::Error::Dns
                            | subsonic::Error::Connect
                            | subsonic::Error::Timeout
                            | subsonic::Error::Tls
                    );
                    last_err = Error::Network(e.to_string());
                    if !retry {
                        break;
                    }
                }
            }
        }
        Err(last_err)
    }
}

/// Upstream video details for [`PhotoHost`] relay mode (never logged: carries `x-api-key`).
#[derive(Clone, Default)]
pub struct RelayVideo {
    pub url: String,
    pub headers: Vec<String>,
}

impl std::fmt::Debug for RelayVideo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RelayVideo { .. }")
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AlbumRecord {
    id: String,
    #[serde(default)]
    album_name: String,
    #[serde(default)]
    asset_count: u32,
    #[serde(default)]
    album_thumbnail_asset_id: Option<String>,
}

#[derive(Default)]
struct HostState {
    seq: u64,
    jpeg: Vec<u8>,
    video: Option<RelayVideo>,
}

/// Tiny local HTTP server that hosts the current Immich JPEG or relayed video for Chromecast
/// (`CC1AD845`) so the receiver doesn't need Immich `x-api-key` headers or HTTPS trust.
pub struct PhotoHost {
    port: u16,
    current: std::sync::Arc<std::sync::Mutex<HostState>>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Drop for PhotoHost {
    /// Stop the listener thread: without this a dropped host kept its port open forever.
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        // Wake the blocking accept so the thread sees the flag and closes the listener.
        let _ = std::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, self.port));
    }
}

/// Most photo requests served at once; more are dropped (the receiver asks again).
const MAX_PHOTO_CLIENTS: usize = 8;

/// The request comes from a Chromecast (`CrKey`) or the Android TV client behind it.
fn is_receiver_request(head: &[u8]) -> bool {
    let head = String::from_utf8_lossy(head);
    head.lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("user-agent").then_some(value)
        })
        .is_some_and(|agent| agent.contains("CrKey") || agent.contains("Dalvik"))
}

/// Answer one HTTP request: `/video-...` streams from Immich via curl, anything else serves
/// the current photo (404 until published).
fn serve_photo(mut stream: std::net::TcpStream, state: &std::sync::Mutex<HostState>) {
    use std::io::{Read as _, Write as _};
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(5)));
    let mut seen = Vec::new();
    let mut buf = [0u8; 512];
    while !seen.windows(4).any(|w| w == b"\r\n\r\n") && seen.len() < 8192 {
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => seen.extend_from_slice(&buf[..n]),
        }
    }
    // The player's Wi-Fi is slow, so a photo or video goes only to the receiver and the TV client
    // that shows it, not to anything else on the network that spots the cast and fetches it.
    if !is_receiver_request(&seen) {
        let _ = stream.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n");
        return;
    }
    let head_str = String::from_utf8_lossy(&seen);
    let path = head_str
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .unwrap_or("/");
    if path.starts_with("/video-") {
        let video = state.lock().ok().and_then(|g| g.video.clone());
        let Some(video) = video else {
            let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
            return;
        };
        let range = head_str.lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("range")
                .then(|| value.trim().to_owned())
        });
        serve_video_relay(stream, &video, range.as_deref());
        return;
    }
    let bytes = state.lock().map(|g| g.jpeg.clone()).unwrap_or_default();
    if bytes.is_empty() {
        let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
    } else {
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\nAccess-Control-Allow-Origin: *\r\nConnection: close\r\n\r\n",
            bytes.len()
        );
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(&bytes);
    }
}

/// Relay an Immich video stream to Chromecast over `curl` without buffering the file in RAM.
fn serve_video_relay(mut stream: std::net::TcpStream, video: &RelayVideo, range: Option<&str>) {
    use std::io::{Read as _, Write as _};
    use std::process::Stdio;
    let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(30)));
    let mut cfg = subsonic::config_line("url", &video.url);
    for h in &video.headers {
        cfg.push_str(&subsonic::config_line("header", h));
    }
    if let Some(r) = range {
        cfg.push_str(&subsonic::config_line("header", &format!("Range: {r}")));
    }
    let mut cmd = subsonic::curl_command("curl");
    cmd.args(["--fail", "--max-time", "1800", "-D", "-"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let Ok(mut child) = subsonic::spawn_with_config(&mut cmd, &cfg) else {
        let _ = stream.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n");
        return;
    };
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return;
    };
    let mut hdr = Vec::new();
    let mut byte = [0u8; 1];
    while hdr.len() < 16 * 1024 {
        match stdout.read(&mut byte) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                hdr.push(byte[0]);
                if hdr.ends_with(b"\r\n\r\n") {
                    break;
                }
            }
        }
    }
    let hdr_text = String::from_utf8_lossy(&hdr);
    let mut lines = hdr_text.lines();
    let status_line = lines.next().unwrap_or("HTTP/1.1 200 OK");
    let code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(200);
    let mut reply_head = format!(
        "HTTP/1.1 {code} {}\r\nAccess-Control-Allow-Origin: *\r\nConnection: close\r\n",
        if code == 206 { "Partial Content" } else { "OK" }
    );
    for line in lines {
        if let Some((name, val)) = line.split_once(':') {
            if matches!(
                name.to_ascii_lowercase().as_str(),
                "content-type" | "content-length" | "content-range" | "accept-ranges"
            ) {
                reply_head.push_str(&format!("{name}: {}\r\n", val.trim()));
            }
        }
    }
    reply_head.push_str("\r\n");
    if stream.write_all(reply_head.as_bytes()).is_err() {
        let _ = child.kill();
        let _ = child.wait();
        return;
    }
    let mut buf = [0u8; 32 * 1024];
    loop {
        match stdout.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if stream.write_all(&buf[..n]).is_err() {
                    break;
                }
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

impl PhotoHost {
    pub fn start() -> Result<Self, String> {
        use std::net::{Ipv4Addr, TcpListener};
        let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0))
            .map_err(|e| format!("Immich photo host bind failed: {e}"))?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let current = std::sync::Arc::new(std::sync::Mutex::new(HostState::default()));
        let state = std::sync::Arc::clone(&current);
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stopped = std::sync::Arc::clone(&stop);
        std::thread::Builder::new()
            .name("immich-photo-host".into())
            .spawn(move || {
                // Several clients fetch every photo (the receiver, its own TV client, home
                // automation that watches it), so a slow one must not hold up the receiver.
                let in_flight = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
                for stream in listener.incoming().flatten() {
                    if stopped.load(std::sync::atomic::Ordering::SeqCst) {
                        break;
                    }
                    if in_flight.load(std::sync::atomic::Ordering::SeqCst) >= MAX_PHOTO_CLIENTS {
                        continue;
                    }
                    in_flight.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let state = std::sync::Arc::clone(&state);
                    let counter = std::sync::Arc::clone(&in_flight);
                    let spawned = std::thread::Builder::new()
                        .name("immich-photo-conn".into())
                        .spawn(move || {
                            serve_photo(stream, &state);
                            counter.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                        });
                    if spawned.is_err() {
                        in_flight.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self {
            port,
            current,
            stop,
        })
    }

    pub fn publish(&self, jpeg: Vec<u8>) -> Option<String> {
        let ip = crate::share::own_address()?;
        let mut guard = self.current.lock().ok()?;
        guard.seq = guard.seq.wrapping_add(1);
        let seq = guard.seq;
        guard.jpeg = jpeg;
        Some(format!("http://{ip}:{}/photo-{seq}.jpg", self.port))
    }

    pub fn publish_video(&self, video: RelayVideo) -> Option<String> {
        let ip = crate::share::own_address()?;
        let mut guard = self.current.lock().ok()?;
        guard.seq = guard.seq.wrapping_add(1);
        let seq = guard.seq;
        guard.video = Some(video);
        Some(format!("http://{ip}:{}/video-{seq}.mp4", self.port))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AlbumDetailRecord {
    #[serde(default)]
    assets: Vec<AssetRecord>,
}

#[derive(Deserialize)]
struct SearchWrap {
    assets: SearchItems,
}

#[derive(Deserialize)]
struct SearchItems {
    #[serde(default)]
    items: Vec<AssetRecord>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AssetRecord {
    id: String,
    #[serde(default, rename = "type")]
    asset_type: String,
    #[serde(default)]
    original_file_name: String,
    #[serde(default)]
    file_created_at: String,
    #[serde(default)]
    is_favorite: bool,
}

impl AssetRecord {
    fn into_asset(self) -> ImmichAsset {
        let date = self
            .file_created_at
            .split('T')
            .next()
            .unwrap_or("")
            .to_owned();
        let title = if self.original_file_name.is_empty() {
            self.id.clone()
        } else {
            self.original_file_name
        };
        ImmichAsset {
            id: self.id,
            title,
            date,
            is_favorite: self.is_favorite,
            is_video: self.asset_type.eq_ignore_ascii_case("VIDEO"),
        }
    }
}

pub fn load_credentials(root: &Path) -> Option<Credentials> {
    let bytes = fs::read(root.join(STATE_FILE)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub fn save_credentials(root: &Path, creds: &Credentials) -> Result<(), Error> {
    let path = root.join(STATE_FILE);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| Error::Io(e.to_string()))?;
    }
    let data = serde_json::to_vec_pretty(creds).map_err(|e| Error::Io(e.to_string()))?;
    curl_exchange::write_private(&path, &data).map_err(|e| Error::Io(e.to_string()))
}

pub fn delete_credentials(root: &Path) {
    let _ = fs::remove_file(root.join(STATE_FILE));
}

/// Sign in with a server URL and API key, verifying `/api/albums` and saving `state/immich.json`.
pub fn sign_in(state: &Path, url: &str, api_key: &str, curl: &str) -> Result<Credentials, Error> {
    let url = crate::endpoints::trim_url(url);
    let api_key = api_key.trim();
    if url.is_empty() || api_key.is_empty() {
        return Err(Error::SignInRequired);
    }
    let creds = Credentials {
        url,
        alt_url: None,
        api_key: api_key.to_owned(),
        net: Endpoints::default(),
    };
    Client::from_credentials(&creds)?.with_curl(curl).albums()?;
    save_credentials(state, &creds)?;
    Ok(creds)
}

pub fn import_if_present(root: &Path, state: &Path) -> Result<Option<Credentials>, Error> {
    let Some(file) = find_import_file(root) else {
        return Ok(None);
    };
    let bytes = fs::read(&file).map_err(|e| Error::Io(e.to_string()))?;
    let spec: ImportSpec =
        serde_json::from_slice(&bytes).map_err(|e| Error::BadResponse(e.to_string()))?;
    let net = spec
        .net
        .checked(&spec.url, spec.alt_url.as_deref())
        .map_err(Error::BadResponse)?;
    let (url, alt_url) = net.legacy_pair();
    let creds = Credentials {
        url,
        alt_url,
        api_key: spec.api_key,
        net: net.for_state(),
    };
    save_credentials(state, &creds)?;
    let _ = fs::remove_file(&file);
    Ok(Some(creds))
}

fn find_import_file(root: &Path) -> Option<PathBuf> {
    let exact = root.join(IMPORT_FILE);
    if exact.is_file() {
        return Some(exact);
    }
    let entries = fs::read_dir(root).ok()?;
    for entry in entries.flatten() {
        if entry
            .file_name()
            .to_string_lossy()
            .eq_ignore_ascii_case(IMPORT_FILE)
        {
            let p = entry.path();
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

fn encode_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_chromecast_and_its_tv_client_get_photos() {
        let chromecast = b"GET /photo-1.jpg HTTP/1.1\r\nUser-Agent: Mozilla/5.0 CrKey/1.56\r\n\r\n";
        let tv =
            b"GET /photo-1.jpg HTTP/1.1\r\nuser-agent: Dalvik/2.1.0 (Linux; Android 14)\r\n\r\n";
        let other = b"GET /photo-1.jpg HTTP/1.1\r\nUser-Agent: Music Assistant/2.11\r\n\r\n";
        assert!(is_receiver_request(chromecast));
        assert!(is_receiver_request(tv));
        assert!(!is_receiver_request(other));
        assert!(!is_receiver_request(b"GET / HTTP/1.1\r\n\r\n"));
    }

    #[test]
    fn parses_albums_and_search_assets() {
        let albums_json = r#"[{"id":"a1","albumName":"Japan 2026","assetCount":42}]"#;
        let albums: Vec<AlbumRecord> = serde_json::from_str(albums_json).expect("albums");
        assert_eq!(albums[0].album_name, "Japan 2026");

        let search_json = r#"{"assets":{"items":[{"id":"img1","type":"IMAGE","originalFileName":"DSC001.JPG","fileCreatedAt":"2026-05-01T12:00:00Z","isFavorite":true}]}}"#;
        let wrap: SearchWrap = serde_json::from_str(search_json).expect("search");
        let asset = wrap.assets.items.into_iter().next().unwrap().into_asset();
        assert_eq!(asset.title, "DSC001.JPG");
        assert_eq!(asset.date, "2026-05-01");
        assert!(asset.is_favorite);
    }

    #[test]
    fn oversized_preview_is_refused_and_curl_reaped() {
        use crate::curl_exchange::test_support::{fake_curl, sandbox};
        let dir = sandbox("immich-big");
        let script = fake_curl(&dir, "cat >/dev/null; yes aaaaaaaaaaaaaaaa");
        let client = Client {
            net: Net::fixed("http://im:2283"),
            api_key: "k".into(),
            curl: script,
        };
        let got = client.send_raw("GET", "/api/x", None, 4096);
        assert_eq!(got, Err(Error::BadResponse("reply too large".into())));
    }

    #[test]
    fn an_album_without_inline_assets_is_searched_by_album() {
        use crate::curl_exchange::test_support::{fake_curl, sandbox};
        let dir = sandbox("immich-album");
        let script = fake_curl(
            &dir,
            r#"req="$(cat) $*"
case "$req" in
  *search*) printf '{"assets":{"items":[{"id":"p1","type":"IMAGE",'
    printf '"originalFileName":"A.JPG"}]}}\n200' ;;
  *) printf '{"id":"al","albumName":"Trip","assetCount":1}\n200' ;;
esac"#,
        );
        let client = Client {
            net: Net::fixed("http://im:2283"),
            api_key: "k".into(),
            curl: script,
        };
        let photos = client.album_assets("al").expect("album");
        assert_eq!(photos.len(), 1);
        assert_eq!(photos[0].id, "p1");
    }

    fn typed_net(home: bool) -> Net {
        let ep = Endpoints {
            auto_switch: true,
            local: Some(crate::endpoints::Local {
                ssid: "Home".into(),
                url: "http://lan.example:2283".into(),
            }),
            external: vec!["http://a.example".into(), "http://b.example".into()],
            headers: vec![crate::endpoints::Header {
                name: "X-Proxy".into(),
                value: "hdr-secret".into(),
            }],
        };
        let name = home.then(|| "Home".to_owned());
        Net::new(ep).with_ssid(std::sync::Arc::new(move || name.clone()))
    }

    #[test]
    fn headers_ride_every_request_and_a_network_failure_moves_to_the_next_address() {
        use crate::curl_exchange::test_support::{fake_curl, sandbox};
        let dir = sandbox("immich-net");
        let seen = dir.join("seen");
        let script = format!(
            "cfg=$(cat)\necho \"$cfg\" >> '{}'\n\
             case \"$cfg\" in *lan.example*|*a.example*) exit 7;; esac\n\
             printf '[]\\n200'",
            seen.display()
        );
        let client = Client {
            net: typed_net(true),
            api_key: "k".into(),
            curl: fake_curl(&dir, &script),
        };
        client.albums().expect("albums");
        let log = fs::read_to_string(&seen).expect("seen");
        let urls: Vec<&str> = log.lines().filter(|l| l.starts_with("url")).collect();
        assert_eq!(urls.len(), 3, "{urls:?}");
        assert!(urls[0].contains("lan.example") && urls[2].contains("b.example"));
        assert_eq!(log.matches("X-Proxy: hdr-secret").count(), 3);
        // The next call starts at the address that answered.
        client.albums().expect("again");
        let log = fs::read_to_string(&seen).expect("seen");
        assert_eq!(log.lines().filter(|l| l.starts_with("url")).count(), 4);
        assert_eq!(client.net.current().as_deref(), Some("http://b.example"));
    }

    #[test]
    fn away_from_home_the_local_address_is_not_tried() {
        let net = typed_net(false);
        assert_eq!(net.bases(), ["http://a.example", "http://b.example"]);
    }

    #[test]
    fn old_state_and_import_files_read_as_before() {
        let old: Credentials =
            serde_json::from_str(r#"{"url":"http://a/","alt_url":"http://b","api_key":"k"}"#)
                .expect("old state");
        assert_eq!(old.endpoints().ordered(None), ["http://a", "http://b"]);
        let spec: ImportSpec =
            serde_json::from_str(r#"{"url":"http://a/","api_key":"k"}"#).expect("old import");
        let ep = spec.net.endpoints(&spec.url, spec.alt_url.as_deref());
        assert_eq!(ep.external, ["http://a"]);
        let new: ImportSpec = serde_json::from_str(
            r#"{"url":"http://a","api_key":"k","external":["http://z"],
                "local":{"ssid":"Home","url":"http://l"},"headers":{"X-A":"v"}}"#,
        )
        .expect("new import");
        let ep = new.net.checked(&new.url, None).expect("valid");
        assert_eq!(ep.external, ["http://z"]);
        assert_eq!(ep.headers.len(), 1);
        let bad: ImportSpec =
            serde_json::from_str(r#"{"url":"http://a","api_key":"k","headers":{"Host":"x"}}"#)
                .expect("bad import");
        assert!(bad.net.checked(&bad.url, None).is_err());
    }

    #[test]
    fn video_assets_and_cast_urls_use_active_base() {
        let search_json = concat!(
            r#"{"assets":{"items":[{"id":"vid1","type":"VIDEO","#,
            r#""originalFileName":"clip.mp4","fileCreatedAt":"2026-06-01T10:00:00Z","#,
            r#""isFavorite":false}]}}"#
        );
        let wrap: SearchWrap = serde_json::from_str(search_json).expect("search");
        let asset = wrap.assets.items.into_iter().next().unwrap().into_asset();
        assert!(asset.is_video);
        assert_eq!(asset.title, "clip.mp4");

        let mut ep = Endpoints::from_legacy("https://public.example", Some("https://bak.example"));
        ep.headers.push(crate::endpoints::Header {
            name: "CF-Access".into(),
            value: "tok".into(),
        });
        let client = Client {
            net: Net::new(ep).with_ssid(std::sync::Arc::new(|| None)),
            api_key: "key&1".into(),
            curl: "curl".into(),
        };
        assert_eq!(
            client.cast_url("vid1"),
            "https://public.example/api/assets/vid1/thumbnail?size=preview&apiKey=key%261"
        );
        assert_eq!(
            client.cast_video_url("vid1"),
            "https://public.example/api/assets/vid1/video/playback?apiKey=key%261"
        );
        let relay = client.relay_video_source("vid1");
        assert_eq!(
            relay.url,
            "https://public.example/api/assets/vid1/video/playback"
        );
        assert!(relay.headers.contains(&"x-api-key: key&1".to_owned()));
        assert!(relay.headers.contains(&"CF-Access: tok".to_owned()));
        assert!(!format!("{relay:?}").contains("key&1"));
    }

    #[test]
    fn api_key_permissions_distinguish_read_only_from_read_write() {
        assert_eq!(
            classify_api_key_permissions(&["asset.read".into(), "album.read".into()]),
            ApiKeyAccess::ReadOnly
        );
        assert_eq!(
            classify_api_key_permissions(&[
                "asset.read".into(),
                "asset.upload".into(),
                "album.delete".into()
            ]),
            ApiKeyAccess::ReadWrite
        );
        assert_eq!(
            classify_api_key_permissions(&["all".into()]),
            ApiKeyAccess::ReadWrite
        );
        assert_eq!(classify_api_key_permissions(&[]), ApiKeyAccess::Unknown);
    }
}
