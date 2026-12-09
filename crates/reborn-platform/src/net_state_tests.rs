use super::*;
use crate::endpoints::Local;
use std::path::PathBuf;

fn dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("netstate-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("state")).expect("state dir");
    dir
}

fn put(root: &Path, file: &str, json: &str) {
    fs::write(root.join(file), json).expect("write state");
}

fn local() -> Local {
    Local {
        ssid: "Home".into(),
        url: "http://192.168.1.5:8096".into(),
    }
}

#[test]
fn an_old_file_reads_as_its_url_and_backup() {
    let root = dir("old");
    put(
        &root,
        "state/jellyfin.json",
        r#"{"url":"https://a.example","alt_url":"https://b.example","user_id":"u","access_token":"t"}"#,
    );
    let ep = read(&root, "jellyfin").expect("signed in");
    assert_eq!(ep.external, ["https://a.example", "https://b.example"]);
    assert!(ep.auto_switch && ep.local.is_none() && ep.headers.is_empty());
}

#[test]
fn a_service_that_is_not_signed_in_has_no_settings() {
    let root = dir("none");
    assert_eq!(read(&root, "jellyfin"), None);
    assert_eq!(read(&root, "plex"), None);
    assert_eq!(read(&root, "nope"), None);
    assert!(write(&root, "jellyfin", &Endpoints::from_legacy("http://x", None)).is_err());
}

#[test]
fn writing_keeps_the_sign_in_and_round_trips() {
    let root = dir("write");
    put(
        &root,
        "state/immich.json",
        r#"{"url":"https://a.example","api_key":"KEY","other":1}"#,
    );
    let mut ep = read(&root, "immich").expect("signed in");
    ep.local = Some(local());
    ep.external = vec!["https://c.example".into(), "https://d.example".into()];
    ep.headers = vec![Header {
        name: "CF-Access-Token".into(),
        value: "s3cret".into(),
    }];
    write(&root, "immich", &ep).expect("saved");
    let text = fs::read_to_string(root.join("state/immich.json")).expect("file");
    assert!(text.contains("\"api_key\": \"KEY\"") && text.contains("\"other\": 1"));
    assert!(text.contains("\"url\": \"https://c.example\""));
    assert!(text.contains("\"alt_url\": \"https://d.example\""));
    assert_eq!(read(&root, "immich"), Some(ep));
}

#[test]
fn plain_settings_are_written_the_way_an_old_build_wrote_them() {
    let root = dir("plain");
    put(
        &root,
        "state/immich.json",
        r#"{"url":"https://a.example","api_key":"KEY","external":["x"],"headers":[]}"#,
    );
    let ep = Endpoints::from_legacy("https://a.example", Some("https://b.example"));
    write(&root, "immich", &ep).expect("saved");
    let value: Value =
        serde_json::from_slice(&fs::read(root.join("state/immich.json")).expect("file")).unwrap();
    let keys: Vec<_> = value.as_object().unwrap().keys().cloned().collect();
    assert!(!keys
        .iter()
        .any(|k| ["external", "headers", "local", "auto_switch"].contains(&k.as_str())));
    assert_eq!(value["alt_url"], "https://b.example");
}

#[test]
fn credentials_nested_in_a_state_file_are_edited_in_place() {
    let root = dir("nested");
    put(
        &root,
        "state/navidrome.json",
        r#"{"credentials":{"url":"https://n.example","user":"u","salt":"s","token":"t"},"settings":{"cache_mb":512}}"#,
    );
    let mut ep = read(&root, "navidrome").expect("signed in");
    ep.local = Some(local());
    write(&root, "navidrome", &ep).expect("saved");
    let value: Value =
        serde_json::from_slice(&fs::read(root.join("state/navidrome.json")).unwrap()).unwrap();
    assert_eq!(value["settings"]["cache_mb"], 512);
    assert_eq!(value["credentials"]["token"], "t");
    assert_eq!(value["credentials"]["local"]["ssid"], "Home");
}

#[test]
fn invalid_settings_are_refused_before_anything_is_written() {
    let root = dir("invalid");
    put(
        &root,
        "state/jellyfin.json",
        r#"{"url":"https://a.example"}"#,
    );
    let mut ep = Endpoints::from_legacy("ftp://nope", None);
    assert!(write(&root, "jellyfin", &ep).is_err());
    ep = Endpoints::from_legacy("https://a.example", None);
    ep.headers = vec![Header {
        name: "Host".into(),
        value: "x".into(),
    }];
    assert!(write(&root, "jellyfin", &ep).is_err());
    let text = fs::read_to_string(root.join("state/jellyfin.json")).unwrap();
    assert_eq!(text, r#"{"url":"https://a.example"}"#);
}

#[test]
fn a_header_without_a_value_keeps_the_saved_one() {
    let saved = [Header {
        name: "X-Token".into(),
        value: "old".into(),
    }];
    let edits = [
        HeaderEdit {
            name: "x-token".into(),
            value: None,
        },
        HeaderEdit {
            name: "X-New".into(),
            value: Some("fresh".into()),
        },
    ];
    let merged = merge_headers(&saved, &edits).expect("merged");
    assert_eq!(merged[0].value, "old");
    assert_eq!(merged[1].value, "fresh");
    let unknown = [HeaderEdit {
        name: "X-Other".into(),
        value: Some(String::new()),
    }];
    assert!(merge_headers(&saved, &unknown).is_err());
}
