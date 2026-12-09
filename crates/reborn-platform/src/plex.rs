//! Plex HTTP client, LAN GDM discovery (UDP 32412), Plex/Plezy Companion remote,
//! and `Plex.json` account import.

use crate::subsonic;
use reborn_core::video_cast::{
    CastTarget, CastTargetKind, MediaItem, MediaKind, RemoteState, TransportCommand,
};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Read;
use std::net::UdpSocket;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

pub const IMPORT_FILE: &str = "Plex.json";
pub const STATE_FILE: &str = "state/plex.json";
const TIMEOUT_SECONDS: u32 = 15;
const GDM_ADDR: &str = "255.255.255.255:32412";
const GDM_MCAST: &str = "239.0.0.250:32412";
const CLIENT_ID: &str = "y2reborn-plex-companion";
const TICKS_PER_MS: u64 = 10_000;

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

/// Persisted Plex credentials (`state/plex.json`, mode 0600).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Credentials {
    pub url: String,
    #[serde(default)]
    pub alt_url: Option<String>,
    pub token: String,
    #[serde(default)]
    pub machine_id: String,
}

/// Format accepted in `Plex.json` on Internal Storage / SD card.
#[derive(Deserialize)]
struct ImportSpec {
    url: String,
    #[serde(default)]
    alt_url: Option<String>,
    token: String,
}

/// A discovered Plex Companion / Plezy Companion target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompanionClient {
    pub target: CastTarget,
    pub host: String,
    pub port: u16,
    pub machine_id: String,
}

#[derive(Clone)]
pub struct Client {
    bases: Vec<String>,
    token: String,
    machine_id: String,
    curl: String,
}

impl Client {
    pub fn from_credentials(creds: &Credentials) -> Result<Self, Error> {
        let mut bases = vec![trim_slash(&creds.url)];
        if let Some(alt) = &creds.alt_url {
            let trimmed = trim_slash(alt);
            if !trimmed.is_empty() && !bases.contains(&trimmed) {
                bases.push(trimmed);
            }
        }
        if bases[0].is_empty() || creds.token.is_empty() {
            return Err(Error::SignInRequired);
        }
        Ok(Self {
            bases,
            token: creds.token.clone(),
            machine_id: creds.machine_id.clone(),
            curl: "curl".to_owned(),
        })
    }

    pub fn with_curl(mut self, curl: &str) -> Self {
        self.curl = curl.to_owned();
        self
    }

    pub fn fetch_machine_id(url: &str, token: &str, curl: &str) -> Result<String, Error> {
        let tmp = Client {
            bases: vec![trim_slash(url)],
            token: token.to_owned(),
            machine_id: String::new(),
            curl: curl.to_owned(),
        };
        let raw = tmp.send_server("GET", "/identity")?;
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct IdentityWrap {
            media_container: IdentityContainer,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct IdentityContainer {
            #[serde(default)]
            machine_identifier: String,
        }
        let parsed: IdentityWrap =
            serde_json::from_slice(&raw).map_err(|e| Error::BadResponse(e.to_string()))?;
        Ok(parsed.media_container.machine_identifier)
    }

    fn send_server(&self, method: &str, path: &str) -> Result<Vec<u8>, Error> {
        let mut last_err = Error::Network("no server URL".into());
        for base in &self.bases {
            let url = format!("{base}{path}");
            match self.send_url(method, &url) {
                Ok(bytes) => return Ok(bytes),
                Err(e @ Error::SignInRequired) | Err(e @ Error::Http(_)) => return Err(e),
                Err(e) => last_err = e,
            }
        }
        Err(last_err)
    }

    fn send_url(&self, method: &str, url: &str) -> Result<Vec<u8>, Error> {
        let mut config = subsonic::config_line("url", url);
        config.push_str(&subsonic::config_line(
            "header",
            &format!("X-Plex-Token: {}", self.token),
        ));
        config.push_str(&subsonic::config_line("header", "Accept: application/json"));
        config.push_str(&subsonic::config_line(
            "header",
            &format!("X-Plex-Client-Identifier: {CLIENT_ID}"),
        ));
        let mut cmd = subsonic::curl_command_no_redirects(&self.curl);
        cmd.args(["-X", method])
            .args(["--max-time", &TIMEOUT_SECONDS.to_string()])
            .args(["--write-out", "\n%{http_code}"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child =
            subsonic::spawn_with_config(&mut cmd, &config).map_err(|e| Error::Io(e.to_string()))?;
        let mut out = Vec::new();
        if let Some(stdout) = child.stdout.take() {
            let _ = stdout
                .take(subsonic::JSON_MAX_BYTES as u64 + 16)
                .read_to_end(&mut out);
        }
        let stderr = subsonic::read_stderr(&mut child);
        let status = child.wait().map_err(|e| Error::Io(e.to_string()))?;
        if !status.success() {
            return Err(Error::Network(
                subsonic::curl_error(status.code(), &stderr).to_string(),
            ));
        }
        let split = out.iter().rposition(|b| *b == b'\n');
        let (raw_body, code) = split.map_or((&out[..], &[][..]), |at| (&out[..at], &out[at + 1..]));
        let http = String::from_utf8_lossy(code)
            .trim()
            .parse::<u16>()
            .unwrap_or(0);
        if http == 401 {
            return Err(Error::SignInRequired);
        }
        if !(200..300).contains(&http) {
            return Err(Error::Http(http));
        }
        Ok(raw_body.to_vec())
    }

    pub fn continue_watching(&self) -> Result<Vec<MediaItem>, Error> {
        let raw = self.send_server("GET", "/hubs/continueWatching")?;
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
            #[serde(default)]
            metadata: Vec<MetadataRecord>,
        }
        let parsed: HubsWrap =
            serde_json::from_slice(&raw).map_err(|e| Error::BadResponse(e.to_string()))?;
        Ok(parsed
            .media_container
            .hub
            .into_iter()
            .flat_map(|h| h.metadata)
            .map(MetadataRecord::into_media_item)
            .collect())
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
            .filter(|d| matches!(d.lib_type.as_str(), "movie" | "show"))
            .map(|d| MediaItem {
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
        let path = format!(
            "/library/sections/{}/all?X-Plex-Container-Start=0&X-Plex-Container-Size=100",
            encode_component(section_id)
        );
        self.fetch_metadata(&path)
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
        let path = format!("/hubs/search?query={}&limit=20", encode_component(query));
        let raw = self.send_server("GET", &path)?;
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
            #[serde(default)]
            metadata: Vec<MetadataRecord>,
        }
        let parsed: HubsWrap =
            serde_json::from_slice(&raw).map_err(|e| Error::BadResponse(e.to_string()))?;
        Ok(parsed
            .media_container
            .hub
            .into_iter()
            .flat_map(|h| h.metadata)
            .map(MetadataRecord::into_media_item)
            .collect())
    }

    fn fetch_metadata(&self, path: &str) -> Result<Vec<MediaItem>, Error> {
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
        }
        let parsed: MetaWrap =
            serde_json::from_slice(&raw).map_err(|e| Error::BadResponse(e.to_string()))?;
        Ok(parsed
            .media_container
            .metadata
            .into_iter()
            .map(MetadataRecord::into_media_item)
            .collect())
    }

    /// Direct/HLS stream URL and thumbnail URL for external receivers (Chromecast / AirPlay).
    pub fn cast_urls(&self, rating_key: &str) -> (String, String, String) {
        let base = &self.bases[0];
        let key = encode_component(rating_key);
        let tok = encode_component(&self.token);
        let id = encode_component(CLIENT_ID);
        let session = new_session_id();
        let stream = format!(
            "{base}/video/:/transcode/universal/start.m3u8?path=%2Flibrary%2Fmetadata%2F{key}\
&mediaIndex=0&partIndex=0&protocol=hls&fastSeek=1&directPlay=1&directStream=1&location=lan\
&session={session}&X-Plex-Session-Identifier={session}&X-Plex-Client-Identifier={id}\
&X-Plex-Platform=Chromecast&X-Plex-Device=Chromecast&X-Plex-Product=Plex%20Cast\
&X-Plex-Version={version}&X-Plex-Token={tok}",
            version = env!("CARGO_PKG_VERSION"),
        );
        let thumb = format!(
            "{base}/photo/:/transcode?width=480&height=720&url=%2Flibrary%2Fmetadata%2F{key}%2Fthumb&X-Plex-Token={tok}"
        );
        (stream, "application/x-mpegURL".to_owned(), thumb)
    }

    /// Report playback progress back to Plex (`/:/timeline`) so watch state stays in sync when
    /// casting to Chromecast or AirPlay.
    pub fn report_progress(
        &self,
        rating_key: &str,
        time_ms: u64,
        duration_ms: u64,
        paused: bool,
    ) -> Result<(), Error> {
        let state = if paused { "paused" } else { "playing" };
        let path = format!(
            "/:/timeline?ratingKey={}&key={}&state={state}&time={time_ms}&duration={duration_ms}",
            encode_component(rating_key),
            encode_component(&format!("/library/metadata/{rating_key}")),
        );
        self.send_server("GET", &path)?;
        Ok(())
    }

    /// Discover Plex Companion & Plezy Companion players from both the server `/clients`
    /// endpoint and LAN GDM UDP broadcast (`32412`).
    pub fn discover_clients(&self) -> Result<Vec<CompanionClient>, Error> {
        let mut out = discover_gdm();
        if let Ok(raw) = self.send_server("GET", "/clients") {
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
            if let Ok(parsed) = serde_json::from_slice::<ClientsWrap>(&raw) {
                for c in parsed.media_container.server {
                    if c.host.is_empty() || c.port == 0 {
                        continue;
                    }
                    if out.iter().any(|e| e.machine_id == c.machine_identifier) {
                        continue;
                    }
                    let is_plezy = c.product.to_ascii_lowercase().contains("plezy")
                        || c.name.to_ascii_lowercase().contains("plezy");
                    out.push(CompanionClient {
                        target: CastTarget {
                            id: c.machine_identifier.clone(),
                            name: c.name,
                            client: if c.product.is_empty() {
                                "Plex Companion".into()
                            } else {
                                c.product
                            },
                            kind: if is_plezy {
                                CastTargetKind::Plezy
                            } else {
                                CastTargetKind::PlexClient
                            },
                            supports_volume: true,
                        },
                        host: c.host,
                        port: c.port,
                        machine_id: c.machine_identifier,
                    });
                }
            }
        }
        Ok(out)
    }

    /// Create a server playQueue and send `/player/playback/playMedia` to the target client.
    pub fn play_on_client(
        &self,
        client: &CompanionClient,
        rating_key: &str,
        start_ms: u64,
    ) -> Result<(), Error> {
        let machine_id = if self.machine_id.is_empty() {
            Self::fetch_machine_id(&self.bases[0], &self.token, &self.curl).unwrap_or_default()
        } else {
            self.machine_id.clone()
        };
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
            #[serde(default, rename = "playQueueID")]
            play_queue_id: u64,
        }
        let pq: PqWrap =
            serde_json::from_slice(&pq_raw).map_err(|e| Error::BadResponse(e.to_string()))?;
        let (srv_proto, srv_host, srv_port) = parse_base(&self.bases[0]);
        let cmd_id = COMMAND_ID.fetch_add(1, Ordering::Relaxed);
        let url = format!(
            "http://{}:{}/player/playback/playMedia?key={}&offset={start_ms}&machineIdentifier={}&protocol={srv_proto}&address={srv_host}&port={srv_port}&playQueueID={}&commandID={cmd_id}&X-Plex-Token={}",
            client.host,
            client.port,
            encode_component(&format!("/library/metadata/{rating_key}")),
            encode_component(&machine_id),
            pq.media_container.play_queue_id,
            encode_component(&self.token),
        );
        self.send_url("GET", &url)?;
        Ok(())
    }

    pub fn send_command(
        &self,
        client: &CompanionClient,
        command: &TransportCommand,
        currently_paused: bool,
    ) -> Result<(), Error> {
        let cmd_id = COMMAND_ID.fetch_add(1, Ordering::Relaxed);
        let base = format!("http://{}:{}", client.host, client.port);
        let url = match command {
            TransportCommand::PlayPause => {
                let verb = if currently_paused { "play" } else { "pause" };
                format!("{base}/player/playback/{verb}?commandID={cmd_id}")
            }
            TransportCommand::Play => format!("{base}/player/playback/play?commandID={cmd_id}"),
            TransportCommand::Pause => format!("{base}/player/playback/pause?commandID={cmd_id}"),
            TransportCommand::Stop => format!("{base}/player/playback/stop?commandID={cmd_id}"),
            TransportCommand::Next => format!("{base}/player/playback/skipNext?commandID={cmd_id}"),
            TransportCommand::Previous => {
                format!("{base}/player/playback/skipPrevious?commandID={cmd_id}")
            }
            TransportCommand::SeekTicks(ticks) => {
                let ms = ticks / TICKS_PER_MS;
                format!("{base}/player/playback/seekTo?offset={ms}&commandID={cmd_id}")
            }
            TransportCommand::SkipSeconds(delta) => {
                let state = self.poll_client(client)?;
                let cur_ms = i64::try_from(state.position_ticks / TICKS_PER_MS).unwrap_or(0);
                let next_ms = (cur_ms + i64::from(*delta) * 1000).max(0);
                format!("{base}/player/playback/seekTo?offset={next_ms}&commandID={cmd_id}")
            }
            TransportCommand::SetVolume(vol) => {
                format!("{base}/player/playback/setParameters?volume={vol}&commandID={cmd_id}")
            }
        };
        self.send_url("GET", &url)?;
        Ok(())
    }

    pub fn poll_client(&self, client: &CompanionClient) -> Result<RemoteState, Error> {
        let cmd_id = COMMAND_ID.fetch_add(1, Ordering::Relaxed);
        let url = format!(
            "http://{}:{}/player/timeline/poll?wait=0&commandID={cmd_id}",
            client.host, client.port
        );
        let raw = self.send_url("GET", &url)?;
        let text = String::from_utf8_lossy(&raw);
        let state_str = xml_attr(&text, "state").unwrap_or("stopped");
        let time_ms = xml_attr(&text, "time")
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let dur_ms = xml_attr(&text, "duration")
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let volume = xml_attr(&text, "volume")
            .and_then(|s| s.parse::<u8>().ok())
            .unwrap_or(100);
        Ok(RemoteState {
            target_name: client.target.name.clone(),
            target_id: client.target.id.clone(),
            title: String::new(),
            subtitle: String::new(),
            position_ticks: time_ms * TICKS_PER_MS,
            duration_ticks: dur_ms * TICKS_PER_MS,
            paused: state_str == "paused",
            volume,
            active: state_str != "stopped",
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MetadataRecord {
    rating_key: String,
    #[serde(default)]
    title: String,
    #[serde(default, rename = "type")]
    media_type: String,
    #[serde(default)]
    grandparent_title: String,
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
}

impl MetadataRecord {
    fn into_media_item(self) -> MediaItem {
        let kind = match self.media_type.as_str() {
            "movie" => MediaKind::Movie,
            "show" => MediaKind::Series,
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
            _ => String::new(),
        };
        MediaItem {
            id: self.rating_key,
            title: self.title,
            subtitle,
            kind: Some(kind),
            resume_ticks: self.view_offset.unwrap_or(0) * TICKS_PER_MS,
            duration_ticks: self.duration.unwrap_or(0) * TICKS_PER_MS,
            series_id: None,
        }
    }
}

/// Discover Plex & Plezy Companion players on the LAN via UDP GDM (`32412`).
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
    let is_plezy = product.to_ascii_lowercase().contains("plezy")
        || name.to_ascii_lowercase().contains("plezy");
    Some(CompanionClient {
        target: CastTarget {
            id: machine_id.clone(),
            name,
            client: if product.is_empty() {
                if is_plezy {
                    "Plezy Companion".into()
                } else {
                    "Plex Companion".into()
                }
            } else {
                product
            },
            kind: if is_plezy {
                CastTargetKind::Plezy
            } else {
                CastTargetKind::PlexClient
            },
            supports_volume: true,
        },
        host: ip.to_owned(),
        port,
        machine_id,
    })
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
    let needle = format!("{name}=\"");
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
    let tmp = path.with_extension("tmp");
    let data = serde_json::to_vec_pretty(creds).map_err(|e| Error::Io(e.to_string()))?;
    fs::write(&tmp, data).map_err(|e| Error::Io(e.to_string()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    }
    fs::rename(&tmp, &path).map_err(|e| Error::Io(e.to_string()))?;
    Ok(())
}

pub fn delete_credentials(root: &Path) {
    let _ = fs::remove_file(root.join(STATE_FILE));
}

pub fn import_if_present(root: &Path, curl: &str) -> Result<Option<Credentials>, Error> {
    let Some(file) = find_import_file(root) else {
        return Ok(None);
    };
    let bytes = fs::read(&file).map_err(|e| Error::Io(e.to_string()))?;
    let spec: ImportSpec =
        serde_json::from_slice(&bytes).map_err(|e| Error::BadResponse(e.to_string()))?;
    let machine_id = Client::fetch_machine_id(&spec.url, &spec.token, curl).unwrap_or_default();
    let creds = Credentials {
        url: trim_slash(&spec.url),
        alt_url: spec.alt_url.as_deref().map(trim_slash),
        token: spec.token,
        machine_id,
    };
    save_credentials(root, &creds)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cast_urls_carry_chromecast_identity() {
        let client = Client {
            bases: vec!["http://pms:32400".into()],
            token: "tok en".into(),
            machine_id: String::new(),
            curl: String::new(),
        };
        let (url, ctype, _) = client.cast_urls("42");
        assert_eq!(ctype, "application/x-mpegURL");
        for part in [
            "path=%2Flibrary%2Fmetadata%2F42",
            "X-Plex-Platform=Chromecast",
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
    fn parses_gdm_plezy_and_plex_replies() {
        let reply = "HTTP/1.0 200 OK\r\nName: Living Room Plezy\r\nPort: 32500\r\nResource-Identifier: plezy-tv-1\r\nProduct: Plezy\r\n";
        let c = parse_gdm_reply(reply, "10.10.10.50").expect("gdm");
        assert_eq!(c.target.name, "Living Room Plezy");
        assert_eq!(c.target.kind, CastTargetKind::Plezy);
        assert_eq!(c.port, 32500);
    }

    #[test]
    fn parses_timeline_poll_xml() {
        let xml = r#"<MediaContainer><Timeline type="video" state="playing" time="125000" duration="3600000" volume="80"/></MediaContainer>"#;
        assert_eq!(xml_attr(xml, "state"), Some("playing"));
        assert_eq!(xml_attr(xml, "time"), Some("125000"));
        assert_eq!(xml_attr(xml, "volume"), Some("80"));
    }
}
