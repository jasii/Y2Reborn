//! Web Setup's "Sign in with Plex": a plex.tv PIN the owner links on app.plex.tv, then a
//! server, then the Plex Home user who is active. Also switches the user of a stored sign-in.
//!
//! Plex calls run on the request thread (never the UI thread) with no lock held. Tokens stay
//! in memory until the sign-in is saved (0600) and are never sent to the page; PINs are used
//! once and never kept.

use super::{json_error, Request, Shared, WebSetupEvent};
use crate::plex::{self, account, Error};
use reborn_core::video_cast::PlexHomeUser;
use serde::Deserialize;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

/// How long a sign-in PIN waits for the owner.
const PIN_LIFETIME: Duration = Duration::from_secs(5 * 60);
/// Least time between two plex.tv checks of the PIN, however often the page asks.
const CHECK_GAP: Duration = Duration::from_secs(2);
/// Least time between two new PINs.
const START_GAP: Duration = Duration::from_secs(5);
/// Least time between two user choices (each may carry a PIN guess).
const CHOOSE_GAP: Duration = Duration::from_secs(3);

/// The sign-in in progress.
#[derive(Default)]
pub(super) struct PlexFlow {
    pin: Option<(u64, Instant)>,
    last_check: Option<Instant>,
    account_token: String,
    servers: Vec<account::Server>,
    chosen: Option<account::Server>,
    selected: Vec<String>,
    users: Vec<PlexHomeUser>,
    last_start: Option<Instant>,
    last_choose: Option<Instant>,
}

fn ok(value: serde_json::Value) -> (u16, String) {
    (200, value.to_string())
}

fn is_json(req: &Request) -> bool {
    req.content_type
        .as_deref()
        .is_some_and(|c| c.to_ascii_lowercase().starts_with("application/json"))
}

fn too_soon(last: &mut Option<Instant>, gap: Duration, now: Instant) -> bool {
    if last.is_some_and(|t| now.duration_since(t) < gap) {
        return true;
    }
    *last = Some(now);
    false
}

/// A Plex failure as the page sees it: never the token or the PIN.
fn plex_error(e: &Error) -> (u16, String) {
    match e {
        Error::SignInRequired => json_error(403, "Plex refused: wrong PIN or no access"),
        _ => json_error(502, "Could not reach Plex; try again"),
    }
}

fn users_json(users: &[PlexHomeUser], active: &str) -> serde_json::Value {
    users
        .iter()
        .map(|u| {
            serde_json::json!({
                "uuid": u.uuid,
                "title": u.title,
                "admin": u.admin,
                "protected": u.protected,
                "active": u.uuid == active,
            })
        })
        .collect()
}

/// Routes `/plex/*`. Pure over its inputs (plus curl) so it can be tested without TLS.
pub(super) fn route(
    req: &Request,
    authed: bool,
    shared: &Shared,
    tx: &Sender<WebSetupEvent>,
    now: Instant,
) -> (u16, String) {
    if !authed {
        return json_error(401, "Unauthorized");
    }
    let post = req.method == "POST";
    if post && !is_json(req) {
        return json_error(400, "Content-Type must be application/json");
    }
    match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/plex/pin") => start(shared, now),
        ("GET", "/plex/pin") => status(shared, now),
        ("POST", "/plex/server") => choose_server(req, shared),
        ("GET", "/plex/users") => list_users(shared),
        ("POST", "/plex/user") => choose_user(req, shared, tx, now),
        _ => json_error(404, "Not found"),
    }
}

fn start(shared: &Shared, now: Instant) -> (u16, String) {
    let Ok(mut flow) = shared.plex.lock() else {
        return json_error(500, "Busy");
    };
    if too_soon(&mut flow.last_start, START_GAP, now) {
        return json_error(429, "Wait a few seconds before starting again");
    }
    drop(flow);
    let pin = match account::create_pin(shared.curl()) {
        Ok(pin) => pin,
        Err(e) => return plex_error(&e),
    };
    let Ok(mut flow) = shared.plex.lock() else {
        return json_error(500, "Busy");
    };
    let last_start = flow.last_start;
    *flow = PlexFlow {
        pin: Some((pin.id, now)),
        last_start,
        ..PlexFlow::default()
    };
    ok(serde_json::json!({ "auth_url": account::auth_url(&pin.code) }))
}

fn servers_json(servers: &[account::Server]) -> serde_json::Value {
    servers
        .iter()
        .map(|s| serde_json::json!({ "id": s.machine_id, "name": s.name, "owned": s.owned }))
        .collect()
}

fn status(shared: &Shared, now: Instant) -> (u16, String) {
    let Ok(mut flow) = shared.plex.lock() else {
        return json_error(500, "Busy");
    };
    if !flow.account_token.is_empty() {
        return ok(serde_json::json!({ "state": "done", "servers": servers_json(&flow.servers) }));
    }
    let Some((id, started)) = flow.pin else {
        return ok(serde_json::json!({ "state": "idle" }));
    };
    if now.duration_since(started) >= PIN_LIFETIME {
        flow.pin = None;
        return ok(serde_json::json!({ "state": "expired" }));
    }
    if too_soon(&mut flow.last_check, CHECK_GAP, now) {
        return ok(serde_json::json!({ "state": "waiting" }));
    }
    drop(flow);
    let token = match account::check_pin(shared.curl(), id) {
        Ok(Some(token)) => token,
        Ok(None) => return ok(serde_json::json!({ "state": "waiting" })),
        Err(e) => return plex_error(&e),
    };
    let servers = match account::servers(shared.curl(), &token) {
        Ok(list) => list,
        Err(e) => return plex_error(&e),
    };
    let Ok(mut flow) = shared.plex.lock() else {
        return json_error(500, "Busy");
    };
    flow.pin = None;
    flow.account_token = token;
    flow.servers = servers;
    ok(serde_json::json!({ "state": "done", "servers": servers_json(&flow.servers) }))
}

/// A server's machine id: letters and digits (plex.tv's `clientIdentifier`).
fn valid_machine_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn choose_server(req: &Request, shared: &Shared) -> (u16, String) {
    #[derive(Deserialize)]
    struct Body {
        machine_id: String,
        #[serde(default)]
        additional: Vec<String>,
    }
    let Ok(body) = serde_json::from_slice::<Body>(&req.body) else {
        return json_error(400, "Invalid request");
    };
    if !valid_machine_id(&body.machine_id) {
        return json_error(400, "Invalid server");
    }
    let Ok(mut flow) = shared.plex.lock() else {
        return json_error(500, "Busy");
    };
    let Some(server) = flow
        .servers
        .iter()
        .find(|s| s.machine_id == body.machine_id)
        .cloned()
    else {
        return json_error(400, "Sign in with Plex first");
    };
    let account_token = flow.account_token.clone();
    let mut selected = vec![body.machine_id];
    for id in body.additional {
        if !valid_machine_id(&id)
            || selected.contains(&id)
            || !flow.servers.iter().any(|s| s.machine_id == id)
        {
            return json_error(400, "Invalid server selection");
        }
        selected.push(id);
    }
    flow.selected = selected;
    flow.chosen = Some(server);
    drop(flow);
    // An account without a Plex Home has no users to choose: the page then just saves.
    let users = account::home_users(shared.curl(), &account_token).unwrap_or_default();
    let Ok(mut flow) = shared.plex.lock() else {
        return json_error(500, "Busy");
    };
    flow.users = users;
    ok(serde_json::json!({ "users": users_json(&flow.users, "") }))
}

/// The Home users of the sign-in in progress, else of the stored sign-in.
fn list_users(shared: &Shared) -> (u16, String) {
    if let Ok(flow) = shared.plex.lock() {
        if flow.chosen.is_some() {
            return ok(serde_json::json!({ "users": users_json(&flow.users, "") }));
        }
    }
    let Some(creds) = plex::load_credentials(&shared.state_root) else {
        return json_error(400, "Sign in with Plex first");
    };
    match account::home_users(shared.curl(), creds.account_token()) {
        Ok(users) => ok(serde_json::json!({ "users": users_json(&users, &creds.user_uuid) })),
        Err(e) => plex_error(&e),
    }
}

fn parse_choice(body: &[u8]) -> Result<(String, Option<String>), &'static str> {
    #[derive(Deserialize)]
    struct Body {
        #[serde(default)]
        uuid: String,
        #[serde(default)]
        pin: String,
    }
    let body: Body = serde_json::from_slice(body).map_err(|_| "Invalid request")?;
    if !body.uuid.is_empty() && !account::valid_uuid(&body.uuid) {
        return Err("Invalid user");
    }
    if !body.pin.is_empty() && !account::valid_pin(&body.pin) {
        return Err("The PIN is 4 digits");
    }
    Ok((body.uuid, Some(body.pin).filter(|p| !p.is_empty())))
}

fn choose_user(
    req: &Request,
    shared: &Shared,
    tx: &Sender<WebSetupEvent>,
    now: Instant,
) -> (u16, String) {
    let (uuid, pin) = match parse_choice(&req.body) {
        Ok(v) => v,
        Err(msg) => return json_error(400, msg),
    };
    let Ok(mut flow) = shared.plex.lock() else {
        return json_error(500, "Busy");
    };
    if too_soon(&mut flow.last_choose, CHOOSE_GAP, now) {
        return json_error(429, "Wait a few seconds before trying again");
    }
    let selection = flow.selected.clone();
    let pending = flow.chosen.clone().map(|server| {
        let user = flow.users.iter().find(|u| u.uuid == uuid).cloned();
        (server, flow.account_token.clone(), user)
    });
    drop(flow);
    let curl = shared.curl();
    let result = match pending {
        Some((server, account_token, _)) if uuid.is_empty() => {
            Ok(account::credentials_for(&server, &account_token, None))
        }
        Some((server, account_token, Some(user))) => account::sign_in_as(
            curl,
            &account_token,
            &server.machine_id,
            &user,
            pin.as_deref(),
        ),
        Some((_, _, None)) => return json_error(400, "Unknown user"),
        None if uuid.is_empty() => return json_error(400, "Choose a user"),
        None => match plex::load_credentials(&shared.state_root) {
            Some(creds) => account::switch_user(&creds, &uuid, pin.as_deref(), curl),
            None => return json_error(400, "Sign in with Plex first"),
        },
    };
    let mut creds = match result {
        Ok(creds) => creds,
        Err(e) => return plex_error(&e),
    };
    if !selection.is_empty() {
        creds.selected_servers = selection;
    }
    // A Plex account token alone says nothing about reachability from this Y2.
    let verified = plex::probe(&creds, curl);
    if let Some((base, _)) = &verified {
        creds.url.clone_from(base);
    }
    if plex::save_credentials(&shared.state_root, &creds).is_err() {
        return json_error(500, "Could not save the sign-in");
    }
    if let Ok(mut flow) = shared.plex.lock() {
        let last_choose = flow.last_choose;
        *flow = PlexFlow {
            last_choose,
            ..PlexFlow::default()
        };
    }
    let _ = tx.send(WebSetupEvent::PlexSignedIn);
    let user = if creds.user_title.is_empty() {
        "Account owner"
    } else {
        creds.user_title.as_str()
    };
    ok(serde_json::json!({
        "ok": true, "server": creds.server_name, "user": user,
        "reachable": verified.is_some(), "selected": creds.selected_servers.len()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::curl_exchange::test_support::{fake_curl, sandbox};
    use std::sync::mpsc::channel;

    const KEY: &str = concat!("auth", "Token");

    fn req(method: &str, path: &str, json: bool, body: &str) -> Request {
        Request {
            method: method.into(),
            path: path.into(),
            cookie: None,
            content_type: json.then(|| "application/json".to_owned()),
            body: body.as_bytes().to_vec(),
        }
    }

    /// A fake plex.tv: a PIN, its token, one server and a Home with a protected kid.
    fn shared(name: &str) -> Shared {
        let dir = sandbox(name);
        let files = [
            ("pin_new", r#"{"id":7,"code":"c0de"}"#.to_owned()),
            ("pin_done", format!(r#"{{"id":7,"{KEY}":"acct"}}"#)),
            (
                "servers",
                r#"[{"name":"Casa","clientIdentifier":"m1","provides":"server",
                "accessToken":"srv","connections":[{"uri":"https://a.plex.direct:32400",
                "local":true},{"uri":"https://remote.example:32400"}]},
                {"name":"Films","clientIdentifier":"m2","provides":"server"}]"#
                    .to_owned(),
            ),
            (
                "users",
                r#"{"users":[{"uuid":"a-1","title":"Owner","admin":true},
                {"uuid":"k-2","title":"Kid","protected":true}]}"#
                    .to_owned(),
            ),
            ("switch", format!(r#"{{"{KEY}":"kid"}}"#)),
        ];
        for (file, body) in files {
            std::fs::write(dir.join(file), body).expect("fixture");
        }
        let script = format!(
            r#"cfg=$(cat); d='{d}'
case "$cfg" in
  *pins?strong*) cat "$d/pin_new" ;;
  *pins/7*) cat "$d/pin_done" ;;
  *switch*) cat "$d/switch" ;;
  *home/users*) cat "$d/users" ;;
  *resources*) cat "$d/servers" ;;
  *a.plex.direct*) exit 28 ;;
  *remote.example*) printf '{{"MediaContainer":{{"machineIdentifier":"m1"}}}}' ;;
esac
printf '\n200'"#,
            d = dir.display()
        );
        Shared {
            curl: fake_curl(&dir, &script),
            state_root: dir,
            ..Shared::default()
        }
    }

    fn run(r: &Request, shared: &Shared, now: Instant) -> (u16, String, Vec<WebSetupEvent>) {
        let (tx, rx) = channel();
        let (code, body) = route(r, true, shared, &tx, now);
        (code, body, rx.try_iter().collect())
    }

    #[test]
    fn plex_routes_need_auth_and_json() {
        let shared = Shared::default();
        let (tx, _rx) = channel();
        let now = Instant::now();
        let get = req("GET", "/plex/pin", false, "");
        assert_eq!(route(&get, false, &shared, &tx, now).0, 401);
        let text = req("POST", "/plex/pin", false, "{}");
        assert_eq!(route(&text, true, &shared, &tx, now).0, 400);
        let bad_id = req("POST", "/plex/server", true, r#"{"machine_id":"../x"}"#);
        assert_eq!(route(&bad_id, true, &shared, &tx, now).0, 400);
        let bad_pin = req("POST", "/plex/user", true, r#"{"uuid":"k-2","pin":"12a4"}"#);
        assert_eq!(route(&bad_pin, true, &shared, &tx, now).0, 400);
        let bad_uuid = req("POST", "/plex/user", true, r#"{"uuid":"a/b"}"#);
        assert_eq!(route(&bad_uuid, true, &shared, &tx, now).0, 400);
        let no_flow = req("POST", "/plex/server", true, r#"{"machine_id":"m1"}"#);
        assert_eq!(route(&no_flow, true, &shared, &tx, now).0, 400);
    }

    #[test]
    fn pin_sign_in_picks_a_server_and_a_protected_user() {
        let shared = shared("ws-plex-flow");
        let t0 = Instant::now();
        let (code, body, _) = run(&req("POST", "/plex/pin", true, "{}"), &shared, t0);
        assert_eq!(code, 200, "{body}");
        assert!(
            body.contains("app.plex.tv/auth") && body.contains("c0de"),
            "{body}"
        );
        let again = run(&req("POST", "/plex/pin", true, "{}"), &shared, t0);
        assert_eq!(again.0, 429, "a new PIN is rate limited");

        let (code, body, _) = run(&req("GET", "/plex/pin", false, ""), &shared, t0);
        assert_eq!(code, 200);
        assert!(
            body.contains(r#""state":"done""#) && body.contains("Casa"),
            "{body}"
        );
        assert!(
            !body.contains("acct") && !body.contains("srv"),
            "no token: {body}"
        );

        let bad = req(
            "POST",
            "/plex/server",
            true,
            r#"{"machine_id":"m1","additional":["unknown"]}"#,
        );
        assert_eq!(run(&bad, &shared, t0).0, 400);
        let pick = req(
            "POST",
            "/plex/server",
            true,
            r#"{"machine_id":"m1","additional":["m2"]}"#,
        );
        let (code, body, _) = run(&pick, &shared, t0);
        assert_eq!(code, 200);
        assert!(
            body.contains("Kid") && body.contains(r#""protected":true"#),
            "{body}"
        );

        let kid = req("POST", "/plex/user", true, r#"{"uuid":"k-2","pin":"1234"}"#);
        let (code, body, events) = run(&kid, &shared, t0);
        assert_eq!(code, 200, "{body}");
        assert_eq!(events, vec![WebSetupEvent::PlexSignedIn]);
        let saved = plex::load_credentials(&shared.state_root).expect("saved");
        assert_eq!(saved.account_token, "acct");
        assert_eq!(saved.user_uuid, "k-2");
        assert_eq!(saved.machine_id, "m1");
        assert_eq!(saved.connections.len(), 2);
        assert_eq!(saved.selected_servers, ["m1", "m2"]);
        assert_eq!(saved.url, "https://remote.example:32400");
        let file = std::fs::read_to_string(shared.state_root.join(plex::STATE_FILE)).expect("file");
        assert!(!file.contains("1234"), "the PIN is never stored");

        let soon = req("POST", "/plex/user", true, r#"{"uuid":"k-2"}"#);
        assert_eq!(run(&soon, &shared, t0).0, 429, "choices are rate limited");
        let later = t0 + CHOOSE_GAP;
        let (code, body, _) = run(&req("GET", "/plex/users", false, ""), &shared, later);
        assert_eq!(code, 200);
        assert!(body.contains(r#""active":true"#), "{body}");
    }

    #[test]
    fn an_unused_pin_expires() {
        let shared = shared("ws-plex-expire");
        let t0 = Instant::now();
        assert_eq!(
            run(&req("POST", "/plex/pin", true, "{}"), &shared, t0).0,
            200
        );
        let late = t0 + PIN_LIFETIME;
        let (_, body, _) = run(&req("GET", "/plex/pin", false, ""), &shared, late);
        assert!(body.contains("expired"), "{body}");
    }
}
