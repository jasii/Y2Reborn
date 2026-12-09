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
use serde::Deserialize;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

pub const DEFAULT_PORT: u16 = 8443;
const CERT_FILE: &str = "state/web_setup_cert.pem";
const KEY_FILE: &str = "state/web_setup_key.pem";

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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WebSetupEvent {
    Saved(Service),
    Forget(Service),
}

pub struct Server {
    pub address: String,
    pub code: String,
    pub events: Receiver<WebSetupEvent>,
    stop: Arc<AtomicBool>,
    status: Arc<Mutex<ServiceStatus>>,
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
        let status = Arc::new(Mutex::new(initial_status));
        let (tx, rx) = channel();

        let stop_bg = Arc::clone(&stop);
        let status_bg = Arc::clone(&status);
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
                    status_bg,
                    tx,
                );
            })
            .map_err(|e| format!("Web Setup thread failed: {e}"))?;

        Ok(Self {
            address,
            code,
            events: rx,
            stop,
            status,
        })
    }

    pub fn update_status(&self, next: ServiceStatus) {
        if let Ok(mut guard) = self.status.lock() {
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
    status: Arc<Mutex<ServiceStatus>>,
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
                let st_c = Arc::clone(&status);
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
    status: &Mutex<ServiceStatus>,
    tx: &Sender<WebSetupEvent>,
) {
    let Some((method, path, cookie, body)) = read_http_request(stream) else {
        return;
    };
    let authed = cookie.as_deref().is_some_and(|c| {
        c.split(';')
            .any(|p| p.trim() == format!("y2_setup={session_token}"))
    });

    if method == "POST" && path == "/login" {
        #[derive(Deserialize)]
        struct PinBody {
            pin: String,
        }
        let Ok(parsed) = serde_json::from_slice::<PinBody>(&body) else {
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

    if !authed {
        write_json(stream, 401, r#"{"error":"Unauthorized"}"#, None);
        return;
    }

    if method == "GET" && path == "/status" {
        let st = status.lock().map(|g| g.clone()).unwrap_or_default();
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
            match save_service(import_root, svc_name, &body) {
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

fn read_http_request(
    stream: &mut openssl::ssl::SslStream<TcpStream>,
) -> Option<(String, String, Option<String>, Vec<u8>)> {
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
            }
        }
    }
    let mut body = vec![0u8; content_len];
    if content_len > 0 && reader.read_exact(&mut body).is_err() {
        return None;
    }
    Some((method, path, cookie, body))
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
</style></head><body>
<h1>Y2Reborn Service Setup</h1>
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
refresh();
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
}
