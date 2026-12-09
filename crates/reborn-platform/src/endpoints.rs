//! How a service is reached: a local address used on the home Wi-Fi, an ordered list of external
//! addresses, and custom headers sent on every request. Shared by every service client.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

const MAX_EXTERNAL: usize = 8;
const MAX_URL: usize = 512;
const MAX_HEADERS: usize = 8;
const MAX_HEADER_NAME: usize = 64;
const MAX_HEADER_VALUE: usize = 1024;
const MAX_SSID_BYTES: usize = 32;
/// Names the player's HTTP client owns: changing them breaks framing or the connection itself.
const BLOCKED_HEADERS: [&str; 4] = ["host", "content-length", "transfer-encoding", "connection"];

/// The Wi-Fi name the player is joined to, read when a request is about to go out.
pub type SsidFn = Arc<dyn Fn() -> Option<String> + Send + Sync>;

/// The address used only while the player is on one Wi-Fi network.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Local {
    pub ssid: String,
    pub url: String,
}

/// One custom request header. The value is a secret (a proxy or access token): it is never
/// shown, so `Debug` prints only the name.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Header {
    pub name: String,
    pub value: String,
}

impl std::fmt::Debug for Header {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Header({}: <hidden>)", self.name)
    }
}

/// Which of the typed addresses answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Local,
    Primary,
    Backup,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Primary => "primary",
            Self::Backup => "backup",
        }
    }
}

fn yes() -> bool {
    true
}

/// The networking settings of one service. Stored next to the legacy `url`/`alt_url` pair
/// (`#[serde(flatten)]`), so an old file reads as before and an old build still reads a new one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Endpoints {
    #[serde(default = "yes")]
    pub auto_switch: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local: Option<Local>,
    #[serde(default)]
    pub external: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<Header>,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            auto_switch: true,
            local: None,
            external: Vec::new(),
            headers: Vec::new(),
        }
    }
}

pub fn trim_url(url: &str) -> String {
    url.trim().trim_end_matches('/').to_owned()
}

impl Endpoints {
    /// The pair every service stored before this model: `url` first, `alt_url` second.
    pub fn from_legacy(url: &str, alt_url: Option<&str>) -> Self {
        let mut external = vec![trim_url(url)];
        external.extend(alt_url.map(trim_url));
        Self {
            external: Self::clean(external),
            ..Self::default()
        }
    }

    /// These settings if they name an external address, else the legacy pair (an old file).
    pub fn or_legacy(&self, url: &str, alt_url: Option<&str>) -> Self {
        if !self.external.is_empty() {
            return self.clone();
        }
        let legacy = Self::from_legacy(url, alt_url);
        Self {
            external: legacy.external,
            ..self.clone()
        }
    }

    /// What to store next to `url`/`alt_url`: nothing new when these settings are just that
    /// pair, so a file that never had typed settings is written as it always was.
    pub fn for_state(&self) -> Endpoints {
        if self.local.is_none()
            && self.headers.is_empty()
            && self.auto_switch
            && self.external.len() <= 2
        {
            Self::default()
        } else {
            self.clone()
        }
    }

    /// [`for_state`](Self::for_state) for a service that stores only a `url` (no `alt_url`):
    /// there a second external address is typed state too and must be written.
    pub fn for_state_url_only(&self) -> Endpoints {
        if self.external.len() <= 1 {
            self.for_state()
        } else {
            self.clone()
        }
    }

    /// The `url` and `alt_url` an older build reads: the first two external addresses.
    pub fn legacy_pair(&self) -> (String, Option<String>) {
        let mut it = self.external.iter();
        let url = it.next().cloned().unwrap_or_default();
        (url, it.next().cloned())
    }

    fn clean(urls: Vec<String>) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for url in urls.iter().map(|u| trim_url(u)) {
            if !url.is_empty() && !out.contains(&url) {
                out.push(url);
            }
        }
        out
    }

    /// Whether the local address applies on `ssid` (exact, case-sensitive).
    pub fn active_local(&self, ssid: Option<&str>) -> Option<String> {
        let local = self.local.as_ref().filter(|_| self.auto_switch)?;
        let url = trim_url(&local.url);
        (ssid == Some(local.ssid.as_str()) && !url.is_empty()).then_some(url)
    }

    /// Addresses to try, best first: the local one while on its Wi-Fi, then the external ones.
    pub fn ordered(&self, ssid: Option<&str>) -> Vec<String> {
        let mut all: Vec<String> = self.active_local(ssid).into_iter().collect();
        all.extend(self.external.iter().cloned());
        Self::clean(all)
    }

    /// Every address typed, whatever the Wi-Fi: the local one, then the external ones.
    pub fn all(&self) -> Vec<String> {
        let local = self.local.iter().map(|l| l.url.clone());
        Self::clean(local.chain(self.external.iter().cloned()).collect())
    }

    /// Replace the first two external addresses (`url`, `alt_url`) and keep the others: for the
    /// device screens that still edit the legacy pair.
    pub fn set_legacy(&mut self, url: &str, alt_url: Option<&str>) {
        let kept = self.external.iter().skip(2).cloned();
        let all = std::iter::once(url.to_owned())
            .chain(alt_url.map(str::to_owned))
            .chain(kept)
            .collect();
        self.external = Self::clean(all);
    }

    /// Which typed address `url` is.
    pub fn kind(&self, url: &str) -> Option<Kind> {
        let url = trim_url(url);
        let local = self.local.as_ref().map(|l| trim_url(&l.url));
        if local.as_deref() == Some(url.as_str()) {
            return Some(Kind::Local);
        }
        let position = Self::clean(self.external.clone())
            .iter()
            .position(|e| *e == url)?;
        Some(if position == 0 {
            Kind::Primary
        } else {
            Kind::Backup
        })
    }

    /// `Name: value` lines for curl. Never log these.
    pub fn header_lines(&self) -> Vec<String> {
        self.headers
            .iter()
            .map(|h| format!("{}: {}", h.name, h.value))
            .collect()
    }

    /// The reason these settings can't be saved, if any. The reason never contains a value.
    pub fn validate(&self) -> Result<(), String> {
        if self.external.len() > MAX_EXTERNAL {
            return Err(format!("At most {MAX_EXTERNAL} external addresses"));
        }
        for url in &self.external {
            check_url(url)?;
        }
        if let Some(local) = &self.local {
            check_url(&local.url)?;
            if local.ssid.is_empty() || local.ssid.len() > MAX_SSID_BYTES {
                return Err(format!("Wi-Fi name must be 1 to {MAX_SSID_BYTES} bytes"));
            }
        }
        if self.headers.len() > MAX_HEADERS {
            return Err(format!("At most {MAX_HEADERS} custom headers"));
        }
        self.headers.iter().try_for_each(check_header)
    }
}

fn check_url(url: &str) -> Result<(), String> {
    let url = url.trim();
    if url.len() > MAX_URL {
        return Err(format!("An address is longer than {MAX_URL} characters"));
    }
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"));
    match rest {
        Some(host) if !host.is_empty() && !url.chars().any(|c| c.is_control() || c == ' ') => {
            Ok(())
        }
        _ => Err("Addresses must start with http:// or https://".into()),
    }
}

fn token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c)
}

fn check_header(h: &Header) -> Result<(), String> {
    if h.name.is_empty() || h.name.len() > MAX_HEADER_NAME || !h.name.chars().all(token_char) {
        return Err("Header names use letters, digits and - _ . only".into());
    }
    if BLOCKED_HEADERS.contains(&h.name.to_ascii_lowercase().as_str()) {
        return Err(format!("The {} header can't be set", h.name));
    }
    if h.value.len() > MAX_HEADER_VALUE || h.value.chars().any(|c| matches!(c, '\r' | '\n' | '\0'))
    {
        return Err(format!("The {} header value is not valid", h.name));
    }
    Ok(())
}

/// The optional networking fields of an import file (`Plex.json` and the others).
#[derive(Debug, Default, Deserialize)]
pub struct ImportNet {
    #[serde(default)]
    auto_switch: Option<bool>,
    #[serde(default)]
    local: Option<Local>,
    #[serde(default)]
    external: Option<Vec<String>>,
    #[serde(default)]
    headers: Option<BTreeMap<String, String>>,
}

impl ImportNet {
    /// [`endpoints`](Self::endpoints), refused with a reason when the file used the new fields
    /// and they don't pass [`Endpoints::validate`]. A file with only `url`/`alt_url` is taken
    /// as it always was.
    pub fn checked(&self, url: &str, alt_url: Option<&str>) -> Result<Endpoints, String> {
        let ep = self.endpoints(url, alt_url);
        let typed = self.external.is_some()
            || self.local.is_some()
            || self.headers.is_some()
            || self.auto_switch.is_some();
        if typed {
            ep.validate()?;
        }
        Ok(ep)
    }

    /// The settings an import file means: `external`, when present, wins over `url`/`alt_url`.
    pub fn endpoints(&self, url: &str, alt_url: Option<&str>) -> Endpoints {
        let mut ep = Endpoints::from_legacy(url, alt_url);
        if let Some(external) = &self.external {
            ep.external = Endpoints::clean(external.clone());
        }
        ep.auto_switch = self.auto_switch.unwrap_or(true);
        ep.local = self.local.clone().map(|l| Local {
            ssid: l.ssid,
            url: trim_url(&l.url),
        });
        ep.headers = self
            .headers
            .iter()
            .flatten()
            .map(|(name, value)| Header {
                name: name.clone(),
                value: value.clone(),
            })
            .collect();
        ep
    }
}

#[derive(Default)]
struct Good {
    url: String,
    /// The Wi-Fi name when it answered: on another network the choice is made again.
    ssid: Option<String>,
}

/// The address that last answered, shared by every clone of a client.
#[derive(Default)]
pub struct Chooser {
    last: Mutex<Option<Good>>,
}

impl Chooser {
    /// `ordered`, with the last good address first while it is still listed and the Wi-Fi is
    /// the one it answered on. The local address stays first on its own Wi-Fi.
    pub fn order(&self, ep: &Endpoints, ssid: Option<&str>) -> Vec<String> {
        let mut list = ep.ordered(ssid);
        let last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        let Some(good) = last.as_ref().filter(|g| g.ssid.as_deref() == ssid) else {
            return list;
        };
        if let Some(at) = list.iter().position(|u| *u == good.url) {
            list.remove(at);
            list.insert(0, good.url.clone());
        }
        list
    }

    pub fn good(&self, url: &str, ssid: Option<&str>) {
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = Some(Good {
            url: trim_url(url),
            ssid: ssid.map(str::to_owned),
        });
    }

    pub fn current(&self) -> Option<String> {
        let last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        last.as_ref().map(|g| g.url.clone())
    }

    pub fn reset(&self) {
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// The chooser of each service, kept for the whole run: a client is rebuilt from its saved
/// credentials often, and the address that answered last must outlive it. Settings can change
/// under it safely: an address that is no longer listed is ignored.
fn chooser_of(service: &str) -> Arc<Chooser> {
    static CHOOSERS: Mutex<BTreeMap<String, Arc<Chooser>>> = Mutex::new(BTreeMap::new());
    let mut all = CHOOSERS.lock().unwrap_or_else(|e| e.into_inner());
    Arc::clone(all.entry(service.to_owned()).or_default())
}

/// The address `service` (`"plex"`, `"jellyfin"`, ...) last answered on, if any.
pub fn current_address(service: &str) -> Option<String> {
    chooser_of(service).current()
}

/// Forget the last good address of `service` (its settings were replaced or removed).
pub fn forget_address(service: &str) {
    chooser_of(service).reset();
}

/// What a client holds: the settings, the shared chooser and where the Wi-Fi name comes from.
#[derive(Clone)]
pub struct Net {
    endpoints: Endpoints,
    chooser: Arc<Chooser>,
    ssid: SsidFn,
}

impl std::fmt::Debug for Net {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Net")
            .field("endpoints", &self.endpoints)
            .finish_non_exhaustive()
    }
}

impl Net {
    pub fn new(endpoints: Endpoints) -> Self {
        Self {
            endpoints,
            chooser: Arc::default(),
            ssid: Arc::new(crate::wifi::current_ssid),
        }
    }

    /// The settings of `service`, sharing that service's chooser with every other client of it.
    pub fn for_service(service: &str, endpoints: Endpoints) -> Self {
        // Tests run side by side: each client keeps its own memory there.
        #[cfg(test)]
        let _ = service;
        #[cfg(not(test))]
        let chooser = chooser_of(service);
        #[cfg(test)]
        let chooser = Arc::<Chooser>::default();
        Self {
            chooser,
            ..Self::new(endpoints)
        }
    }

    /// Every address typed (for telling whether a URL belongs to this server).
    pub fn all(&self) -> Vec<String> {
        self.endpoints.all()
    }

    /// Whether there is no address to try at all.
    pub fn is_empty(&self) -> bool {
        self.endpoints.ordered(None).is_empty() && self.endpoints.local.is_none()
    }

    /// One fixed address (a test, or a caller that already chose one).
    pub fn fixed(url: &str) -> Self {
        Self::new(Endpoints::from_legacy(url, None)).with_ssid(Arc::new(|| None))
    }

    pub fn with_ssid(mut self, ssid: SsidFn) -> Self {
        self.ssid = ssid;
        self
    }

    pub fn endpoints(&self) -> &Endpoints {
        &self.endpoints
    }

    /// Addresses to try for the next request.
    pub fn bases(&self) -> Vec<String> {
        self.chooser
            .order(&self.endpoints, (self.ssid)().as_deref())
    }

    /// The address to build a long-lived URL from: the first one to try.
    pub fn first(&self) -> String {
        self.bases().into_iter().next().unwrap_or_default()
    }

    pub fn good(&self, url: &str) {
        self.chooser.good(url, (self.ssid)().as_deref());
    }

    pub fn current(&self) -> Option<String> {
        self.chooser.current()
    }

    pub fn headers(&self) -> Vec<String> {
        self.endpoints.header_lines()
    }

    /// `headers` plus the custom ones, for one request.
    pub fn with_headers(&self, mut headers: Vec<String>) -> Vec<String> {
        headers.extend(self.headers());
        headers
    }
}

#[cfg(test)]
#[path = "endpoints_tests.rs"]
mod tests;
