//! Plex HTTP client, LAN GDM discovery (UDP 32412), Plex Companion remote, and `Plex.json`
//! account import. Plezy is not a Plex Companion player (it never answers GDM): it is driven by
//! `plezy_remote`.

use crate::curl_exchange;
use crate::endpoints::{Endpoints, ImportNet, Net};
use crate::subsonic;
use reborn_core::video_cast::{
    CastTarget, CastTargetKind, MediaItem, MediaKind, RemoteState, TransportCommand,
};
use serde::{Deserialize, Serialize};
use std::fs;
use std::net::UdpSocket;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

pub mod account;
mod connections;
mod info;
mod playback;
mod recent;
mod video;
pub use connections::{probe, Connection, Reach};
pub use playback::{PlaybackReport, PlaybackState};
pub use reborn_core::video_player::CastOptions;
pub use video::CastStream;

pub const IMPORT_FILE: &str = "Plex.json";
pub const STATE_FILE: &str = "state/plex.json";
const TIMEOUT_SECONDS: u32 = 15;
const GDM_ADDR: &str = "255.255.255.255:32412";
const GDM_MCAST: &str = "239.0.0.250:32412";
const CLIENT_ID: &str = "y2reborn-plex-companion";
const TICKS_PER_MS: u64 = 10_000;
/// Items one library page asks for.
pub const PAGE_SIZE: usize = 100;
/// Most items a library listing returns, however large the library.
const MAX_LIST_ITEMS: usize = 5000;

static COMMAND_ID: AtomicU64 = AtomicU64::new(1);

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
            Self::Http(code) => write!(f, "Plex HTTP {code}"),
            Self::BadResponse(s) => write!(f, "Plex bad response: {s}"),
            Self::SignInRequired => f.write_str("Sign in to Plex first"),
            Self::Io(s) => f.write_str(s),
        }
    }
}

/// Persisted Plex credentials (`state/plex.json`, mode 0600). Every field added after the first
/// release has a serde default, so an older file still loads.
#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Credentials {
    pub url: String,
    #[serde(default)]
    pub alt_url: Option<String>,
    /// The active user's token for this server (its `accessToken`); for a file from before
    /// Plex sign-in, the account token.
    pub token: String,
    #[serde(default)]
    pub machine_id: String,
    /// The plex.tv account (admin) token: lists Plex Home users and switches between them.
    #[serde(default)]
    pub account_token: String,
    /// The active Home profile's plex.tv token for its own list of servers.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub user_token: String,
    /// Every connection plex.tv lists for the server.
    #[serde(default)]
    pub connections: Vec<Connection>,
    /// Servers selected in Web Setup, default first. Legacy accounts show every server.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub selected_servers: Vec<String>,
    #[serde(default)]
    pub server_name: String,
    /// The active Plex Home user (empty: the account itself).
    #[serde(default)]
    pub user_uuid: String,
    #[serde(default)]
    pub user_title: String,
    /// Local address, external list and custom headers; `url`/`alt_url` stay for older builds.
    #[serde(flatten)]
    pub net: Endpoints,
}

/// Hand-written so a token can never reach a log through `{:?}`.
impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials")
            .field("url", &self.url)
            .field("machine_id", &self.machine_id)
            .field("connections", &self.connections.len())
            .field("user_uuid", &self.user_uuid)
            .finish_non_exhaustive()
    }
}

impl Credentials {
    /// The typed addresses and headers in use: the typed ones, or the legacy `url`/`alt_url` of
    /// an old file. (`url` also remembers the address the last probe chose; once typed
    /// addresses are saved, they alone are the typed list.)
    pub fn endpoints(&self) -> Endpoints {
        self.net.or_legacy(&self.url, self.alt_url.as_deref())
    }

    /// The token for plex.tv account calls: the stored account token, else (an older file)
    /// the server token, which was the account token then.
    pub fn account_token(&self) -> &str {
        if self.account_token.is_empty() {
            &self.token
        } else {
            &self.account_token
        }
    }

    /// Older Home sign-ins only stored the server token. Never fall back to the owner.
    pub fn resources_token(&self) -> &str {
        if self.user_uuid.is_empty() {
            self.account_token()
        } else if self.user_token.is_empty() {
            &self.token
        } else {
            &self.user_token
        }
    }
}

/// Format accepted in `Plex.json` on Internal Storage / SD card.
#[derive(Deserialize)]
struct ImportSpec {
    url: String,
    #[serde(default)]
    alt_url: Option<String>,
    token: String,
    #[serde(flatten)]
    net: ImportNet,
}

/// A discovered Plex Companion target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompanionClient {
    pub target: CastTarget,
    pub host: String,
    pub port: u16,
    pub machine_id: String,
    /// Listed by the signed-in server's `/clients`, so a temporary token may be sent. A client that only answered GDM on the LAN is unauthenticated.
    pub confirmed: bool,
}

#[derive(Clone)]
pub struct Client {
    /// Server addresses in the order tried; the first is the one casts use.
    bases: Vec<String>,
    /// The typed settings: custom headers for every server call, and the address that answered.
    net: Net,
    token: String,
    machine_id: String,
    curl: String,
    /// How the first base reaches the server, once a probe chose it.
    reach: Reach,
}

impl Client {
    pub fn from_credentials(creds: &Credentials) -> Result<Self, Error> {
        let net = Net::for_service("plex", creds.endpoints());
        let mut bases: Vec<String> = connections::candidates(creds)
            .into_iter()
            .map(|(base, _)| base)
            .collect();
        // The address the last probe chose is saved as `url`: try it first, so reads made
        // before this start's probe finishes do not wait on unreachable addresses.
        let last = trim_slash(&creds.url);
        if let Some(at) = bases.iter().position(|b| *b == last) {
            let base = bases.remove(at);
            bases.insert(0, base);
        }
        // On the home Wi-Fi the typed local address goes before everything else.
        let ssid = crate::wifi::current_ssid();
        if let Some(local) = creds.endpoints().active_local(ssid.as_deref()) {
            bases.retain(|b| *b != local);
            bases.insert(0, local);
        }
        if bases.is_empty() || creds.token.is_empty() {
            return Err(Error::SignInRequired);
        }
        Ok(Self {
            bases,
            net,
            token: creds.token.clone(),
            machine_id: creds.machine_id.clone(),
            curl: "curl".to_owned(),
            reach: Reach::Unknown,
        })
    }

    /// The same client using only `base` (a probe's choice, which answered), also for casts.
    /// The other addresses are dropped: a dead one would cost a full timeout on every read
    /// that fails, and a failed read makes the app probe again anyway.
    pub fn with_base(mut self, base: &str, reach: Reach) -> Self {
        self.bases = vec![trim_slash(base)];
        self.reach = reach;
        self
    }

    /// How the address casts use reaches the server.
    pub fn reach(&self) -> Reach {
        self.reach
    }

    pub fn with_curl(mut self, curl: &str) -> Self {
        self.curl = curl.to_owned();
        self
    }

    pub fn fetch_machine_id(url: &str, token: &str, curl: &str) -> Result<String, Error> {
        Self::fetch_machine_id_with(url, token, &Endpoints::default(), curl)
    }

    /// [`fetch_machine_id`](Self::fetch_machine_id) sending `net`'s custom headers.
    pub fn fetch_machine_id_with(
        url: &str,
        token: &str,
        net: &Endpoints,
        curl: &str,
    ) -> Result<String, Error> {
        let tmp = Client {
            bases: vec![trim_slash(url)],
            net: Net::new(net.clone()),
            token: token.to_owned(),
            machine_id: String::new(),
            curl: curl.to_owned(),
            reach: Reach::Unknown,
        };
        // /identity is public. The server root also validates this sign-in.
        let raw = tmp.send_server("GET", "/")?;
        connections::identity_machine(&raw)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| Error::BadResponse("missing server machine identifier".into()))
    }

    fn send_server(&self, method: &str, path: &str) -> Result<Vec<u8>, Error> {
        self.server_request(method, path, &[]).map(|(_, data)| data)
    }

    /// Return the address that answered too, so a receiver uses the same server route.
    fn server_request(
        &self,
        method: &str,
        path: &str,
        extra: &[String],
    ) -> Result<(&str, Vec<u8>), Error> {
        let mut headers = self.net.headers();
        headers.extend_from_slice(extra);
        let mut last_err = Error::Network("no server URL".into());
        for (index, base) in self.bases.iter().enumerate() {
            let url = format!("{base}{path}");
            let check = method == "GET" && path == "/";
            let last = index + 1 == self.bases.len();
            match self.send_url(method, &url, Some(&self.token), &headers, check && last) {
                Ok(bytes) => {
                    self.net.good(base);
                    return Ok((base, bytes));
                }
                Err(Error::Http(code))
                    if check && !last && crate::connection_retry::status(code) =>
                {
                    continue
                }
                Err(e @ Error::SignInRequired) | Err(e @ Error::Http(_)) => return Err(e),
                Err(e) => last_err = e,
            }
        }
        Err(last_err)
    }

    /// One request. `token` is the account token for the server; a companion client gets
    /// `None`: it is a LAN device, not the account's server.
    /// Only server calls include the configured proxy headers.
    fn send_url(
        &self,
        method: &str,
        url: &str,
        token: Option<&str>,
        custom: &[String],
        retry: bool,
    ) -> Result<Vec<u8>, Error> {
        let mut headers = Vec::new();
        if let Some(token) = token {
            headers.push(format!("X-Plex-Token: {token}"));
        }
        if !custom.iter().any(|header| header.starts_with("Accept:")) {
            headers.push("Accept: application/json".to_owned());
        }
        headers.push(format!("X-Plex-Client-Identifier: {CLIENT_ID}"));
        headers.extend(custom.iter().cloned());
        let exchange = if retry {
            curl_exchange::check
        } else {
            curl_exchange::request
        };
        let (http, body) = exchange(
            &self.curl,
            method,
            url,
            &headers,
            None,
            subsonic::JSON_MAX_BYTES,
            TIMEOUT_SECONDS,
        )
        .map_err(map_error)?;
        if http == 401 {
            return Err(Error::SignInRequired);
        }
        if !(200..300).contains(&http) {
            return Err(Error::Http(http));
        }
        Ok(body)
    }

    pub fn continue_watching(&self) -> Result<Vec<MediaItem>, Error> {
        let raw = self.send_server(
            "GET",
            "/hubs?identifier=home.continue%2Chome.ondeck&count=20",
        )?;
        continue_items(&raw)
    }

    pub fn libraries(&self) -> Result<Vec<MediaItem>, Error> {
        let raw = self.send_server("GET", "/library/sections")?;
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct LibsWrap {
            media_container: LibsContainer,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct LibsContainer {
            #[serde(default)]
            directory: Vec<DirectoryRecord>,
        }
        #[derive(Deserialize)]
        struct DirectoryRecord {
            key: String,
            title: String,
            #[serde(default, rename = "type")]
            lib_type: String,
        }
        let parsed: LibsWrap =
            serde_json::from_slice(&raw).map_err(|e| Error::BadResponse(e.to_string()))?;
        Ok(parsed
            .media_container
            .directory
            .into_iter()
            .filter(|d| matches!(d.lib_type.as_str(), "movie" | "show" | "artist"))
            .map(|d| MediaItem {
                sort_initial: None,
                id: d.key,
                title: d.title,
                subtitle: d.lib_type,
                kind: Some(MediaKind::Library),
                resume_ticks: 0,
                duration_ticks: 0,
                series_id: None,
            })
            .collect())
    }

    pub fn library_items(&self, section_id: &str) -> Result<Vec<MediaItem>, Error> {
        let mut items = Vec::new();
        while items.len() < MAX_LIST_ITEMS {
            let (page, total) = self.library_page(section_id, items.len(), PAGE_SIZE)?;
            let got = page.len();
            items.extend(page);
            if got == 0 || total.is_none_or(|t| items.len() >= t) {
                break;
            }
        }
        items.truncate(MAX_LIST_ITEMS);
        Ok(items)
    }

    /// One page of a library section from item `start`, and the section's `totalSize`.
    /// Only the fields a list row needs are asked for, so a page of thousands stays small.
    pub fn library_page(
        &self,
        section_id: &str,
        start: usize,
        size: usize,
    ) -> Result<(Vec<MediaItem>, Option<usize>), Error> {
        self.fetch_metadata_page(&library_page_path(section_id, start, size))
    }

    pub fn children(&self, rating_key: &str) -> Result<Vec<MediaItem>, Error> {
        let path = format!(
            "/library/metadata/{}/children",
            encode_component(rating_key)
        );
        self.fetch_metadata(&path)
    }

    pub fn item(&self, rating_key: &str) -> Result<MediaItem, Error> {
        let path = format!("/library/metadata/{}", encode_component(rating_key));
        let mut list = self.fetch_metadata(&path)?;
        list.pop()
            .ok_or_else(|| Error::BadResponse("empty item".into()))
    }

    pub fn search(&self, query: &str) -> Result<Vec<MediaItem>, Error> {
        self.search_in(query, None)
    }

    /// Search every library, or one section when `section` is given.
    pub fn search_in(&self, query: &str, section: Option<&str>) -> Result<Vec<MediaItem>, Error> {
        let raw = self.send_server("GET", &search_path(query, section))?;
        parse_hubs(&raw, section)
    }

    fn fetch_metadata(&self, path: &str) -> Result<Vec<MediaItem>, Error> {
        self.fetch_metadata_page(path).map(|(items, _)| items)
    }

    /// One page of metadata and the container's `totalSize`, when the server says it.
    fn fetch_metadata_page(&self, path: &str) -> Result<(Vec<MediaItem>, Option<usize>), Error> {
        let raw = self.send_server("GET", path)?;
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct MetaWrap {
            media_container: MetaContainer,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct MetaContainer {
            #[serde(default)]
            metadata: Vec<MetadataRecord>,
            #[serde(default, rename = "totalSize")]
            total_size: Option<usize>,
        }
        let parsed: MetaWrap =
            serde_json::from_slice(&raw).map_err(|e| Error::BadResponse(e.to_string()))?;
        let total = parsed.media_container.total_size;
        let items = parsed
            .media_container
            .metadata
            .into_iter()
            .map(MetadataRecord::into_media_item)
            .collect();
        Ok((items, total))
    }

    #[cfg(test)]
    fn cast_urls(&self, rating_key: &str) -> (String, String, String) {
        self.cast_urls_with(rating_key, &CastOptions::default())
    }

    /// Discover Plex Companion players from the server `/clients`
    /// endpoint and LAN GDM UDP broadcast (`32412`).
    ///
    /// Only clients the server lists are `confirmed` (and get a temporary token). A GDM reply
    /// is unauthenticated: anyone on the LAN can send one, so it never overrides the server's
    /// address for the same machine and a GDM-only client stays unconfirmed.
    pub fn discover_clients(&self) -> Result<Vec<CompanionClient>, Error> {
        let mut out = Vec::new();
        if let Ok(raw) = self.send_server("GET", "/clients") {
            out = parse_server_clients(&raw);
        }
        merge_gdm(&mut out, discover_gdm());
        Ok(out)
    }

    fn companion_request(&self, client: &CompanionClient, url: &str) -> Result<Vec<u8>, Error> {
        let headers = [
            format!("X-Plex-Target-Client-Identifier: {}", client.machine_id),
            "Accept: application/xml".to_owned(),
        ];
        self.send_url("GET", url, None, &headers, false)
    }

    /// Create a server playQueue and send `/player/playback/playMedia` to the target client.
    pub fn play_on_client(
        &self,
        client: &CompanionClient,
        rating_key: &str,
        start_ms: u64,
    ) -> Result<(), Error> {
        if !client.confirmed {
            return Err(Error::Network(
                "This player isn't listed by your Plex server, so the sign-in token isn't sent \
                 to it."
                    .into(),
            ));
        }
        let machine_id = if self.machine_id.is_empty() {
            Self::fetch_machine_id(&self.bases[0], &self.token, &self.curl)?
        } else {
            self.machine_id.clone()
        };
        if machine_id.is_empty() {
            return Err(Error::BadResponse(
                "server has no machine identifier".into(),
            ));
        }
        let uri = format!(
            "server://{machine_id}/com.plexapp.plugins.library/library/metadata/{rating_key}"
        );
        let pq_path = format!(
            "/playQueues?type=video&uri={}&continuous=1",
            encode_component(&uri)
        );
        let pq_raw = self.send_server("POST", &pq_path)?;
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct PqWrap {
            media_container: PqContainer,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct PqContainer {
            #[serde(rename = "playQueueID")]
            play_queue_id: u64,
        }
        let pq: PqWrap =
            serde_json::from_slice(&pq_raw).map_err(|e| Error::BadResponse(e.to_string()))?;
        let (base, token) = self.receiver_token()?;
        let url = companion_url(
            client,
            base,
            &machine_id,
            rating_key,
            start_ms,
            pq.media_container.play_queue_id,
            &token,
        );
        self.companion_request(client, &url)?;
        Ok(())
    }

    pub fn send_command(
        &self,
        client: &CompanionClient,
        command: &TransportCommand,
        currently_paused: bool,
    ) -> Result<(), Error> {
        let action = match command {
            TransportCommand::PlayPause if currently_paused => "play".to_owned(),
            TransportCommand::PlayPause | TransportCommand::Pause => "pause".to_owned(),
            TransportCommand::Play => "play".to_owned(),
            TransportCommand::Stop => "stop".to_owned(),
            TransportCommand::Next => "skipNext".to_owned(),
            TransportCommand::Previous => "skipPrevious".to_owned(),
            TransportCommand::SeekTicks(ticks) => format!("seekTo?offset={}", ticks / TICKS_PER_MS),
            TransportCommand::SkipSeconds(delta) => {
                let state = self.poll_client(client)?;
                let ms = (state.position_ticks / TICKS_PER_MS)
                    .saturating_add_signed(i64::from(*delta) * 1000);
                format!("seekTo?offset={ms}")
            }
            TransportCommand::SetVolume(vol) => format!("setParameters?volume={vol}"),
        };
        // A relative seek polls first. Its command id must be newer than the poll's.
        let cmd_id = COMMAND_ID.fetch_add(1, Ordering::Relaxed);
        let sep = if action.contains('?') { '&' } else { '?' };
        let url = format!(
            "http://{}:{}/player/playback/{action}{sep}commandID={cmd_id}&type=video",
            client.host, client.port
        );
        self.companion_request(client, &url)?;
        Ok(())
    }

    pub fn poll_client(&self, client: &CompanionClient) -> Result<RemoteState, Error> {
        let cmd_id = COMMAND_ID.fetch_add(1, Ordering::Relaxed);
        let url = format!(
            "http://{}:{}/player/timeline/poll?wait=0&commandID={cmd_id}",
            client.host, client.port
        );
        let raw = self.companion_request(client, &url)?;
        let text = String::from_utf8_lossy(&raw);
        Ok(remote_state_from_poll(client, &text))
    }
}

fn companion_url(
    client: &CompanionClient,
    base: &str,
    machine: &str,
    key: &str,
    start_ms: u64,
    queue: u64,
    token: &str,
) -> String {
    let (proto, host, port) = parse_base(base);
    let command = COMMAND_ID.fetch_add(1, Ordering::Relaxed);
    format!(
        "http://{}:{}/player/playback/playMedia?key={}&offset={start_ms}&machineIdentifier={}\
&protocol={proto}&address={}&port={port}&type=video&providerIdentifier=com.plexapp.plugins.library\
&containerKey={}&commandID={command}&token={}",
        client.host,
        client.port,
        encode_component(&format!("/library/metadata/{key}")),
        encode_component(machine),
        encode_component(host),
        encode_component(&format!("/playQueues/{queue}?window=100&own=1")),
        encode_component(token),
    )
}

/// The video timeline of a poll reply as a [`RemoteState`]; no video timeline is "stopped".
fn remote_state_from_poll(client: &CompanionClient, text: &str) -> RemoteState {
    let tag = video_timeline(text).unwrap_or("");
    let state_str = xml_attr(tag, "state").unwrap_or("stopped");
    let number = |name: &str| xml_attr(tag, name).and_then(|s| s.parse::<u64>().ok());
    RemoteState {
        target_name: client.target.name.clone(),
        target_id: client.target.id.clone(),
        title: String::new(),
        subtitle: String::new(),
        position_ticks: number("time").unwrap_or(0).saturating_mul(TICKS_PER_MS),
        duration_ticks: number("duration").unwrap_or(0).saturating_mul(TICKS_PER_MS),
        paused: state_str == "paused",
        volume: xml_attr(tag, "volume")
            .and_then(|s| s.parse::<u8>().ok())
            .unwrap_or(100),
        active: state_str != "stopped",
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MetadataRecord {
    title_sort: Option<String>,
    rating_key: String,
    #[serde(default)]
    title: String,
    #[serde(default, rename = "type")]
    media_type: String,
    #[serde(default)]
    grandparent_title: String,
    #[serde(default)]
    grandparent_rating_key: Option<String>,
    #[serde(default, rename = "librarySectionID", deserialize_with = "section_id")]
    library_section_id: Option<String>,
    #[serde(default)]
    parent_index: Option<u32>,
    #[serde(default)]
    index: Option<u32>,
    #[serde(default)]
    year: Option<u32>,
    #[serde(default)]
    duration: Option<u64>,
    #[serde(default)]
    view_offset: Option<u64>,
    #[serde(default)]
    parent_title: String,
    #[serde(default)]
    added_at: Option<i64>,
    #[serde(default)]
    originally_available_at: String,
}

impl MetadataRecord {
    fn into_media_item(self) -> MediaItem {
        let kind = match self.media_type.as_str() {
            "movie" => MediaKind::Movie,
            // Albums and artists open as their children, as shows do.
            "show" | "artist" | "album" => MediaKind::Series,
            "season" => MediaKind::Season,
            "episode" => MediaKind::Episode,
            _ => MediaKind::Other,
        };
        let subtitle = match kind {
            MediaKind::Episode => {
                let s = self.parent_index.unwrap_or(0);
                let e = self.index.unwrap_or(0);
                if !self.grandparent_title.is_empty() && e > 0 {
                    format!("{} · S{s:02}E{e:02}", self.grandparent_title)
                } else {
                    self.grandparent_title
                }
            }
            MediaKind::Movie => self.year.map(|y| y.to_string()).unwrap_or_default(),
            MediaKind::Series if self.media_type == "album" => self.parent_title,
            _ => String::new(),
        };
        MediaItem {
            sort_initial: self
                .title_sort
                .filter(|s| !s.trim().is_empty())
                .map(|s| reborn_core::sort::sort_initial(&reborn_core::sort::fold(&s))),
            id: self.rating_key,
            title: self.title,
            subtitle,
            kind: Some(kind),
            resume_ticks: self.view_offset.unwrap_or(0).saturating_mul(TICKS_PER_MS),
            duration_ticks: self.duration.unwrap_or(0).saturating_mul(TICKS_PER_MS),
            series_id: None,
        }
    }
}

/// Discover Plex Companion players on the LAN via UDP GDM (`32412`).
pub fn discover_gdm() -> Vec<CompanionClient> {
    let Ok(sock) = UdpSocket::bind("0.0.0.0:0") else {
        return Vec::new();
    };
    let _ = sock.set_broadcast(true);
    let _ = sock.set_read_timeout(Some(Duration::from_millis(600)));
    let probe = b"M-SEARCH * HTTP/1.1\r\n\r\n";
    let _ = sock.send_to(probe, GDM_ADDR);
    let _ = sock.send_to(probe, GDM_MCAST);

    let mut clients = Vec::new();
    let mut buf = [0u8; 2048];
    while let Ok((n, src)) = sock.recv_from(&mut buf) {
        let text = String::from_utf8_lossy(&buf[..n]);
        if let Some(c) = parse_gdm_reply(&text, &src.ip().to_string()) {
            if !clients
                .iter()
                .any(|existing: &CompanionClient| existing.machine_id == c.machine_id)
            {
                clients.push(c);
            }
        }
    }
    clients
}

fn parse_gdm_reply(text: &str, ip: &str) -> Option<CompanionClient> {
    let mut name = None;
    let mut port = None;
    let mut resource_id = None;
    let mut product = String::new();
    for line in text.lines() {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let v = v.trim();
        match k.trim().to_ascii_lowercase().as_str() {
            "name" => name = Some(v.to_owned()),
            "port" => port = v.parse::<u16>().ok(),
            "resource-identifier" => resource_id = Some(v.to_owned()),
            "product" => product = v.to_owned(),
            _ => {}
        }
    }
    let name = name?;
    let port = port?;
    let machine_id = resource_id.unwrap_or_else(|| format!("{ip}:{port}"));
    Some(CompanionClient {
        target: CastTarget {
            id: machine_id.clone(),
            name,
            client: if product.is_empty() {
                "Plex Companion".into()
            } else {
                product
            },
            kind: CastTargetKind::PlexClient,
            supports_volume: true,
        },
        host: ip.to_owned(),
        port,
        machine_id,
        confirmed: false,
    })
}

/// The clients in the server's `/clients` reply, all confirmed.
fn parse_server_clients(raw: &[u8]) -> Vec<CompanionClient> {
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct ClientsWrap {
        media_container: ClientsContainer,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct ClientsContainer {
        #[serde(default)]
        server: Vec<ServerClientRecord>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct ServerClientRecord {
        #[serde(default)]
        name: String,
        #[serde(default)]
        host: String,
        #[serde(default)]
        port: u16,
        #[serde(default)]
        machine_identifier: String,
        #[serde(default)]
        product: String,
    }
    let Ok(parsed) = serde_json::from_slice::<ClientsWrap>(raw) else {
        return Vec::new();
    };
    let mut out: Vec<CompanionClient> = Vec::new();
    for c in parsed.media_container.server {
        if c.host.is_empty()
            || c.port == 0
            || c.machine_identifier.is_empty()
            || out.iter().any(|e| e.machine_id == c.machine_identifier)
        {
            continue;
        }
        out.push(CompanionClient {
            target: CastTarget {
                id: c.machine_identifier.clone(),
                name: c.name,
                client: if c.product.is_empty() {
                    "Plex Companion".into()
                } else {
                    c.product
                },
                kind: CastTargetKind::PlexClient,
                supports_volume: true,
            },
            host: c.host,
            port: c.port,
            machine_id: c.machine_identifier,
            confirmed: true,
        });
    }
    out
}

/// Add GDM-only clients (unconfirmed) after the server's; a GDM reply for a machine the
/// server already lists is dropped.
fn merge_gdm(out: &mut Vec<CompanionClient>, gdm: Vec<CompanionClient>) {
    for c in gdm {
        if !out.iter().any(|e| e.machine_id == c.machine_id) {
            out.push(c);
        }
    }
}

fn map_error(e: subsonic::Error) -> Error {
    match e {
        subsonic::Error::TooLarge => Error::BadResponse("reply too large".into()),
        subsonic::Error::Io(s) | subsonic::Error::Tool(s) => Error::Io(s),
        other => Error::Network(other.to_string()),
    }
}

/// The `<Timeline type="video">` start tag of a poll reply: a player also reports music and
/// photo timelines, which must not set the video state.
fn video_timeline(xml: &str) -> Option<&str> {
    let mut rest = xml;
    while let Some(at) = rest.find("<Timeline") {
        let tag_start = &rest[at..];
        let end = tag_start.find('>').unwrap_or(tag_start.len());
        let tag = &tag_start[..end];
        if xml_attr(tag, "type") == Some("video") {
            return Some(tag);
        }
        rest = &tag_start[end..];
    }
    None
}

fn parse_base(base: &str) -> (&str, &str, &str) {
    let (proto, rest) = base.split_once("://").unwrap_or(("http", base));
    let host_port = rest.split('/').next().unwrap_or(rest);
    match host_port.rsplit_once(':') {
        Some((h, p)) => (proto, h, p),
        None => (
            proto,
            host_port,
            if proto == "https" { "443" } else { "80" },
        ),
    }
}

fn xml_attr<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
    let needle = format!(" {name}=\"");
    let start = xml.find(&needle)? + needle.len();
    let end = xml[start..].find('"')?;
    Some(&xml[start..start + end])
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

/// Sign in manually with a server URL and X-Plex-Token, verifying the server root and saving
/// `state/plex.json`.
pub fn sign_in_manual(
    state: &Path,
    url: &str,
    token: &str,
    curl: &str,
) -> Result<Credentials, Error> {
    let url = trim_slash(url);
    let token = token.trim();
    if url.is_empty() || token.is_empty() {
        return Err(Error::SignInRequired);
    }
    let machine_id = Client::fetch_machine_id_with(&url, token, &Endpoints::default(), curl)?;
    let creds = Credentials {
        url,
        alt_url: None,
        token: token.to_owned(),
        machine_id,
        account_token: String::new(),
        user_token: String::new(),
        connections: Vec::new(),
        selected_servers: Vec::new(),
        server_name: String::new(),
        user_uuid: String::new(),
        user_title: String::new(),
        net: Endpoints::default(),
    };
    save_credentials(state, &creds)?;
    Ok(creds)
}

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
    let (url, alt_url) = net.legacy_pair();
    let machine_id = Client::fetch_machine_id_with(&url, &spec.token, &net, curl)?;
    let creds = Credentials {
        url,
        alt_url,
        net: net.for_state(),
        token: spec.token,
        machine_id,
        ..Credentials::default()
    };
    Ok(creds)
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

/// An id from a server other than the signed-in one carries that server: `@<machine>/<id>`.
pub fn scoped_id(machine: &str, id: &str) -> String {
    format!("@{machine}/{id}")
}

/// The server an id names (`None`: the signed-in one) and the server's own id.
pub fn split_scoped(id: &str) -> (Option<&str>, &str) {
    match id.strip_prefix('@').and_then(|rest| rest.split_once('/')) {
        Some((machine, bare)) if !machine.is_empty() => (Some(machine), bare),
        _ => (None, id),
    }
}

/// `/library/sections/{id}/all` for one page, leaving out the tags, media and long
/// text a list row never shows (Plex ignores parameters it does not know).
fn library_page_path(section_id: &str, start: usize, size: usize) -> String {
    format!(
        "/library/sections/{}/all?X-Plex-Container-Start={start}\
&X-Plex-Container-Size={size}&sort=titleSort%3Aasc&excludeElements={LIST_EXCLUDED_ELEMENTS}\
&excludeFields=summary,tagline",
        encode_component(section_id)
    )
}

/// The elements of a library listing that list rows never read.
const LIST_EXCLUDED_ELEMENTS: &str =
    "Media,Genre,Country,Director,Writer,Role,Producer,Collection,Label,Guid,Image,Field";

fn trim_slash(s: &str) -> String {
    s.trim().trim_end_matches('/').to_owned()
}

/// A fresh 16-hex-digit id so each cast is its own transcode session.
fn new_session_id() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let mixed = nanos ^ n.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ u64::from(std::process::id());
    format!("{mixed:016x}")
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

/// `/hubs/search`, narrowed to one library section when given.
fn search_path(query: &str, section: Option<&str>) -> String {
    let section = section.map_or_else(String::new, |id| {
        format!("&sectionId={}", encode_component(id))
    });
    format!(
        "/hubs/search?query={}&limit=20{section}",
        encode_component(query)
    )
}

fn parse_hubs(raw: &[u8], section: Option<&str>) -> Result<Vec<MediaItem>, Error> {
    // Plex treats sectionId as a ranking hint. Enforce the library boundary here.
    Ok(hub_records(raw, false)?
        .into_iter()
        .filter(|item| section.is_none_or(|id| item.library_section_id.as_deref() == Some(id)))
        .map(MetadataRecord::into_media_item)
        .collect())
}

/// Keep one episode per show across Continue Watching and On Deck, preferring a resume point.
fn continue_items(raw: &[u8]) -> Result<Vec<MediaItem>, Error> {
    let mut seen = std::collections::HashMap::new();
    let mut items: Vec<MediaItem> = Vec::new();
    for record in hub_records(raw, true)? {
        let key = match record.media_type.as_str() {
            "movie" => (false, record.rating_key.clone()),
            "episode" => match &record.grandparent_rating_key {
                Some(show) if !show.is_empty() => (true, show.clone()),
                _ => (false, record.rating_key.clone()),
            },
            _ => continue,
        };
        let item = record.into_media_item();
        let index = *seen.entry(key).or_insert(items.len());
        if index == items.len() {
            items.push(item);
        } else if items[index].resume_ticks == 0 && item.resume_ticks > 0 {
            items[index] = item;
        }
    }
    Ok(items)
}

fn section_id<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Ok(match serde_json::Value::deserialize(d)? {
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::String(s) => Some(s),
        _ => None,
    })
}

fn hub_records(raw: &[u8], continuing: bool) -> Result<Vec<MetadataRecord>, Error> {
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct HubsWrap {
        media_container: HubsContainer,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct HubsContainer {
        #[serde(default)]
        hub: Vec<HubRecord>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct HubRecord {
        #[serde(default, rename = "hubIdentifier")]
        id: String,
        #[serde(default, rename = "librarySectionID", deserialize_with = "section_id")]
        section: Option<String>,
        #[serde(default)]
        metadata: Vec<MetadataRecord>,
    }
    let parsed: HubsWrap =
        serde_json::from_slice(raw).map_err(|e| Error::BadResponse(e.to_string()))?;
    Ok(parsed
        .media_container
        .hub
        .into_iter()
        .filter(|h| !continuing || matches!(h.id.as_str(), "" | "home.continue" | "home.ondeck"))
        .flat_map(|h| {
            h.metadata.into_iter().map(move |mut item| {
                if item.library_section_id.is_none() {
                    item.library_section_id.clone_from(&h.section);
                }
                item
            })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::curl_exchange::test_support::{fake_curl, sandbox};

    #[test]
    fn server_discovery_stays_with_the_active_home_profile() {
        let mut creds = Credentials {
            account_token: "owner".into(),
            token: "server".into(),
            ..Default::default()
        };
        assert_eq!(creds.resources_token(), "owner");
        creds.user_uuid = "child".into();
        assert_eq!(creds.resources_token(), "server");
        creds.user_token = "profile".into();
        assert_eq!(creds.resources_token(), "profile");
        assert_eq!(creds.account_token(), "owner");
        assert!(!format!("{creds:?}").contains("profile"));
    }

    #[test]
    fn cast_urls_carry_chromecast_identity() {
        let client = Client {
            bases: vec!["http://pms:32400".into()],
            net: Net::fixed("http://pms:32400"),
            token: "tok en".into(),
            machine_id: String::new(),
            curl: String::new(),
            reach: Reach::Unknown,
        };
        let (url, ctype, _) = client.cast_urls("42");
        assert_eq!(ctype, "application/x-mpegURL");
        for part in [
            "path=%2Flibrary%2Fmetadata%2F42",
            "X-Plex-Platform=Chromecast",
            "X-Plex-Client-Profile-Extra=add-transcode-target",
            "X-Plex-Device=Chromecast",
            "X-Plex-Product=Plex%20Cast",
            "X-Plex-Client-Identifier=y2reborn-plex-companion",
            "X-Plex-Token=tok%20en",
            "&session=",
            "X-Plex-Session-Identifier=",
            "X-Plex-Version=",
        ] {
            assert!(url.contains(part), "{part} missing in {url}");
        }
        let (other, _, _) = client.cast_urls("42");
        assert_ne!(url, other, "each cast gets its own session");
    }

    #[test]
    fn search_path_scopes_to_a_section() {
        assert_eq!(
            search_path("blade run", None),
            "/hubs/search?query=blade%20run&limit=20"
        );
        assert_eq!(
            search_path("x", Some("3")),
            "/hubs/search?query=x&limit=20&sectionId=3"
        );
    }

    #[test]
    fn continue_watching_prefers_the_in_progress_episode_and_ignores_unrelated_hubs() {
        let raw = br#"{"MediaContainer":{"Hub":[
            {"hubIdentifier":"home.ondeck","Metadata":[{"ratingKey":"3","grandparentRatingKey":"9","type":"episode"}]},
            {"hubIdentifier":"home.continue","Metadata":[{"ratingKey":"2","grandparentRatingKey":"9","type":"episode","viewOffset":123}]},
            {"hubIdentifier":"home.recent","Metadata":[{"ratingKey":"7","type":"movie"}]}
        ]}}"#;
        let items = continue_items(raw).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, "2");
        assert_eq!(items[0].resume_ticks, 123 * TICKS_PER_MS);
    }

    #[test]
    fn scoped_search_checks_section_ids_on_items_and_hubs() {
        let raw = br#"{"MediaContainer":{"Hub":[{"librarySectionID":3,"Metadata":[
            {"ratingKey":"1"}, {"ratingKey":"2","librarySectionID":"5"}
        ]}]}}"#;
        assert_eq!(parse_hubs(raw, Some("3")).unwrap()[0].id, "1");
        assert_eq!(parse_hubs(raw, Some("5")).unwrap()[0].id, "2");
        assert!(parse_hubs(raw, Some("7")).unwrap().is_empty());
    }

    #[test]
    fn parses_search_hubs() {
        let json = br#"{"MediaContainer":{"Hub":[
            {"type":"movie","Metadata":[
                {"ratingKey":"10","title":"Alien","type":"movie","year":1979}]},
            {"type":"album","Metadata":[
                {"ratingKey":"20","title":"Kid A","type":"album"}]},
            {"type":"actor"}
        ]}}"#;
        let items = parse_hubs(json, None).expect("hubs");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].id, "10");
        assert_eq!(items[0].subtitle, "1979");
        assert_eq!(items[0].kind, Some(MediaKind::Movie));
        assert_eq!(items[1].kind, Some(MediaKind::Series));
        assert!(parse_hubs(b"{}", None).is_err());
    }

    #[test]
    fn parses_gdm_reply_as_plex_companion() {
        let reply = "HTTP/1.0 200 OK\r\nName: Living Room\r\nPort: 32500\r\n\
Resource-Identifier: tv-1\r\nProduct: Plex HTPC\r\n";
        let c = parse_gdm_reply(reply, "10.10.10.50").expect("gdm");
        assert_eq!(c.target.name, "Living Room");
        assert_eq!(c.target.kind, CastTargetKind::PlexClient);
        assert_eq!(c.port, 32500);
    }

    fn companion(confirmed: bool) -> CompanionClient {
        CompanionClient {
            target: CastTarget {
                id: "m1".into(),
                name: "TV".into(),
                client: "Plex".into(),
                kind: CastTargetKind::PlexClient,
                supports_volume: true,
            },
            host: "10.0.0.9".into(),
            port: 32500,
            machine_id: "m1".into(),
            confirmed,
        }
    }

    #[test]
    fn companion_load_uses_a_queue_container_and_delegated_token() {
        let url = companion_url(
            &companion(true),
            "https://pms:32400",
            "m",
            "42",
            123,
            8,
            "short token",
        );
        assert!(url.contains("containerKey=%2FplayQueues%2F8%3Fwindow%3D100%26own%3D1"));
        assert!(url.contains(
            "&offset=123&machineIdentifier=m&protocol=https&address=pms&port=32400&type=video"
        ));
        assert!(url.ends_with("&token=short%20token"));
        assert!(!url.contains("X-Plex-Token"));
    }

    #[test]
    fn poll_reads_the_video_timeline_only() {
        let xml = r#"<MediaContainer commandID="3">
<Timeline type="music" state="playing" time="1000" duration="2000" volume="10"/>
<Timeline type="photo" state="stopped" time="5" duration="6" volume="20"/>
<Timeline type="video" state="paused" time="125000" duration="3600000" volume="80"/>
</MediaContainer>"#;
        let state = remote_state_from_poll(&companion(true), xml);
        assert!(state.paused);
        assert!(state.active);
        assert_eq!(state.position_ticks, 125_000 * TICKS_PER_MS);
        assert_eq!(state.duration_ticks, 3_600_000 * TICKS_PER_MS);
        assert_eq!(state.volume, 80);
    }

    #[test]
    fn poll_without_a_video_timeline_is_stopped() {
        let xml =
            r#"<MediaContainer><Timeline type="music" state="playing" time="1"/></MediaContainer>"#;
        let state = remote_state_from_poll(&companion(true), xml);
        assert!(!state.active);
        assert_eq!(state.position_ticks, 0);
    }

    #[test]
    fn huge_poll_time_saturates() {
        let xml = format!(
            r#"<Timeline type="video" state="playing" time="{}"/>"#,
            u64::MAX
        );
        let state = remote_state_from_poll(&companion(true), &xml);
        assert_eq!(state.position_ticks, u64::MAX);
    }

    #[test]
    fn only_server_listed_clients_are_confirmed() {
        let raw = br#"{"MediaContainer":{"Server":[
            {"name":"Den","host":"10.0.0.5","port":32500,
             "machineIdentifier":"abc","product":"Plex"}]}}"#;
        let mut out = parse_server_clients(raw);
        assert_eq!(out.len(), 1);
        assert!(out[0].confirmed);
        let spoof = parse_gdm_reply(
            "Name: Evil\r\nPort: 1\r\nResource-Identifier: abc\r\n",
            "10.0.0.66",
        )
        .expect("gdm");
        let other = parse_gdm_reply(
            "Name: Lan\r\nPort: 2\r\nResource-Identifier: zzz\r\n",
            "10.0.0.67",
        )
        .expect("gdm");
        merge_gdm(&mut out, vec![spoof, other]);
        assert_eq!(out.len(), 2);
        assert_eq!(
            out[0].host, "10.0.0.5",
            "GDM never overrides the server entry"
        );
        assert!(out[0].confirmed);
        assert!(!out[1].confirmed);
    }

    #[test]
    fn relative_seek_uses_a_newer_command_id_than_its_poll() {
        let dir = sandbox("plex-seek");
        let log = dir.join("requests");
        let script = format!(
            r#"cat >> '{}'
printf '<Timeline type="video" state="playing" time="8000"/>\n200'"#,
            log.display()
        );
        let client = Client {
            bases: vec!["http://pms:32400".into()],
            net: Net::fixed("http://pms:32400"),
            token: "never-sent".into(),
            machine_id: "srv".into(),
            curl: fake_curl(&dir, &script),
            reach: Reach::Unknown,
        };
        let target = companion(true);
        client
            .send_command(&target, &TransportCommand::SkipSeconds(-3), false)
            .unwrap();
        let requests = fs::read_to_string(log).unwrap();
        assert!(requests.contains("/seekTo?offset=5000&"));
        assert!(requests.contains(&format!(
            "X-Plex-Target-Client-Identifier: {}",
            target.machine_id
        )));
        assert!(!requests.contains("never-sent"));
        let ids: Vec<u64> = requests
            .split("commandID=")
            .skip(1)
            .map(|s| {
                s.split(|c: char| !c.is_ascii_digit())
                    .next()
                    .unwrap()
                    .parse()
                    .unwrap()
            })
            .collect();
        assert_eq!(ids.len(), 2);
        assert!(ids[1] > ids[0]);
    }

    #[test]
    fn manual_sign_in_rejects_a_public_identity_with_an_invalid_token() {
        let dir = sandbox("plex-public-identity");
        let curl = fake_curl(
            &dir,
            r#"case "$(cat)" in
            */identity*) printf '{"MediaContainer":{"machineIdentifier":"abc"}}\n200' ;;
            *) printf '\n401' ;;
        esac"#,
        );
        assert!(matches!(
            sign_in_manual(&dir, "http://example", "invalid", &curl),
            Err(Error::SignInRequired)
        ));
        assert!(!dir.join(STATE_FILE).exists());
    }

    #[test]
    fn unconfirmed_client_never_gets_the_token() {
        let dir = sandbox("plex-unconf");
        let log = dir.join("ran");
        let script = fake_curl(&dir, &format!("cat > '{}'\nprintf '\\n200'", log.display()));
        let client = Client {
            bases: vec!["http://pms:32400".into()],
            net: Net::fixed("http://pms:32400"),
            token: "SECRET".into(),
            machine_id: "srv".into(),
            curl: script,
            reach: Reach::Unknown,
        };
        let err = client.play_on_client(&companion(false), "42", 0);
        assert!(matches!(err, Err(Error::Network(_))), "{err:?}");
        assert!(
            !log.exists(),
            "no request may be made for an unconfirmed client"
        );
        client
            .send_command(&companion(false), &TransportCommand::Pause, false)
            .expect("pause");
        let sent = fs::read_to_string(&log).expect("config");
        assert!(!sent.contains("SECRET"), "{sent}");
        assert!(!sent.contains("X-Plex-Token"), "{sent}");
    }

    #[test]
    fn library_page_asks_for_one_slim_page() {
        let path = library_page_path("1", 200, 100);
        assert!(path.starts_with("/library/sections/1/all?X-Plex-Container-Start=200&"));
        assert!(path.contains("X-Plex-Container-Size=100"));
        assert!(path.contains("excludeElements=Media,Genre"));
        assert!(path.contains("excludeFields=summary"));
    }

    #[test]
    fn library_page_reads_one_page_and_the_total() {
        let dir = sandbox("plex-one-page");
        let body = concat!(
            r#"{"MediaContainer":{"totalSize":4321,"Metadata":"#,
            r#"[{"ratingKey":"7","title":"A","type":"movie","year":1999}]}}"#
        );
        let script = fake_curl(&dir, &format!("cat >/dev/null; printf '%s\\n200' '{body}'"));
        let client = Client {
            bases: vec!["http://pms:32400".into()],
            net: Net::fixed("http://pms:32400"),
            token: "t".into(),
            machine_id: String::new(),
            curl: script,
            reach: Reach::Unknown,
        };
        let (items, total) = client.library_page("1", 0, 100).expect("page");
        assert_eq!(total, Some(4321));
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].subtitle, "1999");
    }

    #[test]
    fn library_items_page_until_the_total() {
        let dir = sandbox("plex-pages");
        let page = |from: usize, count: usize| {
            let items: Vec<String> = (from..from + count)
                .map(|n| format!(r#"{{"ratingKey":"{n}","title":"T{n}","type":"movie"}}"#))
                .collect();
            format!(
                r#"{{"MediaContainer":{{"totalSize":250,"Metadata":[{}]}}}}"#,
                items.join(",")
            )
        };
        for (start, count) in [(0, 100), (100, 100), (200, 50)] {
            fs::write(dir.join(format!("p{start}")), page(start, count)).expect("page");
        }
        let script = fake_curl(
            &dir,
            &format!(
                "start=$(sed -n 's/.*Container-Start=\\([0-9]*\\).*/\\1/p')\n\
                 cat '{}/p'\"$start\"; printf '\\n200'",
                dir.display()
            ),
        );
        let client = Client {
            bases: vec!["http://pms:32400".into()],
            net: Net::fixed("http://pms:32400"),
            token: "t".into(),
            machine_id: String::new(),
            curl: script,
            reach: Reach::Unknown,
        };
        let items = client.library_items("1").expect("items");
        assert_eq!(items.len(), 250);
        assert_eq!(items[249].id, "249");
    }

    #[test]
    fn parses_timeline_poll_xml() {
        let xml = r#"<MediaContainer><Timeline type="video" state="playing"
            time="125000" duration="3600000" volume="80"/></MediaContainer>"#;
        assert_eq!(xml_attr(xml, "state"), Some("playing"));
        assert_eq!(xml_attr(xml, "time"), Some("125000"));
        assert_eq!(xml_attr(xml, "volume"), Some("80"));
    }
}
