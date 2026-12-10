//! Plex, Jellyfin, Immich, Web Setup and video cast fixtures of the preview renderer: each
//! service's account page, root, lists, item and cast pages in every state they have (loading,
//! error, offline, empty), the Info screen, the Web Setup QR page, the cast video player and its
//! options, Home's cast card, and the Plex Home users. Invented titles and people only.
use super::Setup;
use reborn_core::media_info::MediaDetails;
use reborn_core::video_cast::{
    CastTarget, CastTargetKind, ImmichAlbum, ImmichAsset, JellyfinRead, MediaItem, MediaKind,
    PlexHomeUser, PlexRead, PlexRecent, RecentList, PLEX_SERVERS_ROW,
};
use reborn_core::video_player::{Chapter, VideoDetails, VideoService, VideoStream};
use reborn_core::{AppModel, ConfirmAction, Modal, Screen, VideoView};
use reborn_ui::immich::SlideshowState;
use reborn_ui::navidrome_browse::Load;
use reborn_ui::views_video_cast::{picture_address, poster_address, POSTER_PREFIX};
use reborn_ui::{Ui, WebSetupView};

const SEP: char = '\u{1f}';
const OFFLINE: &str = "Connect to Wi-Fi first";
const TIMEOUT: &str = "The server did not answer in time.";

type At = fn(Screen, &str) -> AppModel;
type Case = (&'static str, AppModel, Setup);

fn case(name: &'static str, m: AppModel, setup: impl Fn(&mut Ui, &mut AppModel) + 'static) -> Case {
    (name, m, Box::new(setup))
}

/// Put the focus on the row of the page on screen whose key is `key`.
fn focus_on(ui: &Ui, m: &mut AppModel, key: &str) {
    let rows = reborn_ui::pages::page(ui, m, &[]).rows;
    m.navigation.focus = rows.iter().position(|r| r.key == key).unwrap_or(0);
}

/// `a/b`: "title" parts of a list's filter.
fn titled(key: &str, title: &str) -> String {
    format!("{key}{SEP}{title}")
}

const TICKS_PER_MINUTE: u64 = 600_000_000;

fn media(id: &str, title: &str, subtitle: &str, kind: MediaKind) -> MediaItem {
    MediaItem {
        id: id.into(),
        title: title.into(),
        subtitle: subtitle.into(),
        kind: Some(kind),
        ..MediaItem::default()
    }
}

/// `media` with a runtime and a resume point, both in minutes.
fn timed(mut item: MediaItem, minutes: u64, resume: u64) -> MediaItem {
    item.duration_ticks = minutes * TICKS_PER_MINUTE;
    item.resume_ticks = resume * TICKS_PER_MINUTE;
    item
}

fn libraries() -> Vec<MediaItem> {
    vec![
        media("1", "Movies", "412 items", MediaKind::Library),
        media("2", "TV Shows", "96 items", MediaKind::Library),
        media("3", "Music", "1,208 items", MediaKind::Library),
    ]
}

fn movies() -> Vec<MediaItem> {
    let years = [
        ("m1", "The Lantern Keeper", "2019", 112, 48),
        ("m2", "Salt Flats", "2021", 98, 0),
        ("m3", "Midnight Orchard", "2017", 131, 0),
        ("m4", "Harbor Lights", "2023", 104, 0),
        ("m5", "A Quiet Engine", "2015", 89, 0),
        ("m6", "Paper Kites", "2020", 117, 0),
        ("m7", "The Last Ferry", "2022", 95, 0),
        ("m8", "Winter Orchard", "2018", 126, 0),
        ("m9", "Glass Harbour", "2016", 108, 0),
    ];
    years
        .iter()
        .map(|&(id, title, year, minutes, resume)| {
            timed(media(id, title, year, MediaKind::Movie), minutes, resume)
        })
        .collect()
}

fn shows() -> Vec<MediaItem> {
    vec![
        media("sh1", "Northfall", "3 seasons", MediaKind::Series),
        media("sh2", "The Long Meridian", "1 season", MediaKind::Series),
        media("sh3", "Copper Street", "5 seasons", MediaKind::Series),
        media("sh4", "Understory", "2 seasons", MediaKind::Series),
    ]
}

fn seasons(series: &str) -> Vec<MediaItem> {
    ["Season 1", "Season 2", "Season 3"]
        .iter()
        .enumerate()
        .map(|(i, title)| {
            let mut season = media(
                &format!("se{}", i + 1),
                title,
                "8 episodes",
                MediaKind::Season,
            );
            season.series_id = Some(series.into());
            season
        })
        .collect()
}

fn episodes() -> Vec<MediaItem> {
    let titles = [
        "Cold Open",
        "The Weighing Sky",
        "Salt and Cedar",
        "Low Tide",
        "Understory",
        "A Slow Light",
    ];
    titles
        .iter()
        .enumerate()
        .map(|(i, title)| {
            let resume = if i == 1 { 17 } else { 0 };
            let item = media(
                &format!("e{}", i + 1),
                title,
                &format!("S1 \u{b7} E{}", i + 1),
                MediaKind::Episode,
            );
            timed(item, 46, resume)
        })
        .collect()
}

fn continue_watching() -> Vec<MediaItem> {
    let movie = timed(movies().remove(0), 112, 48);
    let mut episode = timed(episodes().remove(1), 46, 17);
    episode.subtitle = "Northfall \u{b7} S1 \u{b7} E2".into();
    let orchard = timed(movies().remove(2), 131, 90);
    vec![movie, episode, orchard]
}

fn recent_episodes() -> Vec<MediaItem> {
    ["Copper Street", "Northfall", "Understory"]
        .iter()
        .zip(["r1", "r2", "r3"])
        .map(|(show, id)| {
            let mut e = timed(
                media(
                    id,
                    "Cold Open",
                    &format!("{show} \u{b7} S1 \u{b7} E1"),
                    MediaKind::Episode,
                ),
                46,
                0,
            );
            e.title = format!("{show}: Cold Open");
            e
        })
        .collect()
}

fn targets() -> Vec<CastTarget> {
    let target = |id: &str, name: &str, client: &str, kind| CastTarget {
        id: id.into(),
        name: name.into(),
        client: client.into(),
        kind,
        supports_volume: true,
    };
    vec![
        target(
            "t1",
            "Living Room TV",
            "Plex for LG",
            CastTargetKind::PlexClient,
        ),
        target(
            "cc:bedroom",
            "Bedroom Chromecast",
            "Chromecast",
            CastTargetKind::Chromecast,
        ),
        target(
            "ap:office",
            "Office Apple TV",
            "AirPlay",
            CastTargetKind::AirPlay,
        ),
    ]
}

fn users() -> Vec<PlexHomeUser> {
    let user = |uuid: &str, title: &str, admin, protected, thumb: &str| PlexHomeUser {
        uuid: uuid.into(),
        title: title.into(),
        admin,
        protected,
        thumb: thumb.into(),
    };
    vec![
        user(
            "u1",
            "Sam",
            true,
            false,
            "https://plex.example.com/avatar/sam.png",
        ),
        user(
            "u2",
            "Mimi",
            false,
            true,
            "https://plex.example.com/avatar/mimi.png",
        ),
        user("u3", "Movie Night", false, false, ""),
        user("u4", "Guests", false, false, ""),
    ]
}

fn details(id: &str, kind: MediaKind) -> MediaDetails {
    let base = MediaDetails {
        id: id.into(),
        kind: Some(kind),
        title: "The Lantern Keeper".into(),
        year: Some(2019),
        content_rating: "PG-13".into(),
        runtime_ms: 112 * 60_000,
        badges: vec!["4K".into(), "HDR10".into(), "5.1".into()],
        ratings: vec!["IMDb 7.8".into(), "RT 93%".into()],
        genres: vec!["Drama".into(), "Mystery".into()],
        overview: "A retired lighthouse keeper returns to the island he left thirty years ago \
                   and finds the lamp lit. Someone has been tending it, and the logbook \
                   records every ship that passed through the fog since he went away."
            .into(),
        directors: vec!["Ines Calder".into()],
        studio: "Harbour Lane Pictures".into(),
        cast: vec![
            "Marlowe Finch".into(),
            "Ada Verdant".into(),
            "Tomas Kell".into(),
            "Ren Alder".into(),
        ],
        ..MediaDetails::default()
    };
    match kind {
        MediaKind::Series => MediaDetails {
            title: "Northfall".into(),
            runtime_ms: 0,
            seasons: Some(3),
            episodes: Some(24),
            badges: vec!["1080p".into()],
            ..base
        },
        MediaKind::Episode => MediaDetails {
            title: "The Weighing Sky".into(),
            runtime_ms: 46 * 60_000,
            show: "Northfall".into(),
            season_number: Some(1),
            episode_number: Some(2),
            air_date: "2022-10-09".into(),
            badges: vec!["1080p".into()],
            ..base
        },
        _ => base,
    }
}

/// Every poster, avatar and photo the fixtures show: the preview paints each from its address.
pub fn cover_keys() -> Vec<u64> {
    let ids = (1..=9).map(|n| format!("m{n}")).chain(
        [
            "sh1", "sh2", "sh3", "sh4", "se1", "se2", "se3", "e1", "e2", "e3", "e4", "e5", "e6",
            "r1", "r2", "r3", "1", "2", "3",
        ]
        .map(String::from),
    );
    let mut keys = Vec::new();
    for id in ids {
        for kind in ["plexs", "plexw", "jfs", "jfw"] {
            keys.push(reborn_core::logo_key(&format!(
                "{POSTER_PREFIX}{kind}:{id}"
            )));
        }
        keys.push(poster_address(VideoService::Plex, &id).0);
        keys.push(poster_address(VideoService::Jellyfin, &id).0);
    }
    keys.extend(
        users()
            .iter()
            .filter(|u| !u.thumb.is_empty())
            .map(|u| picture_address(&u.thumb).0),
    );
    keys.extend((1..=12).map(|n| reborn_ui::immich::cover_address(&format!("a{n}")).0));
    keys
}

// ---------------------------------------------------------------------------- Plex

fn plex_on(ui: &mut Ui) {
    ui.plex.signed_in = true;
    ui.plex.server_name = "Harbour Media".into();
    ui.plex.user_title = "Sam".into();
    ui.plex.user_uuid = "u1".into();
    ui.plex.reach = "Local".into();
    ui.plex.target = targets().first().cloned();
    ui.plex.apply_clients(Ok(targets()));
}

fn plex_loaded(ui: &mut Ui) {
    plex_on(ui);
    let p = &mut ui.plex;
    p.apply_list(&PlexRead::Libraries, Ok(libraries()));
    p.apply_list(&PlexRead::ContinueWatching, Ok(continue_watching()));
    p.apply_list(&PlexRead::Library("1".into()), Ok(movies()));
    p.apply_list(&PlexRead::Library("2".into()), Ok(shows()));
    p.apply_list(&PlexRead::Children("sh1".into()), Ok(seasons("sh1")));
    p.apply_list(&PlexRead::Children("se1".into()), Ok(episodes()));
    p.apply_list(
        &PlexRead::Recent(PlexRecent::TvAdded),
        Ok(recent_episodes()),
    );
    p.apply_list(&PlexRead::Recent(PlexRecent::MoviesAdded), Ok(movies()));
    p.apply_list(
        &PlexRead::Search("harbor".into()),
        Ok(vec![
            movies().remove(3),
            movies().remove(8),
            shows().remove(2),
        ]),
    );
    let servers = [
        ("srv1", "Garage Server", "Shared by Alex"),
        ("srv2", "Cabin NAS", "Owned by you"),
    ];
    let servers = servers
        .iter()
        .map(|(id, name, by)| media(id, name, by, MediaKind::Other))
        .collect();
    p.apply_list(&PlexRead::Servers, Ok(servers));
    p.apply_list(&PlexRead::ServerLibraries("srv1".into()), Ok(libraries()));
    p.apply_users(Ok(users()));
    p.apply_item("m1", Ok(timed(movies().remove(0), 112, 48)));
    p.apply_item("m2", Ok(timed(movies().remove(1), 98, 0)));
}

fn casting(ui: &mut Ui, service: VideoService) {
    let remote = match service {
        VideoService::Plex => &mut ui.plex.remote,
        VideoService::Jellyfin => &mut ui.jf.remote,
    };
    remote.active = true;
    remote.target_name = "Living Room TV".into();
    remote.target_id = "t1".into();
    remote.title = "The Lantern Keeper".into();
    remote.subtitle = "2019".into();
    remote.position_ticks = 48 * TICKS_PER_MINUTE;
    remote.duration_ticks = 112 * TICKS_PER_MINUTE;
    remote.volume = 45;
}

fn plex_list(at: At, name: &'static str, key: &str, title: &str, view: VideoView) -> Case {
    case(
        name,
        at(Screen::PlexList, &titled(key, title)),
        move |ui, m| {
            plex_loaded(ui);
            m.settings.set_plex_view(view);
            m.navigation.focus = 1;
        },
    )
}

fn plex_state(at: At, name: &'static str, screen: Screen, filter: &str, f: fn(&mut Ui)) -> Case {
    case(name, at(screen, filter), move |ui, _| {
        plex_on(ui);
        f(ui);
    })
}

fn plex_cases(at: At) -> Vec<Case> {
    let list = VideoView::List;
    let mut cases = vec![
        case("100a-plex-root", at(Screen::PlexRoot, ""), |ui, _| {
            plex_loaded(ui)
        }),
        case(
            "100b-plex-root-casting",
            at(Screen::PlexRoot, ""),
            |ui, m| {
                plex_loaded(ui);
                casting(ui, VideoService::Plex);
                focus_on(ui, m, "px_remote");
            },
        ),
        case(
            "100c-plex-root-unreachable",
            at(Screen::PlexRoot, ""),
            |ui, _| {
                plex_loaded(ui);
                ui.plex.reach = "Unreachable".into();
                ui.plex.target = None;
            },
        ),
        case(
            "100d-plex-root-signed-out",
            at(Screen::PlexRoot, ""),
            |_, _| {},
        ),
        plex_list(
            at,
            "100e-plex-continue",
            "continue",
            "Continue Watching",
            list,
        ),
        plex_list(at, "100f-plex-libraries", "libraries", "Libraries", list),
        plex_list(at, "100g-plex-movies", "lib:1", "Movies", list),
        plex_list(
            at,
            "100h-plex-movies-cover",
            "lib:1",
            "Movies",
            VideoView::Cover,
        ),
        plex_list(
            at,
            "100i-plex-movies-grid",
            "lib:1",
            "Movies",
            VideoView::GridMedium,
        ),
        plex_list(
            at,
            "100j-plex-shows-grid",
            "lib:2",
            "TV Shows",
            VideoView::GridSmall,
        ),
        plex_list(at, "100k-plex-seasons", "children:sh1", "Northfall", list),
        plex_list(
            at,
            "100l-plex-season-episodes",
            "children:se1",
            "Season 1",
            list,
        ),
        plex_list(
            at,
            "100m-plex-season-episodes-cover",
            "children:se1",
            "Season 1",
            VideoView::Cover,
        ),
        plex_list(
            at,
            "100n-plex-recent-tv",
            "recent_tv_added",
            "Recently Added TV Shows",
            list,
        ),
        plex_list(at, "100o-plex-servers", PLEX_SERVERS_ROW, "Servers", list),
        plex_list(
            at,
            "100p-plex-server-libraries",
            "srvlibs:srv1",
            "Garage Server",
            list,
        ),
        plex_list(at, "100q-plex-customize", "customize", "Customize", list),
        plex_list(at, "100r-plex-users", "users", "Switch User", list),
        case(
            "100s-plex-users-loading",
            at(Screen::PlexList, &titled("users", "Switch User")),
            |ui, _| {
                plex_on(ui);
                ui.plex.users = Some(Load::Loading);
            },
        ),
        case(
            "100t-plex-users-error",
            at(Screen::PlexList, &titled("users", "Switch User")),
            |ui, _| {
                plex_on(ui);
                ui.plex.users = Some(Load::Failed("plex.tv did not answer.".into()));
            },
        ),
        plex_state(
            at,
            "100u-plex-loading",
            Screen::PlexList,
            &titled("lib:1", "Movies"),
            |ui| {
                ui.plex.entries.insert("lib:1".into(), Load::Loading);
            },
        ),
        plex_state(
            at,
            "100v-plex-error",
            Screen::PlexList,
            &titled("lib:1", "Movies"),
            |ui| {
                ui.plex
                    .entries
                    .insert("lib:1".into(), Load::Failed(TIMEOUT.into()));
            },
        ),
        plex_state(
            at,
            "100zo-plex-session-ended",
            Screen::PlexList,
            &titled("lib:1", "Movies"),
            |ui| {
                ui.plex
                    .entries
                    .insert("lib:1".into(), Load::Failed("Sign in to Plex first".into()));
            },
        ),
        plex_state(
            at,
            "100w-plex-offline",
            Screen::PlexList,
            &titled("lib:1", "Movies"),
            |ui| {
                ui.plex
                    .entries
                    .insert("lib:1".into(), Load::Failed(OFFLINE.into()));
            },
        ),
        plex_state(
            at,
            "100x-plex-empty",
            Screen::PlexList,
            &titled("lib:1", "Movies"),
            |ui| {
                ui.plex
                    .entries
                    .insert("lib:1".into(), Load::Ready(Vec::new()));
            },
        ),
        case(
            "100y-plex-item-resume",
            at(Screen::PlexItem, &titled("m1", "The Lantern Keeper")),
            |ui, _| plex_loaded(ui),
        ),
        case(
            "100z-plex-item",
            at(Screen::PlexItem, &titled("m2", "Salt Flats")),
            |ui, _| plex_loaded(ui),
        ),
        plex_state(
            at,
            "100za-plex-item-loading",
            Screen::PlexItem,
            &titled("m1", "The Lantern Keeper"),
            |ui| {
                ui.plex.items.insert("m1".into(), Load::Loading);
            },
        ),
        plex_state(
            at,
            "100zb-plex-item-error",
            Screen::PlexItem,
            &titled("m1", "The Lantern Keeper"),
            |ui| {
                ui.plex
                    .items
                    .insert("m1".into(), Load::Failed(TIMEOUT.into()));
            },
        ),
        case(
            "100zc-plex-targets",
            at(Screen::PlexTargets, ""),
            |ui, _| plex_loaded(ui),
        ),
        plex_state(
            at,
            "100zd-plex-targets-empty",
            Screen::PlexTargets,
            "",
            |ui| {
                ui.plex.apply_clients(Ok(Vec::new()));
                ui.plex.targets = Load::Ready(Vec::new());
            },
        ),
        plex_state(
            at,
            "100ze-plex-targets-searching",
            Screen::PlexTargets,
            "",
            |ui| {
                ui.plex.targets = Load::Loading;
            },
        ),
        plex_state(
            at,
            "100zf-plex-targets-error",
            Screen::PlexTargets,
            "",
            |ui| {
                ui.plex.targets = Load::Failed(OFFLINE.into());
            },
        ),
        case("100zg-plex-remote", at(Screen::PlexRemote, ""), |ui, _| {
            plex_loaded(ui);
            casting(ui, VideoService::Plex);
        }),
        case(
            "100zh-plex-remote-paused",
            at(Screen::PlexRemote, ""),
            |ui, _| {
                plex_loaded(ui);
                casting(ui, VideoService::Plex);
                ui.plex.remote.paused = true;
                ui.plex.scrub_mode = true;
            },
        ),
        case(
            "100zi-plex-search-results",
            at(Screen::Search, "harbor"),
            |ui, m| {
                plex_loaded(ui);
                ui.wifi.status = reborn_ui::WifiStatus::Connected("Home Wi-Fi".into());
                let rows = reborn_ui::pages::page(ui, m, &[]).rows;
                m.navigation.focus = rows
                    .iter()
                    .position(|r| r.key == "plex_account")
                    .unwrap_or(0);
            },
        ),
    ];
    cases.extend(details_cases(
        at,
        [
            "100zj-plex-details-movie",
            "100zk-plex-details-show",
            "100zl-plex-details-episode",
            "100zm-plex-details-loading",
            "100zn-plex-details-error",
        ],
        "px",
    ));
    cases
}

/// The Info screen of a Plex (`px`) or Jellyfin (`jf`) movie, show and episode, and while it
/// loads or fails.
fn details_cases(at: At, names: [&'static str; 5], svc: &'static str) -> Vec<Case> {
    let jf = svc == "jf";
    let service = if jf {
        VideoService::Jellyfin
    } else {
        VideoService::Plex
    };
    // Each state: the filter's kind and id, the details' kind, and how the details stand.
    let states = [
        ("v:m1", "m1", MediaKind::Movie, "The Lantern Keeper", 0),
        ("s:sh1", "sh1", MediaKind::Series, "Northfall", 0),
        ("v:e2", "e2", MediaKind::Episode, "The Weighing Sky", 0),
        ("v:m1", "m1", MediaKind::Movie, "The Lantern Keeper", 1),
        ("v:m1", "m1", MediaKind::Movie, "The Lantern Keeper", 2),
    ];
    names
        .into_iter()
        .zip(states)
        .map(|(name, (key, id, kind, title, how))| {
            let filter = titled(&format!("{svc}:{key}"), title);
            case(name, at(Screen::MediaInfo, &filter), move |ui, _| {
                if jf {
                    jellyfin_loaded(ui);
                } else {
                    plex_loaded(ui);
                }
                let load = match how {
                    1 => Load::Loading,
                    2 => Load::Failed(TIMEOUT.into()),
                    _ => Load::Ready(details(id, kind)),
                };
                let cache = reborn_ui::media_info::cache_key(service, id);
                ui.media_info.details.insert(cache, load);
            })
        })
        .collect()
}

// ------------------------------------------------------------------------ Jellyfin

fn jellyfin_on(ui: &mut Ui) {
    ui.jf.signed_in = true;
    let sessions = vec![
        CastTarget {
            kind: CastTargetKind::JellyfinSession,
            ..targets().remove(0)
        },
        CastTarget {
            id: "s2".into(),
            name: "Kitchen Tablet".into(),
            client: "Jellyfin Web".into(),
            kind: CastTargetKind::JellyfinSession,
            supports_volume: true,
        },
    ];
    ui.jf.target = sessions.first().cloned();
    ui.jf.apply_sessions(Ok(sessions), None);
}

fn jellyfin_loaded(ui: &mut Ui) {
    jellyfin_on(ui);
    let j = &mut ui.jf;
    j.apply_list(&JellyfinRead::Libraries, Ok(libraries()));
    j.apply_list(&JellyfinRead::ContinueWatching, Ok(continue_watching()));
    j.apply_list(&JellyfinRead::Library("1".into()), Ok(movies()));
    j.apply_list(&JellyfinRead::Library("2".into()), Ok(shows()));
    j.apply_list(&JellyfinRead::Series("sh1".into()), Ok(seasons("sh1")));
    let season = JellyfinRead::Season {
        series_id: "sh1".into(),
        season_id: "se1".into(),
    };
    j.apply_list(&season, Ok(episodes()));
    j.apply_list(&JellyfinRead::Recent(RecentList::MoviesAdded), Ok(movies()));
    j.apply_list(
        &JellyfinRead::Recent(RecentList::TvAdded),
        Ok(recent_episodes()),
    );
    j.apply_list(
        &JellyfinRead::Search("harbor".into()),
        Ok(vec![
            movies().remove(3),
            movies().remove(8),
            shows().remove(2),
        ]),
    );
    j.apply_item("m1", Ok(timed(movies().remove(0), 112, 48)));
    j.apply_item("m2", Ok(timed(movies().remove(1), 98, 0)));
}

fn jf_list(at: At, name: &'static str, key: &str, title: &str, view: VideoView) -> Case {
    case(
        name,
        at(Screen::JellyfinList, &titled(key, title)),
        move |ui, m| {
            jellyfin_loaded(ui);
            m.settings.set_jellyfin_view(view);
            m.navigation.focus = 1;
        },
    )
}

fn jf_state(at: At, name: &'static str, screen: Screen, filter: &str, f: fn(&mut Ui)) -> Case {
    case(name, at(screen, filter), move |ui, _| {
        jellyfin_on(ui);
        f(ui);
    })
}

fn jellyfin_cases(at: At) -> Vec<Case> {
    let list = VideoView::List;
    let mut cases = vec![
        case(
            "101a-jellyfin-root",
            at(Screen::JellyfinRoot, ""),
            |ui, _| jellyfin_loaded(ui),
        ),
        case(
            "101b-jellyfin-root-casting",
            at(Screen::JellyfinRoot, ""),
            |ui, m| {
                jellyfin_loaded(ui);
                casting(ui, VideoService::Jellyfin);
                focus_on(ui, m, "jf_remote");
            },
        ),
        case(
            "101c-jellyfin-root-signed-out",
            at(Screen::JellyfinRoot, ""),
            |_, _| {},
        ),
        jf_list(
            at,
            "101d-jellyfin-continue",
            "continue",
            "Continue Watching",
            list,
        ),
        jf_list(
            at,
            "101e-jellyfin-libraries",
            "libraries",
            "Libraries",
            list,
        ),
        jf_list(at, "101f-jellyfin-movies", "lib:1", "Movies", list),
        jf_list(
            at,
            "101g-jellyfin-movies-cover",
            "lib:1",
            "Movies",
            VideoView::Cover,
        ),
        jf_list(
            at,
            "101h-jellyfin-movies-grid",
            "lib:1",
            "Movies",
            VideoView::GridMedium,
        ),
        jf_list(at, "101i-jellyfin-seasons", "series:sh1", "Northfall", list),
        jf_list(
            at,
            "101j-jellyfin-season-episodes",
            "season:sh1:se1",
            "Season 1",
            list,
        ),
        jf_list(
            at,
            "101k-jellyfin-recent-movies",
            "recent_movies_added",
            "Recently Added Movies",
            list,
        ),
        jf_list(
            at,
            "101l-jellyfin-customize",
            "customize",
            "Customize",
            list,
        ),
        jf_state(
            at,
            "101m-jellyfin-loading",
            Screen::JellyfinList,
            &titled("lib:1", "Movies"),
            |ui| {
                ui.jf.entries.insert("lib:1".into(), Load::Loading);
            },
        ),
        jf_state(
            at,
            "101zc-jellyfin-session-ended",
            Screen::JellyfinList,
            &titled("lib:1", "Movies"),
            |ui| {
                ui.jf.entries.insert(
                    "lib:1".into(),
                    Load::Failed("Sign in to Jellyfin first".into()),
                );
            },
        ),
        jf_state(
            at,
            "101n-jellyfin-error",
            Screen::JellyfinList,
            &titled("lib:1", "Movies"),
            |ui| {
                ui.jf
                    .entries
                    .insert("lib:1".into(), Load::Failed(TIMEOUT.into()));
            },
        ),
        jf_state(
            at,
            "101o-jellyfin-offline",
            Screen::JellyfinList,
            &titled("lib:1", "Movies"),
            |ui| {
                ui.jf
                    .entries
                    .insert("lib:1".into(), Load::Failed(OFFLINE.into()));
            },
        ),
        case(
            "101p-jellyfin-item-resume",
            at(Screen::JellyfinItem, &titled("m1", "The Lantern Keeper")),
            |ui, _| jellyfin_loaded(ui),
        ),
        case(
            "101q-jellyfin-item",
            at(Screen::JellyfinItem, &titled("m2", "Salt Flats")),
            |ui, _| jellyfin_loaded(ui),
        ),
        jf_state(
            at,
            "101r-jellyfin-item-loading",
            Screen::JellyfinItem,
            &titled("m1", "The Lantern Keeper"),
            |ui| {
                ui.jf.items.insert("m1".into(), Load::Loading);
            },
        ),
        case(
            "101s-jellyfin-targets",
            at(Screen::JellyfinTargets, ""),
            |ui, _| jellyfin_loaded(ui),
        ),
        jf_state(
            at,
            "101t-jellyfin-targets-empty",
            Screen::JellyfinTargets,
            "",
            |ui| {
                ui.jf.targets = Load::Ready(Vec::new());
            },
        ),
        jf_state(
            at,
            "101u-jellyfin-targets-searching",
            Screen::JellyfinTargets,
            "",
            |ui| {
                ui.jf.targets = Load::Loading;
            },
        ),
        case(
            "101v-jellyfin-remote",
            at(Screen::JellyfinRemote, ""),
            |ui, _| {
                jellyfin_loaded(ui);
                casting(ui, VideoService::Jellyfin);
            },
        ),
        case(
            "101w-jellyfin-search-results",
            at(Screen::Search, "harbor"),
            |ui, m| {
                jellyfin_loaded(ui);
                ui.wifi.status = reborn_ui::WifiStatus::Connected("Home Wi-Fi".into());
                let rows = reborn_ui::pages::page(ui, m, &[]).rows;
                m.navigation.focus = rows
                    .iter()
                    .position(|r| r.key == "plex_account")
                    .unwrap_or(0);
            },
        ),
    ];
    cases.extend(details_cases(
        at,
        [
            "101x-jellyfin-details-movie",
            "101y-jellyfin-details-show",
            "101z-jellyfin-details-episode",
            "101za-jellyfin-details-loading",
            "101zb-jellyfin-details-error",
        ],
        "jf",
    ));
    cases
}

// -------------------------------------------------------------------------- Immich

fn photos() -> Vec<ImmichAsset> {
    let names = [
        "Harbour at dawn",
        "Fern wall",
        "Market stalls",
        "Salt marsh",
        "Bike on the quay",
        "Kitchen light",
        "Lantern",
        "Cedar path",
        "Ferry crossing",
        "Low tide",
        "Orchard in frost",
        "Paper kites",
    ];
    names
        .iter()
        .enumerate()
        .map(|(i, title)| ImmichAsset {
            id: format!("a{}", i + 1),
            title: (*title).into(),
            date: format!("2026-{:02}-{:02}", 3 + i / 4, 5 + i * 2),
            is_favorite: i % 4 == 0,
            is_video: false,
        })
        .collect()
}

fn immich_on(ui: &mut Ui) {
    ui.immich.signed_in = true;
    ui.immich.target = targets().get(1).cloned();
    ui.immich.apply_targets(Ok(targets()));
    ui.immich.apply_albums(Ok(vec![
        album("al1", "Harbour Summer", 142, "a1"),
        album("al2", "Garden", 58, "a2"),
        album("al3", "Family Dinners", 23, "a3"),
    ]));
    ui.immich.apply_assets("recent", Ok(photos()));
    ui.immich.apply_assets(
        "favorites",
        Ok(photos().into_iter().filter(|a| a.is_favorite).collect()),
    );
    ui.immich
        .apply_assets("album:al1", Ok(photos().into_iter().take(8).collect()));
}

fn album(id: &str, name: &str, count: u32, thumb: &str) -> ImmichAlbum {
    ImmichAlbum {
        id: id.into(),
        name: name.into(),
        count,
        thumb_id: Some(thumb.into()),
    }
}

fn slideshow(ui: &mut Ui, paused: bool) {
    ui.immich.slideshow = SlideshowState {
        active: true,
        paused,
        assets: photos(),
        index: 3,
        target_name: "Bedroom Chromecast".into(),
        target_id: "cc:bedroom".into(),
        interval_secs: 10,
        ..Default::default()
    };
}

fn immich_cases(at: At) -> Vec<Case> {
    let list = |name, key: &str, title: &str, focus| {
        case(
            name,
            at(Screen::ImmichList, &titled(key, title)),
            move |ui, m| {
                immich_on(ui);
                m.navigation.focus = focus;
            },
        )
    };
    let state = |name, key: &str, f: fn(&mut Ui)| {
        case(
            name,
            at(Screen::ImmichList, &titled(key, "Immich")),
            move |ui, _| {
                immich_on(ui);
                f(ui);
            },
        )
    };
    vec![
        case("102a-immich-root", at(Screen::ImmichRoot, ""), |ui, _| {
            immich_on(ui)
        }),
        case(
            "102b-immich-root-slideshow",
            at(Screen::ImmichRoot, ""),
            |ui, m| {
                immich_on(ui);
                m.settings.immich_charging_screensaver = true;
                m.settings.immich_screensaver_album =
                    Some(reborn_core::video_cast::ImmichScreensaverAlbum {
                        id: "al1".into(),
                        name: "Harbour Summer".into(),
                    });
                slideshow(ui, false);
                m.navigation.focus = 6;
            },
        ),
        case(
            "102c-immich-root-signed-out",
            at(Screen::ImmichRoot, ""),
            |_, _| {},
        ),
        list("102d-immich-recent-photos", "recent", "Recent Photos", 5),
        list("102e-immich-favorites", "favorites", "Favorites", 1),
        list("102f-immich-albums", "albums", "Albums", 0),
        list("102g-immich-album", "album:al1", "Harbour Summer", 1),
        state("102h-immich-albums-loading", "albums", |ui| {
            ui.immich.albums = Load::Loading
        }),
        state("102i-immich-albums-error", "albums", |ui| {
            ui.immich.albums = Load::Failed(TIMEOUT.into());
        }),
        state("102r-immich-session-ended", "albums", |ui| {
            ui.immich.albums = Load::Failed("Sign in to Immich first".into());
        }),
        state("102j-immich-albums-empty", "albums", |ui| {
            ui.immich.albums = Load::Ready(Vec::new());
        }),
        state("102k-immich-photos-loading", "recent", |ui| {
            ui.immich.lists.insert("recent".into(), Load::Loading);
        }),
        state("102l-immich-photos-offline", "recent", |ui| {
            ui.immich
                .lists
                .insert("recent".into(), Load::Failed(OFFLINE.into()));
        }),
        case(
            "102m-immich-viewer",
            at(Screen::ImmichViewer, ""),
            |ui, _| {
                immich_on(ui);
                slideshow(ui, false);
            },
        ),
        case(
            "102n-immich-viewer-paused",
            at(Screen::ImmichViewer, ""),
            |ui, m| {
                immich_on(ui);
                slideshow(ui, true);
                m.navigation.focus = 1;
            },
        ),
        case(
            "102o-immich-targets",
            at(Screen::ImmichTargets, ""),
            |ui, _| immich_on(ui),
        ),
        case(
            "102p-immich-targets-empty",
            at(Screen::ImmichTargets, ""),
            |ui, _| {
                immich_on(ui);
                ui.immich.targets = Load::Ready(Vec::new());
            },
        ),
        case(
            "102q-immich-targets-searching",
            at(Screen::ImmichTargets, ""),
            |ui, _| {
                immich_on(ui);
                ui.immich.targets = Load::Loading;
            },
        ),
    ]
}

// ------------------------------------------------------ Web Setup and the accounts

fn web_setup(ui: &mut Ui, saved: u32) {
    ui.web_setup = WebSetupView {
        address: "https://192.168.1.50:8443".into(),
        code: "483920".into(),
        saved,
        error: None,
    };
}

fn setup_cases(at: At) -> Vec<Case> {
    let account = |name, screen, f: fn(&mut Ui)| case(name, at(screen, ""), move |ui, _| f(ui));
    vec![
        case("103a-web-setup", at(Screen::WebSetup, ""), |ui, _| {
            web_setup(ui, 0)
        }),
        case("103b-web-setup-saved", at(Screen::WebSetup, ""), |ui, _| {
            web_setup(ui, 2)
        }),
        case(
            "103c-web-setup-stopped",
            at(Screen::WebSetup, ""),
            |_, _| {},
        ),
        case("103d-web-setup-error", at(Screen::WebSetup, ""), |ui, _| {
            ui.web_setup.error = Some("Couldn't start: Wi-Fi is off.".into());
        }),
        account("105a-plex-account-signed-out", Screen::PlexAccount, |_| {}),
        account("105b-plex-account", Screen::PlexAccount, |ui| {
            ui.plex.signed_in = true;
            ui.plex.server_name = "Garage Server".into();
        }),
        case(
            "105h-plex-sign-out-confirm",
            at(Screen::PlexAccount, ""),
            |ui, m| {
                ui.plex.signed_in = true;
                m.navigation.modal = Some(Modal::Confirm(ConfirmAction::PlexSignOut));
            },
        ),
        account(
            "105c-jellyfin-account-signed-out",
            Screen::JellyfinAccount,
            |_| {},
        ),
        account("105d-jellyfin-account", Screen::JellyfinAccount, |ui| {
            ui.jf.signed_in = true
        }),
        account(
            "105e-immich-account-signed-out",
            Screen::ImmichAccount,
            |_| {},
        ),
        account("105f-immich-account", Screen::ImmichAccount, |ui| {
            ui.immich.signed_in = true
        }),
        case(
            "105g-settings-library-services",
            at(Screen::SettingsLibrary, ""),
            |ui, m| {
                ui.plex.signed_in = true;
                ui.jf.signed_in = true;
                let rows = reborn_ui::pages::page(ui, m, &[]).rows;
                m.navigation.focus = rows
                    .iter()
                    .position(|r| r.key == "plex_account")
                    .unwrap_or(0);
            },
        ),
    ]
}

// ------------------------------------------------------------------ video cast player

fn video_details() -> VideoDetails {
    let stream = |id: &str, label: &str, selected| VideoStream {
        id: id.into(),
        label: label.into(),
        selected,
    };
    let chapter = |title: &str, minutes: u64| Chapter {
        title: title.into(),
        start_ms: minutes * 60_000,
    };
    VideoDetails {
        item_id: "e2".into(),
        title: "The Weighing Sky".into(),
        subtitle: "Northfall \u{b7} S1 \u{b7} E2".into(),
        duration_ms: 46 * 60_000,
        part_id: "p1".into(),
        audio: vec![
            stream("a1", "English \u{b7} Dolby Digital 5.1", true),
            stream("a2", "Spanish \u{b7} Stereo", false),
            stream("a3", "English Commentary \u{b7} Stereo", false),
        ],
        subtitles: vec![
            stream("s1", "English", false),
            stream("s2", "English SDH", false),
            stream("s3", "Spanish", false),
        ],
        chapters: vec![
            chapter("Opening", 0),
            chapter("The Signal", 6),
            chapter("Crossing", 17),
            chapter("The Lamp Room", 31),
        ],
        previous: Some("e1".into()),
        next: Some("e3".into()),
    }
}

fn cast_player(ui: &mut Ui, service: VideoService, paused: bool) {
    let v = &mut ui.cast_video;
    v.active = true;
    v.seq = 5;
    v.service = service;
    v.target_id = "cc:bedroom".into();
    v.target_name = "Bedroom Chromecast".into();
    v.item_id = "e2".into();
    v.title = "The Weighing Sky".into();
    v.subtitle = "Northfall \u{b7} S1 \u{b7} E2".into();
    v.position_ms = 19 * 60_000 + 20_000;
    v.duration_ms = 46 * 60_000;
    v.paused = paused;
    v.volume = 40;
    v.supports_speed = true;
    v.details = Some(video_details());
}

fn video_cases(at: At) -> Vec<Case> {
    let options = |name, filter: &str, f: fn(&mut Ui)| {
        case(name, at(Screen::VideoOptions, filter), move |ui, m| {
            cast_player(ui, VideoService::Plex, false);
            f(ui);
            // Opened as the player opens a list: on the choice now in force.
            m.navigation.focus = reborn_ui::views_video_cast::open_focus(ui, m);
        })
    };
    vec![
        case("104a-cast-player", at(Screen::NowPlaying, ""), |ui, _| {
            cast_player(ui, VideoService::Plex, false);
        }),
        case(
            "104b-cast-player-paused-chapter-speed",
            at(Screen::NowPlaying, ""),
            |ui, _| {
                cast_player(ui, VideoService::Jellyfin, true);
                ui.cast_video.speed = 125;
            },
        ),
        case(
            "104c-cast-player-long-title",
            at(Screen::NowPlaying, ""),
            |ui, _| {
                cast_player(ui, VideoService::Plex, false);
                ui.cast_video.title =
                    "The Extraordinarily Long Title of a Film That Keeps Going".into();
                ui.cast_video.details = None;
            },
        ),
        case("104d-cast-home-card", at(Screen::Home, ""), |ui, _| {
            cast_player(ui, VideoService::Plex, false);
        }),
        options("104f-video-options", "", |_| {}),
        options("104g-video-options-audio", "audio", |_| {}),
        options("104h-video-options-subtitles", "subs", |ui| {
            ui.cast_video.options.subtitle = Some("s2".into());
        }),
        options("104i-video-options-chapters", "chapters", |ui| {
            ui.cast_video.position_ms = 18 * 60_000
        }),
        options("104j-video-options-speed", "speed", |ui| {
            ui.cast_video.speed = 125
        }),
        options("104k-video-options-quality", "quality", |_| {}),
        options("104l-video-options-loading", "audio", |ui| {
            ui.cast_video.details = None
        }),
    ]
}

/// Every Plex, Jellyfin, Immich, Web Setup and video cast state.
pub fn cases(at: At) -> Vec<Case> {
    let mut all = plex_cases(at);
    all.extend(jellyfin_cases(at));
    all.extend(immich_cases(at));
    all.extend(setup_cases(at));
    all.extend(video_cases(at));
    all
}
