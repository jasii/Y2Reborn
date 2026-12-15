//! Web Setup's networking: what addresses and headers a connected service uses, saving them,
//! and testing them from the Y2 (the page can't, a phone is not on the same network).
//!
//! Saved header values are secrets: the page gets the names only, and an edit that leaves a
//! value empty keeps the saved one.

mod check;

use super::{json_error, Request, Service, Shared, WebSetupEvent};
use crate::endpoints::{self, Endpoints, Local};
use crate::net_state::{self, HeaderEdit};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

/// Least time between two connection tests, however often the page asks.
const TEST_GAP: Duration = Duration::from_secs(2);

pub(super) const NAMES: [&str; 5] = ["plex", "jellyfin", "immich", "audiobookshelf", "navidrome"];

fn service_of(name: &str) -> Option<Service> {
    Some(match name {
        "plex" => Service::Plex,
        "jellyfin" => Service::Jellyfin,
        "immich" => Service::Immich,
        "audiobookshelf" => Service::Audiobookshelf,
        "navidrome" => Service::Navidrome,
        _ => return None,
    })
}

/// What the page edits.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Form {
    auto_switch: Option<bool>,
    local: Option<Local>,
    external: Vec<String>,
    headers: Vec<HeaderEdit>,
}

/// The settings a form means, on top of what is saved: headers keep their saved values.
fn endpoints_from(form: Form, saved: &Endpoints) -> Result<Endpoints, String> {
    let local = form
        .local
        .map(|l| Local {
            ssid: l.ssid.trim().to_owned(),
            url: endpoints::trim_url(&l.url),
        })
        .filter(|l| !(l.ssid.is_empty() && l.url.is_empty()));
    if let Some(l) = &local {
        if l.url.is_empty() {
            return Err("Enter the local connection address".into());
        }
    }
    let external: Vec<String> = form
        .external
        .iter()
        .map(|u| endpoints::trim_url(u))
        .filter(|u| !u.is_empty())
        .collect();
    if external.is_empty() {
        return Err("Enter the primary address".into());
    }
    let ep = Endpoints {
        auto_switch: form.auto_switch.unwrap_or(true),
        local,
        external,
        headers: net_state::merge_headers(&saved.headers, &form.headers)?,
    };
    ep.validate()?;
    Ok(ep)
}

/// One service's settings for the page: header names only, never their values.
fn view(name: &str, ep: &Endpoints) -> Value {
    let current = endpoints::current_address(name).map(|url| {
        let kind = ep.kind(&url).map(endpoints::Kind::as_str);
        json!({ "url": url, "kind": kind })
    });
    json!({
        "auto_switch": ep.auto_switch,
        "local": ep.local,
        "external": ep.external,
        "headers": ep.headers.iter().map(|h| h.name.as_str()).collect::<Vec<_>>(),
        "current": current,
    })
}

/// `{service: settings}` for every connected service that has settings to edit.
pub(super) fn status(shared: &Shared) -> Value {
    let all = NAMES.iter().filter_map(|name| {
        let ep = net_state::read(&shared.state_root, name)?;
        Some(((*name).to_owned(), view(name, &ep)))
    });
    Value::Object(all.collect())
}

fn is_json(req: &Request) -> bool {
    req.content_type
        .as_deref()
        .is_some_and(|c| c.to_ascii_lowercase().starts_with("application/json"))
}

/// Routes `POST /net/<service>` and `POST /test/<service>`; `None` for any other path.
pub(super) fn route(
    req: &Request,
    shared: &Shared,
    tx: &Sender<WebSetupEvent>,
    now: Instant,
) -> Option<(u16, String)> {
    if req.method != "POST" {
        return None;
    }
    if let Some(name) = req.path.strip_prefix("/check/") {
        return Some(check::route(name, req, shared, now));
    }
    let (saving, name) = match (
        req.path.strip_prefix("/net/"),
        req.path.strip_prefix("/test/"),
    ) {
        (Some(name), _) => (true, name),
        (_, Some(name)) => (false, name),
        _ => return None,
    };
    let Some(service) = service_of(name) else {
        return Some(json_error(404, "Unknown service"));
    };
    if !is_json(req) {
        return Some(json_error(415, "Expected JSON"));
    }
    let Some(saved) = net_state::read(&shared.state_root, name) else {
        return Some(json_error(409, "Connect this service first"));
    };
    let form: Form = if req.body.is_empty() {
        Form::default()
    } else {
        match serde_json::from_slice(&req.body) {
            Ok(form) => form,
            Err(_) => return Some(json_error(400, "Invalid request")),
        }
    };
    if saving {
        return Some(save(shared, tx, service, name, form, &saved));
    }
    let ep = if req.body.is_empty() {
        saved
    } else {
        match endpoints_from(form, &saved) {
            Ok(ep) => ep,
            Err(why) => return Some(json_error(400, &why)),
        }
    };
    Some(test(shared, name, &ep, now))
}

fn save(
    shared: &Shared,
    tx: &Sender<WebSetupEvent>,
    service: Service,
    name: &str,
    form: Form,
    saved: &Endpoints,
) -> (u16, String) {
    let ep = match endpoints_from(form, saved) {
        Ok(ep) => ep,
        Err(why) => return json_error(400, &why),
    };
    if let Err(why) = net_state::write(&shared.state_root, name, &ep) {
        return json_error(500, &why);
    }
    endpoints::forget_address(name);
    let _ = tx.send(WebSetupEvent::NetSaved(service));
    (
        200,
        json!({ "ok": true, "net": view(name, &ep) }).to_string(),
    )
}

fn test(shared: &Shared, name: &str, ep: &Endpoints, now: Instant) -> (u16, String) {
    if let Some(error) = limit(shared, now) {
        return error;
    }
    // Only use the saved token with the saved server. An edited address gets a
    // public identity check until explicitly saved.
    if name == "plex" {
        if let Some(creds) = crate::plex::load_credentials(&shared.state_root) {
            if !creds.machine_id.is_empty() && creds.endpoints() == *ep {
                let reply = match crate::plex::probe(&creds, shared.curl()) {
                    Some((address, reach)) => json!({
                        "ok": true, "address": address, "route": reach.label(),
                        "kind": ep.kind(&address).map(endpoints::Kind::as_str),
                    }),
                    None => json!({
                        "ok": false,
                        "error":
                            "No address verified this Plex server. Check its address and token."
                    }),
                };
                return (200, reply.to_string());
            }
        }
    }
    let ssid = crate::wifi::current_ssid();
    let res = net_state::probe_endpoints(shared.curl(), name, ep, ssid.as_deref());
    let reply = if res.ok {
        json!({
            "ok": true,
            "address": res.address,
            "kind": res.kind.map(endpoints::Kind::as_str),
            "version": res.version,
            "tried": res.tried,
        })
    } else {
        json!({
            "ok": false,
            "error": res.error,
            "tried": res.tried,
        })
    };
    (200, reply.to_string())
}

fn limit(shared: &Shared, now: Instant) -> Option<(u16, String)> {
    let mut last = shared.last_test.lock().unwrap_or_else(|e| e.into_inner());
    if last.is_some_and(|t| now.duration_since(t) < TEST_GAP) {
        return Some(json_error(429, "Wait a moment before testing again"));
    }
    *last = Some(now);
    None
}

#[cfg(test)]
#[path = "net_tests.rs"]
mod tests;
