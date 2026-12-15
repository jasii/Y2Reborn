//! Reading and changing the networking settings of a saved service without knowing its
//! credentials type: Web Setup edits addresses and headers of a service that is already
//! connected, and the saved sign-in (token, key, password hash) is left exactly as it is.
//!
//! Every service keeps its [`Endpoints`] flattened into its credentials object, next to the
//! legacy `url`/`alt_url` pair. This module edits that object as plain JSON.

use crate::curl_exchange::{self, write_private};
use crate::endpoints::{self, Endpoints, Header};
use crate::subsonic::Error;
use serde_json::{Map, Value};
use std::fs;
use std::path::Path;

const PROBE_TIMEOUT_SECONDS: u32 = 4;
const PROBE_MAX_BYTES: usize = 64 * 1024;

/// Where a service keeps its credentials: the state file, and the key of the credentials
/// object inside it (`None`: the file is the credentials).
fn place(service: &str) -> Option<(&'static str, Option<&'static str>)> {
    Some(match service {
        "plex" => (crate::plex::STATE_FILE, None),
        "jellyfin" => (crate::jellyfin::STATE_FILE, None),
        "immich" => (crate::immich::STATE_FILE, None),
        "audiobookshelf" => (
            crate::audiobookshelf_account::STATE_FILE,
            Some("credentials"),
        ),
        "navidrome" => (crate::navidrome::STATE_FILE, Some("credentials")),
        _ => return None,
    })
}

/// The services whose settings can be edited here.
pub fn editable(service: &str) -> bool {
    place(service).is_some()
}

fn creds_object<'a>(root: &'a mut Value, key: Option<&str>) -> Option<&'a mut Map<String, Value>> {
    match key {
        Some(key) => root.get_mut(key)?.as_object_mut(),
        None => root.as_object_mut(),
    }
}

fn load(root: &Path, service: &str) -> Option<(Value, &'static str, Option<&'static str>)> {
    let (file, key) = place(service)?;
    let bytes = fs::read(root.join(file)).ok()?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    Some((value, file, key))
}

/// The settings of the signed-in `service`, or `None` when it isn't signed in. An old file
/// that only has `url`/`alt_url` gives that pair as the external addresses.
pub fn read(root: &Path, service: &str) -> Option<Endpoints> {
    let (mut value, _, key) = load(root, service)?;
    let object = creds_object(&mut value, key)?;
    let url = object
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let alt = object.get("alt_url").and_then(Value::as_str);
    let typed: Endpoints = serde_json::from_value(Value::Object(object.clone())).ok()?;
    let ep = typed.or_legacy(url, alt);
    (!ep.external.is_empty()).then_some(ep)
}

/// Save `endpoints` for the signed-in `service`: the typed fields, and the first two external
/// addresses as the `url`/`alt_url` an older build reads. A service that was never signed in
/// is left alone.
pub fn write(root: &Path, service: &str, endpoints: &Endpoints) -> Result<(), String> {
    endpoints.validate()?;
    let Some((mut value, file, key)) = load(root, service) else {
        return Err("Connect the service first".into());
    };
    let object = creds_object(&mut value, key).ok_or("Connect the service first")?;
    let (url, alt_url) = endpoints.legacy_pair();
    object.insert("url".into(), Value::String(url));
    match alt_url {
        Some(alt) => object.insert("alt_url".into(), Value::String(alt)),
        None => object.remove("alt_url"),
    };
    for field in ["auto_switch", "local", "external", "headers"] {
        object.remove(field);
    }
    let typed = endpoints.for_state();
    if typed != Endpoints::default() {
        if let Ok(Value::Object(fields)) = serde_json::to_value(&typed) {
            object.extend(fields);
        }
    }
    let data = serde_json::to_vec_pretty(&value).map_err(|e| e.to_string())?;
    write_private(&root.join(file), &data).map_err(|e| format!("Could not save: {e}"))
}

/// A header as the page sends it: no value means "keep the saved value of this name".
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct HeaderEdit {
    pub name: String,
    #[serde(default)]
    pub value: Option<String>,
}

/// The headers after an edit. A saved value is never sent to the page, so the page can't send
/// it back: a header with no value keeps what is saved under that name (case-insensitive), and
/// one that is new needs a value.
pub fn merge_headers(saved: &[Header], edits: &[HeaderEdit]) -> Result<Vec<Header>, String> {
    edits
        .iter()
        .map(|edit| {
            let name = edit.name.trim().to_owned();
            let value = match edit.value.as_deref().filter(|v| !v.is_empty()) {
                Some(value) => value.to_owned(),
                None => saved
                    .iter()
                    .find(|h| h.name.eq_ignore_ascii_case(&name))
                    .map(|h| h.value.clone())
                    .ok_or_else(|| format!("Enter a value for the {name} header"))?,
            };
            Ok(Header { name, value })
        })
        .collect()
}

/// Result of probing a service's ordered addresses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeOutcome {
    pub ok: bool,
    pub address: Option<String>,
    pub kind: Option<endpoints::Kind>,
    pub version: Option<String>,
    pub error: Option<String>,
    pub tried: Vec<Value>,
}

/// Probe `ep`'s addresses in order from this player, returning the first working one and its
/// server version.
pub fn probe_endpoints(curl: &str, name: &str, ep: &Endpoints, ssid: Option<&str>) -> ProbeOutcome {
    let headers = ep.header_lines();
    let mut tried = Vec::new();
    let mut urls = ep.ordered(ssid).into_iter().peekable();
    while let Some(url) = urls.next() {
        match probe_one(curl, name, &url, &headers, urls.peek().is_none()) {
            Ok(version) => {
                let kind = ep.kind(&url);
                tried.push(serde_json::json!({ "url": url, "ok": true }));
                return ProbeOutcome {
                    ok: true,
                    address: Some(url),
                    kind,
                    version: Some(version),
                    error: None,
                    tried,
                };
            }
            Err(why) => tried.push(serde_json::json!({ "url": url, "ok": false, "error": why })),
        }
    }
    let error = tried
        .last()
        .and_then(|t| t.get("error").and_then(Value::as_str))
        .unwrap_or("No address to try")
        .to_owned();
    ProbeOutcome {
        ok: false,
        address: None,
        kind: None,
        version: None,
        error: Some(error),
        tried,
    }
}

/// What a service answers without signing in, and how to read its version.
pub(crate) fn probe_request(name: &str) -> (&'static str, fn(&Value) -> Option<String>) {
    fn text(v: Option<&Value>) -> Option<String> {
        v.and_then(Value::as_str).map(str::to_owned)
    }
    match name {
        "plex" => ("/identity", |v| {
            text(v.get("MediaContainer").and_then(|m| m.get("version")))
        }),
        "jellyfin" => ("/System/Info/Public", |v| text(v.get("Version"))),
        "immich" => ("/api/server/version", |v| {
            let n = |k: &str| v.get(k).and_then(Value::as_u64);
            Some(format!("{}.{}.{}", n("major")?, n("minor")?, n("patch")?))
        }),
        "audiobookshelf" => ("/status", |v| text(v.get("serverVersion"))),
        _ => ("/rest/ping?u=y2&v=1.16.1&c=y2reborn&f=json", |v| {
            let r = v.get("subsonic-response")?;
            text(r.get("serverVersion")).or_else(|| text(r.get("version")))
        }),
    }
}

fn why_not(error: &Error) -> &'static str {
    match error {
        Error::Dns => "Could not find that host",
        Error::Timeout => "Timed out",
        Error::Tls => "Secure connection failed",
        _ => "Could not connect",
    }
}

/// Ask one address who it is. The reason it failed never carries an address or a header.
fn probe_one(
    curl: &str,
    name: &str,
    base: &str,
    headers: &[String],
    retry: bool,
) -> Result<String, String> {
    let (path, version) = probe_request(name);
    let mut all = vec!["Accept: application/json".to_owned()];
    all.extend(headers.iter().cloned());
    let url = format!("{base}{path}");
    let exchange = if retry {
        curl_exchange::check
    } else {
        curl_exchange::request
    };
    let (status, body) = exchange(
        curl,
        "GET",
        &url,
        &all,
        None,
        PROBE_MAX_BYTES,
        PROBE_TIMEOUT_SECONDS,
    )
    .map_err(|e| why_not(&e).to_owned())?;
    match status {
        200..=299 => serde_json::from_slice::<Value>(&body)
            .ok()
            .and_then(|v| version(&v))
            .ok_or_else(|| "That address answered, but not with this service".to_owned()),
        401 | 403 => Err("The address refused access. Check the custom headers".into()),
        other => Err(format!("The server answered with error {other}")),
    }
}

#[cfg(test)]
#[path = "net_state_tests.rs"]
mod tests;
