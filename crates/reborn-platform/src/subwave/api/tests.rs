use super::*;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const PASSWORD: &str = "pw\"sec ret";

fn sandbox(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("subwave-api-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("temp dir");
    dir
}

/// A stand-in for curl that records its arguments and its stdin config, then answers `body`
/// and the status line `--write-out` would add.
fn fake_curl(dir: &Path, status: u16, body: &str) -> String {
    use std::io::Write;
    fs::write(dir.join("reply"), body).expect("fixture");
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{argv}'\ncat > '{stdin}'\ncat '{reply}'\n\
         printf '\\n{status}'\n",
        argv = dir.join("argv").display(),
        stdin = dir.join("stdin").display(),
        reply = dir.join("reply").display(),
    );
    let temp = dir.join(".curl.tmp");
    let mut file = fs::File::create(&temp).expect("script");
    file.write_all(script.as_bytes()).expect("script");
    file.sync_all().expect("sync");
    drop(file);
    fs::set_permissions(&temp, fs::Permissions::from_mode(0o755)).expect("chmod");
    let path = dir.join("curl");
    fs::rename(&temp, &path).expect("rename");
    path.to_string_lossy().into_owned()
}

fn client(dir: &Path, status: u16, body: &str) -> Client {
    let station = Saved {
        url: "https://radio.example.com".into(),
        password: PASSWORD.into(),
        name: "radio".into(),
        format: super::super::Format::Mp3,
        net: crate::endpoints::Endpoints::default(),
    };
    Client::new(&station).with_curl(&fake_curl(dir, status, body))
}

fn config(dir: &Path) -> String {
    fs::read_to_string(dir.join("stdin")).expect("stdin")
}

const HEADER: &str = "header = \"x-station-auth: pw\\\"sec ret\"\n";

#[test]
fn state_reads_privacy_and_the_lyrics_switch() {
    let dir = sandbox("state");
    let body = r#"{"privacy":{"privatePlayer":true,"listenerAuth":false},
        "lyrics":{"enabled":true},"current":{"id":"x"},"history":[],"upcoming":[],"more":1}"#;
    let state = client(&dir, 200, body).state().expect("state");
    assert!(state.privacy.private_player && !state.privacy.listener_auth);
    assert!(state.lyrics.enabled);
    assert_eq!(
        config(&dir),
        "url = \"https://radio.example.com/api/state\"\n"
    );
    let bare = client(&dir, 200, "{}").state().expect("state");
    assert_eq!(bare, StationState::default());
    assert!(bare.requests_open(), "no field means open");
}

#[test]
fn custom_login_headers_are_separate_from_station_passwords() {
    let dir = sandbox("login");
    let mut station = Saved {
        url: "https://radio.example.com".into(),
        ..Saved::default()
    };
    station.net.headers.push(crate::endpoints::Header {
        name: "X-Station-Login".into(),
        value: "login-value".into(),
    });
    assert!(station.needs_relay());
    Client::new(&station)
        .with_curl(&fake_curl(&dir, 200, "{}"))
        .lyrics(None)
        .unwrap();
    let sent = config(&dir);
    assert!(sent.contains("X-Station-Login: login-value"));
    assert!(!sent.contains("x-station-auth"));
}

#[test]
fn state_says_whether_requests_are_open() {
    let dir = sandbox("requests-switch");
    let closed = r#"{"requests":{"open":false,"reason":"show","message":"Closed for the show."}}"#;
    let state = client(&dir, 200, closed).state().expect("state");
    assert!(!state.requests_open());
    assert_eq!(
        state.requests.message.as_deref(),
        Some("Closed for the show.")
    );
    let open = client(&dir, 200, r#"{"requests":{"open":true}}"#)
        .state()
        .expect("state");
    assert!(open.requests_open());
    let odd = client(&dir, 200, r#"{"requests":{"open":"no"}}"#)
        .state()
        .expect("state");
    assert!(odd.requests_open());
}

#[test]
fn the_password_is_in_the_config_and_nowhere_on_the_command_line() {
    let dir = sandbox("secret");
    client(&dir, 200, "{}").lyrics(None).expect("lyrics");
    let argv = fs::read_to_string(dir.join("argv")).expect("argv");
    assert!(argv.contains("--config\n-\n"));
    for secret in [
        "pw",
        "sec",
        "ret",
        "x-station-auth",
        "radio.example",
        "auth=",
    ] {
        assert!(!argv.contains(secret), "{secret} in {argv}");
    }
    assert!(config(&dir).contains(HEADER));
}

#[test]
fn a_redirect_is_not_followed_so_the_header_stays_with_the_station() {
    let dir = sandbox("redirects");
    client(&dir, 200, "{}").like_status().expect("like");
    let argv = fs::read_to_string(dir.join("argv")).expect("argv");
    assert!(!argv.contains("--location"), "{argv}");
    assert!(!argv.contains("--max-redirs\n5"), "{argv}");
}

#[test]
fn a_like_status_is_off_or_on_with_the_song_and_count() {
    let dir = sandbox("like-get");
    let off = client(&dir, 200, r#"{"enabled":false}"#)
        .like_status()
        .expect("off");
    assert_eq!(off, LikeStatus::default());
    let on = r#"{"enabled":true,"songId":"s1","liked":true,"count":4}"#;
    let on = client(&dir, 200, on).like_status().expect("on");
    assert_eq!(
        on,
        LikeStatus {
            enabled: true,
            song_id: Some("s1".into()),
            liked: true,
            count: 4
        }
    );
    let idle = r#"{"enabled":true,"songId":null,"liked":false,"count":0}"#;
    let idle = client(&dir, 200, idle).like_status().expect("idle");
    assert!(idle.enabled && idle.song_id.is_none());
}

#[test]
fn a_like_posts_the_song_id_in_the_config_body() {
    let dir = sandbox("like-post");
    let body =
        r#"{"ok":true,"songId":"s1","title":"T","liked":true,"alreadyLiked":false,"count":5}"#;
    let ack = client(&dir, 200, body).like("s1").expect("like");
    assert_eq!(
        ack,
        LikeAck {
            ok: true,
            song_id: Some("s1".into()),
            liked: true,
            already_liked: false,
            count: 5
        }
    );
    let config = config(&dir);
    assert!(config.contains("url = \"https://radio.example.com/api/like\"\n"));
    assert!(config.contains("header = \"Content-Type: application/json\"\n"));
    assert!(config.contains("data = \"{\\\"songId\\\":\\\"s1\\\"}\"\n"));
    let argv = fs::read_to_string(dir.join("argv")).expect("argv");
    assert!(!argv.contains("s1"), "the body is not on the command line");
}

#[test]
fn like_errors_are_told_apart() {
    let dir = sandbox("like-err");
    let err = |status, body| client(&dir, status, body).like("s1").expect_err("error");
    assert_eq!(err(403, r#"{"error":"Likes are disabled"}"#), Error::Off);
    assert_eq!(
        err(409, r#"{"error":"That track just ended","songId":"s2"}"#),
        Error::Gone {
            song_id: Some("s2".into())
        }
    );
    assert_eq!(
        err(409, r#"{"error":"Nothing likeable on air right now"}"#),
        Error::Gone { song_id: None }
    );
    assert_eq!(
        err(429, r#"{"error":"Too many likes","retryAfter":2}"#),
        Error::RetryAfter {
            secs: 2,
            message: Some("Too many likes".into())
        }
    );
    assert_eq!(
        err(401, r#"{"error":"station password required"}"#),
        Error::Unauthorized
    );
    assert_eq!(
        err(500, r#"{"error":"Could not record the like"}"#),
        Error::Rejected {
            message: "Could not record the like".into()
        }
    );
}

#[test]
fn lyrics_synced_unsynced_and_empty() {
    let dir = sandbox("lyrics");
    let synced = r#"{"songId":"s 1","synced":true,"offsetMs":-250,"source":"music-server",
        "pending":false,"lines":[{"startMs":1000,"text":"one"},{"startMs":null,"text":"two"}]}"#;
    let lyrics = client(&dir, 200, synced)
        .lyrics(Some("s 1"))
        .expect("lyrics");
    assert!(lyrics.synced && !lyrics.pending);
    assert_eq!(lyrics.offset_ms, -250);
    assert_eq!(lyrics.source.as_deref(), Some("music-server"));
    assert_eq!(lyrics.lines[0].start_ms, Some(1000));
    assert_eq!(lyrics.lines[1].start_ms, None);
    assert!(config(&dir).contains("/api/lyrics/current?songId=s%201\""));
    let none =
        r#"{"songId":null,"synced":false,"offsetMs":0,"lines":[],"source":null,"pending":true}"#;
    let none = client(&dir, 200, none).lyrics(None).expect("lyrics");
    assert!(none.pending && none.lines.is_empty() && none.song_id.is_none());
    assert!(config(&dir).contains("/api/lyrics/current\"\n"));
}

#[test]
fn lyrics_reject_a_different_song_and_respect_the_final_retry_header() {
    let dir = sandbox("stale");
    let c = client(&dir, 200, r#"{"songId":"b","lines":[{"text":"old"}]}"#);
    assert_eq!(
        c.lyrics(Some("a")),
        Err(Error::Gone {
            song_id: Some("b".into())
        })
    );
    let reply =
        "HTTP/1.1 200 Connection established\r\n\r\nHTTP/2 503\r\nretry-after: 47\r\n\r\n{}";
    assert_eq!(
        client(&dir, 503, reply).lyrics(Some("a")),
        Err(Error::RetryAfter {
            secs: 47,
            message: None
        })
    );
}

#[test]
fn lyrics_errors_are_told_apart() {
    let dir = sandbox("lyrics-err");
    let err = |status, body| {
        client(&dir, status, body)
            .lyrics(Some("s1"))
            .expect_err("error")
    };
    assert_eq!(err(403, r#"{"error":"off","enabled":false}"#), Error::Off);
    assert_eq!(
        err(
            409,
            r#"{"error":"That track is no longer on air","songId":"s9"}"#
        ),
        Error::Gone {
            song_id: Some("s9".into())
        }
    );
    assert_eq!(
        err(
            503,
            r#"{"error":"The music server did not answer for lyrics","retryAfter":5}"#
        ),
        Error::RetryAfter {
            secs: 5,
            message: None
        }
    );
    assert_eq!(err(401, r#"{"error":"password"}"#), Error::Unauthorized);
    assert_eq!(
        err(429, r#"{"error":"too many attempts"}"#),
        Error::RetryAfter {
            secs: RETRY_DEFAULT_SECONDS,
            message: Some("too many attempts".into())
        }
    );
    assert_eq!(
        err(400, r#"{"error":"songId must be a track id"}"#),
        Error::Rejected {
            message: "songId must be a track id".into()
        }
    );
}

#[test]
fn a_request_returns_its_id_and_each_refusal_its_message() {
    let dir = sandbox("request");
    let ack = client(
        &dir,
        202,
        r#"{"success":true,"requestId":"4f1c","status":"pending"}"#,
    )
    .request(" something slow ", " Joe ")
    .expect("ack");
    assert_eq!(ack.request_id.as_deref(), Some("4f1c"));
    assert!(ack.success && ack.status == "pending");
    let config = config(&dir);
    assert!(config.contains("/api/request\"\n"));
    assert!(config
        .contains("data = \"{\\\"name\\\":\\\"Joe\\\",\\\"text\\\":\\\"something slow\\\"}\""));
    let err = |status, body| {
        client(&dir, status, body)
            .request("x", "")
            .expect_err("error")
    };
    assert_eq!(
        err(503, r#"{"success":false,"message":"Requests are closed."}"#),
        Error::Closed {
            message: "Requests are closed.".into()
        }
    );
    assert_eq!(
        err(
            429,
            r#"{"success":false,"message":"Easy there","retryAfter":60}"#
        ),
        Error::RetryAfter {
            secs: 60,
            message: Some("Easy there".into())
        }
    );
    assert_eq!(
        err(400, r#"{"error":"Empty request"}"#),
        Error::Rejected {
            message: "Empty request".into()
        }
    );
}

#[test]
fn a_request_is_checked_before_it_is_sent() {
    let dir = sandbox("request-local");
    let c = client(&dir, 202, "{}");
    for (text, name) in [
        ("", ""),
        ("   ", ""),
        (&"a".repeat(281), ""),
        ("ok", &"n".repeat(41)),
    ] {
        assert!(matches!(c.request(text, name), Err(Error::Rejected { .. })));
    }
    assert!(!dir.join("stdin").exists(), "curl was never started");
    assert!(c.request(&"a".repeat(280), &"n".repeat(40)).is_ok());
}

#[test]
fn a_request_status_carries_the_outcome_and_a_404_means_stop() {
    let dir = sandbox("poll");
    let body = r#"{"status":"resolved","success":true,"ack":"Coming up","track":
        {"id":"t","title":"Song","artist":"Band"},"queuePosition":2,"outcome":"queued",
        "message":null}"#;
    let status = client(&dir, 200, body)
        .request_status("a/b")
        .expect("status");
    assert!(status.is_final() && status.success);
    assert_eq!(status.ack.as_deref(), Some("Coming up"));
    assert_eq!(status.queue_position, Some(2));
    assert_eq!(status.outcome.as_deref(), Some("queued"));
    assert_eq!(
        status.track,
        Some(RequestTrack {
            title: Some("Song".into()),
            artist: Some("Band".into())
        })
    );
    assert!(config(&dir).contains("/api/request/a%2Fb\""));
    let pending = r#"{"status":"pending","success":false,"ack":null,"track":null}"#;
    let pending = client(&dir, 200, pending)
        .request_status("x")
        .expect("pending");
    assert!(!pending.is_final());
    let gone = client(&dir, 404, r#"{"status":"unknown"}"#)
        .request_status("x")
        .expect("unknown");
    assert!(gone.is_final() && gone.status == "unknown");
}

#[test]
fn a_curl_failure_is_a_network_error_without_the_password() {
    let dir = sandbox("network");
    let program = {
        use std::io::Write;
        let path = dir.join("curl");
        let mut file = fs::File::create(dir.join(".c")).expect("script");
        file.write_all(b"#!/bin/sh\ncat >/dev/null\necho 'pw\"sec ret' >&2\nexit 7\n")
            .expect("script");
        file.sync_all().expect("sync");
        drop(file);
        fs::set_permissions(dir.join(".c"), fs::Permissions::from_mode(0o755)).expect("chmod");
        fs::rename(dir.join(".c"), &path).expect("rename");
        path.to_string_lossy().into_owned()
    };
    let station = Saved {
        url: "https://radio.example.com".into(),
        password: PASSWORD.into(),
        ..Saved::default()
    };
    let error = Client::new(&station)
        .with_curl(&program)
        .state()
        .expect_err("down");
    assert!(matches!(error, Error::Network(_)), "{error:?}");
    assert!(!error.to_string().contains("sec ret"), "{error}");
    let html = client(&dir, 200, "<html>").state().expect_err("html");
    assert!(matches!(html, Error::Network(_)));
}

#[test]
fn server_text_is_cleaned_and_bounded() {
    let long = format!("{{\"error\":\"a\\u001b[31m{}\"}}", "b".repeat(500));
    let dir = sandbox("tidy");
    let error = client(&dir, 400, &long).like("s").expect_err("error");
    let Error::Rejected { message } = error else {
        panic!("rejected expected");
    };
    assert!(!message.contains('\u{1b}') && message.chars().count() <= MESSAGE_MAX);
    assert!(message.starts_with("a[31m"));
}
