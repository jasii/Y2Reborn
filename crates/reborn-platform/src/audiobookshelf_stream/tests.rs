use super::*;
use crate::navidrome_stream::{set_network, Network, TEST_TURN};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

fn turn() -> std::sync::MutexGuard<'static, ()> {
    TEST_TURN.lock().unwrap_or_else(|e| e.into_inner())
}

fn sandbox(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("abs-stream-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("temp dir");
    dir
}

/// A stand-in for curl that writes `body` to the file it was asked for, as the server's file.
fn fake_curl(dir: &Path, body: &str) -> String {
    let path = dir.join("curl");
    let temp = dir.join(".curl.tmp");
    let script = format!(
        "#!/bin/sh\n[ \"$1\" = --probe ] && exit 0\n\
         while [ $# -gt 0 ]; do [ \"$1\" = --output ] && out=\"$2\"; shift; done\n\
         printf '{body}' >> \"$out\"\nprintf 'audio/mpeg\\n200'\n"
    );
    let mut file = fs::File::create(&temp).expect("script");
    file.write_all(script.as_bytes()).expect("script");
    file.sync_all().expect("sync");
    drop(file);
    fs::set_permissions(&temp, fs::Permissions::from_mode(0o755)).expect("chmod");
    fs::rename(&temp, &path).expect("rename");
    for _ in 0..200 {
        match std::process::Command::new(&path).arg("--probe").status() {
            Err(e) if e.raw_os_error() == Some(26) => {
                std::thread::sleep(std::time::Duration::from_millis(5))
            }
            _ => break,
        }
    }
    path.to_string_lossy().into_owned()
}

fn setup_in(dir: &Path, body: &str) -> Setup {
    let cache_dir = dir.join("cache");
    fs::create_dir_all(&cache_dir).expect("cache");
    let program = fake_curl(dir, body);
    let client = Client::new("https://abs.example", None)
        .expect("client")
        .with_curl(&program);
    Setup {
        client,
        cache_dir,
        cap_bytes: 1 << 30,
    }
}

fn file(n: u32, ext: &str) -> File {
    File {
        address: format!("/api/items/li_1/file/ino_{n}"),
        ext: ext.into(),
    }
}

fn never() -> bool {
    false
}

#[test]
fn only_a_file_of_a_book_has_a_cache_entry_and_its_extension_is_made_safe() {
    let book = reborn_core::AbsPart {
        item: "li_1".into(),
        address: "/api/items/li_1/file/ino_1".into(),
        title: "One".into(),
        author: "A".into(),
        book: "B".into(),
        ext: "mp3".into(),
        seconds: 1.,
        size: 1,
        index: 1,
    };
    let track = Track::audiobookshelf(&book);
    assert_eq!(File::of(&track), Some(file(1, "mp3")));
    assert_eq!(File::of(&Track::default()), None);
    assert_eq!(file(1, "../x").extension(), "x");
    assert_eq!(file(1, "").extension(), "bin");
}

#[test]
fn a_cached_file_opens_without_the_network_and_seeks_freely() {
    let _turn = turn();
    let dir = sandbox("cached");
    let setup = setup_in(&dir, "x");
    let f = file(1, "mp3");
    assert_eq!(setup.seek_policy(&f), Seek::Refuse);
    fs::write(setup.cache_path(&f), b"audio").expect("cached");
    assert_eq!(setup.seek_policy(&f), Seek::Free);
    set_network(Network::Offline);
    let opened = setup.open(Some("li_1"), &f, 5_000, &never);
    set_network(Network::Online);
    assert!(matches!(opened, Ok(Opened::File { path, .. }) if path == setup.cache_path(&f)));
}

#[test]
fn a_file_that_is_not_cached_needs_wifi_and_nothing_is_fetched() {
    let _turn = turn();
    let dir = sandbox("offline");
    let setup = setup_in(&dir, "x");
    set_network(Network::Offline);
    let result = setup.open(None, &file(2, "mp3"), 0, &never);
    let prefetch = setup.prefetch(&file(2, "mp3"));
    set_network(Network::Online);
    assert_eq!(
        result.err().map(|e| e.0),
        Some("Connect to Wi-Fi to stream".to_owned())
    );
    assert!(prefetch.is_none());
}

#[test]
fn a_place_past_the_start_waits_for_the_whole_file_then_opens_it() {
    let _turn = turn();
    let dir = sandbox("whole");
    let setup = setup_in(&dir, "abcdef");
    let f = file(3, "mp3");
    set_network(Network::Online);
    let opened = setup.open(None, &f, 30_000, &never);
    match opened {
        Ok(Opened::File { path, .. }) => {
            assert_eq!(fs::read(path).expect("whole file"), b"abcdef")
        }
        _ => unreachable!("a resumed file arrives whole"),
    }
    assert!(setup.is_cached(&f));
}

#[test]
fn a_container_that_seeks_arrives_whole_even_from_its_start() {
    let _turn = turn();
    let dir = sandbox("m4b");
    let setup = setup_in(&dir, "mp4data");
    set_network(Network::Online);
    let opened = setup.open(None, &file(4, "m4b"), 0, &never);
    assert!(matches!(opened, Ok(Opened::File { .. })));
}

#[test]
fn a_start_from_the_beginning_of_a_plain_file_streams_through_a_pipe() {
    let _turn = turn();
    let dir = sandbox("pipe");
    let setup = setup_in(&dir, "streamed");
    set_network(Network::Online);
    let opened = setup.open(None, &file(5, "mp3"), 0, &never);
    assert!(matches!(opened, Ok(Opened::Pipe { base_ms: 0, .. })));
}
