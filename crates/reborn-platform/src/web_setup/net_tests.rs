use super::*;
use crate::curl_exchange::test_support::{fake_curl, sandbox};
use std::fs;
use std::path::Path;
use std::sync::mpsc::channel;

fn req(path: &str, body: &str) -> Request {
    Request {
        method: "POST".into(),
        path: path.into(),
        cookie: None,
        content_type: Some("application/json".into()),
        body: body.as_bytes().to_vec(),
    }
}

fn shared(root: &Path, curl: &str) -> Shared {
    Shared {
        state_root: root.to_path_buf(),
        curl: curl.into(),
        ..Shared::default()
    }
}

fn connected(name: &str) -> (std::path::PathBuf, Shared) {
    let dir = sandbox(name);
    fs::create_dir_all(dir.join("state")).expect("state");
    fs::write(
        dir.join("state/jellyfin.json"),
        r#"{"url":"https://up.example","alt_url":"https://down.example","user_id":"u","access_token":"TOKEN"}"#,
    )
    .expect("state file");
    let curl = fake_curl(
        &dir,
        &format!(
            "cfg=$(cat)\ncase \"$cfg\" in *down.example*) exit 7;; esac\n\
             printf '%s' \"$cfg\" > '{}/last'\n\
             printf '{{\"Version\":\"10.9.1\"}}\\n200'",
            dir.display()
        ),
    );
    let shared = shared(&dir, &curl);
    (dir, shared)
}

fn run(shared: &Shared, request: &Request) -> (u16, Value, Vec<WebSetupEvent>) {
    let (tx, rx) = channel();
    let (code, body) = route(request, shared, &tx, Instant::now()).expect("a net route");
    (
        code,
        serde_json::from_str(&body).expect("json"),
        rx.try_iter().collect(),
    )
}

#[test]
fn status_lists_connected_services_with_header_names_only() {
    let (dir, shared) = connected("status");
    let mut ep = net_state::read(&dir, "jellyfin").unwrap();
    ep.headers = vec![endpoints::Header {
        name: "X-Access".into(),
        value: "HIDDEN".into(),
    }];
    net_state::write(&dir, "jellyfin", &ep).unwrap();
    let status = status(&shared);
    assert_eq!(status["jellyfin"]["external"][0], "https://up.example");
    assert_eq!(status["jellyfin"]["headers"][0], "X-Access");
    assert!(status.get("plex").is_none());
    assert!(!status.to_string().contains("HIDDEN"));
}

#[test]
fn saving_writes_the_state_keeps_header_values_and_tells_the_app() {
    let (dir, shared) = connected("save");
    let mut ep = net_state::read(&dir, "jellyfin").unwrap();
    ep.headers = vec![endpoints::Header {
        name: "X-Access".into(),
        value: "HIDDEN".into(),
    }];
    net_state::write(&dir, "jellyfin", &ep).unwrap();
    let body = r#"{"auto_switch":false,
        "local":{"ssid":"Home","url":"http://192.168.1.5:8096/"},
        "external":["https://new.example/","https://old.example"],
        "headers":[{"name":"x-access"},{"name":"X-Extra","value":"v2"}]}"#;
    let (code, reply, events) = run(&shared, &req("/net/jellyfin", body));
    assert_eq!(code, 200, "{reply}");
    assert_eq!(events, vec![WebSetupEvent::NetSaved(Service::Jellyfin)]);
    let saved = net_state::read(&dir, "jellyfin").unwrap();
    assert!(!saved.auto_switch);
    assert_eq!(saved.local.as_ref().unwrap().url, "http://192.168.1.5:8096");
    assert_eq!(
        saved.external,
        ["https://new.example", "https://old.example"]
    );
    assert_eq!(saved.headers[0].value, "HIDDEN");
    assert_eq!(saved.headers[1].value, "v2");
    assert!(!reply.to_string().contains("HIDDEN") && !reply.to_string().contains("v2"));
    let file = fs::read_to_string(dir.join("state/jellyfin.json")).unwrap();
    assert!(file.contains("TOKEN") && file.contains("\"url\": \"https://new.example\""));
}

#[test]
fn bad_forms_are_refused_and_nothing_changes() {
    let (dir, shared) = connected("bad");
    let before = fs::read_to_string(dir.join("state/jellyfin.json")).unwrap();
    for body in [
        r#"{"external":[]}"#,
        r#"{"external":["ftp://nope"]}"#,
        r#"{"external":["https://a.example"],"local":{"ssid":"Home","url":""}}"#,
        r#"{"external":["https://a.example"],"local":{"ssid":"","url":"http://h"}}"#,
        r#"{"external":["https://a.example"],"headers":[{"name":"Host","value":"x"}]}"#,
        r#"{"external":["https://a.example"],"headers":[{"name":"X-New"}]}"#,
        r#"{"external":["https://a.example"],"headers":[{"name":"X-A","value":"a\nb"}]}"#,
        "not json",
    ] {
        let (code, _, events) = run(&shared, &req("/net/jellyfin", body));
        assert_eq!(code, 400, "{body}");
        assert!(events.is_empty());
    }
    assert_eq!(
        fs::read_to_string(dir.join("state/jellyfin.json")).unwrap(),
        before
    );
}

#[test]
fn a_service_that_is_not_connected_or_not_known_is_refused() {
    let (_, shared) = connected("refuse");
    let (code, ..) = run(
        &shared,
        &req("/net/plex", r#"{"external":["https://a.example"]}"#),
    );
    assert_eq!(code, 409);
    let (code, ..) = run(&shared, &req("/net/radio", "{}"));
    assert_eq!(code, 404);
    let mut plain = req("/net/jellyfin", "{}");
    plain.content_type = Some("text/plain".into());
    assert_eq!(run(&shared, &plain).0, 415);
    let mut get = req("/net/jellyfin", "");
    get.method = "GET".into();
    assert!(route(&get, &shared, &channel().0, Instant::now()).is_none());
}

#[test]
fn a_test_tries_the_addresses_in_order_and_names_the_one_that_answered() {
    let (dir, shared) = connected("test");
    let body = r#"{"external":["https://down.example","https://up.example"],
        "headers":[{"name":"X-Key","value":"sent"}]}"#;
    let (code, reply, events) = run(&shared, &req("/test/jellyfin", body));
    assert_eq!((code, &reply["ok"]), (200, &Value::Bool(true)), "{reply}");
    assert_eq!(reply["address"], "https://up.example");
    assert_eq!(reply["kind"], "backup");
    assert_eq!(reply["version"], "10.9.1");
    assert_eq!(reply["tried"][0]["ok"], false);
    assert!(events.is_empty(), "a test saves nothing");
    let sent = fs::read_to_string(dir.join("last")).unwrap();
    assert!(sent.contains("X-Key: sent") && sent.contains("/System/Info/Public"));
}

#[test]
fn a_test_with_no_form_uses_the_saved_settings() {
    let (_, shared) = connected("saved");
    let (_, reply, _) = run(&shared, &req("/test/jellyfin", ""));
    assert_eq!(reply["ok"], true);
    assert_eq!(reply["address"], "https://up.example");
    assert_eq!(reply["kind"], "primary");
}

#[test]
fn a_failed_test_says_why_without_the_address_or_headers() {
    let (_, shared) = connected("fail");
    let body =
        r#"{"external":["https://down.example"],"headers":[{"name":"X-Key","value":"SECRET"}]}"#;
    let (code, reply, _) = run(&shared, &req("/test/jellyfin", body));
    assert_eq!(code, 200);
    assert_eq!(reply["ok"], false);
    assert_eq!(reply["error"], "Could not connect");
    assert!(!reply["error"].to_string().contains("SECRET"));
}

#[test]
fn a_page_that_is_not_the_service_is_not_a_connection() {
    let (dir, mut shared) = connected("html");
    shared.curl = fake_curl(&dir, "cat >/dev/null; printf '<html>login</html>\\n200'");
    let (_, reply, _) = run(&shared, &req("/test/jellyfin", ""));
    assert_eq!(reply["ok"], false);
    assert!(reply["error"]
        .as_str()
        .unwrap()
        .contains("not with this service"));
    shared.curl = fake_curl(&dir, "cat >/dev/null; printf '\\n403'");
    shared.last_test = Default::default();
    let (_, reply, _) = run(&shared, &req("/test/jellyfin", ""));
    assert!(reply["error"].as_str().unwrap().contains("custom headers"));
}

#[test]
fn tests_are_rate_limited() {
    let (_, shared) = connected("rate");
    assert_eq!(run(&shared, &req("/test/jellyfin", "")).0, 200);
    assert_eq!(run(&shared, &req("/test/jellyfin", "")).0, 429);
}

#[test]
fn every_service_can_say_its_version() {
    let cases = [
        (
            "plex",
            r#"{"MediaContainer":{"version":"1.40.1"}}"#,
            "1.40.1",
        ),
        ("jellyfin", r#"{"Version":"10.9.1"}"#, "10.9.1"),
        ("immich", r#"{"major":1,"minor":118,"patch":2}"#, "1.118.2"),
        ("audiobookshelf", r#"{"serverVersion":"2.9.0"}"#, "2.9.0"),
        (
            "navidrome",
            r#"{"subsonic-response":{"status":"failed","version":"1.16.1","serverVersion":"0.52.5"}}"#,
            "0.52.5",
        ),
    ];
    for (name, body, version) in cases {
        let value: Value = serde_json::from_str(body).unwrap();
        assert_eq!(
            net_state::probe_request(name).1(&value).as_deref(),
            Some(version),
            "{name}"
        );
    }
}

#[test]
fn unsaved_audiobookshelf_login_checks_library_access_without_importing() {
    let dir = sandbox("setup-login");
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audiobookshelf");
    let curl = fake_curl(
        &dir,
        &format!(
            r#"
cfg=$(cat)
case "$cfg" in *X-Check*secret-header*) ;; *) exit 7;; esac
case "$cfg" in
  */status*) reply=status ;;
  */login*correct-secret*) reply=login ;;
  */login*) printf 'bad-secret\n401'; exit 0 ;;
  */api/libraries*eyJaccess*) reply=libraries ;;
  *) exit 7 ;;
esac
cat '{}/'$reply.json
printf '\n200'
"#,
            fixtures.display()
        ),
    );
    let request = |password: &str| {
        req(
            "/check/audiobookshelf",
            &json!({
                "url":"https://abs.example", "user":"reader","password":password,
                "headers":{"X-Check":"secret-header"}
            })
            .to_string(),
        )
    };
    for (password, expected) in [("correct-secret", 200), ("bad-secret", 400)] {
        let server = shared(&dir, &curl);
        let (code, reply, events) = run(&server, &request(password));
        assert_eq!(code, expected, "{reply}");
        if code == 400 {
            assert!(reply["error"].as_str().unwrap().contains("username"));
        }
        assert!(events.is_empty());
        assert!(!dir.join("state").exists());
        assert!(!reply.to_string().contains("secret"));
        assert!(!reply.to_string().contains("eyJaccess"));
        assert_eq!(run(&server, &request(password)).0, 429);
    }
}

#[test]
fn check_requires_a_complete_form_and_json() {
    let server = Shared::default();
    let mut r = req(
        "/check/audiobookshelf",
        r#"{"url":"https://abs.example","user":"reader"}"#,
    );
    r.content_type = None;
    assert_eq!(run(&server, &r).0, 415);
    r.content_type = Some("application/json".into());
    let (code, reply, events) = run(&server, &r);
    assert_eq!(code, 400);
    assert!(reply["error"].as_str().unwrap().contains("password"));
    assert!(events.is_empty());
}

#[test]
fn saved_plex_probe_checks_fallback_identity_but_never_sends_tokens_to_edits() {
    let dir = sandbox("setup-plex-addresses");
    fs::create_dir_all(dir.join("state")).unwrap();
    let raw = r#"{"url":"https://bridge.example","token":"secret-token","machine_id":"m1",
        "connections":[{"uri":"https://bridge.example","local":true},
                       {"uri":"https://remote.example"}]}"#;
    fs::write(dir.join("state/plex.json"), raw).unwrap();
    let curl = fake_curl(
        &dir,
        r#"cfg=$(cat)
case "$cfg" in
  *bridge.example*) exit 28 ;;
  *remote.example*secret-token*) printf '{"MediaContainer":{"machineIdentifier":"m1"}}\n200' ;;
  *edited.example*secret-token*) exit 7 ;;
  *edited.example*) printf '{"MediaContainer":{"version":"1.4"}}\n200' ;;
  *) exit 7 ;;
esac"#,
    );
    let request = |url: &str| {
        req(
            "/test/plex",
            &json!({"external":[url],"auto_switch":true}).to_string(),
        )
    };
    let (_, result, events) = run(&shared(&dir, &curl), &request("https://bridge.example"));
    assert_eq!(result["address"], "https://remote.example", "{result}");
    assert_eq!(result["route"], "Remote");
    assert!(events.is_empty());
    assert!(!result.to_string().contains("secret-token"));
    let (_, edited, _) = run(&shared(&dir, &curl), &request("https://edited.example"));
    assert_eq!(edited["ok"], true, "{edited}");
    assert!(edited.get("route").is_none());
    assert_eq!(
        fs::read_to_string(dir.join("state/plex.json")).unwrap(),
        raw
    );
}
