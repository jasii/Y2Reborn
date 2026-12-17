use super::*;
use crate::curl_exchange::test_support::fake_curl;

/// The jobs, the protected songs and the network state are the process's: tests that use them
/// take turns.
fn turn() -> std::sync::MutexGuard<'static, ()> {
    TEST_TURN.lock().unwrap_or_else(|e| e.into_inner())
}

fn sandbox(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nd-stream-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("temp dir");
    dir
}

/// Every call writes `body` to the file curl was asked for and says it is audio.
fn serving(body: &str) -> String {
    format!(
        "while [ $# -gt 0 ]; do [ \"$1\" = --output ] && out=\"$2\"; shift; done\n\
         printf '{body}' >> \"$out\"\nprintf 'audio/flac'"
    )
}

fn setup_in(dir: &Path, script: &str, quality: StreamQuality) -> Setup {
    let cache_dir = dir.join("cache");
    fs::create_dir_all(&cache_dir).expect("cache");
    let program = fake_curl(dir, script);
    Setup {
        client: Client::new("https://music.example/", "joe", "slt123", "tok456")
            .expect("client")
            .with_curl(&program),
        quality,
        cache_dir,
        cap_bytes: 1 << 30,
    }
}

fn song(id: &str) -> Song {
    Song {
        cover_art: None,
        id: id.into(),
        suffix: "flac".into(),
    }
}

fn never() -> bool {
    false
}

fn read_all(stream: &Stream) -> Vec<u8> {
    let fd = stream
        .reader()
        .expect("reader")
        .try_clone_to_owned()
        .expect("dup");
    let mut bytes = Vec::new();
    fs::File::from(fd)
        .read_to_end(&mut bytes)
        .expect("read the pipe");
    bytes
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(20));
    }
}

fn old(path: &Path, seconds_ago: u64) {
    let file = fs::File::options().write(true).open(path).expect("open");
    file.set_modified(SystemTime::now() - Duration::from_secs(seconds_ago))
        .expect("mtime");
}

#[test]
fn a_cached_song_opens_as_a_file_without_the_network() {
    let _turn = turn();
    let dir = sandbox("cached");
    let setup = setup_in(&dir, "exit 1", StreamQuality::Original);
    let s = song("cached1");
    fs::write(setup.cache_path(&s), b"audio").expect("cached");
    set_network(Network::Offline);
    let opened = setup.open(&s, 0, &never);
    set_network(Network::Online);
    match opened {
        Ok(Opened::File { path, .. }) => assert_eq!(path, setup.cache_dir.join("cached1.flac")),
        _ => unreachable!("a complete song opens from the cache"),
    }
}

#[test]
fn a_song_that_is_not_cached_needs_wifi() {
    let _turn = turn();
    let dir = sandbox("offline");
    let setup = setup_in(&dir, "exit 1", StreamQuality::Original);
    set_network(Network::Offline);
    let result = setup.open(&song("far1"), 0, &never);
    set_network(Network::Online);
    assert_eq!(
        result.err().map(|e| e.0),
        Some("Connect to Wi-Fi to stream".to_owned())
    );
    assert!(!busy(), "nothing was fetched");
}

#[test]
fn an_uncached_song_streams_through_the_pipe_and_lands_in_the_cache() {
    let _turn = turn();
    let dir = sandbox("stream");
    let setup = setup_in(&dir, &serving("SONGBYTES"), StreamQuality::Original);
    let s = song("stream1");
    let Ok(Opened::Pipe { stream, base_ms }) = setup.open(&s, 0, &never) else {
        unreachable!("an uncached song streams");
    };
    assert_eq!(base_ms, 0);
    assert_eq!(read_all(&stream), b"SONGBYTES");
    wait_until("the song in the cache", || setup.is_cached(&s));
    assert_eq!(setup.seek_policy(&s), Seek::Free);
    assert!(!part_of(&setup.cache_path(&s)).exists());
    drop(stream);
    // The next start is a file.
    assert!(matches!(setup.open(&s, 0, &never), Ok(Opened::File { .. })));
}

#[test]
fn a_song_that_needs_seeking_arrives_whole_before_it_opens() {
    let _turn = turn();
    let dir = sandbox("whole");
    let setup = setup_in(&dir, &serving("MOOV"), StreamQuality::Original);
    let s = Song {
        cover_art: None,
        id: "m4a1".into(),
        suffix: "m4a".into(),
    };
    match setup.open(&s, 0, &never) {
        Ok(Opened::File { path, .. }) => assert_eq!(fs::read(path).expect("file"), b"MOOV"),
        _ => unreachable!("an m4a opens as a file"),
    }
}

#[test]
fn a_restored_position_in_the_original_waits_for_the_whole_file() {
    let _turn = turn();
    let dir = sandbox("restore");
    let setup = setup_in(&dir, &serving("FLACDATA"), StreamQuality::Original);
    assert!(matches!(
        setup.open(&song("resume1"), 61_000, &never),
        Ok(Opened::File { .. })
    ));
}

#[test]
fn a_transcoded_stream_restarts_at_the_seek_with_a_time_offset() {
    let _turn = turn();
    let dir = sandbox("offset");
    let args = dir.join("args");
    // The cover fetch is a call of its own: only the song's arguments are kept.
    let script = format!(
        "all=\"$*$(cat)\"\nwhile [ $# -gt 0 ]; do [ \"$1\" = --output ] && out=\"$2\"; shift; done\n\
         case \"$out\" in *cover*) ;; *) printf '%s\\n' \"$all\" > '{}';; esac\n\
         printf 'OPUS' >> \"$out\"\nprintf 'audio/flac'",
        args.display(),
    );
    let setup = setup_in(&dir, &script, StreamQuality::Opus192);
    let s = song("seek1");
    assert_eq!(setup.seek_policy(&s), Seek::Restart);
    let Ok(Opened::Pipe { stream, base_ms }) = setup.open(&s, 93_400, &never) else {
        unreachable!("a seek in a transcoded song streams again");
    };
    assert_eq!(base_ms, 93_000);
    assert_eq!(read_all(&stream), b"OPUS");
    let seen = fs::read_to_string(args).expect("curl arguments");
    assert!(seen.contains("timeOffset=93"), "{seen}");
    assert!(seen.contains("format=opus"), "{seen}");
    wait_until("the job to end", || !busy());
    assert!(!setup.is_cached(&s), "a partial song is not kept");
    drop(stream);
    assert!(
        groups(&setup.cache_dir).iter().all(|g| g.files.is_empty()
            || g.files
                .iter()
                .all(|f| !f.to_string_lossy().ends_with(".tmp"))),
        "its temporary file is gone"
    );
}

#[test]
fn the_original_cannot_be_sought_before_it_has_loaded() {
    let _turn = turn();
    let dir = sandbox("refuse");
    let setup = setup_in(&dir, "exit 1", StreamQuality::Original);
    let s = song("refuse1");
    assert_eq!(setup.seek_policy(&s), Seek::Refuse);
    fs::write(setup.cache_path(&s), b"x").expect("cached");
    assert_eq!(setup.seek_policy(&s), Seek::Free);
}

#[test]
fn a_prefetch_fills_the_cache_and_a_dropped_one_cleans_up() {
    let _turn = turn();
    let dir = sandbox("prefetch");
    let slow =
        "while [ $# -gt 0 ]; do [ \"$1\" = --output ] && printf 'AB' >> \"$2\"; shift; done\n\
                sleep 30";
    let setup = setup_in(&dir, slow, StreamQuality::Original);
    let s = song("next1");
    let prefetch = setup.prefetch(&s).expect("prefetch");
    assert_eq!(prefetch.id(), "next1");
    wait_until("the part file", || part_of(&setup.cache_path(&s)).exists());
    assert!(busy());
    // The queue changed: nobody needs the song any more.
    drop(prefetch);
    wait_until("the part file to go", || {
        !part_of(&setup.cache_path(&s)).exists()
    });
    wait_until("the job to end", || !busy());
    assert!(!setup.is_cached(&s));

    let setup = setup_in(&dir, &serving("DONE"), StreamQuality::Original);
    let next = song("next2");
    let prefetch = setup.prefetch(&next).expect("prefetch");
    wait_until("the song in the cache", || setup.is_cached(&next));
    assert!(setup.prefetch(&next).is_none(), "cached songs need none");
    drop(prefetch);
    assert!(setup.is_cached(&next), "a finished fetch stays");
}

#[test]
fn immediately_replaying_a_cancelled_prefetch_reads_only_the_new_file() {
    let _turn = turn();
    let dir = sandbox("reselect");
    let dest = dir.join("song.mp3");
    let attach = |fetch| {
        Attach {
            id: "reselect".into(),
            dest: dest.clone(),
            cacheable: true,
            resumable: false,
            fetch,
            cache_dir: dir.clone(),
            cap_bytes: 1_000_000,
            thread: "reselect",
        }
        .run()
    };
    let release = Arc::new(AtomicBool::new(false));
    let gate = release.clone();
    let first = attach(Arc::new(move |path, _, _| {
        fs::write(part_of(path), b"old").unwrap();
        wait_until("old writer released", || gate.load(Ordering::Acquire));
        Err(Fetched::Cancelled)
    }));
    wait_until("old file", || part_of(&dest).exists());
    drop(first);
    let next = attach(Arc::new(|path, _, _| {
        fs::write(part_of(path), b"new").unwrap();
        fs::rename(part_of(path), path).unwrap();
        Ok(())
    }));
    let stream = Stream::start(next).unwrap();
    let waiting = !stream.lease.job.ready.load(Ordering::Acquire);
    release.store(true, Ordering::Release);
    assert!(waiting);
    assert_eq!(read_all(&stream), b"new");
}

#[test]
fn a_stream_and_a_prefetch_of_one_song_share_the_download() {
    let _turn = turn();
    let dir = sandbox("share");
    let counter = dir.join("calls");
    // Covers are fetched by their own calls: only the song's counts.
    let script = format!(
        "while [ $# -gt 0 ]; do [ \"$1\" = --output ] && out=\"$2\"; shift; done\n\
         case \"$out\" in *cover*) ;; *) echo x >> '{}';; esac\n\
         sleep 1\nprintf 'SHARED' >> \"$out\"\nprintf 'audio/flac'",
        counter.display(),
    );
    let setup = setup_in(&dir, &script, StreamQuality::Original);
    let s = song("share1");
    let prefetch = setup.prefetch(&s).expect("prefetch");
    let Ok(Opened::Pipe { stream, .. }) = setup.open(&s, 0, &never) else {
        unreachable!("streams");
    };
    // The prefetch goes; the song still plays.
    drop(prefetch);
    assert_eq!(read_all(&stream), b"SHARED");
    let calls = fs::read_to_string(&counter).expect("calls");
    assert_eq!(calls.lines().count(), 1, "one download for both");
}

#[test]
fn a_failed_download_is_tried_once_more_and_the_song_resumes() {
    let _turn = turn();
    let dir = sandbox("retry");
    let flag = dir.join("failed-once");
    let script = format!(
        "while [ $# -gt 0 ]; do [ \"$1\" = --output ] && out=\"$2\"; shift; done\n\
         case \"$out\" in *cover*) printf 'IMG' >> \"$out\"; printf 'image/jpeg'; exit 0;; esac\n\
         if [ ! -e '{f}' ]; then : > '{f}'; printf 'AB' >> \"$out\"; \
         echo 'curl: (56) connection reset' >&2; exit 56; fi\n\
         printf 'CD' >> \"$out\"; printf 'audio/flac'",
        f = flag.display()
    );
    let setup = setup_in(&dir, &script, StreamQuality::Original);
    let s = song("retry1");
    let Ok(Opened::Pipe { stream, .. }) = setup.open(&s, 0, &never) else {
        unreachable!("streams");
    };
    assert_eq!(read_all(&stream), b"ABCD");
    assert_eq!(stream.failure(), None);
}

#[test]
fn a_download_that_keeps_failing_ends_the_stream_and_leaves_no_part_file() {
    let _turn = turn();
    let dir = sandbox("giveup");
    let script =
        "while [ $# -gt 0 ]; do [ \"$1\" = --output ] && printf 'AB' >> \"$2\"; shift; done\n\
                  echo 'curl: (56) connection reset' >&2; exit 56";
    let setup = setup_in(&dir, script, StreamQuality::Original);
    let s = song("giveup1");
    let Ok(Opened::Pipe { stream, .. }) = setup.open(&s, 0, &never) else {
        unreachable!("streams");
    };
    let heard = read_all(&stream);
    assert!(heard.len() <= 4, "only what arrived: {heard:?}");
    assert!(stream.failure().is_some());
    wait_until("the part file to go", || {
        !part_of(&setup.cache_path(&s)).exists()
    });
    assert!(!setup.is_cached(&s));
}

#[test]
fn losing_wifi_ends_the_streaming_song_with_the_message() {
    let _turn = turn();
    let dir = sandbox("lost");
    let slow =
        "while [ $# -gt 0 ]; do [ \"$1\" = --output ] && printf 'AB' >> \"$2\"; shift; done\n\
                sleep 30";
    let setup = setup_in(&dir, slow, StreamQuality::Original);
    let s = song("lost1");
    let Ok(Opened::Pipe { stream, .. }) = setup.open(&s, 0, &never) else {
        unreachable!("streams");
    };
    wait_until("the song to be fetching", busy);
    assert!(network_lost());
    let heard = read_all(&stream);
    assert!(heard.len() <= 2);
    assert_eq!(stream.failure().as_deref(), Some(WIFI_LOST));
    wait_until("the job to end", || !busy());
}

#[test]
fn the_cache_drops_the_least_recently_used_song_first() {
    let _turn = turn();
    let dir = sandbox("lru");
    let cache = dir.join("cache");
    fs::create_dir_all(&cache).expect("cache");
    for (name, age) in [("a.flac", 300), ("b.flac", 200), ("c.flac", 100)] {
        let path = cache.join(name);
        fs::write(&path, vec![0u8; 100]).expect("song");
        old(&path, age);
    }
    // 300 bytes, cap 250: the oldest goes.
    assert_eq!(evict(&cache, 250), 100);
    assert!(!cache.join("a.flac").exists());
    assert!(cache.join("b.flac").exists() && cache.join("c.flac").exists());
    // Playing a song makes it the newest.
    touch(&cache.join("b.flac"));
    assert_eq!(evict(&cache, 150), 100);
    assert!(cache.join("b.flac").exists() && !cache.join("c.flac").exists());
}

#[test]
fn the_song_playing_or_arriving_is_never_evicted() {
    let _turn = turn();
    let dir = sandbox("protect");
    let cache = dir.join("cache");
    fs::create_dir_all(&cache).expect("cache");
    for (name, age) in [("old.flac", 300), ("other.flac", 200)] {
        let path = cache.join(name);
        fs::write(&path, vec![0u8; 100]).expect("song");
        old(&path, age);
    }
    fs::write(cache.join("old.cover"), vec![0u8; 10]).expect("cover");
    let guard = Protect::new("old");
    assert_eq!(evict(&cache, 0), 100, "only the other one goes");
    assert!(cache.join("old.flac").exists() && cache.join("old.cover").exists());
    drop(guard);
    assert_eq!(clear(&cache), 110);
    assert!(fs::read_dir(&cache).expect("dir").next().is_none());
}

#[test]
fn the_cover_and_the_audio_of_a_song_are_evicted_together() {
    let _turn = turn();
    let dir = sandbox("group");
    let cache = dir.join("cache");
    fs::create_dir_all(&cache).expect("cache");
    fs::write(cache.join("s.flac"), vec![0u8; 100]).expect("song");
    fs::write(cache.join("s.cover"), vec![0u8; 20]).expect("cover");
    assert_eq!(evict(&cache, 50), 120);
    assert!(fs::read_dir(&cache).expect("dir").next().is_none());
}

#[test]
fn a_sweep_removes_what_a_crash_left_half_written() {
    let dir = sandbox("sweep");
    fs::write(dir.join("x.flac.part"), b"p").expect("part");
    fs::write(dir.join("x.at3.tmp"), b"t").expect("tmp");
    fs::write(dir.join("y.flac"), b"keep").expect("song");
    sweep(&dir);
    assert!(dir.join("y.flac").exists());
    assert!(!dir.join("x.flac.part").exists() && !dir.join("x.at3.tmp").exists());
}

#[test]
fn ids_become_safe_file_names() {
    assert_eq!(file_stem("Ab-12_z"), "Ab-12_z");
    assert_eq!(file_stem("../etc"), "x2e2e2f657463");
    assert_eq!(file_stem(""), "x");
    let long = "/api/items/".repeat(30);
    assert!(file_stem(&long).len() <= 64);
    assert_ne!(file_stem(&long), file_stem(&format!("{long}2")));
    assert_eq!(stem_of("abc.flac.part"), "abc");
}

#[test]
fn same_format_resume_seeks_in_the_complete_file() {
    let _turn = turn();
    let dir = sandbox("same-format");
    let setup = setup_in(&dir, &serving("MP3"), StreamQuality::Mp3320);
    let mut s = song("same");
    s.suffix = "mp3".into();
    assert!(matches!(
        setup.open(&s, 93_400, &never),
        Ok(Opened::File { .. })
    ));
}

#[test]
fn changed_cover_ids_get_new_cache_entries() {
    let dir = sandbox("cover-id");
    let setup = setup_in(&dir, "exit 1", StreamQuality::Original);
    let mut s = song("song");
    assert!(setup.cover_dest(&s).is_none());
    s.cover_art = Some("mf-song_123".into());
    let first = setup.cover_dest(&s).unwrap();
    s.cover_art = Some("mf-song_456".into());
    assert_ne!(first, setup.cover_dest(&s).unwrap());
}

#[test]
fn the_file_name_follows_the_quality() {
    let dir = sandbox("names");
    let original = setup_in(&dir, "exit 1", StreamQuality::Original);
    assert_eq!(
        original.cache_path(&song("id9")),
        original.cache_dir.join("id9.flac")
    );
    let opus = Setup {
        quality: StreamQuality::Opus192,
        ..original.clone()
    };
    assert_eq!(
        opus.cache_path(&song("id9")),
        opus.cache_dir.join("id9.192.opus")
    );
    assert_eq!(original.stream_options(None).format.as_deref(), Some("raw"));
    let mut mp3 = song("id9");
    mp3.suffix = "mp3".into();
    for (quality, name) in [
        (StreamQuality::Original, "id9.raw.mp3"),
        (StreamQuality::Mp3128, "id9.128.mp3"),
        (StreamQuality::Mp3320, "id9.320.mp3"),
    ] {
        let setup = Setup {
            quality,
            ..original.clone()
        };
        assert_eq!(setup.cache_path(&mp3), setup.cache_dir.join(name));
    }
    let odd = Song {
        cover_art: None,
        id: "id9".into(),
        suffix: "".into(),
    };
    assert_eq!(
        original.cache_path(&odd),
        original.cache_dir.join("id9.bin")
    );
}

#[test]
fn only_navidrome_tracks_make_songs() {
    let track = Track::navidrome(&reborn_core::NavidromeSong {
        id: "abc".into(),
        cover_art: Some("mf-abc_01".into()),
        title: "T".into(),
        suffix: "FLAC".into(),
        seconds: 200,
        ..Default::default()
    });
    assert_eq!(
        Song::of(&track),
        Some(Song {
            cover_art: Some("mf-abc_01".into()),
            id: "abc".into(),
            suffix: "flac".into()
        })
    );
    assert_eq!(Song::of(&Track::default()), None);
}
