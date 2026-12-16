//! Jellyfin HTTP client and `Jellyfin.json` account import.
//!
//! Uses `curl` (matching `audiobookshelf.rs` and `subsonic.rs`) so all TLS and
//! network timeouts stay out of the render thread.

use crate::curl_exchange;
use crate::endpoints::{Endpoints, ImportNet, Net};
use crate::subsonic;
use reborn_core::video_cast::{
    CastTarget, CastTargetKind, MediaItem, MediaKind, RemoteState, TransportCommand,
};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

mod cast;
mod info;
mod playback;
mod recent;
mod video;

pub use cast::CastStream;
pub use playback::{new_play_session, PlaybackEvent, PlaybackReport};
pub use reborn_core::video_player::CastOptions;

pub const IMPORT_FILE: &str = "Jellyfin.json";
pub const STATE_FILE: &str = "state/jellyfin.json";
const TIMEOUT_SECONDS: u32 = 15;
const DEVICE_ID: &str = "y2reborn-jellyfin-remote";
const PAGE_SIZE: usize = 100;
/// Most items a library listing returns, however large the library.
const MAX_LIST_ITEMS: usize = 5000;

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
            Self::Http(code) => write!(f, "Jellyfin HTTP {code}"),
            Self::BadResponse(s) => write!(f, "Jellyfin bad response: {s}"),
            Self::SignInRequired => f.write_str("Sign in to Jellyfin first"),
            Self::Io(s) => f.write_str(s),
        }
    }
}

/// Persisted Jellyfin credentials (`state/jellyfin.json`, mode 0600).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Credentials {
    pub url: String,
    #[serde(default)]
    pub alt_url: Option<String>,
    pub user_id: String,
    pub access_token: String,
    #[serde(default)]
    pub username: String,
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

/// Format accepted in `Jellyfin.json` on Internal Storage / SD card.
#[derive(Deserialize)]
struct ImportSpec {
    url: String,
    #[serde(default)]
    alt_url: Option<String>,
    #[serde(default)]
    user: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    api_key: String,
    #[serde(default)]
    user_id: String,
    #[serde(flatten)]
    net: ImportNet,
}

#[derive(Clone)]
pub struct Client {
    net: Net,
    user_id: String,
    token: String,
    curl: String,
}

impl Client {
    pub fn from_credentials(creds: &Credentials) -> Result<Self, Error> {
        let net = Net::for_service("jellyfin", creds.endpoints());
        if net.is_empty() || creds.access_token.is_empty() || creds.user_id.is_empty() {
            return Err(Error::SignInRequired);
        }
        Ok(Self {
            net,
            user_id: creds.user_id.clone(),
            token: creds.access_token.clone(),
            curl: "curl".to_owned(),
        })
    }

    pub fn with_curl(mut self, curl: &str) -> Self {
        self.curl = curl.to_owned();
        self
    }

    /// Sign in with username + password via `POST /Users/AuthenticateByName`.
    pub fn sign_in(
        url: &str,
        alt_url: Option<&str>,
        username: &str,
        password: &str,
        curl: &str,
    ) -> Result<Credentials, Error> {
        Self::sign_in_with(
            Endpoints::from_legacy(url, alt_url),
            username,
            password,
            curl,
        )
    }

    /// `sign_in` for settings with a local address and custom headers.
    pub fn sign_in_with(
        net: Endpoints,
        username: &str,
        password: &str,
        curl: &str,
    ) -> Result<Credentials, Error> {
        Self::authenticate(Net::for_service("jellyfin", net), username, password, curl)
    }

    pub(crate) fn authenticate(
        network: Net,
        username: &str,
        password: &str,
        curl: &str,
    ) -> Result<Credentials, Error> {
        let body = serde_json::json!({
            "Username": username,
            "Pw": password,
        })
        .to_string();
        let client = Self {
            net: network,
            user_id: String::new(),
            token: String::new(),
            curl: curl.to_owned(),
        };
        let raw = client.send_raw("POST", "/Users/AuthenticateByName", Some(&body))?;
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct AuthReply {
            access_token: String,
            user: AuthUser,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct AuthUser {
            id: String,
            #[serde(default)]
            name: String,
        }
        let auth: AuthReply =
            serde_json::from_slice(&raw).map_err(|e| Error::BadResponse(e.to_string()))?;
        let net = client.net.endpoints();
        let (url, alt_url) = net.legacy_pair();
        Ok(Credentials {
            url,
            alt_url,
            net: net.for_state(),
            user_id: auth.user.id,
            access_token: auth.access_token,
            username: if auth.user.name.is_empty() {
                username.to_owned()
            } else {
                auth.user.name
            },
        })
    }

    fn auth_header(&self) -> String {
        let base = format!(
            "MediaBrowser Client=\"Y2Reborn\", Device=\"Innioasis Y2\", DeviceId=\"{DEVICE_ID}\", Version=\"1.0\""
        );
        if self.token.is_empty() {
            base
        } else {
            format!("{base}, Token=\"{}\"", self.token)
        }
    }

    fn send_raw(&self, method: &str, path: &str, body: Option<&str>) -> Result<Vec<u8>, Error> {
        let mut last_err = Error::Network("no server URL".into());
        let headers = self
            .net
            .with_headers(vec![format!("Authorization: {}", self.auth_header())]);
        let bases = self.net.bases();
        let check =
            path == "/Users/AuthenticateByName" || (method == "GET" && path.starts_with("/Users/"));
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
                subsonic::JSON_MAX_BYTES,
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

    pub fn continue_watching(&self) -> Result<Vec<MediaItem>, Error> {
        let path = format!(
            "/Users/{}/Items/Resume?Limit=24&Recursive=true&MediaTypes=Video",
            self.user_id
        );
        let resume = self.fetch_items(&path)?;
        // Plex's Continue Watching holds the next episodes too: Next Up joins it.
        let next_up = self.next_up().unwrap_or_default();
        Ok(playback::merge_next_up(resume, next_up))
    }

    pub fn libraries(&self) -> Result<Vec<MediaItem>, Error> {
        let path = format!("/Users/{}/Views", self.user_id);
        self.fetch_items(&path)
    }

    pub fn library_items(&self, parent_id: &str) -> Result<Vec<MediaItem>, Error> {
        let mut items = Vec::new();
        while items.len() < MAX_LIST_ITEMS {
            let (page, total) = self.library_page(parent_id, items.len(), PAGE_SIZE)?;
            let got = page.len();
            items.extend(page);
            if got == 0 || total.is_none_or(|t| items.len() >= t) {
                break;
            }
        }
        items.truncate(MAX_LIST_ITEMS);
        Ok(items)
    }

    /// One page of a library from item `start`, and the library's size when the server says.
    pub fn library_page(
        &self,
        parent_id: &str,
        start: usize,
        size: usize,
    ) -> Result<(Vec<MediaItem>, Option<usize>), Error> {
        self.fetch_items_page(&library_page_path(&self.user_id, parent_id, start, size))
    }

    pub fn seasons(&self, series_id: &str) -> Result<Vec<MediaItem>, Error> {
        let path = format!(
            "/Shows/{}/Seasons?userId={}",
            encode_component(series_id),
            self.user_id
        );
        self.fetch_items(&path)
    }

    pub fn episodes(&self, series_id: &str, season_id: &str) -> Result<Vec<MediaItem>, Error> {
        let path = format!(
            "/Shows/{}/Episodes?seasonId={}&userId={}",
            encode_component(series_id),
            encode_component(season_id),
            self.user_id
        );
        self.fetch_items(&path)
    }

    pub fn search(&self, query: &str) -> Result<Vec<MediaItem>, Error> {
        self.search_in(query, None)
    }

    /// Search the whole server, or one library (user view) when `library` is given.
    pub fn search_in(&self, query: &str, library: Option<&str>) -> Result<Vec<MediaItem>, Error> {
        self.fetch_items(&search_path(&self.user_id, query, library))
    }

    pub fn item(&self, id: &str) -> Result<MediaItem, Error> {
        let path = format!("/Users/{}/Items/{}", self.user_id, encode_component(id));
        let raw = self.send_raw("GET", &path, None)?;
        let record: ItemRecord =
            serde_json::from_slice(&raw).map_err(|e| Error::BadResponse(e.to_string()))?;
        Ok(record.into_media_item())
    }

    pub fn fetch_thumbnail(&self, item_id: &str, max_width: u32) -> Result<Vec<u8>, Error> {
        let path = format!(
            "/Items/{}/Images/Primary?maxWidth={max_width}&quality=80",
            encode_component(item_id)
        );
        self.send_raw("GET", &path, None)
    }

    /// Direct/HLS stream URL and thumbnail URL for external receivers (Chromecast / AirPlay).
    pub fn cast_urls(&self, item_id: &str) -> (String, String, String) {
        self.cast_urls_with(item_id, &CastOptions::default())
    }

    /// Report playback progress back to Jellyfin so watch state stays in sync when casting to
    /// Chromecast or AirPlay.
    pub fn report_progress(
        &self,
        item_id: &str,
        position_ticks: u64,
        paused: bool,
    ) -> Result<(), Error> {
        let body = serde_json::json!({
            "ItemId": item_id,
            "PositionTicks": position_ticks,
            "IsPaused": paused,
            "PlayMethod": "DirectStream",
        })
        .to_string();
        self.send_raw("POST", "/Sessions/Playing/Progress", Some(&body))?;
        Ok(())
    }

    pub fn sessions(&self) -> Result<Vec<SessionInfo>, Error> {
        let raw = self.send_raw("GET", "/Sessions", None)?;
        let records: Vec<SessionRecord> =
            serde_json::from_slice(&raw).map_err(|e| Error::BadResponse(e.to_string()))?;
        Ok(records
            .into_iter()
            .filter(|s| s.supports_remote_control && s.device_id != DEVICE_ID)
            .map(|s| s.into_session_info())
            .collect())
    }

    pub fn play_on_session(
        &self,
        session_id: &str,
        item_id: &str,
        start_ticks: u64,
    ) -> Result<(), Error> {
        let path = format!(
            "/Sessions/{}/Playing?playCommand=PlayNow&itemIds={}&startPositionTicks={start_ticks}",
            encode_component(session_id),
            encode_component(item_id),
        );
        self.send_raw("POST", &path, None)?;
        Ok(())
    }

    pub fn send_command(&self, session_id: &str, command: &TransportCommand) -> Result<(), Error> {
        let sid = encode_component(session_id);
        match command {
            TransportCommand::PlayPause => {
                self.send_raw("POST", &format!("/Sessions/{sid}/Playing/PlayPause"), None)?;
            }
            TransportCommand::Play => {
                self.send_raw("POST", &format!("/Sessions/{sid}/Playing/Unpause"), None)?;
            }
            TransportCommand::Pause => {
                self.send_raw("POST", &format!("/Sessions/{sid}/Playing/Pause"), None)?;
            }
            TransportCommand::Stop => {
                self.send_raw("POST", &format!("/Sessions/{sid}/Playing/Stop"), None)?;
            }
            TransportCommand::Next => {
                self.send_raw("POST", &format!("/Sessions/{sid}/Playing/NextTrack"), None)?;
            }
            TransportCommand::Previous => {
                self.send_raw(
                    "POST",
                    &format!("/Sessions/{sid}/Playing/PreviousTrack"),
                    None,
                )?;
            }
            TransportCommand::SeekTicks(ticks) => {
                self.send_raw(
                    "POST",
                    &format!("/Sessions/{sid}/Playing/Seek?seekPositionTicks={ticks}"),
                    None,
                )?;
            }
            TransportCommand::SkipSeconds(delta) => {
                let sessions = self.sessions()?;
                if let Some(s) = sessions.into_iter().find(|s| s.target.id == session_id) {
                    let cur = i64::try_from(s.remote.position_ticks).unwrap_or(0);
                    let next = (cur + i64::from(*delta) * 10_000_000).max(0) as u64;
                    self.send_raw(
                        "POST",
                        &format!("/Sessions/{sid}/Playing/Seek?seekPositionTicks={next}"),
                        None,
                    )?;
                }
            }
            TransportCommand::SetVolume(vol) => {
                let body = serde_json::json!({
                    "Name": "SetVolume",
                    "Arguments": { "Volume": vol.to_string() }
                })
                .to_string();
                self.send_raw("POST", &format!("/Sessions/{sid}/Command"), Some(&body))?;
            }
        }
        Ok(())
    }

    fn fetch_items(&self, path: &str) -> Result<Vec<MediaItem>, Error> {
        self.fetch_items_page(path).map(|(items, _)| items)
    }

    /// One page of items and the server's `TotalRecordCount`, when it gives one.
    fn fetch_items_page(&self, path: &str) -> Result<(Vec<MediaItem>, Option<usize>), Error> {
        let raw = self.send_raw("GET", path, None)?;
        let page: ItemsPage =
            serde_json::from_slice(&raw).map_err(|e| Error::BadResponse(e.to_string()))?;
        let items = page
            .items
            .into_iter()
            .map(ItemRecord::into_media_item)
            .collect();
        Ok((items, page.total_record_count))
    }
}

/// Active Jellyfin session + its live remote state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionInfo {
    pub target: CastTarget,
    pub remote: RemoteState,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ItemsPage {
    #[serde(default)]
    items: Vec<ItemRecord>,
    #[serde(default)]
    total_record_count: Option<usize>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ItemRecord {
    sort_name: Option<String>,
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default, rename = "Type")]
    item_type: String,
    #[serde(default)]
    series_name: String,
    #[serde(default)]
    series_id: Option<String>,
    #[serde(default)]
    album_artist: String,
    #[serde(default)]
    production_year: Option<u32>,
    #[serde(default)]
    index_number: Option<u32>,
    #[serde(default)]
    parent_index_number: Option<u32>,
    #[serde(default)]
    run_time_ticks: Option<u64>,
    #[serde(default)]
    user_data: Option<UserDataRecord>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct UserDataRecord {
    #[serde(default)]
    playback_position_ticks: u64,
}

impl ItemRecord {
    fn into_media_item(self) -> MediaItem {
        let kind = match self.item_type.as_str() {
            // An album opens as a list of its songs, as a library does.
            "CollectionFolder" | "Folder" | "MusicAlbum" => MediaKind::Library,
            "Movie" => MediaKind::Movie,
            "Series" => MediaKind::Series,
            "Season" => MediaKind::Season,
            "Episode" => MediaKind::Episode,
            _ => MediaKind::Other,
        };
        let subtitle = match kind {
            MediaKind::Episode => {
                let s = self.parent_index_number.unwrap_or(0);
                let e = self.index_number.unwrap_or(0);
                if !self.series_name.is_empty() && e > 0 {
                    format!("{} · S{s:02}E{e:02}", self.series_name)
                } else {
                    self.series_name.clone()
                }
            }
            MediaKind::Movie => self
                .production_year
                .map(|y| y.to_string())
                .unwrap_or_default(),
            MediaKind::Library if self.item_type == "MusicAlbum" => self.album_artist.clone(),
            _ => String::new(),
        };
        MediaItem {
            sort_initial: self
                .sort_name
                .filter(|s| !s.trim().is_empty())
                .map(|s| reborn_core::sort::sort_initial(&reborn_core::sort::fold(&s))),
            id: self.id,
            title: self.name,
            subtitle,
            kind: Some(kind),
            resume_ticks: self
                .user_data
                .as_ref()
                .map_or(0, |u| u.playback_position_ticks),
            duration_ticks: self.run_time_ticks.unwrap_or(0),
            series_id: self.series_id,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct SessionRecord {
    id: String,
    #[serde(default)]
    device_id: String,
    #[serde(default)]
    device_name: String,
    #[serde(default)]
    client: String,
    #[serde(default)]
    supports_remote_control: bool,
    #[serde(default)]
    now_playing_item: Option<ItemRecord>,
    #[serde(default)]
    play_state: Option<PlayStateRecord>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct PlayStateRecord {
    #[serde(default)]
    position_ticks: u64,
    #[serde(default)]
    is_paused: bool,
    #[serde(default)]
    volume_level: Option<u8>,
}

impl SessionRecord {
    fn into_session_info(self) -> SessionInfo {
        let name = if self.device_name.is_empty() {
            self.client.clone()
        } else {
            self.device_name.clone()
        };
        let (title, subtitle, duration_ticks) = match self.now_playing_item {
            Some(item) => {
                let m = item.into_media_item();
                (m.title, m.subtitle, m.duration_ticks)
            }
            None => (String::new(), String::new(), 0),
        };
        let active = !title.is_empty();
        let ps = self.play_state.as_ref();
        SessionInfo {
            target: CastTarget {
                id: self.id.clone(),
                name: name.clone(),
                client: self.client,
                kind: CastTargetKind::JellyfinSession,
                supports_volume: true,
            },
            remote: RemoteState {
                target_name: name,
                target_id: self.id,
                title,
                subtitle,
                position_ticks: ps.map_or(0, |p| p.position_ticks),
                duration_ticks,
                paused: ps.is_some_and(|p| p.is_paused),
                volume: ps.and_then(|p| p.volume_level).unwrap_or(100),
                active,
            },
        }
    }
}

/// Load saved credentials from `<root>/state/jellyfin.json`.
pub fn load_credentials(root: &Path) -> Option<Credentials> {
    let bytes = fs::read(root.join(STATE_FILE)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Save credentials to `<root>/state/jellyfin.json` (mode 0600).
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

/// Import `Jellyfin.json` from `root`, sign in if needed, save `state/jellyfin.json`, and remove
/// the import file.
pub fn import_if_present(
    root: &Path,
    state: &Path,
    curl: &str,
) -> Result<Option<Credentials>, Error> {
    let Some(file) = find_import_file(root) else {
        return Ok(None);
    };
    let bytes = fs::read(&file).map_err(|e| Error::Io(e.to_string()))?;
    let creds = credentials_from_import(&bytes, curl)?;
    save_credentials(state, &creds)?;
    let _ = fs::remove_file(&file);
    Ok(Some(creds))
}

/// Check a setup file on the network worker. The caller saves the result
/// only if this is still the current import.
pub fn credentials_from_import(bytes: &[u8], curl: &str) -> Result<Credentials, Error> {
    let spec: ImportSpec =
        serde_json::from_slice(bytes).map_err(|e| Error::BadResponse(e.to_string()))?;
    let net = spec
        .net
        .checked(&spec.url, spec.alt_url.as_deref())
        .map_err(Error::BadResponse)?;
    let creds = if !spec.api_key.is_empty() && !spec.user_id.is_empty() {
        let (url, alt_url) = net.legacy_pair();
        Credentials {
            url,
            alt_url,
            net: net.for_state(),
            user_id: spec.user_id,
            access_token: spec.api_key,
            username: spec.user,
        }
    } else {
        Client::sign_in_with(net, &spec.user, &spec.password, curl)?
    };
    Ok(creds)
}

/// An API key with a user id can be imported even when Wi-Fi is off.
pub fn import_needs_network(bytes: &[u8]) -> bool {
    serde_json::from_slice::<ImportSpec>(bytes)
        .is_ok_and(|spec| spec.api_key.is_empty() || spec.user_id.is_empty())
}

pub fn find_import_file(root: &Path) -> Option<PathBuf> {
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

/// A library page in name order, without image details the rows never read.
fn library_page_path(user_id: &str, parent_id: &str, start: usize, size: usize) -> String {
    format!(
        "/Users/{user_id}/Items?ParentId={}&SortBy=SortName&SortOrder=Ascending&Fields=SortName\
&Limit={size}&StartIndex={start}&EnableImages=false&ImageTypeLimit=0",
        encode_component(parent_id)
    )
}

/// The items search: every library, or one (`ParentId`), video and music alike.
fn search_path(user_id: &str, query: &str, library: Option<&str>) -> String {
    let parent = library.map_or_else(String::new, |id| {
        format!("&ParentId={}", encode_component(id))
    });
    format!(
        "/Users/{user_id}/Items?searchTerm={}&Recursive=true{parent}\
&IncludeItemTypes=Movie,Series,Episode,Audio,MusicAlbum&Limit=30",
        encode_component(query)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_items_and_sessions() {
        let json = r#"{
            "Items": [
                {
                    "Id": "m1",
                    "Name": "Blade Runner",
                    "Type": "Movie",
                    "ProductionYear": 1982,
                    "RunTimeTicks": 70000000000,
                    "UserData": { "PlaybackPositionTicks": 12000000000 }
                },
                {
                    "Id": "e1",
                    "Name": "Pilot",
                    "Type": "Episode",
                    "SeriesName": "Severance",
                    "SeriesId": "s1",
                    "ParentIndexNumber": 1,
                    "IndexNumber": 1,
                    "RunTimeTicks": 30000000000
                }
            ]
        }"#;
        let page: ItemsPage = serde_json::from_str(json).expect("items");
        assert_eq!(page.items.len(), 2);
        let m = page.items[0].clone_for_test().into_media_item();
        assert_eq!(m.title, "Blade Runner");
        assert_eq!(m.subtitle, "1982");
        assert_eq!(m.resume_clock(), "20:00");
        let e = page.items[1].clone_for_test().into_media_item();
        assert_eq!(e.subtitle, "Severance · S01E01");
    }

    #[test]
    fn search_path_scopes_to_a_library() {
        let all = search_path("u1", "kid a", None);
        assert!(all.starts_with("/Users/u1/Items?searchTerm=kid%20a&Recursive=true&Include"));
        assert!(all.contains("Audio,MusicAlbum"));
        assert!(!all.contains("ParentId"));
        let one = search_path("u1", "x", Some("lib 1"));
        assert!(one.contains("&ParentId=lib%201&"), "{one}");
    }

    #[test]
    fn parses_music_search_results() {
        let json = r#"{"Items":[
            {"Id":"a1","Name":"Kid A","Type":"MusicAlbum"},
            {"Id":"t1","Name":"Idioteque","Type":"Audio"}
        ]}"#;
        let page: ItemsPage = serde_json::from_str(json).expect("items");
        let kinds: Vec<_> = page
            .items
            .iter()
            .map(|i| i.clone_for_test().into_media_item().kind)
            .collect();
        assert_eq!(kinds, [Some(MediaKind::Library), Some(MediaKind::Other)]);
    }

    impl ItemRecord {
        fn clone_for_test(&self) -> Self {
            Self {
                id: self.id.clone(),
                name: self.name.clone(),
                sort_name: self.sort_name.clone(),
                item_type: self.item_type.clone(),
                series_name: self.series_name.clone(),
                series_id: self.series_id.clone(),
                album_artist: self.album_artist.clone(),
                production_year: self.production_year,
                index_number: self.index_number,
                parent_index_number: self.parent_index_number,
                run_time_ticks: self.run_time_ticks,
                user_data: self.user_data.as_ref().map(|u| UserDataRecord {
                    playback_position_ticks: u.playback_position_ticks,
                }),
            }
        }
    }

    #[test]
    fn parses_session_record() {
        let json = r#"[{
            "Id": "sess1",
            "DeviceId": "appletv-1",
            "DeviceName": "Living Room TV",
            "Client": "Jellyfin Swiftfin",
            "SupportsRemoteControl": true,
            "NowPlayingItem": {
                "Id": "m1",
                "Name": "Dune",
                "Type": "Movie",
                "RunTimeTicks": 90000000000
            },
            "PlayState": {
                "PositionTicks": 6000000000,
                "IsPaused": false,
                "VolumeLevel": 75
            }
        }]"#;
        let records: Vec<SessionRecord> = serde_json::from_str(json).expect("sessions");
        assert_eq!(records.len(), 1);
        let info = records.into_iter().next().unwrap().into_session_info();
        assert_eq!(info.target.name, "Living Room TV");
        assert_eq!(info.remote.title, "Dune");
        assert_eq!(info.remote.volume, 75);
        assert!(info.remote.active);
    }

    fn client_with(curl: String) -> Client {
        Client {
            net: Net::fixed("http://jf:8096"),
            user_id: "u1".into(),
            token: "tok".into(),
            curl,
        }
    }

    #[test]
    fn library_items_page_with_start_index() {
        use crate::curl_exchange::test_support::{fake_curl, sandbox};
        let dir = sandbox("jf-pages");
        let page = |from: usize, count: usize| {
            let items: Vec<String> = (from..from + count)
                .map(|n| format!(r#"{{"Id":"{n}","Name":"T{n}","Type":"Movie"}}"#))
                .collect();
            format!(
                r#"{{"TotalRecordCount":230,"Items":[{}]}}"#,
                items.join(",")
            )
        };
        for (start, count) in [(0, 100), (100, 100), (200, 30)] {
            fs::write(dir.join(format!("p{start}")), page(start, count)).expect("page");
        }
        let script = fake_curl(
            &dir,
            &format!(
                "start=$(sed -n 's/.*StartIndex=\\([0-9]*\\).*/\\1/p')\n\
                 cat '{}/p'\"$start\"; printf '\\n200'",
                dir.display()
            ),
        );
        let items = client_with(script).library_items("lib").expect("items");
        assert_eq!(items.len(), 230);
    }

    #[test]
    fn library_page_asks_for_one_slim_page() {
        let path = library_page_path("u1", "lib 1", 200, 100);
        assert!(path.starts_with("/Users/u1/Items?ParentId=lib%201&SortBy=SortName&"));
        assert!(path.contains("&Limit=100&StartIndex=200&"), "{path}");
        assert!(path.contains("EnableImages=false"), "{path}");
    }

    #[test]
    fn an_album_names_its_artist() {
        let json = r#"{"Items":[{"Id":"a1","Name":"Kid A","Type":"MusicAlbum",
            "AlbumArtist":"Radiohead"}]}"#;
        let page: ItemsPage = serde_json::from_str(json).expect("items");
        let album = page.items[0].clone_for_test().into_media_item();
        assert_eq!(album.subtitle, "Radiohead");
    }

    #[test]
    fn sign_in_password_stays_off_the_command_line() {
        use crate::curl_exchange::test_support::{fake_curl, sandbox};
        let dir = sandbox("jf-signin");
        let args = dir.join("args");
        let reply = r#"{"AccessToken":"at","User":{"Id":"u9","Name":"joe"}}"#;
        let script = fake_curl(
            &dir,
            &format!(
                "printf '%s\\n' \"$@\" > '{}'\ncat >/dev/null\nprintf '%s\\n200' '{reply}'",
                args.display()
            ),
        );
        let creds =
            Client::sign_in("http://jf:8096", None, "joe", "hunter2", &script).expect("sign in");
        assert_eq!(creds.access_token, "at");
        let seen = fs::read_to_string(&args).expect("args");
        assert!(!seen.contains("hunter2"), "{seen}");
        assert!(!seen.contains("data-raw"), "{seen}");
    }

    #[test]
    fn cast_urls_ask_for_a_stream_the_default_receiver_plays() {
        let client = Client {
            net: Net::fixed("http://jf:8096"),
            user_id: String::new(),
            token: "tok".into(),
            curl: String::new(),
        };
        let (url, ctype, _) = client.cast_urls("abc");
        assert_eq!(ctype, "application/x-mpegURL");
        assert!(url.starts_with("http://jf:8096/Videos/abc/master.m3u8?MediaSourceId=abc&"));
        assert!(url.contains("&VideoCodec=h264&AudioCodec=aac,mp3&"));
        assert!(url.ends_with("&api_key=tok"));
    }

    #[test]
    fn typed_addresses_headers_and_old_files() {
        use crate::curl_exchange::test_support::{fake_curl, sandbox};
        let dir = sandbox("jf-net");
        let seen = dir.join("seen");
        let script = format!(
            "cfg=$(cat)\necho \"$cfg\" >> '{}'\n\
             case \"$cfg\" in *lan.example*) exit 7;; esac\n\
             printf '{{\"Items\":[]}}\\n200'",
            seen.display()
        );
        let ep = Endpoints {
            auto_switch: true,
            local: Some(crate::endpoints::Local {
                ssid: "Home".into(),
                url: "http://lan.example:8096".into(),
            }),
            external: vec!["http://wan.example".into()],
            headers: vec![crate::endpoints::Header {
                name: "X-Proxy".into(),
                value: "hdr-secret".into(),
            }],
        };
        let client = Client {
            net: Net::new(ep).with_ssid(std::sync::Arc::new(|| Some("Home".to_owned()))),
            user_id: "u1".into(),
            token: "t".into(),
            curl: fake_curl(&dir, &script),
        };
        let _ = client.libraries();
        let log = fs::read_to_string(&seen).expect("seen");
        let urls: Vec<&str> = log.lines().filter(|l| l.starts_with("url")).collect();
        assert!(urls[0].contains("lan.example") && urls[1].contains("wan.example"));
        assert_eq!(log.matches("X-Proxy: hdr-secret").count(), 2);

        let old: Credentials = serde_json::from_str(
            r#"{"url":"http://a/","alt_url":"http://b","user_id":"u","access_token":"t"}"#,
        )
        .expect("old state");
        assert_eq!(old.endpoints().ordered(None), ["http://a", "http://b"]);
        let spec: ImportSpec = serde_json::from_str(
            r#"{"url":"http://a","user":"u","password":"p","external":["http://z"]}"#,
        )
        .expect("import");
        assert_eq!(
            spec.net.checked(&spec.url, None).expect("valid").external,
            ["http://z"]
        );
    }
}
