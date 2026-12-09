//! Built-in HTTPS Web Setup server for configuring services from a phone/browser.
//!
//! Generates a self-signed TLS certificate once (`state/web_setup_cert.pem` + `web_setup_key.pem`,
//! mode 0600) and requires a fresh 6-digit PIN shown on the Y2 screen alongside its QR code.

use crate::share::own_address;
use openssl::asn1::Asn1Time;
use openssl::bn::BigNum;
use openssl::hash::MessageDigest;
use openssl::pkey::PKey;
use openssl::rsa::Rsa;
use openssl::ssl::{SslAcceptor, SslMethod};
use openssl::x509::extension::SubjectAlternativeName;
use openssl::x509::{X509Builder, X509NameBuilder};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

mod plex_flow;

pub const DEFAULT_PORT: u16 = 8443;
const CERT_FILE: &str = "state/web_setup_cert.pem";
const KEY_FILE: &str = "state/web_setup_key.pem";
/// Minimum gap between two accepted `/wifi/join` requests.
const JOIN_MIN_GAP: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Service {
    Navidrome,
    Audiobookshelf,
    SubWave,
    Jellyfin,
    Plex,
    Immich,
    SshKey,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServiceStatus {
    pub navidrome: bool,
    pub audiobookshelf: bool,
    pub subwave: bool,
    pub jellyfin: bool,
    pub plex: bool,
    pub immich: bool,
    pub lastfm: bool,
    pub ssh_key: bool,
}

/// One Wi-Fi network as the page sees it. Never carries a password or a saved key.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct WifiNetwork {
    pub ssid: String,
    pub signal: i32,
    pub security: String,
    pub saved: bool,
    pub supported: bool,
    pub needs_password: bool,
}

/// The owner's last join and how it ended (`checking`, `joined`, `wrong_password`,
/// `not_found`, `failed`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct WifiJoinState {
    pub ssid: String,
    pub outcome: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct WifiSnapshot {
    pub connected_ssid: String,
    pub networks: Vec<WifiNetwork>,
    pub scanning: bool,
    pub join: Option<WifiJoinState>,
}

#[derive(Clone, PartialEq, Eq)]
pub enum WebSetupEvent {
    Saved(Service),
    Forget(Service),
    WifiScan,
    /// A Plex sign-in or user switch was saved to `state/plex.json`.
    PlexSignedIn,
    WifiJoin {
        ssid: String,
        password: String,
        hidden: bool,
    },
}

/// Hand-written so a Wi-Fi password can never reach a log through `{:?}`.
impl std::fmt::Debug for WebSetupEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Saved(svc) => f.debug_tuple("Saved").field(svc).finish(),
            Self::Forget(svc) => f.debug_tuple("Forget").field(svc).finish(),
            Self::WifiScan => f.write_str("WifiScan"),
            Self::PlexSignedIn => f.write_str("PlexSignedIn"),
            Self::WifiJoin { ssid, hidden, .. } => f
                .debug_struct("WifiJoin")
                .field("ssid", ssid)
                .field("password", &"<redacted>")
                .field("hidden", hidden)
                .finish(),
        }
    }
}

/// State shared between the app and the request threads.
#[derive(Default)]
struct Shared {
    status: Mutex<ServiceStatus>,
    wifi: Mutex<WifiSnapshot>,
    last_join: Mutex<Option<Instant>>,
    /// The "Sign in with Plex" flow in progress.
    plex: Mutex<plex_flow::PlexFlow>,
    /// Where the Plex sign-in is saved.
    state_root: PathBuf,
    /// The curl program (empty: `curl`); tests put a fake here.
    curl: String,
}

impl Shared {
    fn curl(&self) -> &str {
        if self.curl.is_empty() {
            "curl"
        } else {
            &self.curl
        }
    }

    /// True (and records the time) when a join may go ahead now.
    fn allow_join(&self, now: Instant) -> bool {
        let Ok(mut last) = self.last_join.lock() else {
            return false;
        };
        if last.is_some_and(|t| now.duration_since(t) < JOIN_MIN_GAP) {
            return false;
        }
        *last = Some(now);
        true
    }
}

struct Request {
    method: String,
    path: String,
    cookie: Option<String>,
    content_type: Option<String>,
    body: Vec<u8>,
}

pub struct Server {
    pub address: String,
    pub code: String,
    pub events: Receiver<WebSetupEvent>,
    stop: Arc<AtomicBool>,
    shared: Arc<Shared>,
}

impl Server {
    pub fn start(
        state_root: PathBuf,
        import_root: PathBuf,
        port: u16,
        initial_status: ServiceStatus,
    ) -> Result<Self, String> {
        let ip = own_address().unwrap_or(Ipv4Addr::LOCALHOST);
        let (cert_path, key_path) = ensure_cert(&state_root, ip)?;
        let mut acceptor = SslAcceptor::mozilla_intermediate(SslMethod::tls())
            .map_err(|e| format!("TLS setup failed: {e}"))?;
        acceptor
            .set_private_key_file(&key_path, openssl::ssl::SslFiletype::PEM)
            .map_err(|e| format!("TLS key failed: {e}"))?;
        acceptor
            .set_certificate_chain_file(&cert_path)
            .map_err(|e| format!("TLS cert failed: {e}"))?;
        let acceptor = Arc::new(acceptor.build());

        let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, port))
            .map_err(|e| format!("Web Setup bind failed: {e}"))?;
        let actual_port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let _ = listener.set_nonblocking(true);

        let code = random_pin();
        let session_token = random_hex(16);
        let address = format!("https://{ip}:{actual_port}");
        let stop = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(Shared {
            status: Mutex::new(initial_status),
            state_root,
            ..Shared::default()
        });
        let (tx, rx) = channel();

        let stop_bg = Arc::clone(&stop);
        let shared_bg = Arc::clone(&shared);
        let code_bg = code.clone();
        thread::Builder::new()
            .name("web-setup".into())
            .spawn(move || {
                accept_loop(
                    listener,
                    acceptor,
                    stop_bg,
                    import_root,
                    code_bg,
                    session_token,
                    shared_bg,
                    tx,
                );
            })
            .map_err(|e| format!("Web Setup thread failed: {e}"))?;

        Ok(Self {
            address,
            code,
            events: rx,
            stop,
            shared,
        })
    }

    pub fn update_status(&self, next: ServiceStatus) {
        if let Ok(mut guard) = self.shared.status.lock() {
            *guard = next;
        }
    }

    pub fn update_wifi(&self, next: WifiSnapshot) {
        if let Ok(mut guard) = self.shared.wifi.lock() {
            *guard = next;
        }
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop();
    }
}

#[allow(clippy::too_many_arguments)]
fn accept_loop(
    listener: TcpListener,
    acceptor: Arc<SslAcceptor>,
    stop: Arc<AtomicBool>,
    import_root: PathBuf,
    pin: String,
    session_token: String,
    shared: Arc<Shared>,
    tx: Sender<WebSetupEvent>,
) {
    while !stop.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _)) => {
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                let acc = Arc::clone(&acceptor);
                let root = import_root.clone();
                let pin_c = pin.clone();
                let tok_c = session_token.clone();
                let st_c = Arc::clone(&shared);
                let tx_c = tx.clone();
                let _ = thread::Builder::new()
                    .name("web-setup-req".into())
                    .spawn(move || {
                        if let Ok(mut tls) = acc.accept(stream) {
                            handle_client(&mut tls, &root, &pin_c, &tok_c, &st_c, &tx_c);
                        }
                    });
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(80));
            }
            Err(_) => break,
        }
    }
}

fn handle_client(
    stream: &mut openssl::ssl::SslStream<TcpStream>,
    import_root: &Path,
    pin: &str,
    session_token: &str,
    shared: &Shared,
    tx: &Sender<WebSetupEvent>,
) {
    let Some(req) = read_http_request(stream) else {
        return;
    };
    let Request {
        method,
        path,
        cookie,
        body,
        ..
    } = &req;
    let (method, path) = (method.as_str(), path.as_str());
    let authed = cookie.as_deref().is_some_and(|c| {
        c.split(';')
            .any(|p| p.trim() == format!("y2_setup={session_token}"))
    });

    if method == "POST" && path == "/login" {
        #[derive(Deserialize)]
        struct PinBody {
            pin: String,
        }
        let Ok(parsed) = serde_json::from_slice::<PinBody>(body) else {
            write_json(stream, 400, r#"{"error":"Invalid request"}"#, None);
            return;
        };
        if constant_time_eq(parsed.pin.trim().as_bytes(), pin.as_bytes()) {
            let cookie_hdr =
                format!("y2_setup={session_token}; Path=/; HttpOnly; Secure; SameSite=Strict");
            write_json(stream, 200, r#"{"ok":true}"#, Some(&cookie_hdr));
        } else {
            write_json(stream, 403, r#"{"error":"Wrong PIN"}"#, None);
        }
        return;
    }

    if method == "GET" && path == "/" {
        if authed {
            write_html(stream, 200, SETUP_HTML);
        } else {
            write_html(stream, 200, LOGIN_HTML);
        }
        return;
    }

    if path.starts_with("/wifi") {
        let (code, json) = wifi_route(&req, authed, shared, tx, Instant::now());
        write_json(stream, code, &json, None);
        return;
    }

    if path.starts_with("/plex/") {
        let (code, json) = plex_flow::route(&req, authed, shared, tx, Instant::now());
        write_json(stream, code, &json, None);
        return;
    }

    if !authed {
        write_json(stream, 401, r#"{"error":"Unauthorized"}"#, None);
        return;
    }

    if method == "GET" && path == "/status" {
        let st = shared.status.lock().map(|g| g.clone()).unwrap_or_default();
        let json = serde_json::json!({
            "navidrome": st.navidrome,
            "audiobookshelf": st.audiobookshelf,
            "subwave": st.subwave,
            "jellyfin": st.jellyfin,
            "plex": st.plex,
            "immich": st.immich,
            "lastfm": st.lastfm,
            "ssh_key": st.ssh_key,
        })
        .to_string();
        write_json(stream, 200, &json, None);
        return;
    }

    if method == "POST" {
        if let Some(svc_name) = path.strip_prefix("/save/") {
            match save_service(import_root, svc_name, body) {
                Ok(svc) => {
                    let _ = tx.send(WebSetupEvent::Saved(svc));
                    write_json(stream, 200, r#"{"ok":true}"#, None);
                }
                Err(msg) => {
                    let err = serde_json::json!({"error": msg}).to_string();
                    write_json(stream, 400, &err, None);
                }
            }
            return;
        }
        if let Some(svc_name) = path.strip_prefix("/forget/") {
            if let Some(svc) = parse_service(svc_name) {
                let _ = tx.send(WebSetupEvent::Forget(svc));
                write_json(stream, 200, r#"{"ok":true}"#, None);
                return;
            }
        }
    }

    write_json(stream, 404, r#"{"error":"Not found"}"#, None);
}

fn json_error(code: u16, msg: &str) -> (u16, String) {
    (code, serde_json::json!({ "error": msg }).to_string())
}

/// Routes `/wifi*`. Pure over its inputs so it can be tested without TLS.
fn wifi_route(
    req: &Request,
    authed: bool,
    shared: &Shared,
    tx: &Sender<WebSetupEvent>,
    now: Instant,
) -> (u16, String) {
    if !authed {
        return json_error(401, "Unauthorized");
    }
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/wifi") => {
            let snap = shared.wifi.lock().map(|g| g.clone()).unwrap_or_default();
            let json = serde_json::to_string(&snap).unwrap_or_else(|_| "{}".into());
            (200, json)
        }
        ("POST", "/wifi/scan") => {
            let _ = tx.send(WebSetupEvent::WifiScan);
            (200, r#"{"ok":true}"#.into())
        }
        ("POST", "/wifi/join") => wifi_join(req, shared, tx, now),
        _ => json_error(404, "Not found"),
    }
}

fn wifi_join(
    req: &Request,
    shared: &Shared,
    tx: &Sender<WebSetupEvent>,
    now: Instant,
) -> (u16, String) {
    let is_json = req
        .content_type
        .as_deref()
        .is_some_and(|c| c.to_ascii_lowercase().starts_with("application/json"));
    if !is_json {
        return json_error(400, "Content-Type must be application/json");
    }
    let (ssid, password, hidden) = match parse_join(&req.body) {
        Ok(v) => v,
        Err(msg) => return json_error(400, msg),
    };
    if !shared.allow_join(now) {
        return json_error(429, "Wait a few seconds before joining again");
    }
    let _ = tx.send(WebSetupEvent::WifiJoin {
        ssid,
        password,
        hidden,
    });
    (200, r#"{"ok":true}"#.into())
}

fn parse_join(body: &[u8]) -> Result<(String, String, bool), &'static str> {
    #[derive(Deserialize)]
    struct JoinBody {
        ssid: String,
        #[serde(default)]
        password: String,
        #[serde(default)]
        hidden: bool,
    }
    let parsed: JoinBody = serde_json::from_slice(body).map_err(|_| "Invalid request")?;
    validate_ssid(&parsed.ssid)?;
    validate_password(&parsed.password)?;
    Ok((parsed.ssid, parsed.password, parsed.hidden))
}

fn validate_ssid(ssid: &str) -> Result<(), &'static str> {
    if ssid.is_empty() || ssid.len() > 32 {
        return Err("Network name must be 1 to 32 bytes");
    }
    if ssid.chars().any(char::is_control) {
        return Err("Network name has control characters");
    }
    Ok(())
}

/// Empty (open network), 8 to 63 printable ASCII characters, or exactly 64 hex digits.
fn validate_password(password: &str) -> Result<(), &'static str> {
    let printable = password.bytes().all(|b| (0x20..=0x7e).contains(&b));
    let ok = match password.len() {
        0 => true,
        8..=63 => printable,
        64 => password.bytes().all(|b| b.is_ascii_hexdigit()),
        _ => false,
    };
    if ok {
        Ok(())
    } else {
        Err("Password must be 8 to 63 characters, or 64 hex digits")
    }
}

fn parse_service(name: &str) -> Option<Service> {
    match name {
        "navidrome" => Some(Service::Navidrome),
        "audiobookshelf" => Some(Service::Audiobookshelf),
        "subwave" => Some(Service::SubWave),
        "jellyfin" => Some(Service::Jellyfin),
        "plex" => Some(Service::Plex),
        "immich" => Some(Service::Immich),
        "ssh_key" => Some(Service::SshKey),
        _ => None,
    }
}

fn save_service(root: &Path, name: &str, body: &[u8]) -> Result<Service, String> {
    let Some(svc) = parse_service(name) else {
        return Err("Unknown service".into());
    };
    let val: serde_json::Value =
        serde_json::from_slice(body).map_err(|e| format!("Invalid JSON: {e}"))?;
    if svc == Service::SshKey {
        let key = val
            .get("public_key")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        crate::wifi_ssh::install_public_key(key)?;
        return Ok(Service::SshKey);
    }
    let file_name = match svc {
        Service::Navidrome => "Navidrome.json",
        Service::Audiobookshelf => "Audiobookshelf.json",
        Service::SubWave => "SubWave.json",
        Service::Jellyfin => "Jellyfin.json",
        Service::Plex => "Plex.json",
        Service::Immich => "Immich.json",
        Service::SshKey => unreachable!(),
    };
    let dest = root.join(file_name);
    let data = serde_json::to_vec_pretty(&val).map_err(|e| e.to_string())?;
    fs::write(&dest, data).map_err(|e| format!("Could not write {file_name}: {e}"))?;
    Ok(svc)
}

fn read_http_request(stream: &mut openssl::ssl::SslStream<TcpStream>) -> Option<Request> {
    let mut reader = BufReader::new(stream);
    let mut first = String::new();
    if reader.read_line(&mut first).ok()? == 0 {
        return None;
    }
    let mut parts = first.split_whitespace();
    let method = parts.next()?.to_owned();
    let path = parts.next()?.to_owned();
    let mut content_len = 0usize;
    let mut cookie = None;
    let mut content_type = None;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                content_len = v.trim().parse::<usize>().unwrap_or(0).min(64 * 1024);
            } else if k.trim().eq_ignore_ascii_case("cookie") {
                cookie = Some(v.trim().to_owned());
            } else if k.trim().eq_ignore_ascii_case("content-type") {
                content_type = Some(v.trim().to_owned());
            }
        }
    }
    let mut body = vec![0u8; content_len];
    if content_len > 0 && reader.read_exact(&mut body).is_err() {
        return None;
    }
    Some(Request {
        method,
        path,
        cookie,
        content_type,
        body,
    })
}

fn write_html(stream: &mut openssl::ssl::SslStream<TcpStream>, status: u16, body: &str) {
    let resp = format!(
        "HTTP/1.1 {status} OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes());
}

fn write_json(
    stream: &mut openssl::ssl::SslStream<TcpStream>,
    status: u16,
    body: &str,
    set_cookie: Option<&str>,
) {
    let cookie_line = set_cookie.map_or(String::new(), |c| format!("Set-Cookie: {c}\r\n"));
    let resp = format!(
        "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\n{cookie_line}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes());
}

fn ensure_cert(state_root: &Path, ip: Ipv4Addr) -> Result<(PathBuf, PathBuf), String> {
    let cert_path = state_root.join(CERT_FILE);
    let key_path = state_root.join(KEY_FILE);
    if cert_path.is_file() && key_path.is_file() {
        return Ok((cert_path, key_path));
    }
    if let Some(parent) = cert_path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let rsa = Rsa::generate(2048).map_err(|e| e.to_string())?;
    let pkey = PKey::from_rsa(rsa).map_err(|e| e.to_string())?;
    let mut name = X509NameBuilder::new().map_err(|e| e.to_string())?;
    name.append_entry_by_text("CN", "y2reborn.local")
        .map_err(|e| e.to_string())?;
    let name = name.build();
    let mut builder = X509Builder::new().map_err(|e| e.to_string())?;
    builder.set_version(2).map_err(|e| e.to_string())?;
    let serial = BigNum::from_u32(1)
        .and_then(|b| b.to_asn1_integer())
        .map_err(|e| e.to_string())?;
    builder
        .set_serial_number(&serial)
        .map_err(|e| e.to_string())?;
    builder.set_subject_name(&name).map_err(|e| e.to_string())?;
    builder.set_issuer_name(&name).map_err(|e| e.to_string())?;
    builder.set_pubkey(&pkey).map_err(|e| e.to_string())?;
    let not_before = Asn1Time::days_from_now(0).map_err(|e| e.to_string())?;
    let not_after = Asn1Time::days_from_now(3650).map_err(|e| e.to_string())?;
    builder
        .set_not_before(&not_before)
        .map_err(|e| e.to_string())?;
    builder
        .set_not_after(&not_after)
        .map_err(|e| e.to_string())?;
    let san = SubjectAlternativeName::new()
        .ip(&ip.to_string())
        .dns("y2reborn.local")
        .build(&builder.x509v3_context(None, None))
        .map_err(|e| e.to_string())?;
    builder.append_extension(san).map_err(|e| e.to_string())?;
    builder
        .sign(&pkey, MessageDigest::sha256())
        .map_err(|e| e.to_string())?;
    let cert_pem = builder.build().to_pem().map_err(|e| e.to_string())?;
    let key_pem = pkey.private_key_to_pem_pkcs8().map_err(|e| e.to_string())?;
    fs::write(&cert_path, cert_pem).map_err(|e| e.to_string())?;
    fs::write(&key_path, key_pem).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&key_path, fs::Permissions::from_mode(0o600));
    }
    Ok((cert_path, key_path))
}

fn random_pin() -> String {
    let mut buf = [0u8; 4];
    if let Ok(mut f) = fs::File::open("/dev/urandom") {
        let _ = f.read_exact(&mut buf);
    }
    let val = 100_000 + (u32::from_le_bytes(buf) % 900_000);
    format!("{val:06}")
}

fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    if let Ok(mut f) = fs::File::open("/dev/urandom") {
        let _ = f.read_exact(&mut buf);
    }
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

const LOGIN_HTML: &str = r#"<!doctype html>
<html><head><meta name="viewport" content="width=device-width,initial-scale=1">
<title>Y2Reborn Web Setup</title>
<style>
body{font-family:system-ui,-apple-system,sans-serif;background:#111;color:#eee;max-width:420px;margin:48px auto;padding:0 16px}
h1{font-size:1.3rem}input,button{width:100%;box-sizing:border-box;padding:12px;margin:8px 0;border-radius:8px;border:1px solid #333;background:#1c1c1e;color:#fff;font-size:1rem}
button{background:#0a84ff;border:none;font-weight:600;cursor:pointer}.err{color:#ff453a;min-height:1.2em}
</style></head><body>
<h1>Y2Reborn Web Setup</h1>
<p>Enter the 6-digit PIN shown on your Y2 screen.</p>
<input id="pin" inputmode="numeric" maxlength="6" placeholder="6-digit PIN" autofocus>
<button onclick="login()">Unlock</button>
<p class="err" id="err"></p>
<script>
async function login(){
  const r=await fetch('/login',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({pin:document.getElementById('pin').value})});
  if(r.ok){location.reload();}else{const d=await r.json();document.getElementById('err').textContent=d.error||'Failed';}
}
</script></body></html>"#;

const SETUP_HTML: &str = r#"<!doctype html>
<html><head><meta name="viewport" content="width=device-width,initial-scale=1">
<title>Y2Reborn Service Setup</title>
<style>
body{font-family:system-ui,-apple-system,sans-serif;background:#111;color:#eee;max-width:520px;margin:24px auto;padding:0 16px}
.card{background:#1c1c1e;border-radius:12px;padding:16px;margin:14px 0;border:1px solid #2c2c2e}
h1{font-size:1.3rem}h2{font-size:1.05rem;margin:0 0 8px;display:flex;justify-content:space-between}
.badge{font-size:.8rem;padding:2px 8px;border-radius:99px;background:#2c2c2e;color:#aaa}
.badge.on{background:#1c4d2e;color:#30d158}
input{width:100%;box-sizing:border-box;padding:10px;margin:6px 0;border-radius:8px;border:1px solid #333;background:#111;color:#fff;font-size:.95rem}
.row{display:flex;gap:8px;margin-top:8px}
button{flex:1;padding:10px;border-radius:8px;border:none;background:#0a84ff;color:#fff;font-weight:600;cursor:pointer}
button.sec{background:#3a3a3c}
.msg{font-size:.85rem;color:#30d158;min-height:1.1em;margin-top:6px}
.warn{font-size:.8rem;color:#ff9f0a;margin:8px 0}
.net{display:flex;align-items:center;gap:8px;padding:10px 4px;
  border-top:1px solid #2c2c2e;cursor:pointer}
.net.off{opacity:.45;cursor:default}
.net .nm{flex:1;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.net .tag{font-size:.75rem;color:#aaa}
.bars{font-family:monospace;letter-spacing:1px;color:#30d158}
</style></head><body>
<h1>Y2Reborn Service Setup</h1>
<div class="card" id="wifi">
<h2>Wi-Fi<span class="badge" id="w_cur">...</span></h2>
<div class="row"><button id="w_scan" onclick="wifiScan()">Scan</button>
<button class="sec" onclick="wifiForm('',true)">Hidden network</button></div>
<div id="w_list"></div>
<div id="w_form" style="display:none">
<div id="w_title" style="margin-top:10px;font-weight:600;word-break:break-all"></div>
<input id="w_ssid" placeholder="Network name" maxlength="32" autocomplete="off"
  style="display:none">
<input id="w_pw" type="password" placeholder="Password" autocomplete="off">
<div class="row"><button onclick="wifiJoin()">Join</button>
<button class="sec" onclick="wifiCancel()">Cancel</button></div>
</div>
<div class="msg" id="w_msg"></div>
<div class="warn">Joining another network may disconnect this page;
reopen Web Setup on the new network.</div>
</div>
<div class="card" id="plex">
<h2>Plex Account</h2>
<div class="row"><button onclick="plexStart()">Sign in with Plex</button>
<button class="sec" onclick="plexUsers()">Switch User</button></div>
<div id="p_link" style="margin-top:10px;word-break:break-all"></div>
<div id="p_list"></div>
<div id="p_pin" style="display:none">
<input id="p_pinv" type="password" inputmode="numeric" maxlength="4" autocomplete="off"
  placeholder="4-digit PIN">
<div class="row"><button onclick="plexPinGo()">Switch</button></div></div>
<div class="msg" id="p_msg"></div>
<div class="warn">Or type a server URL and token in the Plex card below.</div>
</div>
<div id="cards"></div>
<script>
const SVCS=[
  {id:'navidrome',name:'Navidrome',fields:[['url','Server URL'],['user','Username'],['password','Password','password']]},
  {id:'audiobookshelf',name:'Audiobookshelf',fields:[['url','Server URL'],['alt_url','Alt URL (optional)'],['user','Username'],['password','Password','password']]},
  {id:'subwave',name:'SubWave',fields:[['name','Station Name (optional)'],['url','Station URL'],['password','Stream Password','password']]},
  {id:'jellyfin',name:'Jellyfin',fields:[['url','Server URL'],['alt_url','Alt URL (optional)'],['user','Username'],['password','Password','password']]},
  {id:'plex',name:'Plex',fields:[['url','Server URL'],['alt_url','Alt URL (optional)'],['token','X-Plex-Token','password']]},
  {id:'immich',name:'Immich',fields:[['url','Server URL'],['alt_url','Alt URL (optional)'],['api_key','API Key','password']]},
  {id:'ssh_key',name:'SSH Public Key',fields:[['public_key','Public Key (ssh-ed25519 ...)']]}
];
async function refresh(){
  const st=await (await fetch('/status')).json();
  const c=document.getElementById('cards'); c.innerHTML='';
  for(const s of SVCS){
    const on=st[s.id];
    const div=document.createElement('div'); div.className='card';
    div.innerHTML=`<h2>${s.name}<span class="badge ${on?'on':''}">${on?'Connected':'Not set'}</span></h2>`+
      s.fields.map(f=>`<input id="${s.id}_${f[0]}" type="${f[2]||'text'}" placeholder="${f[1]}">`).join('')+
      `<div class="row"><button onclick="save('${s.id}')">Save & Connect</button>`+
      (on?`<button class="sec" onclick="forget('${s.id}')">Disconnect</button>`:'')+`</div><div class="msg" id="m_${s.id}"></div>`;
    c.appendChild(div);
  }
  const lf=document.createElement('div'); lf.className='card';
  lf.innerHTML=`<h2>Last.fm<span class="badge ${st.lastfm?'on':''}">${st.lastfm?'Connected':'Not set'}</span></h2><div style="font-size:.85rem;color:#aaa">Sign in via Settings → Last.fm on the Y2 (uses Last.fm QR approval).</div>`;
  c.appendChild(lf);
}
async function save(id){
  const s=SVCS.find(x=>x.id===id); const body={};
  for(const f of s.fields){const v=document.getElementById(`${id}_${f[0]}`).value.trim(); if(v)body[f[0]]=v;}
  const r=await fetch('/save/'+id,{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(body)});
  const d=await r.json();
  document.getElementById('m_'+id).textContent=r.ok?'Saved! Importing on Y2…':(d.error||'Error');
  setTimeout(refresh,800);
}
async function forget(id){
  await fetch('/forget/'+id,{method:'POST'});
  setTimeout(refresh,400);
}
const P={timer:null,uuid:''};
function pEl(id){return document.getElementById(id);}
function pMsg(t){pEl('p_msg').textContent=t;}
async function pPost(path,body){
  const r=await fetch(path,{method:'POST',headers:{'Content-Type':'application/json'},
    body:JSON.stringify(body)});
  let d={}; try{d=await r.json();}catch(e){} return [r,d];
}
function pList(items){
  const l=pEl('p_list'); l.textContent='';
  for(const it of items){
    const d=document.createElement('div'); d.className='net';
    const n=document.createElement('span'); n.className='nm'; n.textContent=it.label;
    const t=document.createElement('span'); t.className='tag'; t.textContent=it.tag||'';
    d.append(n,t); d.onclick=it.go; l.append(d);
  }
}
async function plexStart(){
  clearInterval(P.timer); pList([]); pEl('p_link').textContent=''; pMsg('Asking Plex...');
  const [r,d]=await pPost('/plex/pin',{});
  if(!r.ok){pMsg(d.error||'Error');return;}
  const a=document.createElement('a'); a.href=d.auth_url; a.target='_blank';
  a.rel='noopener noreferrer'; a.style.color='#0a84ff';
  a.textContent='Open Plex to approve this Y2'; pEl('p_link').append(a);
  pMsg('Approve on plex.tv; this page waits for it.');
  P.timer=setInterval(plexPoll,3000);
}
async function plexPoll(){
  const r=await fetch('/plex/pin'); let d={}; try{d=await r.json();}catch(e){}
  if(!r.ok){pMsg(d.error||'Error');return;}
  if(d.state==='expired'||d.state==='idle'){
    clearInterval(P.timer); pEl('p_link').textContent='';
    pMsg(d.state==='expired'?'Sign-in timed out. Try again.':''); return;
  }
  if(d.state!=='done')return;
  clearInterval(P.timer); pEl('p_link').textContent='';
  pList(d.servers.map(s=>({label:s.name,tag:s.owned?'':'Shared',go:()=>plexServer(s.id)})));
  pMsg(d.servers.length?'Choose a server':'This account has no Plex servers');
}
async function plexServer(id){
  pMsg('Reading Plex Home...');
  const [r,d]=await pPost('/plex/server',{machine_id:id});
  if(!r.ok){pMsg(d.error||'Error');return;}
  if(!d.users.length){P.uuid='';plexChoose('');return;}
  showUsers(d.users);
}
function showUsers(users){
  pList(users.map(u=>({label:u.title,
    tag:[u.admin?'Owner':'',u.protected?'PIN':'',u.active?'Active':''].filter(Boolean).join(' · '),
    go:()=>plexUser(u.uuid,u.protected)})));
  pMsg('Choose who is watching');
}
async function plexUsers(){
  clearInterval(P.timer); pMsg('Loading users...');
  const r=await fetch('/plex/users'); let d={}; try{d=await r.json();}catch(e){}
  if(!r.ok){pMsg(d.error||'Error');return;}
  showUsers(d.users);
}
function plexUser(uuid,prot){
  P.uuid=uuid;
  if(prot){pEl('p_pin').style.display='block';pEl('p_pinv').focus();
    pMsg('Type this user\'s PIN');return;}
  plexChoose('');
}
function plexPinGo(){const v=pEl('p_pinv').value; pEl('p_pinv').value=''; plexChoose(v);}
async function plexChoose(pin){
  pMsg('Signing in...');
  const [r,d]=await pPost('/plex/user',{uuid:P.uuid,pin});
  if(!r.ok){pMsg(d.error||'Error');return;}
  pEl('p_pin').style.display='none'; pList([]);
  pMsg('Signed in to '+(d.server||'Plex')+' as '+d.user); setTimeout(refresh,800);
}
refresh();
const W={sel:null,hidden:false,last:''};
const JOIN_TXT={checking:'Checking...',joined:'Joined',wrong_password:'Wrong password',
  not_found:'Network not found',failed:'Failed'};
function bars(sig){const n=sig>=-55?4:sig>=-65?3:sig>=-75?2:1;
  return '▮'.repeat(n)+'▯'.repeat(4-n);}
function wifiRender(w){
  document.getElementById('w_cur').textContent=w.connected_ssid||'Not connected';
  document.getElementById('w_scan').disabled=!!w.scanning;
  document.getElementById('w_scan').textContent=w.scanning?'Scanning...':'Scan';
  const seen=new Map();
  for(const n of w.networks){if(!n.ssid)continue;const o=seen.get(n.ssid);
    if(!o||n.signal>o.signal)seen.set(n.ssid,n);}
  const nets=[...seen.values()].sort((a,b)=>b.signal-a.signal);
  const key=JSON.stringify(nets);
  if(key!==W.last){
    W.last=key;
    const list=document.getElementById('w_list'); list.textContent='';
    for(const n of nets){
      const d=document.createElement('div'); d.className='net'+(n.supported?'':' off');
      const nm=document.createElement('span'); nm.className='nm'; nm.textContent=n.ssid;
      const tag=document.createElement('span'); tag.className='tag';
      tag.textContent=!n.supported?'Unsupported':n.saved?'Saved':n.needs_password?'🔒':'Open';
      const b=document.createElement('span'); b.className='bars'; b.textContent=bars(n.signal);
      d.append(nm,tag,b);
      if(n.supported)d.onclick=()=>wifiForm(n.ssid,false,n);
      list.appendChild(d);
    }
  }
  const m=document.getElementById('w_msg');
  if(w.join){m.textContent=w.join.ssid+': '+(JOIN_TXT[w.join.outcome]||w.join.outcome);}
}
async function wifiPoll(){
  if(document.hidden)return;
  try{const r=await fetch('/wifi'); if(r.ok)wifiRender(await r.json());}catch(e){}
}
function wifiForm(ssid,hidden,n){
  W.sel=ssid; W.hidden=hidden;
  document.getElementById('w_form').style.display='block';
  document.getElementById('w_title').textContent=hidden?'Hidden network':ssid;
  const si=document.getElementById('w_ssid'); si.style.display=hidden?'block':'none'; si.value='';
  const pw=document.getElementById('w_pw'); pw.value='';
  pw.style.display=(hidden||(n&&n.needs_password&&!n.saved))?'block':'none';
}
function wifiCancel(){document.getElementById('w_form').style.display='none';
  document.getElementById('w_pw').value='';}
async function wifiScan(){
  await fetch('/wifi/scan',{method:'POST'}); wifiPoll();
}
async function wifiJoin(){
  const ssid=W.hidden?document.getElementById('w_ssid').value:W.sel;
  const password=document.getElementById('w_pw').value;
  const m=document.getElementById('w_msg');
  const r=await fetch('/wifi/join',{method:'POST',headers:{'Content-Type':'application/json'},
    body:JSON.stringify({ssid,password,hidden:W.hidden})});
  if(r.ok){m.textContent='Joining '+ssid+'...';wifiCancel();}
  else{const d=await r.json();m.textContent=d.error||'Error';}
}
wifiPoll(); setInterval(wifiPoll,2000);
</script></body></html>"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_pin_and_constant_time_compare() {
        let p = random_pin();
        assert_eq!(p.len(), 6);
        assert!(constant_time_eq(b"123456", b"123456"));
        assert!(!constant_time_eq(b"123456", b"123457"));
    }

    fn req(method: &str, path: &str, ct: Option<&str>, body: &str) -> Request {
        Request {
            method: method.into(),
            path: path.into(),
            cookie: None,
            content_type: ct.map(str::to_owned),
            body: body.as_bytes().to_vec(),
        }
    }

    fn route(r: &Request, authed: bool, shared: &Shared) -> (u16, String, Vec<WebSetupEvent>) {
        let (tx, rx) = channel();
        let (code, body) = wifi_route(r, authed, shared, &tx, Instant::now());
        (code, body, rx.try_iter().collect())
    }

    #[test]
    fn ssid_rules() {
        assert!(validate_ssid("Home").is_ok());
        assert!(validate_ssid(&"a".repeat(32)).is_ok());
        assert!(validate_ssid("").is_err());
        assert!(validate_ssid(&"a".repeat(33)).is_err());
        assert!(validate_ssid("bad\nname").is_err());
        assert!(validate_ssid("nul\u{0}").is_err());
    }

    #[test]
    fn password_rules() {
        assert!(validate_password("").is_ok());
        assert!(validate_password("12345678").is_ok());
        assert!(validate_password(&"a".repeat(63)).is_ok());
        assert!(validate_password("short").is_err());
        assert!(validate_password(&"g".repeat(64)).is_err());
        assert!(validate_password(&"A1".repeat(32)).is_ok());
        assert!(validate_password(&"a".repeat(65)).is_err());
        assert!(validate_password("pass\tword1").is_err());
        assert!(validate_password("p\u{e9}ssword12").is_err());
    }

    #[test]
    fn join_event_debug_hides_password() {
        let ev = WebSetupEvent::WifiJoin {
            ssid: "Home".into(),
            password: "hunter2hunter2".into(),
            hidden: false,
        };
        let text = format!("{ev:?}");
        assert!(!text.contains("hunter2"));
        assert!(text.contains("Home"));
    }

    #[test]
    fn wifi_json_has_no_password_field() {
        let shared = Shared::default();
        *shared.wifi.lock().unwrap() = WifiSnapshot {
            connected_ssid: "Home".into(),
            networks: vec![WifiNetwork {
                ssid: "Home".into(),
                signal: -40,
                security: "psk".into(),
                saved: true,
                supported: true,
                needs_password: true,
            }],
            scanning: false,
            join: None,
        };
        let (code, body, _) = route(&req("GET", "/wifi", None, ""), true, &shared);
        assert_eq!(code, 200);
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        let net = &v["networks"][0];
        assert!(net.get("password").is_none() && net.get("psk").is_none());
        assert!(v.get("password").is_none());
    }

    #[test]
    fn wifi_routes_need_auth() {
        let shared = Shared::default();
        let (code, _, events) = route(&req("POST", "/wifi/scan", None, ""), false, &shared);
        assert_eq!(code, 401);
        assert!(events.is_empty());
        assert_eq!(route(&req("GET", "/wifi", None, ""), false, &shared).0, 401);
    }

    #[test]
    fn scan_sends_event() {
        let shared = Shared::default();
        let (code, _, events) = route(&req("POST", "/wifi/scan", None, ""), true, &shared);
        assert_eq!((code, events), (200, vec![WebSetupEvent::WifiScan]));
    }

    #[test]
    fn join_needs_json_content_type_and_valid_body() {
        let shared = Shared::default();
        let good = r#"{"ssid":"Home","password":"12345678"}"#;
        let (code, _, ev) = route(&req("POST", "/wifi/join", None, good), true, &shared);
        assert_eq!((code, ev.len()), (400, 0));
        let text = Some("text/plain");
        assert_eq!(
            route(&req("POST", "/wifi/join", text, good), true, &shared).0,
            400
        );
        let bad = r#"{"ssid":"Home","password":"short"}"#;
        let json = Some("application/json; charset=utf-8");
        assert_eq!(
            route(&req("POST", "/wifi/join", json, bad), true, &shared).0,
            400
        );
        let (code, _, ev) = route(&req("POST", "/wifi/join", json, good), true, &shared);
        assert_eq!(code, 200);
        assert_eq!(
            ev,
            vec![WebSetupEvent::WifiJoin {
                ssid: "Home".into(),
                password: "12345678".into(),
                hidden: false
            }]
        );
    }

    #[test]
    fn join_is_rate_limited() {
        let shared = Shared::default();
        let t0 = Instant::now();
        assert!(shared.allow_join(t0));
        assert!(!shared.allow_join(t0 + Duration::from_secs(1)));
        assert!(shared.allow_join(t0 + JOIN_MIN_GAP));
    }
}
