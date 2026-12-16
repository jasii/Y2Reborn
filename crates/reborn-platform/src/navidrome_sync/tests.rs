use super::*;
use std::collections::HashMap;
use std::fs;
use std::sync::Mutex;

fn sandbox(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nd-sync-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("temp dir");
    dir
}

fn song(id: &str, artist: &str, album: &str, track: u32, title: &str) -> Song {
    Song {
        id: id.into(),
        title: title.into(),
        album: album.into(),
        artist: artist.into(),
        track: Some(track),
        suffix: Some("flac".into()),
        size: 1000,
        duration: 200,
        cover_art: Some(format!("cv-{album}")),
        ..Song::default()
    }
}

type Resolutions = HashMap<String, (String, String, Vec<Song>)>;

/// A server with a few albums and playlists; it records what is fetched.
#[derive(Clone, Default)]
struct Fake {
    resolved: Arc<Mutex<Resolutions>>,
    fetched: Arc<Mutex<Vec<String>>>,
    cached: Arc<Mutex<HashMap<String, PathBuf>>>,
    /// Interrupt (set the cancel flag) when this many songs have been fetched.
    interrupt_after: Arc<Mutex<Option<usize>>>,
    covers: Arc<Mutex<usize>>,
}

impl Fake {
    fn with(self, target: &Target, artist: &str, songs: Vec<Song>) -> Fake {
        self.resolved
            .lock()
            .expect("lock")
            .insert(target.key(), (target.name.clone(), artist.into(), songs));
        self
    }
}

impl Remote for Fake {
    fn resolve(&self, target: &Target) -> Result<Resolved, Error> {
        let table = self.resolved.lock().expect("lock");
        let (name, artist, songs) = table.get(&target.key()).cloned().ok_or(Error::NotFound)?;
        Ok(Resolved {
            name,
            artist,
            songs,
        })
    }
    fn fetch(
        &self,
        song: &Song,
        dest: &Path,
        cancel: &AtomicBool,
        _progress: &mut dyn FnMut(u64),
    ) -> Result<u64, Error> {
        let mut fetched = self.fetched.lock().expect("lock");
        if let Some(limit) = *self.interrupt_after.lock().expect("lock") {
            if fetched.len() >= limit {
                // A half-written file stays behind, as curl leaves it.
                let mut part = dest.as_os_str().to_os_string();
                part.push(".part");
                fs::write(PathBuf::from(part), b"half").expect("part");
                cancel.store(true, Ordering::Relaxed);
                return Err(Error::Cancelled);
            }
        }
        fetched.push(song.id.clone());
        fs::write(dest, vec![7u8; song.size as usize]).expect("song");
        Ok(song.size)
    }
    fn cover(&self, _id: &str, dest: &Path) -> Result<(), Error> {
        *self.covers.lock().expect("lock") += 1;
        fs::write(dest, b"jpg").map_err(|e| Error::Io(e.to_string()))
    }
    fn cached(&self, song: &Song) -> Option<PathBuf> {
        self.cached.lock().expect("lock").get(&song.id).cloned()
    }
    fn estimate(&self, song: &Song) -> u64 {
        song.size
    }
    fn extension(&self, _song: &Song) -> String {
        "flac".into()
    }
}

/// The index of synced songs is the process's: tests take turns.
static TURN: Mutex<()> = Mutex::new(());

struct Rig {
    _turn: std::sync::MutexGuard<'static, ()>,
    root: PathBuf,
    fake: Fake,
    cancel: Arc<AtomicBool>,
    online: Arc<AtomicBool>,
    outbox: Sender<Event>,
    events: Receiver<Event>,
}

impl Rig {
    fn new(name: &str) -> Rig {
        let (outbox, events) = channel();
        Rig {
            outbox,
            events,
            _turn: TURN.lock().unwrap_or_else(|e| e.into_inner()),
            root: sandbox(name),
            fake: Fake::default(),
            cancel: Arc::new(AtomicBool::new(false)),
            online: Arc::new(AtomicBool::new(true)),
        }
    }
    fn music(&self) -> PathBuf {
        self.root.join("music")
    }
    fn engine(&self) -> Engine {
        let online = Arc::clone(&self.online);
        let epoch = *super::generation();
        Engine::new(
            Box::new(self.fake.clone()),
            &self.music(),
            &self.root.join("state/navidrome-sync.json"),
            Box::new(move || online.load(Ordering::Relaxed)),
            Arc::clone(&self.cancel),
            self.outbox.clone(),
            epoch,
        )
        .with_free(Box::new(|_| Some(10_000_000_000)))
    }
}

fn album(id: &str, name: &str) -> Target {
    Target {
        kind: Kind::Album,
        id: id.into(),
        name: name.into(),
    }
}

fn playlist(id: &str, name: &str) -> Target {
    Target {
        kind: Kind::Playlist,
        id: id.into(),
        name: name.into(),
    }
}

fn run_all(engine: &mut Engine) {
    for _ in 0..20 {
        if engine.step() == Step::Idle {
            return;
        }
    }
}

fn changed(rig: &Rig) -> usize {
    rig.events
        .try_iter()
        .filter(|e| matches!(e, Event::Changed))
        .count()
}

#[test]
fn names_are_safe_for_ext4_and_fat() {
    assert_eq!(sanitize("AC/DC"), "AC_DC");
    assert_eq!(
        sanitize(r#"What?: "Yes" <no> a|b*c\d"#),
        "What__ _Yes_ _no_ a_b_c_d"
    );
    assert_eq!(sanitize("  ..Hidden. . "), "Hidden");
    assert_eq!(sanitize("..."), "Unknown");
    assert_eq!(sanitize(""), "Unknown");
    assert_eq!(sanitize("CON"), "CON_");
    assert_eq!(sanitize("com1.txt"), "com1.txt_");
    assert_eq!(sanitize("tab\there"), "tab_here");
    let long = "\u{e9}".repeat(300);
    assert!(sanitize(&long).len() <= 120, "bytes, not characters");
    assert!(sanitize(&"a. ".repeat(100)).len() <= 120);
    assert!(!sanitize(&"a ".repeat(100)).ends_with(' '));
}

#[test]
fn songs_are_named_by_number_and_disc() {
    assert_eq!(song_name(Some(3), None, "Neon Skyline"), "03 Neon Skyline");
    assert_eq!(song_name(Some(3), Some(1), "Neon"), "03 Neon");
    assert_eq!(song_name(Some(3), Some(2), "Neon"), "2-03 Neon");
    assert_eq!(song_name(None, None, "Neon/Sky"), "Neon_Sky");
    assert_eq!(extension("FLAC"), "flac");
    assert_eq!(extension("../x"), "x");
    assert_eq!(extension(""), "bin");
}

#[test]
fn the_manifest_survives_a_round_trip() {
    let dir = sandbox("manifest");
    let path = dir.join("state/navidrome-sync.json");
    let mut manifest = Manifest::default();
    manifest.songs.insert(
        "s1".into(),
        Copied {
            path: "A/B/01 C.flac".into(),
            size: 5,
            metadata: None,
        },
    );
    manifest.groups.insert(
        "album:al1".into(),
        Group {
            kind: Kind::Album,
            name: "B".into(),
            artist: "A".into(),
            songs: vec!["s1".into()],
            complete: true,
            synced_at: 42,
            playlist_file: None,
        },
    );
    manifest.queue.push(playlist("pl1", "Mix"));
    manifest.save(&path).expect("saved");
    assert_eq!(Manifest::load(&path), manifest);
    fs::write(&path, b"not json").expect("garbage");
    assert_eq!(Manifest::load(&path), Manifest::default());
    assert_eq!(Manifest::load(&dir.join("none.json")), Manifest::default());
}

#[test]
fn an_album_lands_in_artist_album_folders_with_its_cover() {
    let rig = Rig::new("land");
    let target = album("al1", "Night Drive");
    let songs = vec![
        song("s1", "Northark", "Night Drive", 1, "Intro"),
        song("s2", "Northark", "Night Drive", 2, "Neon: Skyline"),
    ];
    let fake = rig.fake.clone().with(&target, "Northark", songs);
    assert!(Arc::ptr_eq(&fake.fetched, &rig.fake.fetched));
    let mut engine = rig.engine();
    engine.enqueue(vec![target]);
    run_all(&mut engine);
    let folder = rig.music().join("Navidrome/Northark/Night Drive");
    assert!(folder.join("01 Intro.flac").is_file());
    assert!(folder.join("02 Neon_ Skyline.flac").is_file());
    assert_eq!(fs::read(folder.join("cover.jpg")).expect("cover"), b"jpg");
    assert_eq!(
        *rig.fake.covers.lock().expect("lock"),
        1,
        "one cover per folder"
    );
    let group = &engine.manifest().groups["album:al1"];
    assert!(group.complete);
    assert_eq!(group.songs, ["s1", "s2"]);
    assert!(engine.manifest().queue.is_empty());
}

#[test]
fn a_song_already_on_the_player_is_not_downloaded_again() {
    let rig = Rig::new("skip");
    let target = album("al1", "Night Drive");
    rig.fake.clone().with(
        &target,
        "Northark",
        vec![song("s1", "Northark", "Night Drive", 1, "Intro")],
    );
    let mut engine = rig.engine();
    engine.enqueue(vec![target.clone()]);
    run_all(&mut engine);
    assert_eq!(rig.fake.fetched.lock().expect("lock").len(), 1);
    engine.enqueue(vec![target]);
    run_all(&mut engine);
    assert_eq!(
        rig.fake.fetched.lock().expect("lock").len(),
        1,
        "re-sync downloads nothing"
    );
}

#[test]
fn a_song_whole_in_the_stream_cache_is_copied_not_downloaded() {
    let rig = Rig::new("cache");
    let target = album("al1", "Night Drive");
    rig.fake.clone().with(
        &target,
        "Northark",
        vec![song("s1", "Northark", "Night Drive", 1, "Intro")],
    );
    let cached = rig.root.join("s1.flac");
    fs::write(&cached, b"cached bytes").expect("cache");
    rig.fake
        .cached
        .lock()
        .expect("lock")
        .insert("s1".into(), cached);
    let mut engine = rig.engine();
    engine.enqueue(vec![target]);
    run_all(&mut engine);
    assert!(rig.fake.fetched.lock().expect("lock").is_empty());
    let file = rig
        .music()
        .join("Navidrome/Northark/Night Drive/01 Intro.flac");
    assert_eq!(fs::read(file).expect("copy"), b"cached bytes");
}

#[test]
fn removing_one_album_keeps_a_song_another_playlist_still_holds() {
    let rig = Rig::new("refcount");
    let al = album("al1", "Night Drive");
    let pl = playlist("pl1", "Mix");
    let shared = song("s1", "Northark", "Night Drive", 1, "Intro");
    let own = song("s2", "Northark", "Night Drive", 2, "Outro");
    rig.fake
        .clone()
        .with(&al, "Northark", vec![shared.clone(), own])
        .with(&pl, "", vec![shared]);
    let mut engine = rig.engine();
    engine.enqueue(vec![al, pl]);
    run_all(&mut engine);
    let folder = rig.music().join("Navidrome/Northark/Night Drive");
    engine.remove("album:al1");
    assert!(
        folder.join("01 Intro.flac").is_file(),
        "the playlist holds it"
    );
    assert!(!folder.join("02 Outro.flac").exists());
    assert!(engine.manifest().songs.contains_key("s1"));
    assert!(!engine.manifest().songs.contains_key("s2"));
    engine.remove("playlist:pl1");
    assert!(
        !rig.music().join("Navidrome").join("Northark").exists(),
        "no empty folder, no stray cover, is left"
    );
    assert!(engine.manifest().songs.is_empty());
    assert!(!rig.music().join("Playlists/Mix.m3u8").exists());
}

#[test]
fn a_full_storage_stops_the_sync_with_a_message() {
    let rig = Rig::new("full");
    let target = album("al1", "Night Drive");
    rig.fake.clone().with(
        &target,
        "Northark",
        vec![
            song("s1", "Northark", "Night Drive", 1, "Intro"),
            song("s2", "Northark", "Night Drive", 2, "Outro"),
        ],
    );
    let left = Arc::new(Mutex::new(KEEP_FREE + 1500));
    let seen = Arc::clone(&left);
    let mut engine = rig.engine().with_free(Box::new(move |_| {
        let mut left = seen.lock().expect("lock");
        let now = *left;
        // Each file takes its 1000 bytes.
        *left = left.saturating_sub(1000);
        Some(now)
    }));
    engine.enqueue(vec![target]);
    run_all(&mut engine);
    let folder = rig.music().join("Navidrome/Northark/Night Drive");
    assert!(folder.join("01 Intro.flac").is_file());
    assert!(
        !folder.join("02 Outro.flac").exists(),
        "stopped before the second"
    );
    let events: Vec<_> = rig.events.try_iter().collect();
    let notices: Vec<String> = events
        .iter()
        .filter_map(|e| match e {
            Event::Notice(text) => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(notices, [STORAGE_FULL]);
    assert!(engine.manifest().queue.is_empty(), "the rest is dropped");
    assert!(!engine.busy());
    assert_eq!(STORAGE_FULL, "Storage is full. Sync stopped");
    let last = events.iter().rev().find_map(|e| match e {
        Event::Status(status) => Some(status.clone()),
        _ => None,
    });
    assert_eq!(
        last.and_then(|s| s.line()),
        Some(STORAGE_FULL.to_owned()),
        "the page keeps saying why"
    );
}

#[test]
fn a_sync_interrupted_by_a_restart_resumes_with_what_is_left() {
    let rig = Rig::new("resume");
    let target = album("al1", "Night Drive");
    let songs: Vec<Song> = (1..=3)
        .map(|n| {
            song(
                &format!("s{n}"),
                "Northark",
                "Night Drive",
                n,
                &format!("T{n}"),
            )
        })
        .collect();
    rig.fake.clone().with(&target, "Northark", songs);
    *rig.fake.interrupt_after.lock().expect("lock") = Some(1);
    let mut engine = rig.engine();
    engine.enqueue(vec![target]);
    assert_eq!(engine.step(), Step::Worked);
    assert_eq!(rig.fake.fetched.lock().expect("lock").len(), 1);
    let part = rig
        .music()
        .join("Navidrome/Northark/Night Drive/02 T2.flac.part");
    assert!(part.exists(), "the half file stays for curl to resume");
    // The player restarts: a new engine reads the manifest.
    drop(engine);
    *rig.fake.interrupt_after.lock().expect("lock") = None;
    rig.cancel.store(false, Ordering::Relaxed);
    let mut engine = rig.engine();
    assert_eq!(engine.manifest().queue.len(), 1, "the job was kept");
    run_all(&mut engine);
    assert_eq!(
        *rig.fake.fetched.lock().expect("lock"),
        ["s1", "s2", "s3"],
        "s1 was not fetched twice"
    );
    assert!(engine.manifest().groups["album:al1"].complete);
}

#[test]
fn a_job_waits_for_wi_fi_and_goes_on_when_it_is_back() {
    let rig = Rig::new("wifi");
    let target = album("al1", "Night Drive");
    rig.fake.clone().with(
        &target,
        "Northark",
        vec![song("s1", "Northark", "Night Drive", 1, "Intro")],
    );
    let mut engine = rig.engine();
    rig.online.store(false, Ordering::Relaxed);
    engine.enqueue(vec![target]);
    assert_eq!(engine.step(), Step::Waiting);
    assert!(engine.busy(), "Wi-Fi stays wanted");
    let events: Vec<_> = rig.events.try_iter().collect();
    let line = events.iter().rev().find_map(|e| match e {
        Event::Status(status) => status.line(),
        _ => None,
    });
    assert_eq!(
        line.as_deref(),
        Some("Waiting for Wi-Fi \u{b7} Night Drive")
    );
    rig.online.store(true, Ordering::Relaxed);
    run_all(&mut engine);
    assert_eq!(rig.fake.fetched.lock().expect("lock").len(), 1);
}

#[test]
fn progress_reads_as_song_x_of_y() {
    let status = Status {
        phase: Phase::Syncing,
        name: "Night Drive".into(),
        done: 2,
        total: 12,
        ..Status::default()
    };
    assert_eq!(
        status.line().as_deref(),
        Some("Syncing 3 of 12 \u{b7} Night Drive")
    );
    let more = Status {
        queued: 2,
        ..status
    };
    assert_eq!(
        more.line().as_deref(),
        Some("Syncing 3 of 12 \u{b7} Night Drive (+2 more)")
    );
    assert_eq!(Status::default().line(), None);
}

#[test]
fn a_playlist_becomes_an_m3u8_with_relative_paths() {
    let rig = Rig::new("m3u");
    let target = playlist("pl1", "Morning/Run");
    let songs = vec![
        song("s1", "Northark", "Night Drive", 1, "Intro"),
        song("s2", "Vela", "Tides", 4, "Low"),
    ];
    rig.fake.clone().with(&target, "", songs);
    let mut engine = rig.engine();
    engine.enqueue(vec![target.clone()]);
    run_all(&mut engine);
    let text = fs::read_to_string(rig.music().join("Playlists/Morning_Run.m3u8")).expect("m3u8");
    assert_eq!(
        text,
        "#EXTM3U\n#EXTINF:200,Northark - Intro\n../Navidrome/Northark/Night Drive/01 Intro.flac\n\
         #EXTINF:200,Vela - Low\n../Navidrome/Vela/Tides/04 Low.flac\n"
    );
    // A re-sync after the playlist lost a song rewrites the file and drops the song.
    rig.fake
        .clone()
        .with(&target, "", vec![song("s2", "Vela", "Tides", 4, "Low")]);
    engine.enqueue(vec![target]);
    run_all(&mut engine);
    let text = fs::read_to_string(rig.music().join("Playlists/Morning_Run.m3u8")).expect("m3u8");
    assert_eq!(
        text,
        "#EXTM3U\n#EXTINF:200,Vela - Low\n../Navidrome/Vela/Tides/04 Low.flac\n"
    );
    assert!(!rig.music().join("Navidrome/Northark").exists());
}

#[test]
fn a_playlist_of_the_listeners_own_is_not_overwritten() {
    let rig = Rig::new("own-m3u");
    let target = playlist("pl1", "Mix");
    rig.fake.clone().with(
        &target,
        "",
        vec![song("s1", "Northark", "Night Drive", 1, "Intro")],
    );
    fs::create_dir_all(rig.music().join("Playlists")).expect("dir");
    fs::write(
        rig.music().join("Playlists/Mix.m3u8"),
        "#EXTM3U\nmine.mp3\n",
    )
    .expect("own");
    let mut engine = rig.engine();
    engine.enqueue(vec![target]);
    run_all(&mut engine);
    assert_eq!(
        fs::read_to_string(rig.music().join("Playlists/Mix.m3u8")).expect("own"),
        "#EXTM3U\nmine.mp3\n"
    );
    assert!(rig.music().join("Playlists/Mix (Navidrome).m3u8").is_file());
}

#[test]
fn the_library_is_told_to_rescan_after_a_job_and_after_a_removal() {
    let rig = Rig::new("rescan");
    let target = album("al1", "Night Drive");
    rig.fake.clone().with(
        &target,
        "Northark",
        vec![song("s1", "Northark", "Night Drive", 1, "Intro")],
    );
    let mut engine = rig.engine();
    engine.enqueue(vec![target.clone()]);
    run_all(&mut engine);
    assert_eq!(changed(&rig), 1, "once, when the job ended");
    // Nothing new to copy: nothing to look at again.
    engine.enqueue(vec![target]);
    run_all(&mut engine);
    assert_eq!(changed(&rig), 0);
    engine.remove("album:al1");
    assert_eq!(changed(&rig), 1);
}

#[test]
fn the_player_prefers_the_synced_file_and_maps_a_path_back_to_its_id() {
    let rig = Rig::new("index");
    let target = album("al1", "Night Drive");
    rig.fake.clone().with(
        &target,
        "Northark",
        vec![song("s-index", "Northark", "Night Drive", 1, "Intro")],
    );
    let mut engine = rig.engine();
    engine.enqueue(vec![target]);
    run_all(&mut engine);
    let file = rig
        .music()
        .join("Navidrome/Northark/Night Drive/01 Intro.flac");
    assert_eq!(local_path("s-index"), Some(file.clone()));
    assert_eq!(id_of_path(&file).as_deref(), Some("s-index"));
    engine.remove("album:al1");
    assert_eq!(local_path("s-index"), None);
    assert_eq!(id_of_path(&file), None);
}

#[test]
fn two_songs_with_one_name_do_not_overwrite_each_other() {
    let rig = Rig::new("clash");
    let target = album("al1", "Night Drive");
    rig.fake.clone().with(
        &target,
        "Northark",
        vec![
            song("s1", "Northark", "Night Drive", 1, "Intro"),
            song("s2", "Northark", "Night Drive", 1, "intro"),
        ],
    );
    let mut engine = rig.engine();
    engine.enqueue(vec![target]);
    run_all(&mut engine);
    let paths: Vec<&str> = engine
        .manifest()
        .songs
        .values()
        .map(|c| c.path.as_str())
        .collect();
    assert_eq!(paths.len(), 2);
    assert_ne!(paths[0].to_ascii_lowercase(), paths[1].to_ascii_lowercase());
}

#[test]
fn a_synced_song_plays_from_its_file_and_counts_as_cached() {
    let rig = Rig::new("open");
    let target = album("al1", "Night Drive");
    rig.fake.clone().with(
        &target,
        "Northark",
        vec![song("s-open", "Northark", "Night Drive", 1, "Intro")],
    );
    let mut engine = rig.engine();
    engine.enqueue(vec![target]);
    run_all(&mut engine);
    let setup = Setup {
        client: Client::new("https://music.example/", "joe", "slt", "tok").expect("client"),
        quality: crate::navidrome::StreamQuality::Original,
        cache_dir: rig.root.join("cache"),
        cap_bytes: 1 << 30,
    };
    let id = navidrome_stream::Song {
        cover_art: None,
        id: "s-open".into(),
        suffix: "flac".into(),
    };
    assert!(setup.is_cached(&id), "no Wi-Fi is needed for it");
    let file = rig
        .music()
        .join("Navidrome/Northark/Night Drive/01 Intro.flac");
    match setup.open(&id, 0, &|| false) {
        Ok(navidrome_stream::Opened::File { path, .. }) => assert_eq!(path, file),
        _ => unreachable!("a synced song opens as a file"),
    }
    engine.remove("album:al1");
    assert!(!setup.is_cached(&id), "gone with its album");
}

#[test]
fn replaced_worker_cannot_publish_a_late_song() {
    let rig = Rig::new("retired");
    let target = playlist("p", "Playlist");
    rig.fake
        .clone()
        .with(&target, "", vec![song("s", "Artist", "Album", 1, "Song")]);
    let mut old = rig.engine();
    super::claim_index();
    old.enqueue(vec![target]);
    run_all(&mut old);
    assert!(old.manifest().songs.contains_key("s"));
    assert!(local_path("s").is_none());
}
#[test]
fn reboot_offline_recovers_playlist_metadata_and_skips_missing_files() {
    let rig = Rig::new("offline-restart");
    let target = playlist("mix", "Mix");
    rig.fake.clone().with(
        &target,
        "",
        vec![
            song("s2", "Artist", "Album", 2, "Second"),
            song("s1", "Artist", "Album", 1, "First"),
        ],
    );
    let mut engine = rig.engine();
    engine.enqueue(vec![target]);
    run_all(&mut engine);
    let path = engine.dir().join(&engine.manifest().songs["s1"].path);
    engine.favorite("s2", true);
    drop(engine);
    rig.events.try_iter().for_each(drop);
    rig.online.store(false, Ordering::Relaxed);
    let _engine = rig.engine();
    let Event::Index(list) = rig.events.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(list[0].tracks[0].1.title, "Second");
    assert_eq!(list[0].tracks[1].1.title, "First");
    assert!(list[0].complete && list[0].synced_at > 0);
    assert!(list[0].tracks[0].1.links.starred);
    fs::write(&path, []).unwrap();
    let mut again = rig.engine();
    let Event::Index(list) = rig.events.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(list[0].tracks.len(), 1);
    assert_eq!(list[0].tracks[0].1.id, "s2");
    assert!(!list[0].complete);
    rig.online.store(true, Ordering::Relaxed);
    again.enqueue(vec![playlist("mix", "Mix")]);
    run_all(&mut again);
    assert!(path.metadata().unwrap().len() > 0);
}
