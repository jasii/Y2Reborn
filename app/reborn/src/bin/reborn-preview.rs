#![forbid(unsafe_code)]
//! Isolated host fixture renderer. This binary and its demonstration state are
//! never installed by the production package. It uses the production UI and
//! the production platform projection; only the input records are fixtures.
use reborn_core::{
    platform::{BatteryState, ChargingState, LowBattery},
    Action, AppModel, AudioOutput, MediaSource, PlaybackState, Screen, Source, Track,
};
use reborn_platform::client;
use reborn_ui::{BluetoothDeviceView, BluetoothView, NetworkView, Ui, WifiStatus, WifiView};
use serde_json::{json, Value};
use std::{fs, path::PathBuf};

#[path = "preview/audiobookshelf.rs"]
mod preview_audiobookshelf;
#[path = "preview/audiobookshelf_stats.rs"]
mod preview_audiobookshelf_stats;
#[path = "preview/buttons.rs"]
mod preview_buttons;
#[path = "preview/radio.rs"]
mod preview_radio;
#[path = "preview/video_servers.rs"]
mod preview_video_servers;
#[path = "../skins.rs"]
mod skins;

/// The cover address of the song on air in the SubWave previews (painted from its key).
const SUBWAVE_COVER: &str = "https://radio.example.com/api/cover/song-1";

fn signed_in_navidrome() -> reborn_ui::NavidromeView {
    reborn_ui::NavidromeView {
        downloaded_only: false,
        unavailable: None,
        signed_in: true,
        server: "https://music.example.com".into(),
        user: "luca".into(),
        quality: "Original".into(),
        sync_format: "Opus 192".into(),
        send_plays: true,
        auto_refresh: false,
        cache_size: "1 GB".into(),
        status: None,
        busy: false,
        cached: false,
    }
}

/// A Navidrome library of a few artists, with covers the preview paints from their ids.
fn navidrome_library() -> reborn_ui::navidrome_browse::NdBrowse {
    use reborn_core::{AlbumKind, Browse};
    use reborn_ui::navidrome_browse::{
        Delivered, NdAlbum, NdArtist, NdBrowse, NdFound, NdPlaylist, NdSong, NdSongs,
    };
    let artist = |id: &str, name: &str, albums| NdArtist {
        starred: false,
        cover: None,
        id: id.into(),
        name: name.into(),
        albums,
    };
    let album = |id: &str, title: &str, who: &str, year| NdAlbum {
        starred: false,
        artist_id: None,
        id: id.into(),
        title: title.into(),
        artist: who.into(),
        year: Some(year),
        songs: 9,
        cover: Some(format!("cv-{id}")),
    };
    let song = |id: &str, title: &str, who: &str, track, seconds| NdSong {
        id: id.into(),
        title: title.into(),
        artist: who.into(),
        track: Some(track),
        seconds,
        ..NdSong::default()
    };
    let albums = [
        album("al1", "Night Drive", "Northark", 2021),
        album("al2", "Echoes of a Higher Place", "Northark", 2019),
        album("al3", "Low Tide", "Quiet Harbour", 2022),
        album(
            "al4",
            "A Landscape in Sound",
            "Émilie & the Northern Lights",
            2023,
        ),
        album("al5", "Halcyon Days", "Verdant", 2018),
        album("al6", "Slow Light", "Marlowe", 2020),
        album("al7", "Paper Moons", "Ines Calder", 2017),
        album("al8", "Cold Water", "Lowlands", 2016),
    ];
    let songs = vec![
        song("s1", "A Brighter Silence", "Northark", 1, 247),
        song("s2", "Fields of Tomorrow", "Northark", 2, 203),
        song("s3", "The Weighing Sky", "Northark", 3, 311),
        song("s4", "Halcyon Lights", "Northark", 4, 198),
        song("s5", "Still Water", "Northark", 5, 264),
        song("s6", "Morning Ferry", "Northark", 6, 232),
    ];
    let mut nd = NdBrowse::default();
    nd.apply(Delivered::Artists(vec![
        artist("ar1", "Ines Calder", 1),
        artist("ar2", "Lowlands", 1),
        artist("ar3", "Marlowe", 2),
        artist("ar4", "Northark", 2),
        artist("ar5", "Quiet Harbour", 1),
        artist("ar6", "Verdant", 1),
        artist("ar7", "Émilie & the Northern Lights", 3),
    ]));
    nd.apply(Delivered::Artist {
        id: "ar4".into(),
        albums: albums[..2].to_vec(),
    });
    for (kind, from, to) in [
        (AlbumKind::Newest, 0, 8),
        (AlbumKind::Frequent, 2, 8),
        (AlbumKind::Random, 0, 5),
        (AlbumKind::AlphabeticalByName, 0, 8),
    ] {
        nd.apply(Delivered::AlbumList {
            kind,
            offset: 0,
            albums: albums[from..to].to_vec(),
            more: kind == AlbumKind::Newest,
        });
    }
    nd.apply(Delivered::Album {
        id: "al1".into(),
        page: NdSongs {
            artist: "Northark".into(),
            year: Some(2021),
            cover: Some("cv-al1".into()),
            songs: songs.clone(),
        },
    });
    nd.apply(Delivered::Playlists(vec![
        NdPlaylist {
            id: "pl1".into(),
            name: "Morning Run".into(),
            songs: 24,
            seconds: 5_460,
        },
        NdPlaylist {
            id: "pl2".into(),
            name: "Rainy Day".into(),
            songs: 12,
            seconds: 2_880,
        },
    ]));
    nd.apply(Delivered::Playlist {
        id: "pl1".into(),
        page: NdSongs {
            artist: String::new(),
            year: None,
            cover: None,
            songs: songs
                .iter()
                .map(|s| NdSong {
                    track: None,
                    ..s.clone()
                })
                .collect(),
        },
    });
    nd.apply(Delivered::Search {
        query: "north".into(),
        found: NdFound {
            artists: vec![artist("ar4", "Northark", 2)],
            albums: albums[..2].to_vec(),
            songs: songs[..3].to_vec(),
        },
    });
    // Pages for the loading and error states.
    nd.asking(&Browse::Album("loading".into()));
    nd.fail(
        &Browse::Album("failed".into()),
        "The server did not answer in time.".into(),
    );
    nd.fail(
        &Browse::Artist("offline".into()),
        "Connect to Wi-Fi first".into(),
    );
    nd
}

/// The cover thumbnails the Navidrome fixtures show.
fn navidrome_cover_keys() -> Vec<u64> {
    (1..=8)
        .map(|n| reborn_ui::navidrome_browse::cover_address(&format!("cv-al{n}")).0)
        .collect()
}

fn tracks() -> Vec<Track> {
    let albums = [
        ("Northark", "Night Drive", ["A Brighter Silence", "Fields of Tomorrow", "The Weighing Sky"]),
        ("Northark", "Echoes of a Higher Place", ["Halcyon Lights", "Still Water", "Morning Ferry"]),
        ("Quiet Harbour", "Low Tide", ["Halcyon", "Harbour Lights", "Salt and Cedar"]),
        ("Émilie & the Northern Lights", "A Landscape in Sound", ["Lumière à l'horizon", "Северный свет", "A very long title that extends well beyond the edge of a small physical music player"]),
        ("Verdant", "Halcyon Days", ["Green Room", "Fern", "Understory"]),
        ("Marlowe", "Slow Light", ["Amber", "Late Afternoon", "Dust"]),
        ("Ines Calder", "Paper Moons", ["Paper Moons", "Orbit", "Quiet Hours"]),
        ("Lowlands", "Cold Water", ["Cold Water", "Deep End", "Kelp"]),
    ];
    let mut out = vec![];
    for (a, (artist, album, titles)) in albums.iter().enumerate() {
        for (n, title) in titles.iter().enumerate() {
            let i = out.len();
            out.push(Track {
                id: i as i64 + 1,
                source_id: if a < 6 { "internal" } else { "uuid:CARD" }.into(),
                path: format!("/media/internal/music/{artist}/{album}/{n:02}.flac").into(),
                filename: format!("{n:02} {title}.flac"),
                title: (*title).into(),
                artist: (*artist).into(),
                album: (*album).into(),
                album_artist: (*artist).into(),
                track: n as u32 + 1,
                duration_ms: 198_000 + i as u64 * 17_000,
                codec: "flac".into(),
                sample_rate: if i % 2 == 0 { 96_000 } else { 44_100 },
                channels: 2,
                artwork: true,
                online: true,
                genre: [
                    "Ambient",
                    "Ambient",
                    "Folk",
                    "Classical",
                    "Folk",
                    "Jazz",
                    "Jazz",
                    "",
                ][a]
                    .into(),
                ..Default::default()
            });
        }
    }
    out
}

/// Japanese, Korean and Chinese tags (Beta 8.15): drawn from the CJK font
/// when `REBORN_CJK_FONT` (or the image path) names it, else as U+FFFD.
fn cjk_tracks() -> Vec<Track> {
    let albums: [(&str, &str, &[&str]); 5] = [
        (
            "高橋洋子",
            "残酷な天使のテーゼ／FLY ME TO THE MOON",
            &[
                "「残酷な天使のテーゼ」",
                "FLY ME TO THE MOON",
                "魂のルフラン",
            ],
        ),
        (
            "宇多田ヒカル",
            "First Love",
            &[
                "Automatic",
                "甘いワナ ～Paint It, Black",
                "First Love",
                "初恋 (Director's Edit with an unusually long title)",
            ],
        ),
        (
            "아이유",
            "Real",
            &["좋은 날", "이 밤의 끝을 잡고", "첫 이별 그날 밤"],
        ),
        ("周杰倫", "葉惠美", &["晴天", "東風破", "以父之名"]),
        ("米津玄師", "STRAY SHEEP", &["感電", "馬と鹿", "Lemon"]),
    ];
    let mut out = vec![];
    for (artist, album, titles) in albums {
        for (n, title) in titles.iter().enumerate() {
            let i = out.len();
            out.push(Track {
                id: 1000 + i as i64,
                source_id: "internal".into(),
                path: format!("/media/internal/music/cjk/{i:02}.flac").into(),
                filename: format!("{n:02} {title}.flac"),
                title: (*title).into(),
                artist: artist.into(),
                album: album.into(),
                album_artist: artist.into(),
                track: n as u32 + 1,
                duration_ms: 241_000 + i as u64 * 13_000,
                codec: "flac".into(),
                sample_rate: 44_100,
                channels: 2,
                artwork: true,
                online: true,
                genre: "J-Pop".into(),
                ..Default::default()
            });
        }
    }
    out
}

/// Titles with symbols, emoji sequences and a decomposed accent (Y2Reborn
/// #213): drawn from the emoji and symbol fonts when `REBORN_EMOJI_FONT`,
/// `REBORN_SYMBOLS_FONT` and `REBORN_SYMBOLS2_FONT` (or the image paths)
/// name them.
fn emoji_tracks() -> Vec<Track> {
    let albums: [(&str, &str, &[&str]); 4] = [
        (
            "Neon ☆ Arcade",
            "Synthwave ♫ Nights",
            &[
                "Drive ⏵ 🚗💨",
                "Heartbeat ❤\u{fe0f}",
                "Sunrise ☀\u{fe0f} (Extended Mix)",
            ],
        ),
        (
            "Família Ferreira",
            // As macOS writes it: "e" + U+0301.
            "Cafe\u{301} da Manhã",
            &["Saudade 🇧🇷", "Noite 🌙✨", "Mãe"],
        ),
        (
            "DJ 👨\u{200d}👩\u{200d}👧 Crew",
            "Party 🎉",
            &[
                "Level 1\u{fe0f}\u{20e3}",
                "Thumbs 👍🏽 Up",
                "Pride 🏳\u{fe0f}\u{200d}🌈 Anthem",
                "Rock 🤘🏻 n Roll",
            ],
        ),
        (
            "∞ Infinity",
            "Symbols ⌘ ⚡",
            &["√2 ≈ 1.414", "✓ Done ✗ Not", "⏻ Power Off"],
        ),
    ];
    let mut out = vec![];
    for (artist, album, titles) in albums {
        for (n, title) in titles.iter().enumerate() {
            let i = out.len();
            out.push(Track {
                id: 2000 + i as i64,
                source_id: "internal".into(),
                path: format!("/media/internal/music/emoji/{i:02}.flac").into(),
                filename: format!("{n:02} {title}.flac"),
                title: (*title).into(),
                artist: artist.into(),
                album: album.into(),
                album_artist: artist.into(),
                track: n as u32 + 1,
                duration_ms: 198_000 + i as u64 * 11_000,
                codec: "flac".into(),
                sample_rate: 44_100,
                channels: 2,
                artwork: true,
                online: true,
                genre: "Pop".into(),
                ..Default::default()
            });
        }
    }
    out
}

fn status() -> Value {
    json!({"schema":"org.y2linux.status/v1",
        "record":{"kernel":"6.18.0-y2linux-preview","boot_id":"preview-boot"},
        "cpu":{"online":"0-3","load_average":"0.24 0.18 0.12","policies":[{"scaling_cur_freq":"598000","affected_cpus":"0 1 2 3","scaling_governor":"schedutil"}],"timer":{"clocksource":"arch_sys_counter","highres_active":true,"no_hz_active":true}},
        "memory":{"meminfo":{"MemTotal":954376,"MemAvailable":742112},"processes":[{"pss_kib":22400}]},
        "thermal":{"zones":[{"type":"cpu","temperature_millicelsius":46800}]},
        "power":{"soc_percent":72,"soc_source":"voltage_estimate","soc_confidence":"provisional","low_battery":{"state":"Normal","voltage_uv":3912000},"supplies":[{"name":"BAT0","type":"Battery","status":"Discharging"}]},
        "storage":{"volumes":[
            {"path":"/data","state":"Ready","space_state":"Normal","filesystem":"ext4","total_bytes":6_442_450_944_u64,"available_bytes":3_221_225_472_u64,"uuid":"preview"},
            {"path":"/media/sd","state":"Ready","space_state":"Normal","filesystem":"exfat","total_bytes":64_000_000_000_u64,"available_bytes":48_000_000_000_u64},
            {"path":"/","state":"Ready","space_state":"Normal","filesystem":"ext4","total_bytes":536_870_912,"available_bytes":400_000_000}]},
        "wifi":{"state":"Online","ip_addresses":["192.0.2.42"],"default_route":[{"gateway":"192.0.2.1","dev":"wlan0"}],"dns_ready":true,"rssi_dbm":-51},
        "bluetooth":{"selected_peer":{"trusted":true},"reconnect":{"state":"Connected"}},
        "system":{"versions":{"release_version":"1.0.0-reborn-product-ui-v2-candidate.1","rootfs_version":"2025.02.18-platform-v1.10","build_id":"Y2LINUX-REBORN-PRODUCT-UI-V2","reborn_source_commit":"preview","build_git_commit":"preview"},
            "time":{"tls_ready":true,"source":"ntp"},"ssh":{"state":"Ready","bind":"10.42.0.1:22","sftp":true},
            "usb":{"file_transfer":{"schema":"org.y2linux.usb-transfer/v1","boot_id":"preview-boot","mode":"mtp","state":"Ready"},"udcs":[{"state":"configured"}],"dma":{"transfer":"dma","dma_errors":0}},
            "update":{"state":"Idle","download":{"state":"Checked","release_version":"1.0.0-reborn-product-ui-v2-candidate.1"}},
            "boot_history":{"previous_boot_id":"previous","last_stage":"application_ready"},
            "previous_boot_evidence":{"previous_orderly_shutdown":true},"kernel_taint":0},
        "readiness":{"storage":{"state":"Ready"},"audio":{"state":"Ready"}}})
}
fn caps() -> Value {
    json!({"schema":"org.y2linux.capabilities/v1","capabilities":{
        "ota":{"implemented":true,"enabled":true},"storage":{"implemented":true,"enabled":true},
        "audio":{"implemented":true,"enabled":true,"enabled_formats":["S16_LE"],"enabled_rates_hz":[44100,48000]},
        "bluetooth":{"implemented":true,"enabled":true,"optional_codecs":["AAC"],"codec_auto":{"eligible_codecs":[]}},
        "usb_host":{"implemented":true,"enabled":false,"experimental":true}}})
}

fn model() -> AppModel {
    let mut m = AppModel {
        playback: PlaybackState::Playing,
        ..Default::default()
    };
    m.replace_queue(tracks()[..6].to_vec(), 0).unwrap();
    m.position_ms = 137_000;
    m.library.tracks = tracks();
    m.settings.volume = 56;
    m.sources = vec![
        Source {
            id: "internal".into(),
            kind: MediaSource::Internal,
            root: "/data/music".into(),
            online: true,
            mount: "internal".into(),
            mount_id: Some(41),
        },
        Source {
            id: "uuid:CARD".into(),
            kind: MediaSource::SdCard("CARD".into()),
            root: "/media/sd".into(),
            online: true,
            mount: "sd".into(),
            mount_id: Some(52),
        },
    ];
    m.platform.snapshot = client::snapshot(&status(), &caps());
    m.platform.battery = BatteryState {
        percent: Some(72),
        estimated: true,
        charging: ChargingState::OnBattery,
        cable: false,
        level: LowBattery::Normal,
    };
    m.platform.brightness_available = true;
    m.platform.audio_facts = vec![reborn_core::platform::Fact::new("PCM format", "S16_LE")];
    m
}

fn ui() -> Ui {
    let mut ui = Ui::default();
    ui.wifi = WifiView {
        available: true,
        powered: true,
        status: WifiStatus::Connected("Home Wi-Fi".into()),
        networks: vec![
            NetworkView {
                ssid: "Home Wi-Fi".into(),
                bars: 3,
                security: reborn_core::platform::NetworkSecurity::Password,
                saved_id: Some(7),
                visible: true,
            },
            NetworkView {
                ssid: "Studio".into(),
                bars: 2,
                security: reborn_core::platform::NetworkSecurity::Password,
                saved_id: Some(3),
                visible: true,
            },
            NetworkView {
                ssid: "A very long network name with spaces and more".into(),
                bars: 1,
                security: reborn_core::platform::NetworkSecurity::Password,
                saved_id: None,
                visible: true,
            },
            NetworkView {
                ssid: "Café Gäste".into(),
                bars: 2,
                security: reborn_core::platform::NetworkSecurity::Open,
                saved_id: None,
                visible: true,
            },
        ],
        ..Default::default()
    };
    ui.bluetooth = BluetoothView {
        available: true,
        powered: true,
        devices: vec![
            BluetoothDeviceView {
                name: "AirPods Pro".into(),
                path: "/bt/a".into(),
                address: "AA".into(),
                paired: true,
                bonded: true,
                connected: true,
                audio_ready: true,
                codec: Some("AAC".into()),
                ..Default::default()
            },
            BluetoothDeviceView {
                name: "Living Room Speaker with an Unusually Long Name".into(),
                path: "/bt/b".into(),
                address: "BB".into(),
                paired: true,
                bonded: true,
                ..Default::default()
            },
            BluetoothDeviceView {
                name: "Kopfhörer Ü2".into(),
                path: "/bt/c".into(),
                address: "CC".into(),
                ..Default::default()
            },
        ],
        codec_choices: vec![],
        ..Default::default()
    };
    ui
}

/// Adjusts one preview state before it is drawn.
type Setup = Box<dyn Fn(&mut Ui, &mut AppModel)>;

/// Focus a Home item by its key, so fixtures follow the menu as it changes.
fn home_focus(ui: &Ui, m: &mut AppModel, key: &str) {
    m.navigation.focus = reborn_ui::pages::page(ui, m, &[])
        .rows
        .iter()
        .position(|row| row.key == key)
        .unwrap_or_else(|| panic!("Home has no {key}"));
}

fn at(screen: Screen, filter: &str) -> AppModel {
    let mut m = model();
    m.screen = screen;
    m.navigation.filter = filter.into();
    m
}

/// `at` over `tracks` as the whole library, playing `current` (an index).
fn library_at(screen: Screen, filter: &str, tracks: Vec<Track>, current: usize) -> AppModel {
    let mut m = at(screen, filter);
    m.replace_queue(tracks.clone(), current).unwrap();
    m.library.tracks = tracks;
    m
}

/// `at` over the CJK library, playing `current` (an index into it).
fn cjk_at(screen: Screen, filter: &str, current: usize) -> AppModel {
    library_at(screen, filter, cjk_tracks(), current)
}

/// `at` over the emoji library, playing `current` (an index into it).
fn emoji_at(screen: Screen, filter: &str, current: usize) -> AppModel {
    library_at(screen, filter, emoji_tracks(), current)
}

/// The key of the book titled `title` (preview fixtures only).
fn ui_book_key(_ui: &Ui, tracks: &[Track], title: &str) -> String {
    reborn_core::books::books(tracks)
        .into_iter()
        .find(|b| b.title == title)
        .map(|b| b.key)
        .unwrap_or_default()
}

/// `at` with three audiobooks: "Momo" (three parts, the middle one half
/// heard), "Dune" (one 21-hour M4B with chapter marks, playing at 1.25x
/// from chapter 3) and "The Hobbit" (finished).
fn books_at(screen: Screen, filter: &str) -> AppModel {
    use reborn_core::books::{self, ChapterMark};
    let mut m = at(screen, filter);
    let base = m.library.tracks[0].clone();
    let part = |id: i64, title: &str, album: &str, author: &str, path: &str, ms: u64| {
        let mut t = Track {
            id,
            title: title.into(),
            album: album.into(),
            artist: author.into(),
            album_artist: author.into(),
            path: path.into(),
            filename: path.rsplit('/').next().unwrap().into(),
            size: id as u64 * 1000,
            duration_ms: ms,
            artwork: true,
            genre: String::new(),
            ..base.clone()
        };
        t.book = books::is_book(&t);
        t
    };
    let momo = "/data/music/Hörbücher/Michael Ende/Momo";
    for n in 1..=3 {
        m.library.tracks.push(part(
            900 + n,
            &format!("Momo – Teil {n}"),
            "Momo",
            "Michael Ende",
            &format!("{momo}/0{n}.mp3"),
            2_400_000,
        ));
    }
    let dune = "/data/music/Audiobooks/Dune.m4b";
    m.library
        .tracks
        .push(part(910, "Dune", "Dune", "Frank Herbert", dune, 75_600_000));
    m.library.tracks.push(part(
        911,
        "The Hobbit",
        "The Hobbit",
        "J. R. R. Tolkien",
        "/data/music/Audiobooks/The Hobbit.m4b",
        40_000_000,
    ));
    let titles = [
        "Opening Credits",
        "Book One: Dune",
        "Arrakis",
        "The Sietch",
        "Muad'Dib",
        "Book Two: Muad'Dib",
        "The Water of Life",
        "Book Three: The Prophet",
        "End Credits",
    ];
    let step = 75_600_000 / titles.len() as u64;
    m.library.chapters.insert(
        dune.into(),
        titles
            .iter()
            .enumerate()
            .map(|(n, t)| ChapterMark {
                start_ms: n as u64 * step,
                end_ms: (n as u64 + 1) * step,
                title: (*t).into(),
            })
            .collect(),
    );
    let tracks = m.library.tracks.clone();
    let all = books::books(&tracks);
    let find = |title: &str| all.iter().find(|b| b.title == title).unwrap().clone();
    let now = 1_792_600_000;
    m.library
        .shelf
        .record(&find("Momo"), &tracks, 1, 1_200_000, 1.0, now - 3_600);
    m.library
        .shelf
        .set_finished(&find("The Hobbit"), &tracks, true, now - 86_400);
    // Dune plays, chapter 3, at 1.25x.
    let dune_book = find("Dune");
    let mut listening = books::Listening::new(&dune_book, &tracks, 1.25);
    let parts: Vec<&Track> = dune_book.parts.iter().map(|&i| &tracks[i]).collect();
    let marks: Vec<_> = parts
        .iter()
        .map(|t| m.library.chapters.get(&t.path).cloned().unwrap_or_default())
        .collect();
    listening.chapters = books::spans(&parts, &marks);
    m.replace_queue(parts.iter().map(|t| (*t).clone()).collect(), 0)
        .unwrap();
    m.position_ms = 2 * step + 754_000;
    m.book = Some(listening);
    m.library
        .shelf
        .record(&dune_book, &tracks, 0, m.position_ms, 1.25, now);
    m
}

/// Storage with sizes: the fixture songs inside weigh 100 MB each; on the card sit `songs` songs,
/// `books` audiobooks (one file each) and `films` videos, and the card's space is `used` of 128 GB.
fn storage_library(m: &mut AppModel, songs: usize, books: usize, films: usize, used: u64) {
    use reborn_core::platform::{SdCard, VolumeSpace, VolumeState};
    for t in &mut m.library.tracks {
        t.size = 100_000_000;
    }
    let on_card = |path: String, size: u64, ms: u64, codec: &str, book: bool| Track {
        source_id: "uuid:CARD".into(),
        filename: path.rsplit('/').next().unwrap_or_default().into(),
        path: path.into(),
        size,
        duration_ms: ms,
        codec: codec.into(),
        book,
        online: true,
        ..Default::default()
    };
    for i in 0..songs {
        let path = format!(
            "/media/sd/Music/Artist {}/Album {}/{i}.flac",
            i / 90,
            i / 12
        );
        m.library
            .tracks
            .push(on_card(path, 11_300_000, 224_000, "flac", false));
    }
    for i in 0..books {
        let path = format!("/media/sd/Audiobooks/Book {i}/01.mp3");
        m.library
            .tracks
            .push(on_card(path, 544_000_000, 30_600_000, "mp3", true));
    }
    for i in 0..films {
        let path = format!("/media/sd/Videos/Film {i}.mp4");
        m.library
            .tracks
            .push(on_card(path, 380_000_000, 5_400_000, "h264/aac", false));
    }
    m.platform.snapshot.storage.sd = SdCard::Ready(VolumeSpace {
        state: VolumeState::Ready,
        free_bytes: Some(128_000_000_000 - used),
        total_bytes: Some(128_000_000_000),
    });
    m.navigation.focus = 0;
}

/// A real player's Storage: 745 FLAC files on a 64 GB card and nothing in the library inside (the
/// 889 MB used there is the radio firmware).
fn storage_player(m: &mut AppModel) {
    use reborn_core::platform::{SdCard, VolumeSpace, VolumeState};
    m.library.tracks.clear();
    for i in 0..745 {
        m.library.tracks.push(Track {
            source_id: "uuid:CARD".into(),
            path: format!("/media/sd/Music/Artist/Album/{i}.flac").into(),
            filename: format!("{i}.flac"),
            size: 22_677_935,
            duration_ms: 237_030,
            codec: "flac".into(),
            online: true,
            ..Default::default()
        });
    }
    let space = |free, total| VolumeSpace {
        state: VolumeState::Ready,
        free_bytes: Some(free),
        total_bytes: Some(total),
    };
    m.platform.snapshot.storage.internal = space(4_796_477_440, 5_685_657_600);
    m.platform.snapshot.storage.sd = SdCard::Ready(space(45_782_564_864, 62_692_630_528));
    m.navigation.focus = 0;
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Each state is drawn once: rasterise every CJK glyph it needs at once.
    reborn_ui::set_glyph_budget(None);
    let args: Vec<String> = std::env::args().skip(1).collect();
    // `--light`: every state in Reborn Light (Y2Linux #112).
    let light = args.iter().any(|a| a == "--light");
    let skin_dir = args
        .iter()
        .position(|a| a == "--skin")
        .and_then(|i| args.get(i + 1))
        .map(PathBuf::from);
    let output = PathBuf::from(
        args.iter()
            .enumerate()
            .find(|(i, a)| !a.starts_with("--") && (*i == 0 || args[i - 1] != "--skin"))
            .map(|(_, a)| a.clone())
            .unwrap_or_else(|| "out/product-ui-v3-preview-quads".into()),
    );
    fs::create_dir_all(&output)?;
    // `--skin DIR`: every state in that skin; the atlas is written next to
    // the quads for render_previews.py.
    let skin = match &skin_dir {
        Some(dir) => {
            let id = dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let skin = skins::load(dir, &id, &|path, w, h| {
                reborn_media::decode_image(path, w, h)
            })
            .map_err(|e| format!("skin {}: {e}", dir.display()))?;
            for w in &skin.warnings {
                eprintln!("skin warning: {w}");
            }
            fs::write(output.join("skin-atlas.rgba"), &skin.atlas)?;
            fs::write(
                output.join("skin-atlas.json"),
                serde_json::to_vec(&json!({"width":skin.atlas_width,"height":skin.atlas_height,
                    "square_covers":skin.square_covers}))?,
            )?;
            Some(std::rc::Rc::new(skin))
        }
        None => None,
    };
    let themes = skins::scan(&[PathBuf::from("skins")]);
    let album = "album:Quiet Harbour\u{1f}Low Tide";
    let mut cases: Vec<(&str, AppModel, Setup)> = vec![];
    let none = || -> Setup { Box::new(|_, _| {}) };
    macro_rules! case {
        ($name:expr, $m:expr) => {
            cases.push(($name, $m, none()))
        };
        ($name:expr, $m:expr, $f:expr) => {
            cases.push(($name, $m, Box::new($f)))
        };
    }
    let orange = 0xFF965AFFu32;
    let teal = 0x5AE6CDFFu32;
    // Audiobooks (Beta 8.19)
    case!(
        "b1-home-audiobooks",
        books_at(Screen::Home, ""),
        move |ui, m| {
            ui.accent = orange;
            m.navigation.focus = 2;
        }
    );
    case!("b2-audiobooks", books_at(Screen::Audiobooks, ""));
    case!("b3-book-momo", books_at(Screen::Book, ""), |ui, m| {
        let tracks = m.library.tracks.clone();
        m.navigation.filter = ui_book_key(ui, &tracks, "Momo");
    });
    case!(
        "b4-book-dune-chapters",
        books_at(Screen::Book, ""),
        |ui, m| {
            let tracks = m.library.tracks.clone();
            m.navigation.filter = ui_book_key(ui, &tracks, "Dune");
            m.navigation.focus = 4;
        }
    );
    case!(
        "b5-now-playing-book",
        books_at(Screen::NowPlaying, ""),
        move |ui, _| {
            ui.accent = orange;
        }
    );
    case!("b6-book-hold", books_at(Screen::Audiobooks, ""), |ui, m| {
        ui.model_action(m, Action::ContextMenu);
    });
    // Home, library
    case!("04-home-playing", at(Screen::Home, ""), move |ui, _| ui
        .accent =
        orange);
    case!("05-home-idle", at(Screen::Home, ""), move |ui, m| {
        ui.accent = teal;
        m.queue.clear();
        m.queue_entry_ids.clear();
        m.playback = PlaybackState::Stopped;
        m.navigation.focus = 1;
    });
    case!("06-artists", at(Screen::Artists, ""), move |ui, m| {
        ui.accent = teal;
        m.navigation.focus = 2;
    });
    case!(
        "07-artist",
        at(Screen::Artist, "artist:Northark"),
        move |ui, _| ui.accent = orange
    );
    case!("08-albums", at(Screen::Albums, ""), move |ui, m| {
        ui.accent = orange;
        m.navigation.focus = 5;
    });
    case!("08b-albums-grid", at(Screen::Albums, ""), move |ui, m| {
        ui.accent = orange;
        m.settings.album_view = reborn_core::AlbumView::Grid;
        m.navigation.focus = 5;
    });
    case!(
        "08c-cover-flow-first",
        at(Screen::Albums, ""),
        move |ui, m| {
            ui.accent = orange;
            m.navigation.focus = 0;
        }
    );
    case!("08d-genres", at(Screen::Genres, ""), move |ui, m| {
        ui.accent = teal;
        m.navigation.focus = 1;
    });
    case!(
        "08e-genre-albums",
        at(Screen::Albums, "genre:Jazz"),
        move |ui, m| {
            ui.accent = teal;
            m.navigation.focus = 1;
        }
    );
    // 8.36 (#50): an album opened from a genre, its other songs a row away.
    case!(
        "09b-album-from-genre",
        at(
            Screen::Album,
            "album:Marlowe\u{1f}Slow Light\u{1f}genre:Jazz"
        ),
        move |ui, m| {
            ui.accent = teal;
            if let Some(t) = m.library.tracks.iter_mut().find(|t| t.title == "Dust") {
                t.genre = "Blues".into();
            }
            m.navigation.focus = 4;
        }
    );
    case!("09-album", at(Screen::Album, album), move |ui, m| {
        ui.accent = teal;
        m.navigation.focus = 3;
    });
    case!("10-songs", at(Screen::Tracks, ""), move |ui, m| {
        ui.accent = teal;
        m.navigation.focus = 2;
    });
    case!(
        "11-songs-fast-scroll",
        at(Screen::Tracks, ""),
        move |ui, m| {
            ui.accent = teal;
            m.navigation.focus = 2;
            ui.fast_scroll_until =
                Some(std::time::Instant::now() + std::time::Duration::from_secs(600));
        }
    );
    case!("12-folders", at(Screen::Folders, ""));
    case!(
        "13-folder",
        at(Screen::Folders, "folder:/media/internal/music"),
        |_, m| m.navigation.focus = 1
    );
    // A folder's songs by file name (Beta 8.39).
    case!(
        "13b-folder-songs",
        at(
            Screen::Folders,
            "folder:/media/internal/music/Émilie & the Northern Lights/A Landscape in Sound"
        ),
        |_, m| m.navigation.focus = 1
    );
    // Playing
    case!(
        "14-now-playing",
        at(Screen::NowPlaying, ""),
        move |ui, m| {
            ui.accent = orange;
            m.settings.shuffle = true;
            m.settings.gapless_enabled = true;
            m.output = AudioOutput::Bluetooth("AA".into());
        }
    );
    // 8.38: the wave with loud music (bass and highs), and quiet music.
    case!(
        "14e-now-playing-loud",
        at(Screen::NowPlaying, ""),
        move |ui, _| {
            ui.accent = orange;
            ui.set_heard(Some(reborn_ui::Levels {
                bass: 0.95,
                mid: 0.9,
                high: 0.8,
            }));
        }
    );
    case!(
        "14f-now-playing-quiet",
        at(Screen::NowPlaying, ""),
        move |ui, _| {
            ui.accent = orange;
            ui.set_heard(Some(reborn_ui::Levels {
                bass: 0.2,
                mid: 0.25,
                high: 0.1,
            }));
        }
    );
    // 8.37 (#29): a sleep timer running, then its picker.
    case!(
        "14c-now-playing-sleep",
        at(Screen::NowPlaying, ""),
        move |ui, m| {
            ui.accent = orange;
            m.sleep_timer = Some(reborn_core::SleepTimer {
                choice: reborn_core::SleepChoice::Minutes(45),
                until: Some(std::time::Instant::now() + std::time::Duration::from_secs(23 * 60)),
                item: m.sleep_item(),
            });
        }
    );
    case!(
        "14d-sleep-timer-picker",
        at(Screen::NowPlaying, ""),
        move |ui, m| {
            ui.accent = orange;
            m.sleep_timer = Some(reborn_core::SleepTimer {
                choice: reborn_core::SleepChoice::Minutes(45),
                until: Some(std::time::Instant::now() + std::time::Duration::from_secs(23 * 60)),
                item: m.sleep_item(),
            });
            ui.model_action(m, Action::ContextMenu);
            let tracks = m.library.tracks.clone();
            assert!(ui.focus_menu_row(m, &tracks, "sleep_timer"));
            ui.model_action(m, Action::Select);
        }
    );
    case!(
        "14b-now-playing-all-options",
        at(Screen::NowPlaying, ""),
        move |ui, m| {
            ui.accent = orange;
            m.settings.shuffle = true;
            m.settings.repeat = reborn_core::RepeatMode::All;
            m.settings.eq_enabled = true;
            m.settings.replay_gain = reborn_core::ReplayGainMode::Track;
            m.output = AudioOutput::Bluetooth("AA".into());
        }
    );
    case!(
        "15-now-playing-paused",
        at(Screen::NowPlaying, ""),
        move |ui, m| {
            ui.accent = orange;
            m.playback = PlaybackState::Paused;
            m.settings.repeat = reborn_core::RepeatMode::Track;
        }
    );
    case!("16-volume", at(Screen::NowPlaying, ""), move |ui, _| {
        ui.accent = orange;
        ui.volume_until = Some(std::time::Instant::now() + std::time::Duration::from_secs(600));
    });
    // Now Playing's seek screen ("Scrub Track"), four detents on.
    case!("16c-scrub-track", at(Screen::NowPlaying, ""), |ui, m| {
        ui.model_action(m, Action::Command(reborn_core::buttons::Command::Scrub));
        ui.model_action(m, Action::WheelClockwise(4));
    });
    // Skins can tell the wheel from the volume buttons and the screen under the line (#143).
    case!(
        "16b-volume-wheel-home",
        at(Screen::Home, ""),
        move |ui, _| {
            ui.accent = orange;
            ui.volume_wheel = true;
            ui.volume_until = Some(std::time::Instant::now() + std::time::Duration::from_secs(600));
        }
    );
    // Up Next (Beta 8.33): history above the song playing, your queue,
    // then the rest of the album.
    fn up_next(ui: &mut reborn_ui::Ui, m: &mut AppModel, focus_key: Option<&str>) {
        let lib = m.library.tracks.clone();
        m.step(1);
        m.step(1);
        m.position_ms = 137_000;
        m.playback = PlaybackState::Playing;
        for i in [12, 7, 0, 1] {
            m.note_played(&lib[i]);
        }
        m.queue_source = "Night Drive".into();
        m.queue_last(vec![lib[9].clone(), lib[13].clone()]).unwrap();
        let rows = ui.rows(m, &lib);
        let now = format!("queue:{}", m.current_entry_id().unwrap().0);
        let key = focus_key.unwrap_or(&now);
        m.navigation.focus = rows
            .iter()
            .position(|r| r.key == key || (key == "first_source" && r.key == "heading:source"))
            .map(|i| if key == "first_source" { i + 1 } else { i })
            .unwrap();
        m.navigation.scroll = if focus_key.is_some() {
            m.navigation.focus.saturating_sub(2)
        } else {
            m.navigation.focus
        };
    }
    case!("17-up-next", at(Screen::Queue, ""), move |ui, m| {
        ui.accent = orange;
        up_next(ui, m, None);
    });
    case!(
        "17b-up-next-history",
        at(Screen::Queue, ""),
        move |ui, m| {
            ui.accent = orange;
            up_next(ui, m, Some("hist:7"));
            m.navigation.scroll = 0;
        }
    );
    case!("17c-up-next-moving", at(Screen::Queue, ""), move |ui, m| {
        ui.accent = orange;
        up_next(ui, m, Some("first_source"));
        ui.model_action(m, Action::ContextMenu);
        let tracks = m.library.tracks.clone();
        assert!(ui.focus_menu_row(m, &tracks, "queue_move"));
        ui.model_action(m, Action::Select);
        // One detent up: into your queue.
        let id = m.queue_entry_ids[m.source_start()];
        ui.model_action(m, Action::WheelCounterClockwise(1));
        m.move_entry(id, true);
        let lib = m.library.tracks.clone();
        ui.normalize(m, &lib);
    });
    case!(
        "17d-up-next-selecting",
        at(Screen::Queue, ""),
        move |ui, m| {
            ui.accent = orange;
            up_next(ui, m, Some("first_source"));
            // Select Songs…, then the next song too.
            ui.model_action(m, Action::ContextMenu);
            let tracks = m.library.tracks.clone();
            assert!(ui.focus_menu_row(m, &tracks, "select_songs"));
            ui.model_action(m, Action::Select);
            ui.model_action(m, Action::WheelClockwise(1));
            ui.model_action(m, Action::Select);
        }
    );
    // 8.36: the song playing holds what acts on the whole list.
    case!(
        "17g-up-next-playing-menu",
        at(Screen::Queue, ""),
        move |ui, m| {
            ui.accent = orange;
            up_next(ui, m, None);
            ui.model_action(m, Action::ContextMenu);
        }
    );
    // 8.36 (#60): Up Next names the whole next song when the row has room.
    case!(
        "17h-now-playing-menu-next",
        at(Screen::NowPlaying, ""),
        move |ui, m| {
            let next = m.queue_position + 1;
            if let Some(t) = m.queue.get_mut(next) {
                t.title = "Fields of Tomorrow (Extended Night Version)".into();
            }
            ui.model_action(m, Action::ContextMenu);
        }
    );
    case!("17e-up-next-menu", at(Screen::Queue, ""), move |ui, m| {
        ui.accent = orange;
        up_next(ui, m, Some("first_source"));
        ui.model_action(m, Action::ContextMenu);
    });
    case!(
        "17f-up-next-selection-menu",
        at(Screen::Queue, ""),
        move |ui, m| {
            ui.accent = orange;
            up_next(ui, m, Some("first_source"));
            ui.model_action(m, Action::ContextMenu);
            let tracks = m.library.tracks.clone();
            assert!(ui.focus_menu_row(m, &tracks, "select_songs"));
            ui.model_action(m, Action::Select);
            ui.model_action(m, Action::WheelClockwise(1));
            ui.model_action(m, Action::Select);
            ui.model_action(m, Action::ContextMenu);
        }
    );
    case!("18c-album-menu", at(Screen::Albums, ""), move |ui, m| {
        ui.accent = teal;
        m.settings.album_view = reborn_core::AlbumView::Grid;
        m.navigation.focus = 1;
        ui.model_action(m, Action::ContextMenu);
    });
    case!(
        "10b-songs-selecting",
        at(Screen::Tracks, ""),
        move |ui, m| {
            ui.accent = teal;
            m.navigation.focus = 2;
            ui.model_action(m, Action::ContextMenu);
            let tracks = m.library.tracks.clone();
            assert!(ui.focus_menu_row(m, &tracks, "select_songs"));
            ui.model_action(m, Action::Select);
            ui.model_action(m, Action::WheelClockwise(1));
            ui.model_action(m, Action::WheelClockwise(1));
            ui.model_action(m, Action::Select);
        }
    );
    case!("18-song-menu", at(Screen::Tracks, ""), move |ui, m| {
        ui.accent = teal;
        m.navigation.focus = 2;
        ui.model_action(m, Action::ContextMenu);
    });
    case!(
        "18b-now-playing-menu",
        at(Screen::NowPlaying, ""),
        move |ui, m| {
            ui.accent = orange;
            ui.model_action(m, Action::Select);
        }
    );
    case!("19-play-error", at(Screen::NowPlaying, ""), move |ui, _| {
        ui.accent = orange;
        ui.flash("Can't play Intro.flac");
    });
    // Settings
    case!("20-settings", at(Screen::Settings, ""));
    // Settings v2: eight places and the line under them, the last one in view.
    case!("20b-settings-last", at(Screen::Settings, ""), |_, m| {
        m.navigation.focus = 7;
    });
    case!(
        "21-bluetooth-pairing",
        at(Screen::Bluetooth, ""),
        |ui, _| {
            ui.pairing =
                Some("Kopfhörer Ü2 shows code 482 913. Pair only if the code matches.".into());
            ui.pairing_focus = 0;
        }
    );
    case!("23-bluetooth", at(Screen::Bluetooth, ""), |_, m| {
        m.output = AudioOutput::Bluetooth("AA".into());
        m.navigation.focus = 2;
    });
    case!("24-wifi-off", at(Screen::Wifi, ""), |ui, _| {
        ui.wifi.powered = false;
        ui.wifi.status = WifiStatus::Disconnected;
    });
    case!("25-wifi", at(Screen::Wifi, ""), |_, m| m.navigation.focus =
        2);
    case!("26-wifi-password", at(Screen::Wifi, ""), |ui, m| {
        m.navigation.focus = 3;
        ui.model_action(m, Action::Select);
        for a in [Action::NavigateRight, Action::NavigateRight, Action::Select] {
            ui.model_action(m, a);
        }
        for a in [Action::NavigateDown, Action::Select, Action::NavigateDown] {
            ui.model_action(m, a);
        }
    });
    case!("26b-wifi-password-shown", at(Screen::Wifi, ""), |ui, m| {
        m.navigation.focus = 3;
        ui.model_action(m, Action::Select);
        if let Some(k) = ui.keyboard.as_mut() {
            k.text = "Correct Horse 42".into();
            k.reveal = true;
            k.layer = reborn_ui::keyboard::Layer::Digits;
            k.row = 3;
            k.col = 1;
        }
    });
    // Y2Reborn #20: a wrong password reopens the keyboard with it.
    case!("26c-wifi-wrong-password", at(Screen::Wifi, ""), |ui, m| {
        m.navigation.focus = 3;
        ui.model_action(m, Action::Select);
        if let Some(k) = ui.keyboard.as_mut() {
            k.text = "Correct Horse 43".into();
            k.note = "Wrong password".into();
        }
    });
    // Keyboard and library search (Beta 5)
    case!("70-search-keyboard", at(Screen::Home, ""), |ui, m| {
        home_focus(ui, m, "search");
        ui.model_action(m, Action::Select);
        if let Some(k) = ui.keyboard.as_mut() {
            k.text = "nort".into();
        }
        // "h" (middle row, sixth key) typed with the buttons; the count follows.
        ui.model_action(m, Action::NavigateDown);
        for _ in 0..5 {
            ui.model_action(m, Action::NavigateRight);
        }
        ui.model_action(m, Action::Select);
    });
    case!("70b-search-folded", at(Screen::Home, ""), |ui, m| {
        home_focus(ui, m, "search");
        ui.model_action(m, Action::Select);
        if let Some(k) = ui.keyboard.as_mut() {
            k.text = "nort".into();
        }
        ui.model_action(m, Action::NavigateDown);
        for _ in 0..5 {
            ui.model_action(m, Action::NavigateRight);
        }
        ui.model_action(m, Action::Select);
        // Up through the top row: the keys fold away into the results.
        ui.model_action(m, Action::NavigateUp);
        ui.model_action(m, Action::NavigateUp);
    });
    case!("70c-search-live-no-match", at(Screen::Home, ""), |ui, m| {
        home_focus(ui, m, "search");
        ui.model_action(m, Action::Select);
        if let Some(k) = ui.keyboard.as_mut() {
            k.text = "zz".into();
        }
        ui.model_action(m, Action::Select);
    });
    case!("71-search-results", at(Screen::Search, "north"), |_, m| m
        .navigation
        .focus =
        3);
    // Down to the songs: Play All under the Songs heading.
    case!("71b-search-songs", at(Screen::Search, "north"), |ui, m| {
        for _ in 0..6 {
            ui.model_action(m, Action::WheelClockwise(1));
        }
    });
    // 8.36 (#44): a long search, its sections short with See All; then the
    // songs alone (a playlist among the results: 71h, with the playlists).
    case!("71f-search-see-all", at(Screen::Search, "a"), |ui, m| {
        for _ in 0..7 {
            ui.model_action(m, Action::WheelClockwise(1));
        }
    });
    case!(
        "71g-search-songs-alone",
        at(Screen::Search, "a\u{1f}songs"),
        |ui, m| {
            ui.model_action(m, Action::WheelClockwise(1));
        }
    );
    case!("71c-search-field", at(Screen::Search, "north"), |_, m| m
        .navigation
        .focus =
        0);
    case!(
        "71d-search-no-matches",
        at(Screen::Search, "zzq"),
        |_, _| {}
    );
    // Select on the field: the keys rise again with the text.
    case!("71e-search-edit", at(Screen::Search, "north"), |ui, m| {
        m.navigation.focus = 0;
        ui.model_action(m, Action::Select);
    });
    case!("72-search-keyboard-shift", at(Screen::Home, ""), |ui, m| {
        home_focus(ui, m, "search");
        ui.model_action(m, Action::Select);
        if let Some(k) = ui.keyboard.as_mut() {
            k.text.clear();
            k.shift = reborn_ui::keyboard::Shift::Once;
            k.row = 2;
            k.col = 0;
        }
    });
    case!("73-radio-search-accents", at(Screen::Radio, ""), |ui, m| {
        ui.radio.online = true;
        m.navigation.focus = 4;
        ui.model_action(m, Action::Select);
        if let Some(k) = ui.keyboard.as_mut() {
            k.text = "Radio Bremen Zwei".into();
            k.layer = reborn_ui::keyboard::Layer::Accents;
            k.row = 0;
            k.col = 2;
        }
    });
    case!("74-home-search", at(Screen::Home, ""), |ui, m| home_focus(
        ui, m, "search"
    ));
    case!("27-sound", at(Screen::SettingsAudio, ""), |_, m| {
        m.output = AudioOutput::Bluetooth("AA".into());
        m.settings.eq_enabled = true;
        m.settings.eq_bands = reborn_core::flat_eq_bands();
        m.settings.eq_bands[0].gain_db = 6.;
        m.settings.eq_bands[1].gain_db = 4.;
    });
    case!("28-equalizer", at(Screen::Equalizer, ""), |_, m| {
        m.settings.eq_enabled = true;
        m.settings.eq_bands = reborn_core::flat_eq_bands();
        m.settings.eq_bands[0].gain_db = 6.;
        m.settings.eq_bands[1].gain_db = 4.;
        m.navigation.focus = 1;
    });
    case!("29-crossfade", at(Screen::Crossfade, ""), |_, m| {
        m.navigation.focus = 2;
    });
    case!("29d-balance", at(Screen::Balance, ""), |_, m| {
        m.settings.balance = -1;
        m.navigation.focus = 9;
    });
    case!(
        "29e-sound-balance",
        at(Screen::SettingsAudio, ""),
        |_, m| {
            m.settings.balance = -1;
            m.navigation.focus = 4;
        }
    );
    case!(
        "28b-eq-profiles",
        at(Screen::Equalizer, "profile"),
        |ui, m| {
            ui.eq_profiles = ["Moondrop Aria", "Sennheiser HD 650", "Sony WH-1000XM4"]
                .into_iter()
                .map(|name| reborn_core::eq::ProfileFile {
                    name: name.into(),
                    path: format!("/media/internal/music/EQ/{name} ParametricEQ.txt").into(),
                })
                .collect();
            m.settings.eq_profile = reborn_core::eq::parse(
                "Sennheiser HD 650",
                "Preamp: -6.1 dB\nFilter 1: ON LSC Fc 105 Hz Gain 6.4 dB Q 0.70\n",
            )
            .ok();
            m.settings.eq_profile_on = true;
            m.navigation.focus = 1;
        }
    );
    case!(
        "28c-equalizer-profile-on",
        at(Screen::Equalizer, ""),
        |_, m| {
            m.settings.eq_profile = reborn_core::eq::parse(
                "Sennheiser HD 650",
                "Filter 1: ON LSC Fc 105 Hz Gain 6.4 dB Q 0.70\n",
            )
            .ok();
            m.settings.eq_profile_on = true;
            m.navigation.focus = 5;
        }
    );
    // #222: each output has its own equalizer; the title names the one playing.
    case!(
        "28d-equalizer-bluetooth",
        at(Screen::Equalizer, ""),
        |_, m| {
            m.output = AudioOutput::Bluetooth("AA".into());
            m.settings.eq_output = Some(reborn_core::EqOutput::Bluetooth {
                address: "AA".into(),
                name: "AirPods Pro".into(),
            });
            m.settings.eq_enabled = true;
            m.settings.eq_bands = reborn_core::flat_eq_bands();
            for (band, gain) in m.settings.eq_bands.iter_mut().zip([-2., 0., 4., 3., 0.]) {
                band.gain_db = gain;
            }
            m.navigation.focus = 2;
        }
    );
    case!("27b-output", at(Screen::Output, ""), |_, m| {
        m.settings.hp_level = reborn_core::HpLevel::Medium;
        m.navigation.focus = 2;
    });
    case!("27c-sound-wired", at(Screen::SettingsAudio, ""), |_, m| {
        m.settings.hp_level = reborn_core::HpLevel::Medium;
        m.navigation.focus = 4;
    });
    case!(
        "29b-headphone-level",
        at(Screen::HeadphoneLevel, ""),
        |_, m| {
            m.settings.hp_level = reborn_core::HpLevel::Low;
            m.navigation.focus = 2;
        }
    );
    case!("29c-dac-filter", at(Screen::DacFilter, ""), |_, m| {
        m.navigation.focus = 3;
    });
    case!("30-display", at(Screen::SettingsDisplay, ""));
    case!("30b-time-zone", at(Screen::TimeZone, ""), |ui, m| {
        m.settings.time_zone = "Europe/Berlin".into();
        m.settings.time_zone_auto = Some(false);
        m.navigation.focus = ui
            .rows(m, &[])
            .iter()
            .position(|r| r.key == "tz_country:DE")
            .unwrap_or(0);
    });
    case!(
        "30c-time-zone-cities",
        at(Screen::TimeZone, "country:US"),
        |ui, m| {
            m.settings.time_zone = "America/Chicago".into();
            m.settings.time_zone_auto = Some(false);
            m.navigation.focus = ui
                .rows(m, &[])
                .iter()
                .position(|r| r.key == "tz_set:America/Chicago")
                .unwrap_or(0);
        }
    );
    case!("30d-date-time", at(Screen::DateTime, ""), |_, m| {
        m.settings.time_zone = "Europe/Berlin".into();
        m.settings.time_zone_auto = Some(false);
        m.navigation.focus = 3;
    });
    case!("30e-date-time-hour", at(Screen::DateTime, ""), |_, m| {
        m.settings.time_zone = "America/Chicago".into();
        m.settings.time_zone_auto = Some(false);
        m.navigation.focus = 3;
        m.navigation.modal = Some(reborn_core::Modal::DateField(reborn_core::DateField::Hour));
        m.navigation.modal_focus = 4;
    });
    case!("31-screen-off", at(Screen::ScreenTimeout, ""), |_, m| {
        m.navigation.focus = 1;
        m.settings.screen_timeout_seconds = 30;
    });
    // Power plan 2026-11: Display > Battery Saver.
    case!(
        "31b-battery-saver",
        at(Screen::SettingsDisplay, reborn_ui::BATTERY_SAVER),
        |_, m| {
            m.navigation.focus = 1;
        }
    );
    case!("32-storage", at(Screen::Storage, ""), |_, m| m
        .navigation
        .focus = 0);
    // A skin's `storage_usage` page: the charts alone.
    case!("32-storage-usage", at(Screen::Storage, "usage"), |_, m| {
        storage_library(m, 5_400, 18, 9, 75_400_000_000)
    });
    case!("32-storage-split", at(Screen::Storage, ""), |_, m| {
        storage_library(m, 5_400, 18, 9, 75_400_000_000)
    });
    // A real player: 745 FLAC files on a 64 GB card, nothing inside but the radio firmware.
    case!(
        "32-storage-split-player",
        at(Screen::Storage, ""),
        |_, m| { storage_player(m) }
    );
    case!("32-storage-split-music", at(Screen::Storage, ""), |_, m| {
        storage_library(m, 1_500, 0, 0, 17_000_000_000)
    });
    // The most the page can hold: every kind on both volumes, a cable in and a card to repair.
    case!("32-storage-split-full", at(Screen::Storage, ""), |_, m| {
        storage_library(m, 5_400, 18, 9, 84_000_000_000);
        for (i, t) in m.library.tracks.iter_mut().take(18).enumerate() {
            match i {
                0..=1 => t.book = true,
                2..=3 => t.codec = "h264/aac".into(),
                _ => {}
            }
        }
        m.platform.snapshot.usb = reborn_core::platform::UsbTransfer::Ready;
        if let reborn_core::platform::SdCard::Ready(space) = m.platform.snapshot.storage.sd {
            m.platform.snapshot.storage.sd = reborn_core::platform::SdCard::ReadOnly(space);
        }
    });
    case!(
        "32-storage-setup-waiting",
        at(Screen::Storage, ""),
        |_, m| {
            m.navigation.focus = 0;
            m.platform.snapshot.internal_setup = reborn_core::platform::InternalSetup::Waiting {
                files: 1234,
                bytes: 3_100_000_000,
            };
        }
    );
    case!(
        "32-storage-setup-battery",
        at(Screen::Storage, ""),
        |_, m| {
            m.navigation.focus = 0;
            m.platform.snapshot.internal_setup = reborn_core::platform::InternalSetup::Pending(
                reborn_core::platform::SetupWait::Battery,
            );
        }
    );
    case!("32-storage-setup-question", at(Screen::Home, ""), |_, m| {
        m.platform.snapshot.internal_setup = reborn_core::platform::InternalSetup::Waiting {
            files: 1234,
            bytes: 3_100_000_000,
        };
        m.navigation.modal = Some(reborn_core::Modal::Confirm(
            reborn_core::ConfirmAction::Platform(reborn_core::PlatformTask::InternalStorageSetup),
        ));
    });
    case!("32-firmware-no-space", at(Screen::Wifi, ""), |_, m| {
        m.platform.snapshot.radio_firmware = reborn_core::platform::RadioFirmware::Missing;
        m.platform.snapshot.firmware_no_space = true;
    });
    case!("32-storage-sd-repair", at(Screen::Storage, ""), |_, m| {
        m.navigation.focus = 0;
        m.platform.snapshot.storage.sd = reborn_core::platform::SdCard::NeedsRepair;
    });
    case!("32-storage-sd-errors", at(Screen::Storage, ""), |_, m| {
        m.navigation.focus = 1;
        m.platform.snapshot.storage.sd =
            reborn_core::platform::SdCard::ReadOnly(reborn_core::platform::VolumeSpace {
                free_bytes: Some(9_700_000_000),
                total_bytes: Some(62_400_000_000),
                ..Default::default()
            });
    });
    case!(
        "32-storage-sd-repair-question",
        at(Screen::Storage, ""),
        |_, m| {
            m.platform.snapshot.storage.sd = reborn_core::platform::SdCard::ReadOnly(
                reborn_core::platform::VolumeSpace::default(),
            );
            m.navigation.modal = Some(reborn_core::Modal::Confirm(
                reborn_core::ConfirmAction::Platform(reborn_core::PlatformTask::SdRepair),
            ));
        }
    );
    case!("33-about", at(Screen::Update, ""), |_, m| {
        m.platform.snapshot.update.phase = reborn_core::platform::UpdatePhase::Available {
            version: "1.1.0".into(),
        };
        m.platform.snapshot.update.can_download = true;
    });
    // #217: System > Name (Settings v2: out of About), and the keyboard it opens.
    case!("33c-about-name", at(Screen::Update, ""), |ui, m| {
        ui.bluetooth.name = Some("Kitchen Y2".into());
        m.navigation.focus = 1;
    });
    case!("33d-name-keyboard", at(Screen::Update, ""), |ui, m| {
        ui.bluetooth.name = Some("Kitchen Y2".into());
        m.navigation.focus = 1;
        ui.model_action(m, Action::Select);
    });
    case!("33b-error-reports", at(Screen::ErrorReports, ""), |_, m| {
        m.platform.snapshot.reports = Some(reborn_core::platform::ReportState {
            enabled: Some(true),
            install_id: Some("da2c48ea-218a-40c6-b0fc-144cbff777de".into()),
            queued: 1,
            last: Some(reborn_core::platform::ReportLast {
                trigger: "manual".into(),
                state: "queued".into(),
                ..Default::default()
            }),
            upload: true,
            destinations: Vec::new(),
        });
    });
    // Y2Linux #153: hold Select on Install ID.
    case!("33j-install-id", at(Screen::ErrorReports, ""), |ui, m| {
        m.platform.snapshot.reports = Some(reborn_core::platform::ReportState {
            enabled: Some(true),
            install_id: Some("da2c48ea-218a-40c6-b0fc-144cbff777de".into()),
            upload: true,
            ..Default::default()
        });
        m.navigation.focus = 4;
        ui.model_action(m, Action::ContextMenu);
    });
    case!(
        "33h-error-reports-save",
        at(Screen::ErrorReports, ""),
        |_, m| {
            m.platform.snapshot.reports = Some(reborn_core::platform::ReportState {
                destinations: vec![
                    reborn_core::platform::ReportDestination::Internal,
                    reborn_core::platform::ReportDestination::Sd,
                ],
                ..Default::default()
            });
        }
    );
    case!(
        "33i-report-destination",
        at(Screen::ErrorReports, "save"),
        |_, m| {
            m.platform.snapshot.reports = Some(reborn_core::platform::ReportState {
                destinations: vec![
                    reborn_core::platform::ReportDestination::Internal,
                    reborn_core::platform::ReportDestination::Sd,
                ],
                ..Default::default()
            });
        }
    );
    case!("33j-report-saved", at(Screen::ErrorReports, ""), |_, m| {
        m.platform.snapshot.reports = Some(reborn_core::platform::ReportState {
            destinations: vec![reborn_core::platform::ReportDestination::Internal],
            last: Some(reborn_core::platform::ReportLast {
                trigger: "manual".into(),
                state: "saved".into(),
                destination: Some(reborn_core::platform::ReportDestination::Internal),
                ..Default::default()
            }),
            ..Default::default()
        });
    });
    case!(
        "33k-error-reports-save-info",
        at(Screen::ErrorReports, "info"),
        |_, m| {
            m.platform.snapshot.reports = Some(reborn_core::platform::ReportState::default());
        }
    );
    case!("33c-error-reports-info", at(Screen::ErrorReports, "info"));
    case!("33g-about-error-reports", at(Screen::Update, ""), |_, m| {
        m.platform.snapshot.reports = Some(reborn_core::platform::ReportState {
            enabled: Some(true),
            upload: true,
            ..Default::default()
        });
        m.navigation.focus = 1;
    });
    case!("33d-error-report-question", at(Screen::Home, ""), |_, m| {
        m.navigation.modal = Some(reborn_core::Modal::Confirm(
            reborn_core::ConfirmAction::ReportsQuestion,
        ));
    });
    // A report the owner started: before the first record, then each step.
    case!(
        "33f-report-preparing",
        at(Screen::ErrorReports, ""),
        |_, m| {
            m.platform.busy = Some(reborn_core::PlatformTask::ReportSend);
        }
    );
    for (name, step, percent, seconds, bytes, save) in [
        (
            "33l-report-collect",
            reborn_core::platform::ReportStep::Collect,
            6.,
            None,
            None,
            false,
        ),
        (
            "33m-report-clean",
            reborn_core::platform::ReportStep::Clean,
            47.,
            Some(6),
            None,
            false,
        ),
        (
            "33n-report-send",
            reborn_core::platform::ReportStep::Finish,
            91.,
            Some(1),
            Some((260_000, 503_213)),
            false,
        ),
        (
            "33o-report-save",
            reborn_core::platform::ReportStep::Finish,
            88.,
            Some(1),
            None,
            true,
        ),
    ] {
        case!(name, at(Screen::ErrorReports, ""), move |_, m| {
            m.platform.busy = Some(if save {
                reborn_core::PlatformTask::ReportSave(reborn_core::platform::ReportDestination::Sd)
            } else {
                reborn_core::PlatformTask::ReportSend
            });
            m.platform.report = Some(reborn_core::platform::ReportLive {
                step,
                percent,
                seconds_left: seconds,
                bytes_done: bytes.map(|(done, _)| done),
                bytes_total: bytes.map(|(_, total)| total),
            });
        });
    }
    case!("35-about-up-to-date", at(Screen::Update, ""), |_, m| m
        .navigation
        .focus =
        1);
    case!("36-reset-confirm", at(Screen::Update, ""), |ui, m| {
        m.navigation.focus = 3;
        ui.model_action(m, Action::Select);
    });
    // System
    case!("37-power-hold", at(Screen::NowPlaying, ""), move |ui, m| {
        ui.accent = orange;
        ui.model_action(m, Action::PowerHold);
        ui.power_hold = Some(std::time::Instant::now() - std::time::Duration::from_millis(750));
    });
    case!(
        "37b-quick-menu",
        at(Screen::NowPlaying, ""),
        move |ui, m| {
            ui.accent = orange;
            m.platform.battery.percent = Some(72);
            ui.model_action(m, Action::PowerHold);
            ui.model_action(m, Action::PowerHoldCancel);
        }
    );
    case!(
        "37c-quick-menu-brightness",
        at(Screen::NowPlaying, ""),
        move |ui, m| {
            ui.accent = orange;
            ui.model_action(m, Action::PowerHold);
            ui.model_action(m, Action::PowerHoldCancel);
            ui.model_action(m, Action::Select);
        }
    );
    case!("38-battery-low", at(Screen::Home, ""), move |ui, m| {
        ui.accent = orange;
        m.platform.battery = BatteryState {
            percent: Some(8),
            estimated: true,
            charging: ChargingState::OnBattery,
            cable: false,
            level: LowBattery::Critical,
        };
    });
    case!("40-usb-connected", at(Screen::Home, ""), |ui, m| {
        // Plugged in while the player is in use: a message, not a screen.
        m.platform.snapshot.usb = reborn_core::platform::UsbTransfer::Disconnected;
        ui.observe(m);
        m.platform.snapshot.usb = reborn_core::platform::UsbTransfer::Ready;
        ui.observe(m);
    });
    case!("41-usb-copying", at(Screen::Home, ""), |ui, m| {
        // Plugged in while the player is in use: a message, not a screen.
        m.platform.snapshot.usb = reborn_core::platform::UsbTransfer::Disconnected;
        ui.observe(m);
        m.platform.snapshot.usb = reborn_core::platform::UsbTransfer::Copying;
        ui.observe(m);
    });
    case!("42-computer-page", at(Screen::PcTransfer, ""));
    case!(
        "21b-bluetooth-pairing-progress",
        at(Screen::Bluetooth, ""),
        |ui, m| {
            m.navigation.focus = 3;
            ui.model_action(m, Action::Select);
        }
    );
    case!("22-bluetooth-failed", at(Screen::Bluetooth, ""), |ui, _| {
        ui.alert = Some(reborn_ui::Alert::BluetoothFailed {
            path: "/bt/c".into(),
            name: "Kopfhörer Ü2".into(),
            operation: "pair".into(),
        });
    });
    case!("34-update-downloading", at(Screen::Update, ""), |_, m| {
        m.platform.snapshot.update.phase = reborn_core::platform::UpdatePhase::Downloading;
        m.platform.busy = Some(reborn_core::PlatformTask::UpdateStage(None));
    });
    case!("35-wifi-needs-firmware", at(Screen::Wifi, ""), |_, m| {
        m.platform.snapshot.radio_firmware = reborn_core::platform::RadioFirmware::Missing;
    });
    case!(
        "35b-bluetooth-firmware-failed",
        at(Screen::Bluetooth, ""),
        |_, m| {
            m.platform.snapshot.radio_firmware = reborn_core::platform::RadioFirmware::Failed;
        }
    );
    case!(
        "34b-update-download-progress",
        at(Screen::Update, ""),
        |ui, m| {
            ui.update_run = true;
            m.platform.busy = Some(reborn_core::PlatformTask::UpdateStage(None));
            m.platform.download = Some(reborn_core::platform::DownloadLive {
                verifying: false,
                release: Some("1.0.0-beta.9.3.43".into()),
                bytes_done: 23_400_000,
                bytes_total: 58_700_000,
                speed_bytes_per_s: Some(3_250_000),
                seconds_left: Some(11),
                check_percent: None,
            });
        }
    );
    case!(
        "34c-update-download-check",
        at(Screen::Update, ""),
        |ui, m| {
            ui.update_run = true;
            m.platform.busy = Some(reborn_core::PlatformTask::UpdateStage(None));
            m.platform.download = Some(reborn_core::platform::DownloadLive {
                verifying: true,
                release: Some("1.0.0-beta.9.3.43".into()),
                bytes_done: 58_700_000,
                bytes_total: 58_700_000,
                speed_bytes_per_s: None,
                seconds_left: None,
                check_percent: Some(63),
            });
        }
    );
    // Y2Reborn #192: the page names the version that is downloaded.
    case!(
        "34e-update-ready",
        at(Screen::Update, "software"),
        |_, m| {
            let u = &mut m.platform.snapshot.update;
            u.phase = reborn_core::platform::UpdatePhase::ReadyToInstall;
            u.queued_version = Some("1.0.0-beta.9.3.43".into());
            u.can_install = true;
            u.can_cancel = true;
        }
    );
    case!("34d-update-installing", at(Screen::Update, ""), |ui, _| {
        ui.update_run = true;
        ui.update_restarting = true;
    });
    case!(
        "14c-now-playing-crossfade",
        at(Screen::NowPlaying, ""),
        move |ui, m| {
            ui.accent = orange;
            m.settings.crossfade_ms = 6000;
            m.settings.shuffle = true;
        }
    );
    case!(
        "38b-battery-low-dialog",
        at(Screen::Home, ""),
        move |ui, m| {
            ui.accent = orange;
            m.platform.battery = BatteryState {
                percent: Some(10),
                estimated: true,
                charging: ChargingState::OnBattery,
                cable: false,
                level: LowBattery::Low,
            };
            ui.observe(m);
        }
    );
    case!("43-sd-removed", at(Screen::Albums, ""), |ui, _| ui
        .flash("SD card removed"));
    case!("44-songs-added", at(Screen::Tracks, ""), |ui, _| ui
        .flash("12 new songs added"));
    case!("44b-long-toast", at(Screen::Tracks, ""), |ui, _| ui.flash(
        "Couldn't reach the update server. Try again in a moment."
    ));
    case!("45-empty-library", at(Screen::Albums, ""), |_, m| {
        m.library.tracks.clear();
        m.queue.clear();
        m.queue_entry_ids.clear();
        m.playback = PlaybackState::Stopped;
    });
    case!("03-scanning", at(Screen::Albums, ""), |_, m| {
        m.library.tracks.clear();
        m.library.scanning = true;
        m.queue.clear();
        m.queue_entry_ids.clear();
    });
    // Internet radio (Beta 4)
    let stations = preview_radio::stations;
    case!("60-radio", at(Screen::Radio, ""), move |ui, m| {
        ui.radio.online = true;
        ui.radio.favorites = vec!["a".into(), "b".into()];
        ui.radio.now = Some(stations().remove(0));
        ui.radio.set_song(Some("Ahmad Jamal - Poinciana"));
        m.navigation.focus = 0;
    });
    case!("60b-radio-idle", at(Screen::Radio, ""), |ui, m| {
        ui.radio.online = true;
        ui.radio.favorites = vec!["a".into(), "b".into()];
        m.navigation.focus = 1;
    });
    cases.extend(preview_radio::fm_cases(at));
    case!("61-radio-no-wifi", at(Screen::Radio, ""), |ui, _| ui
        .radio
        .online =
        false);
    case!(
        "62-radio-stations",
        at(Screen::RadioStations, "Popular"),
        move |ui, m| {
            ui.radio.online = true;
            ui.radio.set_stations_ranked(stations(), 2);
            ui.radio.favorites = vec!["b".into(), "c".into()];
            ui.radio.now = Some(stations().remove(1));
            m.navigation.focus = 2;
        }
    );
    case!(
        "63-radio-countries",
        at(Screen::RadioCategories, "Countries"),
        |ui, _| {
            ui.radio.online = true;
            ui.radio.set_categories(
                [
                    ("DE", "Germany", 5124),
                    ("US", "USA", 6301),
                    ("FR", "France", 2048),
                    ("AT", "Austria", 412),
                    ("GB", "UK", 1890),
                    ("CH", "Switzerland", 310),
                ]
                .into_iter()
                .map(|(id, name, n)| reborn_ui::RadioCategory {
                    id: id.into(),
                    name: name.into(),
                    stations: n,
                })
                .collect(),
            );
        }
    );
    case!(
        "63b-radio-genres",
        at(Screen::RadioCategories, "Genres"),
        |ui, m| {
            ui.radio.online = true;
            ui.radio.genres = true;
            ui.radio.set_categories(
                [
                    ("pop", 9120),
                    ("news", 6400),
                    ("jazz", 2300),
                    ("classical", 3100),
                    ("hip hop", 1200),
                    ("80s", 980),
                ]
                .into_iter()
                .map(|(name, n)| reborn_ui::RadioCategory {
                    id: name.into(),
                    name: name.into(),
                    stations: n,
                })
                .collect(),
            );
            m.navigation.focus = 3;
        }
    );
    case!(
        "66-radio-station-info",
        at(Screen::RadioInfo, ""),
        move |ui, _| {
            ui.radio.online = true;
            ui.radio.favorites = vec!["a".into()];
            ui.radio.info = Some(stations().remove(0));
            ui.radio.now = Some(stations().remove(0));
        }
    );
    case!("64-radio-search", at(Screen::Radio, ""), |ui, m| {
        ui.radio.online = true;
        m.navigation.focus = 4;
        ui.model_action(m, Action::Select);
        // Type "jaz" with the buttons: j and a on the middle row, z below.
        let right = |ui: &mut Ui, m: &mut AppModel, n: usize, a: Action| {
            for _ in 0..n {
                ui.model_action(m, a);
            }
        };
        ui.model_action(m, Action::NavigateDown);
        right(ui, m, 6, Action::NavigateRight);
        ui.model_action(m, Action::Select);
        right(ui, m, 6, Action::NavigateLeft);
        ui.model_action(m, Action::Select);
        ui.model_action(m, Action::NavigateDown);
        ui.model_action(m, Action::NavigateRight);
        ui.model_action(m, Action::Select);
    });
    case!(
        "65-radio-playing",
        at(Screen::NowPlaying, ""),
        move |ui, m| {
            ui.accent = teal;
            let station = stations().remove(0);
            m.replace_queue(vec![reborn_core::Track::radio(&station)], 0)
                .unwrap();
            m.queue[0].artist = "Ahmad Jamal - Poinciana".into();
            ui.radio.now = Some(station);
            ui.radio.set_song(Some("Ahmad Jamal - Poinciana"));
            m.position_ms = 754_000;
            m.playback = reborn_core::PlaybackState::Playing;
        }
    );
    // Last.fm scrobbling.
    case!("96-lastfm-sign-in", at(Screen::LastFm, ""), |ui, _| {
        ui.lastfm = reborn_ui::LastFmView {
            available: true,
            ..Default::default()
        };
    });
    case!("96b-lastfm-code", at(Screen::LastFm, ""), |ui, _| {
        ui.lastfm = reborn_ui::LastFmView {
            available: true,
            approval: Some(
                "https://www.last.fm/api/auth/?api_key=0123456789abcdef0123456789abcdef&token=Zx8f3kQwErTyUiOpAsDfGhJkLzXcVbNm"
                    .into(),
            ),
            ..Default::default()
        };
    });
    case!("96c-lastfm-connected", at(Screen::LastFm, ""), |ui, m| {
        ui.lastfm = reborn_ui::LastFmView {
            available: true,
            user: Some("luca".into()),
            waiting: 3,
            ..Default::default()
        };
        m.navigation.focus = 3;
    });
    // Navidrome account: signed out (how to add one), signed in, and the connection test's answers.
    case!(
        "96e-navidrome-signed-out",
        at(Screen::Navidrome, ""),
        |_, _| {}
    );
    case!(
        "96f-navidrome-signed-in",
        at(Screen::Navidrome, ""),
        |ui, _| {
            ui.navidrome = signed_in_navidrome();
        }
    );
    case!(
        "96g-navidrome-tested",
        at(Screen::Navidrome, ""),
        |ui, m| {
            ui.navidrome = reborn_ui::NavidromeView {
                status: Some("OK, Navidrome 0.54.1".into()),
                ..signed_in_navidrome()
            };
            m.navigation.focus = 2;
        }
    );
    case!(
        "96h-navidrome-wrong-password",
        at(Screen::Navidrome, ""),
        |ui, m| {
            ui.navidrome = reborn_ui::NavidromeView {
                status: Some("Wrong user name or password.".into()),
                ..signed_in_navidrome()
            };
            m.navigation.focus = 2;
        }
    );
    case!(
        "99n-navidrome-send-plays-off",
        at(Screen::Navidrome, ""),
        |ui, m| {
            ui.navidrome = reborn_ui::NavidromeView {
                send_plays: false,
                ..signed_in_navidrome()
            };
            m.navigation.focus = 5;
        }
    );
    // Navidrome library (home entry, pages, loading and error states).
    // Spotify (ported from PiPod-OS).
    case!("97-spotify-connect", at(Screen::Spotify, ""), |ui, _| {
        ui.spotify.available = true;
        ui.radio.online = true;
    });
    case!("97b-spotify-code", at(Screen::Spotify, ""), |ui, _| {
        ui.spotify.available = true;
        ui.spotify.approval =
            Some("https://www.spotify.com/pair?code=QKZD-TRMV&utm_source=device".into());
        ui.spotify.user_code = "QKZD-TRMV".into();
    });
    case!("97c-spotify-library", at(Screen::Spotify, ""), |ui, _| {
        ui.spotify.available = true;
        ui.spotify.signed_in = true;
        ui.radio.online = true;
        ui.spotify.song = Some(("Blue in Green".into(), "Miles Davis".into()));
    });
    case!(
        "97d-spotify-playlist",
        at(
            Screen::SpotifyList,
            "playlist-tracks:37i9dQZF1DXbITWG1ZJKYt\u{1f}Jazz Classics"
        ),
        |ui, m| {
            ui.spotify.available = true;
            ui.spotify.signed_in = true;
            let rows = [
                ("So What", "Miles Davis"),
                ("Take Five", "The Dave Brubeck Quartet"),
                ("My Favorite Things", "John Coltrane"),
                ("Round Midnight", "Thelonious Monk"),
                ("Moanin'", "Art Blakey & The Jazz Messengers"),
                ("Cantaloupe Island", "Herbie Hancock"),
            ];
            ui.spotify.lists.insert(
                "playlist-tracks:37i9dQZF1DXbITWG1ZJKYt".into(),
                reborn_ui::SpotifyList {
                    title: "Jazz Classics".into(),
                    rows: rows
                        .iter()
                        .map(|(t, a)| reborn_ui::SpotifyRow {
                            title: (*t).into(),
                            detail: (*a).into(),
                            uri: "spotify:track:x".into(),
                            duration_ms: Some(324000),
                            id: "a".into(),
                            ..Default::default()
                        })
                        .collect(),
                    next: Some("50".into()),
                    ..Default::default()
                },
            );
            m.navigation.focus = 2;
        }
    );
    case!(
        "97e-spotify-now-playing",
        at(Screen::NowPlaying, ""),
        |_, m| {
            let mut t = reborn_core::Track::spotify("spotify:track:x", "So What");
            t.artist = "Miles Davis".into();
            t.album = "Kind of Blue".into();
            t.duration_ms = 562_000;
            let _ = m.replace_queue(vec![t], 0);
            m.set_source("Spotify: Jazz Classics", None);
            m.position_ms = 131_000;
            m.playback = reborn_core::PlaybackState::Playing;
        }
    );
    fn nd_on(ui: &mut Ui, _: &mut AppModel) {
        ui.navidrome = signed_in_navidrome();
        ui.nd = navidrome_library();
    }
    case!("97a-navidrome-home", at(Screen::Home, ""), |ui, m| {
        nd_on(ui, m);
        home_focus(ui, m, reborn_core::NAVIDROME_PLACE);
    });
    case!("97b-navidrome-root", at(Screen::NavidromeRoot, ""), nd_on);
    case!(
        "97c-navidrome-not-signed-in",
        at(Screen::NavidromeRoot, ""),
        |_, _| {}
    );
    case!(
        "97d-navidrome-artists",
        at(Screen::NavidromeArtists, ""),
        |ui, m| {
            nd_on(ui, m);
            m.navigation.focus = 3;
        }
    );
    case!(
        "97e-navidrome-artist",
        at(
            Screen::NavidromeArtist,
            &reborn_ui::navidrome_browse::named("ar4", "Northark")
        ),
        nd_on
    );
    case!(
        "97f-navidrome-albums",
        at(Screen::NavidromeAlbums, ""),
        nd_on
    );
    case!(
        "97g-navidrome-album-list",
        at(Screen::NavidromeAlbumList, "newest"),
        |ui, m| {
            nd_on(ui, m);
            m.navigation.focus = 1;
        }
    );
    case!(
        "97h-navidrome-album",
        at(
            Screen::NavidromeAlbum,
            &reborn_ui::navidrome_browse::named("al1", "Night Drive")
        ),
        |ui, m| {
            nd_on(ui, m);
            m.navigation.focus = 1;
        }
    );
    case!(
        "97i-navidrome-playlists",
        at(Screen::NavidromePlaylists, ""),
        nd_on
    );
    case!(
        "97j-navidrome-playlist",
        at(
            Screen::NavidromePlaylist,
            &reborn_ui::navidrome_browse::named("pl1", "Morning Run")
        ),
        nd_on
    );
    case!(
        "97k-navidrome-search",
        at(Screen::NavidromeSearch, "north"),
        |ui, m| {
            nd_on(ui, m);
            m.navigation.focus = 3;
        }
    );
    case!(
        "97l-navidrome-loading",
        at(
            Screen::NavidromeAlbum,
            &reborn_ui::navidrome_browse::named("loading", "Night Drive")
        ),
        nd_on
    );
    case!(
        "97m-navidrome-error",
        at(
            Screen::NavidromeAlbum,
            &reborn_ui::navidrome_browse::named("failed", "Night Drive")
        ),
        nd_on
    );
    case!(
        "97n-navidrome-offline",
        at(
            Screen::NavidromeArtist,
            &reborn_ui::navidrome_browse::named("offline", "Northark")
        ),
        nd_on
    );
    cases.extend(preview_audiobookshelf::cases(at, home_focus));
    cases.extend(preview_audiobookshelf_stats::cases(at));
    cases.extend(preview_video_servers::cases(at));
    // Streaming playback: Now Playing says where the song comes from, and the menus play.
    fn nd_playing(cached: bool) -> impl Fn(&mut Ui, &mut AppModel) {
        move |ui, m| {
            nd_on(ui, m);
            ui.navidrome.cached = cached;
            let song = reborn_core::NavidromeSong {
                id: "so1".into(),
                title: "Neon Skyline".into(),
                artist: "Northark".into(),
                album: "Night Drive".into(),
                album_artist: "Northark".into(),
                track: Some(3),
                year: Some(2021),
                suffix: "flac".into(),
                size: 31_000_000,
                bit_rate: 900,
                seconds: 215,
                ..Default::default()
            };
            let next = reborn_core::NavidromeSong {
                id: "so2".into(),
                title: "Afterglow".into(),
                track: Some(4),
                ..song.clone()
            };
            let queue = vec![Track::navidrome(&song), Track::navidrome(&next)];
            let _ = m.replace_queue(queue, 0); // two tracks: always in bounds
            m.set_source("Night Drive", None);
            m.position_ms = 61_000;
        }
    }
    case!(
        "98a-navidrome-now-playing-streaming",
        at(Screen::NowPlaying, ""),
        nd_playing(false)
    );
    case!(
        "98b-navidrome-now-playing-cached",
        at(Screen::NowPlaying, ""),
        nd_playing(true)
    );
    case!(
        "98c-navidrome-song-menu",
        at(
            Screen::NavidromeAlbum,
            &reborn_ui::navidrome_browse::named("al1", "Night Drive")
        ),
        |ui, m| {
            nd_on(ui, m);
            m.navigation.focus = 1;
            ui.model_action(m, Action::ContextMenu);
        }
    );
    case!(
        "98d-navidrome-album-menu",
        at(Screen::NavidromeAlbumList, "newest"),
        |ui, m| {
            nd_on(ui, m);
            m.navigation.focus = 1;
            ui.model_action(m, Action::ContextMenu);
        }
    );
    case!(
        "98e-navidrome-wifi-needed",
        at(
            Screen::NavidromeAlbum,
            &reborn_ui::navidrome_browse::named("al1", "Night Drive")
        ),
        |ui, m| {
            nd_on(ui, m);
            m.navigation.focus = 1;
            ui.flash("Connect to Wi-Fi to stream");
        }
    );
    // Sync to the player: progress, On This Player, the marks in the lists and the menus.
    fn nd_synced_item(
        playlist: bool,
        id: &str,
        name: &str,
        artist: &str,
        songs: usize,
        complete: bool,
    ) -> reborn_ui::navidrome_browse::SyncedItem {
        reborn_ui::navidrome_browse::SyncedItem {
            key: format!("{}:{id}", if playlist { "playlist" } else { "album" }),
            playlist,
            id: id.into(),
            name: name.into(),
            artist: artist.into(),
            songs,
            complete,
            synced_at: 0,
        }
    }
    fn nd_with_synced(ui: &mut Ui, m: &mut AppModel) {
        nd_on(ui, m);
        ui.nd.sync.set_items(vec![
            nd_synced_item(false, "al1", "Night Drive", "Northark", 6, true),
            nd_synced_item(false, "al3", "Low Tide", "Quiet Harbour", 9, true),
            nd_synced_item(true, "pl1", "Morning Run", "", 24, false),
        ]);
    }
    case!(
        "99a-navidrome-sync-progress",
        at(Screen::NavidromeRoot, ""),
        |ui, m| {
            nd_with_synced(ui, m);
            ui.nd.sync.line = Some("Syncing 3 of 12 \u{b7} Night Drive".into());
            ui.nd.sync.active = true;
        }
    );
    case!(
        "99b-navidrome-sync-waiting-for-wifi",
        at(Screen::NavidromeRoot, ""),
        |ui, m| {
            nd_with_synced(ui, m);
            ui.nd.sync.line = Some("Waiting for Wi-Fi \u{b7} Night Drive".into());
            ui.nd.sync.active = true;
        }
    );
    case!(
        "99c-navidrome-on-this-player",
        at(Screen::NavidromeSynced, ""),
        nd_with_synced
    );
    case!(
        "99d-navidrome-on-this-player-empty",
        at(Screen::NavidromeSynced, ""),
        nd_on
    );
    case!(
        "99e-navidrome-synced-badge-albums",
        at(Screen::NavidromeAlbumList, "newest"),
        nd_with_synced
    );
    case!(
        "99f-navidrome-synced-badge-playlists",
        at(Screen::NavidromePlaylists, ""),
        nd_with_synced
    );
    case!(
        "99g-navidrome-synced-album-page",
        at(
            Screen::NavidromeAlbum,
            &reborn_ui::navidrome_browse::named("al1", "Night Drive")
        ),
        nd_with_synced
    );
    case!(
        "99h-navidrome-album-menu-sync",
        at(Screen::NavidromeAlbumList, "newest"),
        |ui, m| {
            nd_with_synced(ui, m);
            m.navigation.focus = 1;
            ui.model_action(m, Action::ContextMenu);
        }
    );
    case!(
        "99i-navidrome-album-menu-remove",
        at(Screen::NavidromeAlbumList, "newest"),
        |ui, m| {
            nd_with_synced(ui, m);
            m.navigation.focus = 0;
            ui.model_action(m, Action::ContextMenu);
        }
    );
    case!(
        "99j-navidrome-playlist-menu-sync",
        at(Screen::NavidromePlaylists, ""),
        |ui, m| {
            nd_on(ui, m);
            m.navigation.focus = 1;
            ui.model_action(m, Action::ContextMenu);
        }
    );
    case!(
        "99k-navidrome-artist-menu-sync",
        at(Screen::NavidromeArtists, ""),
        |ui, m| {
            nd_with_synced(ui, m);
            m.navigation.focus = 3;
            ui.model_action(m, Action::ContextMenu);
        }
    );
    case!(
        "99l-navidrome-on-this-player-menu",
        at(Screen::NavidromeSynced, ""),
        |ui, m| {
            nd_with_synced(ui, m);
            m.navigation.focus = 0;
            ui.model_action(m, Action::ContextMenu);
        }
    );
    case!(
        "99m-navidrome-sync-storage-full",
        at(Screen::NavidromeRoot, ""),
        |ui, m| {
            nd_with_synced(ui, m);
            ui.nd.sync.line = Some("Storage is full. Sync stopped".into());
        }
    );
    case!(
        "96d-settings-with-lastfm",
        at(Screen::Settings, ""),
        |ui, m| {
            ui.lastfm = reborn_ui::LastFmView {
                available: true,
                user: Some("luca".into()),
                ..Default::default()
            };
            m.navigation.focus = 6;
        }
    );
    case!(
        "65b-radio-tuning-in",
        at(Screen::NowPlaying, ""),
        move |ui, m| {
            let station = stations().remove(2);
            m.replace_queue(vec![reborn_core::Track::radio(&station)], 0)
                .unwrap();
            m.queue[0].artist = "Connecting…".into();
            ui.radio.now = Some(station);
            m.position_ms = 3_000;
            m.playback = reborn_core::PlaybackState::Playing;
        }
    );
    // SUB/WAVE: a saved station in My Stations (with Remove in its menu), the station's own feed
    // on Now Playing as a song and as the DJ talking.
    case!(
        "98s-subwave-now-playing-song",
        at(Screen::NowPlaying, ""),
        move |ui, m| {
            ui.accent = teal;
            let station = preview_radio::subwave_station();
            let _ = m.replace_queue(vec![reborn_core::Track::radio(&station)], 0);
            m.queue[0].artist = "Live".into();
            ui.radio.now = Some(station);
            ui.radio.song = Some(("Springtime Meditation".into(), "Hannes Hofkind".into()));
            ui.radio.album = "Music for Meditation".into();
            m.playback = reborn_core::PlaybackState::Playing;
        }
    );
    case!(
        "98t-subwave-now-playing-dj",
        at(Screen::NowPlaying, ""),
        move |ui, m| {
            ui.accent = teal;
            let station = preview_radio::subwave_station();
            let _ = m.replace_queue(vec![reborn_core::Track::radio(&station)], 0);
            m.queue[0].artist = "Live".into();
            ui.radio.now = Some(station);
            ui.radio.segment = Some(reborn_ui::RadioSegment {
                dj: "Indigo".into(),
                show: "Deep Field".into(),
            });
            m.playback = reborn_core::PlaybackState::Playing;
        }
    );
    case!(
        "98u-subwave-my-stations",
        at(Screen::RadioStations, "My Stations"),
        move |ui, m| {
            ui.radio.online = true;
            ui.radio.last_request = Some(reborn_core::RadioRequest::Own);
            ui.radio.set_stations(preview_radio::own_stations());
            m.navigation.focus = 1;
        }
    );
    case!(
        "98v-subwave-station-menu",
        at(Screen::RadioStations, "My Stations"),
        move |ui, m| {
            ui.radio.online = true;
            ui.radio.last_request = Some(reborn_core::RadioRequest::Own);
            ui.radio.set_stations(preview_radio::own_stations());
            m.navigation.focus = 1;
            ui.model_action(m, Action::ContextMenu);
        }
    );
    // The SubWave screen: the song with its cover and a row each for Like, Lyrics and Request,
    // as the station offers them (Like unliked, liked, and off; the DJ talking; the menu entry).
    let subwave_screen = move |ui: &mut Ui, m: &mut AppModel, like, dj: bool| {
        ui.accent = teal;
        let mut station = preview_radio::subwave_station();
        station.favicon = SUBWAVE_COVER.into();
        let _ = m.replace_queue(vec![reborn_core::Track::radio(&station)], 0);
        m.queue[0].artist = "Live".into();
        ui.radio.now = Some(station);
        if dj {
            ui.radio.segment = Some(reborn_ui::RadioSegment {
                dj: "Indigo".into(),
                show: "Deep Field".into(),
            });
        } else {
            ui.radio.song = Some(("Springtime Meditation".into(), "Hannes Hofkind".into()));
            ui.radio.album = "Music for Meditation".into();
        }
        ui.subwave = reborn_ui::SubWaveView {
            like,
            lyrics: true,
            request: true,
            ..reborn_ui::SubWaveView::default()
        };
        m.playback = reborn_core::PlaybackState::Playing;
    };
    case!(
        "98w-subwave-screen-unliked",
        at(Screen::SubWave, ""),
        move |ui, m| subwave_screen(ui, m, reborn_ui::LikeView::Open { count: 12 }, false)
    );
    case!(
        "98x-subwave-screen-liked",
        at(Screen::SubWave, ""),
        move |ui, m| {
            subwave_screen(ui, m, reborn_ui::LikeView::Liked { count: 13 }, false);
            m.navigation.focus = 1;
        }
    );
    case!(
        "98y-subwave-screen-likes-off",
        at(Screen::SubWave, ""),
        move |ui, m| subwave_screen(ui, m, reborn_ui::LikeView::Hidden, false)
    );
    case!(
        "98z-subwave-screen-dj",
        at(Screen::SubWave, ""),
        move |ui, m| subwave_screen(ui, m, reborn_ui::LikeView::Hidden, true)
    );
    case!(
        "98za-subwave-now-playing-menu",
        at(Screen::NowPlaying, ""),
        move |ui, m| {
            subwave_screen(ui, m, reborn_ui::LikeView::Open { count: 12 }, false);
            ui.model_action(m, Action::ContextMenu);
        }
    );
    // The SubWave lyrics page, timed by the station's clock: the song is 25 s in.
    case!(
        "98zb-subwave-lyrics-synced",
        at(Screen::SubWaveLyrics, ""),
        move |ui, m| {
            subwave_screen(ui, m, reborn_ui::LikeView::Open { count: 12 }, false);
            let text = [
                (0, "Morning on the harbour"),
                (8, "The boats are slow to wake"),
                (16, "Light along the water"),
                (24, "Carries me back home"),
                (32, "Back to where the quiet is"),
                (40, "And the tide forgets my name"),
                (48, "Hold the lantern low"),
            ]
            .iter()
            .map(|(secs, line)| format!("[{:02}:{:02}.00]{line}\n", secs / 60, secs % 60))
            .collect::<String>();
            let document = reborn_core::lyrics::parse(text.as_bytes()).unwrap_or_default();
            ui.station_lyrics.view.publish(
                None,
                reborn_ui::lyrics::State::Ready(std::sync::Arc::new(
                    reborn_ui::lyrics::Prepared::new(document),
                )),
            );
            ui.station_lyrics.position_ms = 25_000;
        }
    );
    // Asking the station for a song: the keyboard, then where the request stands.
    case!(
        "98zc-subwave-request-keyboard",
        at(Screen::SubWave, ""),
        move |ui, m| {
            subwave_screen(ui, m, reborn_ui::LikeView::Open { count: 12 }, false);
            ui.keyboard = Some(reborn_ui::keyboard::Keyboard::new(
                reborn_ui::keyboard::Purpose::SubWaveRequest,
                "Something calm with piano, like Nils Frahm",
            ));
        }
    );
    let request_page = move |ui: &mut Ui, m: &mut AppModel, sent: reborn_ui::RequestView| {
        subwave_screen(ui, m, reborn_ui::LikeView::Open { count: 12 }, false);
        ui.subwave.name = "Joe".into();
        ui.subwave.sent = sent;
    };
    let asked = "Something calm with piano, like Nils Frahm";
    case!(
        "98zd-subwave-request-waiting",
        at(Screen::SubWaveRequest, ""),
        move |ui, m| request_page(
            ui,
            m,
            reborn_ui::RequestView {
                phase: reborn_ui::RequestPhase::Waiting,
                text: asked.into(),
                ack: "On it. Let me dig through the crates.".into(),
                ..Default::default()
            }
        )
    );
    case!(
        "98ze-subwave-request-queued",
        at(Screen::SubWaveRequest, ""),
        move |ui, m| request_page(
            ui,
            m,
            reborn_ui::RequestView {
                phase: reborn_ui::RequestPhase::Accepted,
                text: asked.into(),
                ack: "Found one. It is coming up.".into(),
                song: "Says · Nils Frahm".into(),
                position: Some(2),
                ..Default::default()
            }
        )
    );
    case!(
        "98zf-subwave-request-closed",
        at(Screen::SubWaveRequest, ""),
        move |ui, m| request_page(
            ui,
            m,
            reborn_ui::RequestView {
                phase: reborn_ui::RequestPhase::Refused,
                text: asked.into(),
                message:
                    "Requests are closed during Harbour Session. They reopen when the show ends."
                        .into(),
                ..Default::default()
            }
        )
    );
    // Casting: the Quick Menu's Cast row and the Cast page in its states.
    let cast_device = |id: &str, name: &str, kind| reborn_ui::CastEntry {
        device: reborn_core::CastDevice {
            id: id.into(),
            name: name.into(),
            kind,
        },
        found: true,
    };
    case!(
        "96a-cast-quick-menu",
        at(Screen::NowPlaying, ""),
        move |ui, m| {
            ui.accent = orange;
            m.platform.battery.percent = Some(72);
            ui.model_action(m, Action::PowerHold);
            ui.model_action(m, Action::PowerHoldCancel);
            m.navigation.modal_focus = 3;
        }
    );
    case!(
        "96b-cast-quick-menu-receiver",
        at(Screen::NowPlaying, ""),
        move |ui, m| {
            ui.accent = orange;
            m.platform.battery.percent = Some(72);
            m.cast_target = reborn_core::CastTarget::of(
                cast_device(
                    "5660c6866e52",
                    "Living Room",
                    reborn_core::CastKind::AirPlay2,
                )
                .device,
            );
            ui.model_action(m, Action::PowerHold);
            ui.model_action(m, Action::PowerHoldCancel);
            m.navigation.modal_focus = 3;
        }
    );
    case!("96c-cast-searching", at(Screen::Cast, ""), |_, _| {});
    case!("96d-cast-devices", at(Screen::Cast, ""), move |ui, m| {
        use reborn_core::CastKind::{AirPlay1, AirPlay2, Chromecast};
        ui.accent = orange;
        let mut porch = cast_device("old", "Porch", Chromecast);
        porch.found = false;
        ui.cast = reborn_ui::CastView {
            phase: reborn_ui::CastPhase::Found,
            devices: vec![
                porch,
                cast_device("a", "Bedroom", Chromecast),
                cast_device("b", "Living Room", AirPlay2),
                cast_device("c", "Kitchen", AirPlay1),
            ],
        };
        m.cast_target =
            reborn_core::CastTarget::of(cast_device("b", "Living Room", AirPlay2).device);
        m.navigation.focus = 2;
    });
    case!("96e-cast-none-found", at(Screen::Cast, ""), |ui, _| {
        ui.cast.phase = reborn_ui::CastPhase::Empty;
    });
    case!("96f-cast-offline", at(Screen::Cast, ""), |ui, _| {
        ui.cast.phase = reborn_ui::CastPhase::Offline;
        ui.wifi.status = WifiStatus::Disconnected;
    });
    // Casting: Now Playing while a Chromecast plays, and what the player says when it cannot.
    let bedroom = reborn_core::CastTarget::of(
        cast_device("a", "Bedroom", reborn_core::CastKind::Chromecast).device,
    );
    let casting = bedroom.clone();
    case!(
        "96g-cast-now-playing",
        at(Screen::NowPlaying, ""),
        move |ui, m| {
            ui.accent = orange;
            m.cast_target = casting.clone();
        }
    );
    let casting = bedroom.clone();
    case!(
        "96h-cast-format-refused",
        at(Screen::NowPlaying, ""),
        move |ui, m| {
            ui.accent = orange;
            m.cast_target = casting.clone();
            ui.flash("Can't cast ALAC files");
        }
    );
    case!(
        "96i-cast-receiver-lost",
        at(Screen::NowPlaying, ""),
        move |ui, m| {
            ui.accent = orange;
            m.playback = PlaybackState::Paused;
            ui.flash("Lost connection to Bedroom");
        }
    );
    // Casting to an AirPlay 1 receiver: the player decodes and the receiver plays; and the
    // receiver that wants a password.
    let study = cast_device("5855ca1ae288", "Study", reborn_core::CastKind::AirPlay1).device;
    let airplay = study.clone();
    case!(
        "96j-airplay-now-playing",
        at(Screen::NowPlaying, ""),
        move |ui, m| {
            ui.accent = orange;
            m.cast_target = reborn_core::CastTarget::of(airplay.clone());
            m.output = AudioOutput::AirPlay(airplay.id.clone());
        }
    );
    case!(
        "96k-airplay-needs-password",
        at(Screen::Cast, ""),
        move |ui, _| {
            ui.flash("This AirPlay device needs a password");
        }
    );
    // Casting to an AirPlay 2 receiver: the code a receiver shows to pair, a wrong code, a
    // pairing it refuses, and Now Playing on it.
    let den = cast_device("2811a5b364df", "Den", reborn_core::CastKind::AirPlay2).device;
    case!(
        "96l-airplay2-pin-entry",
        at(Screen::Cast, ""),
        move |ui, _| {
            ui.open_airplay_pin("Den".into(), "");
        }
    );
    case!(
        "96m-airplay2-wrong-code",
        at(Screen::Cast, ""),
        move |ui, _| {
            ui.open_airplay_pin("Den".into(), "Wrong code. Try again.");
            if let Some(k) = ui.keyboard.as_mut() {
                k.text = "3940".into();
            }
        }
    );
    case!(
        "96n-airplay2-pairing-refused",
        at(Screen::Cast, ""),
        move |ui, _| {
            ui.flash("The device refused to pair.");
        }
    );
    let airplay = den.clone();
    case!(
        "96o-airplay2-now-playing",
        at(Screen::NowPlaying, ""),
        move |ui, m| {
            ui.accent = orange;
            m.cast_target = reborn_core::CastTarget::of(airplay.clone());
            m.output = AudioOutput::AirPlay(airplay.id.clone());
        }
    );
    // Playlists (Beta 6)
    let lists = || {
        let entry = |l: &str| reborn_core::playlist::PlaylistEntry {
            location: l.into(),
            ..Default::default()
        };
        let list = |path: &str, entries: Vec<reborn_core::playlist::PlaylistEntry>| {
            reborn_core::playlist::Playlist {
                path: path.into(),
                name: std::path::Path::new(path)
                    .file_stem()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
                entries,
                stamp: (1, 1),
                ..Default::default()
            }
        };
        vec![
            list(
                "/media/internal/music/Playlists/Favorites.m3u8",
                vec![
                    entry("../Quiet Harbour/Low Tide/01.flac"),
                    entry("../Marlowe/Slow Light/00.flac"),
                ],
            ),
            list(
                "/media/internal/music/Playlists/Road Trip.m3u8",
                vec![
                    entry("../Northark/Night Drive/00.flac"),
                    entry(r"C:\Users\me\Music\Verdant\Halcyon Days\01.flac"),
                    entry("../Lost/Album/Missing Song.mp3"),
                    entry("../Quiet Harbour/Low Tide/02.flac"),
                    entry("../Marlowe/Slow Light/02.flac"),
                    entry("../Northark/Echoes of a Higher Place/00.flac"),
                ],
            ),
            list(
                "/media/internal/music/Playlists/Focus.m3u8",
                vec![
                    entry("../Quiet Harbour/Low Tide/00.flac"),
                    entry("../Verdant/Halcyon Days/02.flac"),
                ],
            ),
            list("/media/sd/Mixes/Party.m3u", vec![entry("../Music/x.mp3")]),
        ]
    };
    let playlists_setup = move |ui: &mut Ui, m: &mut AppModel| {
        m.settings.music_directory = "/media/internal/music".into();
        ui.playlists.set_lists(lists());
    };
    case!(
        "71h-search-playlist",
        at(Screen::Search, "road"),
        move |ui, m| {
            playlists_setup(ui, m);
            m.navigation.focus = 2;
        }
    );
    case!("80-playlists", at(Screen::Playlists, ""), move |ui, m| {
        playlists_setup(ui, m);
        m.navigation.focus = 2;
    });
    case!(
        "81-playlist",
        at(
            Screen::Playlist,
            "/media/internal/music/Playlists/Road Trip.m3u8"
        ),
        move |ui, m| {
            playlists_setup(ui, m);
            m.navigation.focus = 2;
        }
    );
    case!(
        "82-playlist-moving",
        at(
            Screen::Playlist,
            "/media/internal/music/Playlists/Road Trip.m3u8"
        ),
        move |ui, m| {
            playlists_setup(ui, m);
            ui.playlists.moving = Some((m.navigation.filter.clone().into(), 0, 2));
            m.navigation.focus = 4;
        }
    );
    case!(
        "83-add-to-playlist",
        at(Screen::Tracks, ""),
        move |ui, m| {
            playlists_setup(ui, m);
            ui.open_picker(m, vec![3]);
            m.navigation.modal_focus = 2;
        }
    );
    case!(
        "84-new-playlist",
        at(Screen::Playlists, ""),
        move |ui, m| {
            playlists_setup(ui, m);
            m.navigation.focus = 0;
            ui.model_action(m, Action::Select);
            if let Some(k) = ui.keyboard.as_mut() {
                k.text = "Late Night".into();
            }
        }
    );
    case!("85-home-playlists", at(Screen::Home, ""), move |ui, m| {
        playlists_setup(ui, m);
        home_focus(ui, m, "playlists");
    });
    case!(
        "87-now-playing-favorite",
        at(Screen::NowPlaying, ""),
        move |ui, m| {
            playlists_setup(ui, m);
            let mut lists = lists();
            lists[0].entries.push(reborn_core::playlist::PlaylistEntry {
                location: "../Northark/Night Drive/00.flac".into(),
                ..Default::default()
            });
            ui.playlists.set_lists(lists);
        }
    );
    case!(
        "86-now-playing-menu-playlists",
        at(Screen::NowPlaying, ""),
        move |ui, m| {
            playlists_setup(ui, m);
            ui.model_action(m, Action::ContextMenu);
            m.navigation.modal_focus = 3;
        }
    );
    case!("46-service-menu", at(Screen::SettingsSystem, ""));
    case!("47-diagnostics", at(Screen::Diagnostics, ""));
    case!(
        "48-sd-removed-now-playing",
        at(Screen::NowPlaying, ""),
        move |ui, m| {
            ui.accent = orange;
            m.replace_queue(tracks()[18..].to_vec(), 0).unwrap();
            m.sources.truncate(1);
            m.playback = PlaybackState::Paused;
        }
    );
    case!("49-long-names", at(Screen::NowPlaying, ""), move |ui, m| {
        ui.accent = teal;
        m.replace_queue(tracks()[11..12].to_vec(), 0).unwrap();
        m.position_ms = 20_000;
    });
    case!("50-song-info", at(Screen::TrackInfo, "0"));
    case!("51-display", at(Screen::SettingsDisplay, ""), |_, m| {
        m.navigation.focus = 1;
    });
    // Beta 7.5: the last row fits under the brightness card, no scrolling.
    case!(
        "51b-display-last-row",
        at(Screen::SettingsDisplay, ""),
        |_, m| {
            m.navigation.focus = 2;
        }
    );
    // Power plan 2026-11: the third row (Battery Saver) still fits; its line while it is on.
    case!(
        "51d-display-saver-on",
        at(Screen::SettingsDisplay, ""),
        |_, m| {
            m.navigation.focus = 2;
            m.settings.battery_saver = reborn_core::BatterySaver::On;
        }
    );
    // Settings v2: Buttons & Wheel (Customize without a filter).
    case!("51c-customize", at(Screen::Customize, ""));
    case!(
        "51d-customize-everywhere",
        at(Screen::Customize, ""),
        |_, m| {
            m.settings.wrap_around = reborn_core::WrapAround::Everywhere;
            m.navigation.focus = 1;
        }
    );
    // 9.2.10: Customize's pages, a picker with its meaning, System and Library.
    case!(
        "51f-customize-browsing",
        at(Screen::Customize, "browsing"),
        |_, m| {
            m.navigation.focus = 1;
        }
    );
    // #256, #171: Fast Scrolling's two slider cards and its switch.
    case!(
        "51fa-fast-scrolling",
        at(Screen::Customize, "fast_scrolling"),
        |_, m| {
            m.navigation.focus = 1;
            m.settings.fast_scroll.letters_stay_ms = 1_200;
        }
    );
    case!(
        "51fb-fast-scrolling-albums",
        at(Screen::Customize, "fast_scrolling"),
        |_, m| {
            m.navigation.focus = 2;
            m.settings.fast_scroll = m.settings.fast_scroll.with_level(10);
            m.settings.fast_scroll.album_views = false;
        }
    );
    cases.extend(preview_buttons::cases(at));
    case!("51i-system", at(Screen::Update, ""));
    case!("51j-library", at(Screen::SettingsLibrary, ""));
    // Settings v2: Battery, Bluetooth's Sound Quality, the path in the title, and what holding
    // Select on a setting says.
    case!("51k-battery", at(Screen::Battery, ""));
    case!(
        "51l-sound-quality",
        at(Screen::Bluetooth, "codecs"),
        |ui, _| {
            ui.bluetooth.codec_choices = vec![
                reborn_core::CodecPreference::Sbc,
                reborn_core::CodecPreference::Aac,
            ];
        }
    );
    case!("51m-path", at(Screen::Settings, ""), |ui, m| {
        for key in ["audio", "playback"] {
            let rows = ui.rows(m, &m.library.tracks.clone());
            m.navigation.focus = rows.iter().position(|r| r.key == key).unwrap_or_default();
            ui.model_action(m, Action::Select);
        }
    });
    case!(
        "51n-more-about",
        at(Screen::SettingsDisplay, ""),
        |ui, m| {
            m.settings.smooth_scrolling = false;
            let rows = ui.rows(m, &m.library.tracks.clone());
            m.navigation.focus = rows
                .iter()
                .position(|r| r.key == "smooth_scrolling")
                .unwrap_or_default();
            ui.model_action(m, Action::ContextMenu);
        }
    );
    // The last rows of a long settings page: the list scrolls as Artists does.
    case!("51e-balance-last", at(Screen::Balance, ""), |_, m| {
        m.navigation.focus = 20;
    });
    // Home and Music (UI v4 phase 2)
    case!("53-home-menu", at(Screen::HomeMenu, ""), |_, m| {
        m.settings.pin_home("albums", true);
        m.navigation.focus = 1;
    });
    // Y2Reborn #195: switched on, but no book or film for Home to show yet.
    case!(
        "53b-home-menu-empty-shelves",
        at(Screen::HomeMenu, ""),
        |_, m| {
            m.library.tracks.retain(|t| !t.book && !t.is_video());
            m.navigation.focus = 1;
        }
    );
    case!("75-music", at(Screen::Music, ""), |_, m| m
        .navigation
        .focus = 1);
    // #74: the Music list's last rows, scrolled into view as every list is.
    case!("75b-music-last", at(Screen::Music, ""), |_, m| {
        m.settings.show_on_home("playlists", false);
        m.settings.show_on_home("search", false);
        m.navigation.focus = 6;
        m.navigation.scroll = 2;
    });
    // #109 #158: Music's own lists, and Songs' Play All / Shuffle All (#163).
    case!("75c-music-lists", at(Screen::Music, ""), |_, m| {
        m.navigation.focus = 6;
        m.navigation.scroll = 1;
    });
    case!(
        "75d-recently-added",
        at(Screen::Tracks, "recent:added"),
        |_, m| m.navigation.focus = 1
    );
    case!(
        "75e-recently-played-empty",
        at(Screen::Tracks, "recent:played")
    );
    case!(
        "75f-most-played",
        at(Screen::Tracks, "most:played"),
        |_, m| {
            let tracks = m.library.tracks.clone();
            for (i, t) in tracks.iter().enumerate().take(4) {
                for _ in 0..(5 - i) {
                    m.play_stats.record(t);
                }
            }
            m.navigation.focus = 2;
        }
    );
    // Y2Linux #128: Software Update → What's New, with a real release text.
    case!("78-whats-new", at(Screen::WhatsNew, ""), |ui, _| {
        let body = concat!(
            "**Y2Linux 1.0 Beta 9.3.33**: lyrics, Recently Added, ",
            "Recently Played and Most Played, ",
            "and Shuffle All for Songs.\n\n## What's new\n",
            "- **Lyrics** ([Y2Reborn #126](https://x), thanks to Lord-Funion): Now Playing → hold ",
            "Select → **Lyrics**. They come from a `.lrc` file next to the song, ",
            "or from the lyrics ",
            "stored in the song's tags.\n",
            "- **Recently Added, Recently Played and Most Played** under Music, 100 songs each.\n",
            "- **Play All and Shuffle All on Songs**.\n\n## Fixed\n",
            "- **The library was read twice after every start**.\n\nMore details: x\n\n",
            "<!-- github-only -->\n## Files"
        );
        ui.whats_new.set(reborn_ui::whats_new::State::Ready(
            reborn_core::whats_new::lines(body),
        ));
    });
    case!("10c-songs-play-all", at(Screen::Tracks, ""), |_, m| m
        .navigation
        .focus =
        0);
    case!("76-home-pinned", at(Screen::Home, ""), |ui, m| {
        m.settings.pin_home("albums", true);
        m.settings.pin_home("tracks", true);
        home_focus(ui, m, "albums");
    });
    {
        let themes = themes.clone();
        case!("52-theme-picker", at(Screen::Theme, ""), move |ui, m| {
            ui.themes = themes.clone();
            m.navigation.focus = 1;
            m.settings.theme = themes.first().map(|t| t.id.clone()).unwrap_or_default();
        });
    }

    // `--motion`: frames caught mid-animation (Beta 7.2), to look at the
    // motion itself. Timing-dependent, so never part of the normal set.
    if args.iter().any(|a| a == "--motion") {
        fn wait(ms: u64) {
            std::thread::sleep(std::time::Duration::from_millis(ms));
        }
        fn settle(ui: &Ui, m: &AppModel) {
            ui.draw(m, &m.library.tracks, false);
            wait(260);
            ui.draw(m, &m.library.tracks, false);
        }
        case!("m1-slide-in", at(Screen::Home, ""), |ui, m| {
            ui.ui_motion = true;
            m.navigation.focus = 1;
            settle(ui, m);
            ui.model_action(m, Action::Select);
            ui.draw(m, &m.library.tracks, false);
            wait(70);
        });
        case!("m2-slide-back", at(Screen::Home, ""), |ui, m| {
            ui.ui_motion = true;
            m.navigation.focus = 1;
            settle(ui, m);
            ui.model_action(m, Action::Select);
            settle(ui, m);
            ui.model_action(m, Action::Back);
            ui.draw(m, &m.library.tracks, false);
            wait(70);
        });
        case!("m3-sheet-rising", at(Screen::Tracks, ""), |ui, m| {
            ui.ui_motion = true;
            m.navigation.focus = 2;
            settle(ui, m);
            ui.model_action(m, Action::ContextMenu);
            ui.draw(m, &m.library.tracks, false);
            wait(50);
        });
        case!("m4-list-scrolling", at(Screen::Tracks, ""), |ui, m| {
            ui.ui_motion = true;
            m.navigation.focus = 5;
            settle(ui, m);
            ui.model_action(m, Action::NavigateDown);
            ui.draw(m, &m.library.tracks, false);
            wait(45);
        });
        case!("m5-focus-gliding", at(Screen::Settings, ""), |ui, m| {
            ui.ui_motion = true;
            settle(ui, m);
            ui.model_action(m, Action::NavigateDown);
            ui.draw(m, &m.library.tracks, false);
            wait(30);
        });
        case!("m6-toast-dropping", at(Screen::Albums, ""), |ui, m| {
            ui.ui_motion = true;
            settle(ui, m);
            ui.flash("12 new songs added");
            ui.draw(m, &m.library.tracks, false);
            wait(50);
        });
        case!(
            "m7-switch-sliding",
            at(Screen::SettingsAudio, ""),
            |ui, m| {
                ui.ui_motion = true;
                settle(ui, m);
                m.settings.gapless_enabled = !m.settings.gapless_enabled;
                ui.draw(m, &m.library.tracks, false);
                wait(40);
            }
        );
        case!("m8-wave-playing", at(Screen::NowPlaying, ""), |ui, m| {
            ui.ui_motion = true;
            m.position_ms = 137_000;
            settle(ui, m);
            wait(333);
        });
    }

    // Japanese, Korean and Chinese tags (CJK font fallback, Beta 8.15).
    case!(
        "77a-cjk-now-playing",
        cjk_at(Screen::NowPlaying, "", 0),
        move |ui, _| ui.accent = orange
    );
    case!(
        "77b-cjk-now-playing-mixed",
        cjk_at(Screen::NowPlaying, "", 4),
        move |ui, _| ui.accent = teal
    );
    case!(
        "77c-cjk-now-playing-korean",
        cjk_at(Screen::NowPlaying, "", 7),
        move |ui, _| ui.accent = orange
    );
    case!(
        "77d-cjk-now-playing-long",
        cjk_at(Screen::NowPlaying, "", 6),
        move |ui, _| ui.accent = teal
    );
    case!(
        "77e-cjk-songs",
        cjk_at(Screen::Tracks, "", 0),
        move |ui, m| {
            ui.accent = teal;
            m.navigation.focus = 3;
        }
    );
    case!(
        "77f-cjk-artists",
        cjk_at(Screen::Artists, "", 0),
        move |ui, m| {
            ui.accent = orange;
            m.navigation.focus = 1;
        }
    );
    case!(
        "77g-cjk-albums",
        cjk_at(Screen::Albums, "", 0),
        move |ui, m| {
            ui.accent = orange;
            m.navigation.focus = 2;
        }
    );
    case!(
        "77h-cjk-albums-grid",
        cjk_at(Screen::Albums, "", 0),
        move |ui, m| {
            ui.accent = orange;
            m.settings.album_view = reborn_core::AlbumView::Grid;
            m.navigation.focus = 2;
        }
    );
    case!(
        "77i-cjk-album",
        cjk_at(Screen::Album, "album:宇多田ヒカル\u{1f}First Love", 4),
        move |ui, m| {
            ui.accent = teal;
            m.navigation.focus = 3;
        }
    );
    case!(
        "77j-cjk-up-next",
        cjk_at(Screen::Queue, "", 0),
        move |ui, m| {
            ui.accent = orange;
            m.navigation.focus = 2;
        }
    );
    case!(
        "77k-cjk-home-playing",
        cjk_at(Screen::Home, "", 0),
        move |ui, _| ui.accent = orange
    );
    case!(
        "77l-cjk-search-results",
        cjk_at(Screen::Search, "first", 0),
        |_, m| m.navigation.focus = 1
    );

    // Symbols and emoji in titles and playlist names (Y2Reborn #213).
    case!(
        "77m-emoji-now-playing",
        emoji_at(Screen::NowPlaying, "", 8),
        move |ui, _| ui.accent = orange
    );
    case!(
        "77n-emoji-songs",
        emoji_at(Screen::Tracks, "", 0),
        move |ui, m| {
            ui.accent = teal;
            m.navigation.focus = 4;
        }
    );
    case!(
        "77o-emoji-albums",
        emoji_at(Screen::Albums, "", 0),
        move |ui, m| {
            ui.accent = orange;
            m.navigation.focus = 1;
        }
    );
    case!(
        "77p-emoji-playlists",
        at(Screen::Playlists, ""),
        move |ui, m| {
            m.settings.music_directory = "/media/internal/music".into();
            let names = [
                "🎧 Chill Vibes",
                "Workout 💪🔥",
                "Sleep 😴🌙",
                "🇯🇵 Japan Trip",
                "Up Vibe ☀\u{fe0f}",
                "Party 🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉🎉",
            ];
            ui.playlists.set_lists(
                names
                    .iter()
                    .map(|name| reborn_core::playlist::Playlist {
                        path: format!("/media/internal/music/Playlists/{name}.m3u8").into(),
                        name: (*name).into(),
                        stamp: (1, 1),
                        ..Default::default()
                    })
                    .collect(),
            );
            m.navigation.focus = 3;
        }
    );

    let mut manifest = vec![];
    let write = |name: &str, quads: &[reborn_graphics::Quad], focus: usize| {
        fs::write(
            output.join(format!("{name}.json")),
            serde_json::to_vec(
                &json!({"width":480,"height":360,"screen":name,"fixture":true,
                "focus_targets":focus,"quads":quads}),
            )
            .unwrap(),
        )
    };
    let mut keys: Vec<u64> = tracks().iter().map(reborn_ui::art_key).collect();
    keys.extend(navidrome_cover_keys());
    keys.extend(preview_audiobookshelf::cover_keys());
    keys.extend(preview_video_servers::cover_keys());
    keys.push(reborn_core::logo_key(SUBWAVE_COVER));
    let mut home = vec![];
    for (name, mut m, setup) in cases {
        let mut ui = ui();
        ui.skin = skin.clone();
        ui.light = light;
        ui.spin_fixed = Some(0.45);
        ui.motion_fixed = true;
        // 09:41 UTC.
        ui.clock_fixed = Some(1_791_798_060);
        setup(&mut ui, &mut m);
        ui.set_resident_thumbs(keys.clone());
        let tracks = std::mem::take(&mut m.library.tracks);
        ui.normalize(&mut m, &tracks);
        m.library.tracks = tracks;
        let draw = ui.draw(&m, &m.library.tracks, !m.queue.is_empty());
        let focus = reborn_ui::focus_target_count(&draw);
        assert!(focus <= 1, "{name}: {focus} focus targets");
        write(name, &draw, focus)?;
        if name == "04-home-playing" {
            home = draw;
        }
        manifest.push(name.to_owned());
    }
    // Boot. The splash draws the first and last screens and every fill between
    // them; Reborn's first frame is the complete boot screen over the UI.
    let phase = |token: &str| {
        reborn_ui::BOOT_PHASES
            .iter()
            .find(|p| p.token == token)
            .expect("known boot phase")
    };
    let boot_state = |token: &str| {
        let p = phase(token);
        reborn_ui::boot_screen(f32::from(p.fill_permille) / 1000., p.label)
    };
    write("01-boot-splash", &boot_state("start"), 0)?;
    write("01b-boot-25", &boot_state("rc_time"), 0)?;
    write("01c-boot-60", &boot_state("conn_wifi"), 0)?;
    write("01d-boot-final-phase", &boot_state("runtime_ready"), 0)?;
    write("02-boot-handoff", &boot_state("ready"), 0)?;
    for (name, remaining) in [
        ("03a-boot-fade-bar-out", 0.7),
        ("03-boot-fade", 0.5),
        ("03c-boot-fade-lift", 0.3),
    ] {
        write(
            name,
            &reborn_ui::boot_transition(home.clone(), remaining),
            0,
        )?;
    }
    write("03b-boot-failed", &reborn_ui::boot_failure_screen(), 0)?;
    // Shutdown sequence, one frame per stage.
    let plan = reborn_ui::shutdown_plan(false);
    let closing = reborn_ui::closing_label(false, false);
    let stages = [
        ("a-recede", plan.close_frame / 2),
        ("b-saving", plan.close_frame - 1),
        ("c-closing", plan.close_frame + 8),
        ("d-last-step", plan.close_frame + 26),
        ("e-bar-gone", plan.close_frame + 36),
        ("f-dimming", plan.frames - 12),
        ("g-last-light", plan.frames - 4),
    ];
    for (label, frame) in stages {
        write(
            &format!("90-shutdown-{label}"),
            &reborn_ui::shutdown_frame(&home, frame, closing, plan),
            0,
        )?;
        manifest.push(format!("90-shutdown-{label}"));
    }
    let low = reborn_ui::shutdown_plan(true);
    write(
        "93-shutdown-low-battery",
        &reborn_ui::shutdown_frame(
            &home,
            low.close_frame + 4,
            reborn_ui::closing_label(false, true),
            low,
        ),
        0,
    )?;
    write("94-shutdown-final-black", &reborn_ui::black_frame(), 0)?;
    for (name, turn, title, hint) in [
        ("39-charging-off", 0.42, 0, 0),
        ("39b-charged-off", 1.0, 1, 0),
        ("39c-charging-paused-off", 0.0, 2, 2),
    ] {
        write(name, &reborn_ui::charge::charge_frame(turn, title, hint), 0)?;
        manifest.push(name.into());
    }
    for name in [
        "01-boot-splash",
        "01b-boot-25",
        "01c-boot-60",
        "01d-boot-final-phase",
        "02-boot-handoff",
        "03a-boot-fade-bar-out",
        "03-boot-fade",
        "03c-boot-fade-lift",
        "03b-boot-failed",
        "93-shutdown-low-battery",
        "94-shutdown-final-black",
    ] {
        manifest.push(name.into());
    }
    // Everything the early splash needs to draw the same screens: the phase
    // table, the layout and the rendered wordmark and status lines. Consumed by
    // Y2Linux `tools/graphics/make-splash-mark.py`.
    let mut texts = reborn_ui::BOOT_PHASES
        .iter()
        .map(|p| (p.label, reborn_ui::LABEL_Y))
        .collect::<Vec<_>>();
    for (i, line) in reborn_ui::BOOT_FAILURE_LABELS.iter().enumerate() {
        texts.push((*line, reborn_ui::failure_line_y(i)));
    }
    let mut seen = vec![];
    texts.retain(|t| {
        let fresh = !seen.contains(&(t.0, t.1.to_bits()));
        seen.push((t.0, t.1.to_bits()));
        fresh
    });
    fs::write(
        output.join("boot-layout.json"),
        serde_json::to_vec_pretty(&json!({
            "schema": "org.reborn.boot-layout/v1",
            "width": 480, "height": 360,
            "background": 0x06070Au32,
            "bar": {"x": reborn_ui::BAR_X, "y": reborn_ui::BAR_Y, "w": reborn_ui::BAR_W,
                    "h": reborn_ui::BAR_H, "track": reborn_ui::BAR_TRACK >> 8,
                    "fill": reborn_ui::BAR_FILL >> 8},
            "phases": reborn_ui::BOOT_PHASES.iter().map(|p| json!({
                "token": p.token, "label": p.label, "fill_permille": p.fill_permille,
            })).collect::<Vec<_>>(),
            "failure_tokens": reborn_ui::BOOT_FAILURE_TOKENS,
            "failure_lines": reborn_ui::BOOT_FAILURE_LABELS.iter().enumerate().map(|(i, text)| json!({
                "text": text,
                "y": reborn_ui::failure_line_y(i),
            })).collect::<Vec<_>>(),
            "mark": reborn_ui::boot_mark_frame(),
            "labels": texts.iter().map(|(text, y)| json!({
                "text": text, "y": y, "quads": reborn_ui::boot_label_frame(text, *y),
            })).collect::<Vec<_>>(),
        }))?,
    )?;
    // The charging screen drawn by the rescue charger: base image, text lines
    // and the ring geometry. Consumed by Y2Linux `tools/graphics/make-charge-art.py`.
    fs::write(
        output.join("charge-layout.json"),
        serde_json::to_vec_pretty(&json!({
            "schema": "org.reborn.charge-layout/v1",
            "width": 480, "height": 360,
            "background": reborn_ui::charge::CHARGE_BG,
            "ring": {"cx": reborn_ui::charge::CHARGE_CX, "cy": reborn_ui::charge::CHARGE_CY,
                     "outer": reborn_ui::charge::CHARGE_RING_OUTER, "inner": reborn_ui::charge::CHARGE_RING_INNER,
                     "track": reborn_ui::charge::CHARGE_TRACK, "lit": reborn_ui::charge::CHARGE_LIT},
            "base": reborn_ui::charge::charge_base_frame(),
            "titles": reborn_ui::charge::CHARGE_TITLES.iter().map(|t| json!({
                "text": t, "quads": reborn_ui::charge::charge_label_frame(t, reborn_ui::charge::CHARGE_TITLE_Y)})).collect::<Vec<_>>(),
            "hints": reborn_ui::charge::CHARGE_HINTS.iter().map(|t| json!({
                "text": t, "quads": reborn_ui::charge::charge_label_frame(t, reborn_ui::charge::CHARGE_HINT_Y)})).collect::<Vec<_>>(),
        }))?,
    )?;
    // The runtime glyph page the CJK states drew from (tools/preview).
    {
        let page = reborn_graphics::glyph_page();
        if page.allocated() {
            fs::write(output.join("glyph-page.a8"), page.pixels())?;
        }
    }
    manifest.sort();
    fs::write(
        output.join("manifest.json"),
        serde_json::to_vec_pretty(&manifest)?,
    )?;
    println!(
        "Rendered {} production UI states at 480×360. Fixture data only.",
        manifest.len()
    );
    Ok(())
}
