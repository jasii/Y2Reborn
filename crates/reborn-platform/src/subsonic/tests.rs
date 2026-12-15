use super::*;
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::AtomicBool;

const PING: &str = include_str!("../../tests/fixtures/subsonic/ping.json");
const FAILED_40: &str = include_str!("../../tests/fixtures/subsonic/failed_40.json");
const FAILED_70: &str = include_str!("../../tests/fixtures/subsonic/failed_70.json");
const FAILED_LEAK: &str = include_str!("../../tests/fixtures/subsonic/failed_t_leak.json");
const ARTISTS: &str = include_str!("../../tests/fixtures/subsonic/artists.json");
const ARTIST: &str = include_str!("../../tests/fixtures/subsonic/artist.json");
const ALBUM: &str = include_str!("../../tests/fixtures/subsonic/album.json");
const ALBUM_LIST: &str = include_str!("../../tests/fixtures/subsonic/album_list.json");
const PLAYLISTS: &str = include_str!("../../tests/fixtures/subsonic/playlists.json");
const PLAYLIST: &str = include_str!("../../tests/fixtures/subsonic/playlist.json");
const SEARCH: &str = include_str!("../../tests/fixtures/subsonic/search3.json");
const SEARCH_EMPTY: &str = include_str!("../../tests/fixtures/subsonic/search3_empty.json");

fn sandbox(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("subsonic-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("temp dir");
    dir
}

/// A stand-in for curl: a shell script run instead of `/usr/bin/curl`.
fn fake_curl(dir: &Path, script: &str) -> String {
    use std::io::Write;
    let path = dir.join("curl");
    // Written under another name, synced and closed, then renamed: no thread of this process holds
    // the executable open for writing when another test runs it ("Text file busy").
    let temp = dir.join(".curl.tmp");
    let mut file = fs::File::create(&temp).expect("script");
    file.write_all(format!("#!/bin/sh\n{script}\n").as_bytes())
        .expect("script");
    file.sync_all().expect("sync");
    drop(file);
    fs::set_permissions(&temp, fs::Permissions::from_mode(0o755)).expect("chmod");
    fs::rename(&temp, &path).expect("rename");
    path.to_string_lossy().into_owned()
}

fn client(program: &str) -> Client {
    Client::new("https://music.example/", "joe", "slt123", "tok456")
        .expect("client")
        .with_curl(program)
}

fn serving(dir: &Path, fixture: &str) -> Client {
    fs::write(dir.join("reply.json"), fixture).expect("fixture");
    let reply = dir.join("reply.json");
    let script = format!(
        "printf '%s\\n' \"$@\" > '{}'\ncat >> '{}'\ncat '{}'",
        dir.join("args").display(),
        dir.join("args").display(),
        reply.display()
    );
    client(&fake_curl(dir, &script))
}

// ------------------------------------------------------------- tokens, URLs

#[test]
fn token_is_md5_of_password_then_salt() {
    // The worked example in the Subsonic API documentation.
    assert_eq!(
        derive_token("sesame", "c19b2d"),
        "26719a1196d2a940705a59634eb18eab"
    );
}

#[test]
fn a_password_becomes_a_random_salt_and_a_matching_token() {
    let a = Credentials::from_password("https://m.example", "joe", "pw").expect("a");
    let b = Credentials::from_password("https://m.example", "joe", "pw").expect("b");
    assert_eq!(a.salt.len(), 16);
    assert!(a.salt.bytes().all(|c| c.is_ascii_hexdigit()));
    assert_ne!(a.salt, b.salt);
    assert_eq!(a.token, derive_token("pw", &a.salt));
    assert!(!format!("{a:?}").contains(&a.token));
}

#[test]
fn credentials_round_trip_without_a_password_field() {
    let a = Credentials::from_password("https://m.example", "joe", "pw").expect("a");
    let text = serde_json::to_string(&a).expect("json");
    assert!(!text.contains("password"));
    let back: Credentials = serde_json::from_str(&text).expect("back");
    assert_eq!(a, back);
}

#[test]
fn request_urls_carry_auth_and_encode_values() {
    let c = Client::new("http://nas.lan:4533/", "jo e", "s&lt", "tok").expect("client");
    let url = c.url("getAlbum", &[("id", "al 1/é".into())]);
    assert_eq!(
        url,
        "http://nas.lan:4533/rest/getAlbum?u=jo%20e&t=tok&s=s%26lt&v=1.16.1&c=reborn-y2&f=json\
         &id=al%201%2F%C3%A9"
    );
}

#[test]
fn a_server_address_must_be_http_without_spaces() {
    for bad in ["", "ftp://x", "music.example", "http://a b", "file:///etc"] {
        assert_eq!(
            Client::new(bad, "u", "s", "t").err(),
            Some(Error::InvalidUrl),
            "{bad}"
        );
    }
    assert_eq!(
        Client::new("https://x", "", "s", "t").err(),
        Some(Error::InvalidUrl)
    );
    assert!(Client::new(" https://x/music/ ", "u", "s", "t").is_ok());
}

#[test]
fn stream_download_and_cover_urls() {
    let c = client("/bin/false");
    let original = c.stream_url("tr-1", &StreamOptions::default());
    assert!(original.starts_with("https://music.example/rest/stream?u=joe&t=tok456&s=slt123"));
    assert!(original.ends_with("&f=json&id=tr-1"));
    let options = StreamOptions {
        format: Some("opus".into()),
        max_bit_rate: Some(192),
        time_offset: Some(75),
    };
    assert!(c
        .stream_url("tr-1", &options)
        .ends_with("&id=tr-1&format=opus&maxBitRate=192&timeOffset=75"));
    assert!(c.download_url("tr 2").contains("/rest/download?"));
    assert!(c.download_url("tr 2").ends_with("&id=tr%202&format=raw"));
    assert!(c.cover_art_url("al-1", Some(240)).ends_with(
        "/rest/getCoverArt?u=joe&t=tok456&s=slt123&v=1.16.1&c=reborn-y2&f=json&id=al-1&size=240"
    ));
    assert!(c.cover_art_url("al-1", None).ends_with("&id=al-1"));
}

#[test]
fn the_client_debug_text_hides_the_token_and_salt() {
    let text = format!("{:?}", client("/bin/false"));
    assert!(!text.contains("tok456") && !text.contains("slt123"));
}

// ---------------------------------------------------------------- redaction

#[test]
fn redact_hides_token_salt_and_password_values_only() {
    let text = "GET /rest/ping?u=joe&t=abc123&s=salty&p=enc:7365&v=1.16.1&size=3 failed";
    assert_eq!(
        redact(text),
        "GET /rest/ping?u=joe&t=<redacted>&s=<redacted>&p=<redacted>&v=1.16.1&size=3 failed"
    );
    assert_eq!(redact("(https://h/x?t=zz)"), "(https://h/x?t=<redacted>)");
    assert_eq!(
        redact("nothing to hide? yes & no"),
        "nothing to hide? yes & no"
    );
}

#[test]
fn redact_hides_media_server_credentials() {
    let text = "GET http://h/x?size=1&X-Plex-Token=plexsecret&api_key=jfsecret&apiKey=imsecret\
                &Token=tt&x-emby-token=em&ok=1 failed";
    let shown = redact(text);
    for secret in ["plexsecret", "jfsecret", "imsecret", "=tt&", "=em&"] {
        assert!(!shown.contains(secret), "{shown}");
    }
    assert!(shown.contains("&ok=1"), "{shown}");
}

#[test]
fn error_text_from_the_server_and_curl_is_redacted() {
    let dir = sandbox("redact");
    let leak = serving(&dir, FAILED_LEAK).ping().expect_err("failed");
    let text = format!("{leak} {leak:?}");
    assert!(
        !text.contains("abc123") && !text.contains("salty"),
        "{text}"
    );

    let own = "echo 'curl: (22) fail https://x/rest/ping?t=tok456&s=slt123' >&2; exit 9";
    let stub = client(&fake_curl(&dir, own));
    let error = stub.ping().expect_err("curl failure");
    let text = format!("{error} {error:?}");
    assert!(matches!(error, Error::Curl { code: 9, .. }), "{text}");
    assert!(
        !text.contains("tok456") && !text.contains("slt123"),
        "{text}"
    );
}

// ------------------------------------------------------------ typed records

#[test]
fn ping_reads_the_server_info() {
    let dir = sandbox("ping");
    let info = serving(&dir, PING).ping().expect("ping");
    assert_eq!(info.version, "1.16.1");
    assert_eq!(info.product, "navidrome");
    assert_eq!(info.server_version, "0.53.3 (13ba2f8)");
    assert!(info.open_subsonic);
    let args = fs::read_to_string(dir.join("args")).expect("args");
    assert!(args.contains("--fail\n") && args.contains("--max-time\n20\n"));
    assert!(args.contains(&format!("--max-filesize\n{JSON_MAX_BYTES}\n")));
    assert!(args.contains("=http,https\n"));
    assert!(args.contains("/rest/ping?u=joe&t=tok456&s=slt123"));
}

#[test]
fn the_json_cap_is_larger_than_radios() {
    const { assert!(JSON_MAX_BYTES > 4_000_000) };
}

#[test]
fn artists_index_groups_and_optional_fields() {
    let artists: Artists = parse_reply::<ArtistsBody>(ARTISTS.as_bytes())
        .expect("parse")
        .artists;
    assert_eq!(artists.ignored_articles, "The El La Los Las Le Les");
    assert_eq!(artists.index.len(), 2);
    assert_eq!(artists.index[0].name, "A");
    let first = &artists.index[0].artist[0];
    assert_eq!(
        (first.id.as_str(), first.name.as_str(), first.album_count),
        ("ar-1", "Ancient Lights", 2)
    );
    assert_eq!(first.cover_art.as_deref(), Some("ar-ar-1"));
    assert_eq!(artists.index[1].artist[0].cover_art, None);
}

#[test]
fn artist_lists_its_albums() {
    let artist = parse_reply::<ArtistBody>(ARTIST.as_bytes())
        .expect("parse")
        .artist;
    assert_eq!(artist.name, "Ancient Lights");
    assert_eq!(artist.album.len(), 2);
    let album = &artist.album[0];
    assert_eq!(
        (album.id.as_str(), album.song_count, album.duration),
        ("al-1", 10, 2400)
    );
    assert_eq!(album.year, Some(2019));
    assert_eq!(album.genre.as_deref(), Some("Ambient"));
    assert_eq!(album.artist_id.as_deref(), Some("ar-1"));
    assert!(album.song.is_empty());
    assert_eq!(artist.album[1].year, Some(2021));
    assert_eq!(artist.album[1].cover_art, None);
}

#[test]
fn album_carries_its_songs() {
    let album = parse_reply::<AlbumBody>(ALBUM.as_bytes())
        .expect("parse")
        .album;
    assert_eq!(
        (album.name.as_str(), album.play_count, album.song.len()),
        ("First Light", 4, 2)
    );
    let song = &album.song[0];
    assert_eq!(
        (song.id.as_str(), song.title.as_str(), song.track),
        ("tr-1", "Dawn", Some(1))
    );
    assert_eq!(
        (song.size, song.duration, song.bit_rate),
        (8_123_456, 201, Some(324))
    );
    assert_eq!(song.suffix.as_deref(), Some("flac"));
    assert_eq!(song.content_type.as_deref(), Some("audio/flac"));
    assert_eq!(
        (song.bit_depth, song.sampling_rate, song.channel_count),
        (Some(16), Some(44100), Some(2))
    );
    assert_eq!(
        song.path.as_deref(),
        Some("Ancient Lights/First Light/01 Dawn.flac")
    );
    assert_eq!(song.disc_number, Some(1));
    assert_eq!(album.song[1].bit_depth, None);
    assert_eq!(album.song[1].suffix.as_deref(), Some("mp3"));
}

#[test]
fn album_list_reads_the_albums() {
    let list = parse_reply::<AlbumListBody>(ALBUM_LIST.as_bytes()).expect("parse");
    assert_eq!(list.album_list.album.len(), 1);
    assert_eq!(list.album_list.album[0].name, "Newest");
    assert_eq!(
        list.album_list.album[0].created.as_deref(),
        Some("2026-12-01T09:00:00Z")
    );
}

#[test]
fn playlists_and_one_playlist() {
    let lists = parse_reply::<PlaylistsBody>(PLAYLISTS.as_bytes())
        .expect("parse")
        .playlists;
    assert_eq!(lists.playlist.len(), 2);
    let road = &lists.playlist[0];
    assert_eq!(
        (road.id.as_str(), road.song_count, road.duration),
        ("pl-1", 25, 6000)
    );
    assert_eq!((road.owner.as_deref(), road.public), (Some("joe"), false));
    assert_eq!(road.comment.as_deref(), Some("long drive"));
    assert_eq!(lists.playlist[1].owner, None);

    let one = parse_reply::<PlaylistBody>(PLAYLIST.as_bytes())
        .expect("parse")
        .playlist;
    assert_eq!(one.entry.len(), 1);
    assert_eq!(one.entry[0].title, "Dawn");
    assert_eq!(one.entry[0].album_id.as_deref(), Some("al-1"));
}

#[test]
fn search_returns_artists_albums_and_songs() {
    let found = parse_reply::<SearchBody>(SEARCH.as_bytes())
        .expect("parse")
        .result;
    assert_eq!(found.artist.len(), 1);
    assert_eq!(found.album[0].song_count, 10);
    assert_eq!(found.song[0].title, "Dawn");
    let none = parse_reply::<SearchBody>(SEARCH_EMPTY.as_bytes())
        .expect("parse")
        .result;
    assert_eq!(
        (none.artist.len(), none.album.len(), none.song.len()),
        (0, 0, 0)
    );
}

#[test]
fn every_call_hits_its_endpoint_with_its_parameters() {
    let dir = sandbox("calls");
    let args = |name: &str| fs::read_to_string(dir.join(name)).expect("args");
    let c = serving(&dir, ARTISTS);
    assert_eq!(c.artists().expect("artists").index.len(), 2);
    assert!(args("args").contains("/rest/getArtists?"));
    let c = serving(&dir, ARTIST);
    assert_eq!(c.artist("ar-1").expect("artist").album.len(), 2);
    assert!(args("args").contains("/rest/getArtist?") && args("args").contains("&id=ar-1"));
    let c = serving(&dir, ALBUM);
    assert_eq!(c.album("al-1").expect("album").song.len(), 2);
    let c = serving(&dir, ALBUM_LIST);
    assert_eq!(
        c.album_list(AlbumList::Newest, 30, 60).expect("list").len(),
        1
    );
    assert!(args("args").contains("&type=newest&size=30&offset=60"));
    c.album_list(AlbumList::Newest, 501, 0)
        .expect("bounded list");
    assert!(args("args").contains("&type=newest&size=500&offset=0"));
    let c = serving(&dir, PLAYLISTS);
    assert_eq!(c.playlists().expect("playlists").len(), 2);
    let c = serving(&dir, PLAYLIST);
    assert_eq!(c.playlist("pl-1").expect("playlist").entry.len(), 1);
    let c = serving(&dir, SEARCH);
    let found = c
        .search("dawn & dusk", SearchLimits::default())
        .expect("search");
    assert_eq!(found.song.len(), 1);
    assert!(
        args("args").contains("&query=dawn%20%26%20dusk&artistCount=20&albumCount=20&songCount=40")
    );
    let c = serving(&dir, PING);
    c.scrobble("tr-1", Some(1_700_000_000_000), true)
        .expect("scrobble");
    assert!(args("args").contains("/rest/scrobble?"));
    assert!(args("args").contains("&id=tr-1&submission=true&time=1700000000000"));
    c.scrobble("tr-1", None, false).expect("now playing");
    assert!(args("args").contains("&id=tr-1&submission=false"));
    assert!(!args("args").contains("&time="));
}

#[test]
fn every_album_list_kind_has_its_subsonic_name() {
    let names = [
        (AlbumList::Random, "random"),
        (AlbumList::Newest, "newest"),
        (AlbumList::Frequent, "frequent"),
        (AlbumList::Recent, "recent"),
        (AlbumList::AlphabeticalByName, "alphabeticalByName"),
        (AlbumList::AlphabeticalByArtist, "alphabeticalByArtist"),
        (AlbumList::Starred, "starred"),
    ];
    for (kind, name) in names {
        assert_eq!(kind.as_str(), name);
    }
}

// ----------------------------------------------------------- error mapping

#[test]
fn empty_artist_index_is_distinct_from_a_missing_artist() {
    let dir = sandbox("no-artists");
    let c = serving(&dir, FAILED_70);
    assert_eq!(c.artists().unwrap(), Artists::default());
    assert_eq!(c.artist("missing").unwrap_err(), Error::NotFound);
}

#[test]
fn failed_replies_map_to_errors() {
    assert_eq!(
        parse_reply::<PingBody>(FAILED_40.as_bytes()).err(),
        Some(Error::WrongCredentials)
    );
    assert_eq!(
        parse_reply::<PingBody>(FAILED_70.as_bytes()).err(),
        Some(Error::NotFound)
    );
    assert_eq!(api_error(41, "ldap"), Error::WrongCredentials);
    assert_eq!(api_error(50, "no"), Error::NotAuthorized);
    assert_eq!(
        api_error(20, "upgrade"),
        Error::Api {
            code: 20,
            message: "upgrade".into()
        }
    );
    assert_eq!(
        Error::WrongCredentials.to_string(),
        "Wrong user name or password."
    );
}

#[test]
fn not_json_and_odd_status_are_bad_responses() {
    assert!(matches!(
        parse_reply::<PingBody>(b"<html>"),
        Err(Error::BadResponse(_))
    ));
    let odd = br#"{"subsonic-response":{"status":"maybe"}}"#;
    assert!(matches!(
        parse_reply::<PingBody>(odd),
        Err(Error::BadResponse(_))
    ));
    assert!(matches!(
        parse_reply::<PingBody>(b"{}"),
        Err(Error::BadResponse(_))
    ));
}

#[test]
fn curl_exit_codes_map_to_errors() {
    assert_eq!(curl_error(Some(6), ""), Error::Dns);
    assert_eq!(curl_error(Some(7), ""), Error::Connect);
    assert_eq!(curl_error(Some(28), ""), Error::Timeout);
    assert_eq!(curl_error(Some(60), ""), Error::Tls);
    assert_eq!(curl_error(Some(63), ""), Error::TooLarge);
    let refused = "curl: (22) The requested URL returned error: 404";
    assert_eq!(curl_error(Some(22), refused), Error::Http(404));
    assert_eq!(curl_error(Some(22), "curl: (22) odd"), Error::Http(0));
    assert!(matches!(
        curl_error(Some(2), "x"),
        Error::Curl { code: 2, .. }
    ));
    assert!(matches!(curl_error(None, ""), Error::Tool(_)));
}

#[test]
fn a_failing_curl_reaches_the_caller() {
    let dir = sandbox("exit");
    let timeout = client(&fake_curl(&dir, "echo 'curl: (28) timed out' >&2; exit 28"));
    assert_eq!(timeout.ping().err(), Some(Error::Timeout));
    let http = client(&fake_curl(
        &dir,
        "echo 'curl: (22) The requested URL returned error: 502' >&2; exit 22",
    ));
    assert_eq!(http.ping().err(), Some(Error::Http(502)));
    let missing = client("/nonexistent/curl");
    assert!(matches!(missing.ping(), Err(Error::Tool(_))));
}

#[test]
fn an_oversized_reply_is_cut_off() {
    let dir = sandbox("big");
    let program = fake_curl(&dir, "head -c 33000000 /dev/zero");
    assert_eq!(client(&program).ping().err(), Some(Error::TooLarge));
}

// --------------------------------------------------------------- downloads

/// A curl stand-in that behaves like a download: honours `--output`, appends (resume),
/// and prints the content type for `--write-out`.
fn download_script(dir: &Path, body: &str, content_type: &str) -> String {
    let script = format!(
        "printf '%s\\n' \"$@\" > '{args}'\ncat >> '{args}'\n\
         while [ $# -gt 0 ]; do [ \"$1\" = --output ] && out=\"$2\"; shift; done\n\
         printf '%s' '{body}' >> \"$out\"\n\
         printf '%s' '{content_type}'",
        args = dir.join("args").display(),
    );
    fake_curl(dir, &script)
}

fn run_download(c: &Client, dest: &Path) -> Result<u64, Error> {
    let cancel = AtomicBool::new(false);
    c.download_file(&c.download_url("tr-1"), dest, &cancel, &mut |_| {})
}

#[test]
fn a_download_goes_through_a_part_file_and_is_renamed() {
    let dir = sandbox("download");
    let c = client(&download_script(&dir, "AUDIO", "audio/flac"));
    let dest = dir.join("Music/Artist/Album/01 Dawn.flac");
    assert_eq!(run_download(&c, &dest), Ok(5));
    assert_eq!(fs::read(&dest).expect("file"), b"AUDIO");
    assert!(!part_path(&dest).exists());
    let args = fs::read_to_string(dir.join("args")).expect("args");
    assert!(args.contains("--continue-at\n-\n"));
    assert!(args.contains("--speed-limit\n1024\n--speed-time\n30\n"));
    assert!(!args.contains("--max-time"));
    assert!(args.contains("--output\n") && args.contains("01 Dawn.flac.part\n"));
    assert!(args.contains("/rest/download?"));
}

#[test]
fn a_download_resumes_a_part_file() {
    let dir = sandbox("resume");
    let c = client(&download_script(&dir, "DEF", "audio/mpeg"));
    let dest = dir.join("a.mp3");
    fs::write(part_path(&dest), "ABC").expect("part");
    let mut seen = Vec::new();
    let cancel = AtomicBool::new(false);
    let size = c.download_file(&c.download_url("t"), &dest, &cancel, &mut |n| seen.push(n));
    assert_eq!(size, Ok(6));
    assert_eq!(fs::read(&dest).expect("file"), b"ABCDEF");
    assert_eq!(seen.last(), Some(&6));
}

#[test]
fn a_refused_range_restarts_from_the_beginning() {
    let dir = sandbox("restart");
    let counter = dir.join("calls");
    let script = format!(
        "if [ ! -e '{c}' ]; then : > '{c}'; \
         echo 'curl: (22) The requested URL returned error: 416' >&2; exit 22; fi\n\
         while [ $# -gt 0 ]; do [ \"$1\" = --output ] && out=\"$2\"; shift; done\n\
         printf '%s' \"$(cat \"$out\" 2>/dev/null)NEW\" > \"$out\"\n\
         printf 'audio/ogg'",
        c = counter.display()
    );
    let c = client(&fake_curl(&dir, &script));
    let dest = dir.join("b.ogg");
    fs::write(part_path(&dest), "STALE").expect("part");
    assert_eq!(run_download(&c, &dest), Ok(3));
    assert_eq!(fs::read(&dest).expect("file"), b"NEW");
}

#[test]
fn a_download_failure_keeps_the_part_and_maps_the_error() {
    let dir = sandbox("fail");
    let program = fake_curl(
        &dir,
        "while [ $# -gt 0 ]; do [ \"$1\" = --output ] && printf 'AB' >> \"$2\"; shift; done\n\
         echo 'curl: (28) Operation too slow' >&2; exit 28",
    );
    let c = client(&program);
    let dest = dir.join("c.flac");
    assert_eq!(run_download(&c, &dest), Err(Error::Timeout));
    assert!(!dest.exists());
    assert_eq!(fs::read(part_path(&dest)).expect("part kept"), b"AB");
}

#[test]
fn a_json_reply_in_place_of_audio_is_the_servers_error() {
    let dir = sandbox("jsonerr");
    let reply = dir.join("reply.json");
    fs::write(&reply, FAILED_40).expect("fixture");
    let script = format!(
        "while [ $# -gt 0 ]; do [ \"$1\" = --output ] && cp '{}' \"$2\"; shift; done\n\
         printf 'application/json; charset=utf-8'",
        reply.display()
    );
    let c = client(&fake_curl(&dir, &script));
    let dest = dir.join("d.flac");
    assert_eq!(run_download(&c, &dest), Err(Error::WrongCredentials));
    assert!(!dest.exists() && !part_path(&dest).exists());
}

#[test]
fn a_cancelled_download_stops_and_reports_it() {
    let dir = sandbox("cancel");
    let program = fake_curl(
        &dir,
        "while [ $# -gt 0 ]; do [ \"$1\" = --output ] && printf 'AB' >> \"$2\"; shift; done\n\
         sleep 30",
    );
    let c = client(&program);
    let dest = dir.join("e.flac");
    let cancel = AtomicBool::new(false);
    let started = std::time::Instant::now();
    let result = thread::scope(|scope| {
        let handle =
            scope.spawn(|| c.download_file(&c.download_url("t"), &dest, &cancel, &mut |_| {}));
        thread::sleep(Duration::from_millis(400));
        cancel.store(true, Ordering::Relaxed);
        handle.join().expect("thread")
    });
    assert_eq!(result, Err(Error::Cancelled));
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(!dest.exists());
}

#[test]
fn a_download_needs_an_http_address() {
    let dir = sandbox("scheme");
    let c = client("/bin/false");
    let cancel = AtomicBool::new(false);
    let result = c.download_file("file:///etc/passwd", &dir.join("x"), &cancel, &mut |_| {});
    assert_eq!(result, Err(Error::InvalidUrl));
}

#[test]
fn the_sign_in_reaches_curl_on_stdin_and_never_on_its_command_line() {
    let dir = sandbox("secret-argv");
    fs::write(dir.join("reply.json"), PING).expect("fixture");
    let script = format!(
        "printf '%s\\n' \"$@\" > '{}'\ncat > '{}'\ncat '{}'",
        dir.join("argv").display(),
        dir.join("stdin").display(),
        dir.join("reply.json").display()
    );
    client(&fake_curl(&dir, &script)).ping().expect("ping");
    let argv = fs::read_to_string(dir.join("argv")).expect("argv");
    assert!(argv.contains("--config\n-\n"));
    for secret in [
        "t=",
        "s=",
        "u=",
        "p=",
        "auth=",
        "joe",
        "tok456",
        "slt123",
        "music.example",
    ] {
        assert!(!argv.contains(secret), "{secret} in {argv}");
    }
    let config = fs::read_to_string(dir.join("stdin")).expect("stdin");
    assert_eq!(
        config,
        "url = \"https://music.example/rest/ping?u=joe&t=tok456&s=slt123&v=1.16.1&c=reborn-y2&f=json\"\n"
    );
}

#[test]
fn a_url_is_escaped_for_a_curl_config() {
    assert_eq!(
        url_config("http://h/a\"b\\c\nd", &[]),
        "url = \"http://h/a\\\"b\\\\c\\nd\"\n"
    );
}

#[test]
fn endpoints_fall_back_on_network_error_and_remember_good_address() {
    let dir = sandbox("endpoints");
    let script = format!(
        "cfg=$(cat)\n\
         printf '%s\\n---\\n' \"$cfg\" >> '{0}/calls'\n\
         case \"$cfg\" in\n\
         *down.example*) exit 7;;\n\
         esac\n\
         printf '%s' '{{\"subsonic-response\":{{\"status\":\"ok\",\"version\":\"1.16.1\",\"serverVersion\":\"0.53.0\"}}}}'",
        dir.display()
    );
    let ep = crate::endpoints::Endpoints {
        auto_switch: true,
        local: Some(crate::endpoints::Local {
            ssid: "Home".into(),
            url: "http://192.168.1.20:4533".into(),
        }),
        external: vec!["https://down.example".into(), "https://up.example".into()],
        headers: vec![crate::endpoints::Header {
            name: "X-Access".into(),
            value: "SECRET".into(),
        }],
    };
    let creds = Credentials::from_password_with(ep, "joe", "pw").expect("creds");
    let client = Client::from_credentials(&creds)
        .expect("client")
        .with_curl(&fake_curl(&dir, &script))
        .with_ssid(std::sync::Arc::new(|| Some("Away".into())));
    let info = client.ping().expect("fallback ping");
    assert_eq!(info.server_version, "0.53.0");
    // Second call starts at the remembered address instead of retrying down.example.
    client.ping().expect("remembered ping");
    let calls = fs::read_to_string(dir.join("calls")).expect("calls");
    assert_eq!(calls.matches("down.example").count(), 1);
    assert_eq!(calls.matches("up.example").count(), 2);
    assert!(calls.contains("header = \"X-Access: SECRET\""));
}

#[test]
fn http_errors_do_not_fall_back_to_backup_address() {
    let dir = sandbox("no-fallback");
    let script = format!(
        "cfg=$(cat)\n\
         printf '%s\\n' \"$cfg\" >> '{0}/calls'\n\
         printf 'The requested URL returned error: 404\\n' >&2\n\
         exit 22",
        dir.display()
    );
    let ep = crate::endpoints::Endpoints::from_legacy(
        "https://first.example",
        Some("https://second.example"),
    );
    let creds = Credentials::from_password_with(ep, "joe", "pw").expect("creds");
    let client = Client::from_credentials(&creds)
        .expect("client")
        .with_curl(&fake_curl(&dir, &script));
    assert_eq!(client.ping(), Err(Error::Http(404)));
    let calls = fs::read_to_string(dir.join("calls")).expect("calls");
    assert!(!calls.contains("second.example"));
}

#[test]
fn favorite_and_playlist_writes_use_the_subsonic_song_and_occurrence_parameters() {
    use reborn_core::NavidromeEdit::*;
    let dir = sandbox("edits");
    let c = serving(
        &dir,
        r#"{"subsonic-response":{"status":"ok","starred2":{"song":[{"id":"a&b","starred":"2026-01-01T01:00:00Z"}]},"playlist":{"entry":[{"id":"x"},{"id":"a&b"}]}}}"#,
    );
    let args = || fs::read_to_string(dir.join("args")).unwrap();
    assert!(c.favorites().unwrap()[0].starred.is_some());
    assert!(args().contains("/rest/getStarred2?"));
    for (edit, endpoint, params) in [
        (
            Rename {
                playlist: "p".into(),
                name: "Rain".into(),
            },
            "updatePlaylist",
            "&playlistId=p&name=Rain",
        ),
        (
            Favorite {
                song: "a&b".into(),
                starred: true,
            },
            "star",
            "&id=a%26b",
        ),
        (
            Favorite {
                song: "a&b".into(),
                starred: false,
            },
            "unstar",
            "&id=a%26b",
        ),
        (
            Add {
                song: "a&b".into(),
                playlist: "p".into(),
            },
            "updatePlaylist",
            "&playlistId=p&songIdToAdd=a%26b",
        ),
        (
            Create {
                song: "a&b".into(),
                name: "Jazz & Pop".into(),
            },
            "createPlaylist",
            "&name=Jazz%20%26%20Pop&songId=a%26b",
        ),
        (
            Remove {
                song: "a&b".into(),
                playlist: "p".into(),
                index: 1,
            },
            "updatePlaylist",
            "&playlistId=p&songIndexToRemove=1",
        ),
    ] {
        c.edit(&edit).unwrap();
        assert!(args().contains(&format!("/rest/{endpoint}?")));
        assert!(args().contains(params));
    }
    assert!(c
        .edit(&Remove {
            song: "x".into(),
            playlist: "p".into(),
            index: 1
        })
        .is_err());
    assert!(args().contains("/rest/getPlaylist?"));
    fs::write(
        dir.join("reply.json"),
        r#"{"subsonic-response":{"status":"failed","error":{"code":50,"message":"Forbidden"}}}"#,
    )
    .unwrap();
    assert!(matches!(
        c.edit(&Favorite {
            song: "x".into(),
            starred: true
        }),
        Err(Error::NotAuthorized)
    ));
}

#[test]
fn remote_lyrics_prefer_timestamps_and_fall_back_to_plain_text() {
    let dir = sandbox("remote-lyrics");
    let c = serving(
        &dir,
        r#"{"subsonic-response":{"status":"ok","lyricsList":{"structuredLyrics":[{"synced":false,"line":[{"value":"other"}]},{"synced":true,"offset":100,"line":[{"start":2000,"value":"two"},{"start":0,"value":"one"}]}]}}}"#,
    );
    let doc = c.song_lyrics("s1", "A", "B").unwrap().unwrap();
    assert!(doc.synced);
    assert_eq!(doc.active(1899), Some(0));
    assert_eq!(doc.active(1900), Some(1));
    assert_eq!(&*doc.lines[1].text, "two");
    assert!(fs::read_to_string(dir.join("args"))
        .unwrap()
        .contains("/rest/getLyricsBySongId?"));
    fs::write(
        dir.join("reply.json"),
        r#"{"subsonic-response":{"status":"ok","lyrics":{"value":"first\nsecond"}}}"#,
    )
    .unwrap();
    let doc = c.song_lyrics("s1", "A & B", "Title").unwrap().unwrap();
    assert!(!doc.synced);
    assert_eq!(doc.lines.len(), 2);
    assert!(fs::read_to_string(dir.join("args"))
        .unwrap()
        .contains("&artist=A%20%26%20B&title=Title"));
}
