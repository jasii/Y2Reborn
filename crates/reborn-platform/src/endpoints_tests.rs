use super::*;

fn ep() -> Endpoints {
    Endpoints {
        auto_switch: true,
        local: Some(Local {
            ssid: "Home".into(),
            url: "http://192.168.1.5:8096/".into(),
        }),
        external: vec!["https://a.example/".into(), "https://b.example".into()],
        headers: Vec::new(),
    }
}

#[test]
fn local_first_only_on_its_wifi() {
    let e = ep();
    let home = e.ordered(Some("Home"));
    assert_eq!(home[0], "http://192.168.1.5:8096");
    assert_eq!(home.len(), 3);
    assert_eq!(
        e.ordered(Some("home")),
        ["https://a.example", "https://b.example"]
    );
    assert_eq!(e.ordered(None), ["https://a.example", "https://b.example"]);
}

#[test]
fn switching_off_ignores_the_local_address() {
    let mut e = ep();
    e.auto_switch = false;
    assert_eq!(e.ordered(Some("Home")).len(), 2);
}

#[test]
fn ordered_drops_empty_and_duplicates() {
    let mut e = ep();
    e.external = vec!["".into(), "http://x/".into(), "http://x".into(), " ".into()];
    assert_eq!(e.ordered(None), ["http://x"]);
    e.local = Some(Local {
        ssid: "Home".into(),
        url: "http://x".into(),
    });
    assert_eq!(e.ordered(Some("Home")), ["http://x"]);
}

#[test]
fn legacy_pair_maps_to_external() {
    let e = Endpoints::from_legacy("http://a/", Some("http://b"));
    assert_eq!(e.external, ["http://a", "http://b"]);
    assert!(e.auto_switch && e.local.is_none());
    assert_eq!(
        e.legacy_pair(),
        ("http://a".to_owned(), Some("http://b".to_owned()))
    );
    assert_eq!(
        Endpoints::from_legacy("http://a", Some(" ")).external,
        ["http://a"]
    );
}

#[test]
fn old_file_has_no_external_and_uses_legacy() {
    let old: Endpoints = serde_json::from_str("{}").expect("old file");
    assert!(old.auto_switch);
    let used = old.or_legacy("http://a/", Some("http://b"));
    assert_eq!(used.ordered(Some("Home")), ["http://a", "http://b"]);
    let typed = ep().or_legacy("http://ignored", None);
    assert_eq!(typed.external.len(), 2);
}

#[test]
fn kind_names_the_address() {
    let e = ep();
    assert_eq!(e.kind("http://192.168.1.5:8096"), Some(Kind::Local));
    assert_eq!(e.kind("https://a.example/"), Some(Kind::Primary));
    assert_eq!(e.kind("https://b.example"), Some(Kind::Backup));
    assert_eq!(e.kind("https://c.example"), None);
}

#[test]
fn chooser_prefers_the_last_good_address() {
    let e = ep();
    let c = Chooser::default();
    assert_eq!(c.order(&e, None)[0], "https://a.example");
    c.good("https://b.example", None);
    assert_eq!(
        c.order(&e, None),
        ["https://b.example", "https://a.example"]
    );
    assert_eq!(c.current().as_deref(), Some("https://b.example"));
    c.reset();
    assert_eq!(c.current(), None);
    assert_eq!(c.order(&e, None)[0], "https://a.example");
}

#[test]
fn chooser_forgets_when_the_wifi_changes() {
    let e = ep();
    let c = Chooser::default();
    c.good("https://b.example", Some("Cafe"));
    // Arriving home: the local address is tried first again.
    assert_eq!(c.order(&e, Some("Home"))[0], "http://192.168.1.5:8096");
    // Same network as the answer: the working address first.
    assert_eq!(c.order(&e, Some("Cafe"))[0], "https://b.example");
    // A good address no longer listed is ignored.
    c.good("https://gone.example", None);
    assert_eq!(c.order(&e, None)[0], "https://a.example");
}

#[test]
fn validate_rules() {
    assert!(ep().validate().is_ok());
    let mut e = ep();
    e.external = (0..9).map(|i| format!("http://h{i}")).collect();
    assert!(e.validate().is_err());
    e.external = vec!["ftp://x".into()];
    assert!(e.validate().is_err());
    e.external = vec![format!("http://{}", "a".repeat(512))];
    assert!(e.validate().is_err());
    let mut e = ep();
    e.local = Some(Local {
        ssid: String::new(),
        url: "http://x".into(),
    });
    assert!(e.validate().is_err());
    e.local = Some(Local {
        ssid: "x".repeat(33),
        url: "http://x".into(),
    });
    assert!(e.validate().is_err());
}

fn header(name: &str, value: &str) -> Header {
    Header {
        name: name.into(),
        value: value.into(),
    }
}

#[test]
fn header_rules_never_echo_the_value() {
    let mut e = ep();
    e.headers = vec![header("CF-Access-Client-Id", "s3cret")];
    assert!(e.validate().is_ok());
    assert_eq!(e.header_lines(), ["CF-Access-Client-Id: s3cret"]);
    assert!(!format!("{e:?}").contains("s3cret"));
    for bad in [
        header("Bad Name", "v"),
        header("", "v"),
        header("host", "v"),
        header("Content-Length", "1"),
        header("TRANSFER-ENCODING", "x"),
        header("Connection", "x"),
        header("X-A", "a\r\nX-B: b"),
    ] {
        e.headers = vec![bad];
        let err = e.validate().expect_err("rejected");
        assert!(!err.contains("a\r"), "{err}");
    }
    e.headers = (0..9).map(|i| header(&format!("X-{i}"), "v")).collect();
    assert!(e.validate().is_err());
}

#[test]
fn state_file_round_trip_and_import() {
    let json = serde_json::to_string(&ep()).expect("json");
    let back: Endpoints = serde_json::from_str(&json).expect("back");
    assert_eq!(back, ep());
    assert!(!json.contains("headers"));

    let spec: ImportNet = serde_json::from_str(
        r#"{"local":{"ssid":"Home","url":"http://10.0.0.2/"},"external":["https://z/"],
            "auto_switch":false,"headers":{"X-Token":"t"}}"#,
    )
    .expect("import");
    let e = spec.endpoints("http://url", Some("http://alt"));
    assert_eq!(e.external, ["https://z"]);
    assert!(!e.auto_switch);
    assert_eq!(e.local.expect("local").url, "http://10.0.0.2");
    assert_eq!(e.headers.len(), 1);

    let plain: ImportNet = serde_json::from_str("{}").expect("plain");
    let e = plain.endpoints("http://url/", Some("http://alt"));
    assert_eq!(e.external, ["http://url", "http://alt"]);
    assert!(e.auto_switch && e.local.is_none() && e.headers.is_empty());
}

#[test]
fn net_uses_the_fake_wifi_name_and_remembers() {
    let net = Net::new(ep()).with_ssid(Arc::new(|| Some("Home".to_owned())));
    assert_eq!(net.bases()[0], "http://192.168.1.5:8096");
    net.good("https://a.example");
    assert_eq!(net.current().as_deref(), Some("https://a.example"));
    assert_eq!(net.bases()[0], "https://a.example");
    assert_eq!(Net::fixed("http://x/").first(), "http://x");
}
