//! Normal product pages, built from typed state only.
//!
//! A page is an optional hero message (empty, off, error or progress state),
//! a few static facts, and the interactive rows the wheel moves through.
//! Engineering detail is never placed here; it belongs to `diagnostics`.
mod abs_browse;
pub(crate) mod immich;
pub(crate) mod jellyfin;
mod library;
mod navidrome;
pub(crate) mod plex;
mod plezy;
mod radio;
pub(crate) mod window;
use crate::{
    components::output_label, BluetoothDeviceView, CastPhase, CastView, Item, NetworkView, RowKind,
    Ui, WifiStatus,
};
use reborn_core::{
    platform::{
        human_bytes, ChargingState, HealthLevel, LowBattery, SdCard, SleepPhase, SleepProblem,
        UpdatePhase, UpdateProblem, UsbTransfer, VolumeSpace, VolumeState, WakeReason, WifiProblem,
    },
    AppModel, MediaSource, PlatformTask, Screen, Settings, Track, HOME_HIDEABLE, HOME_PINNABLE,
};

/// What a hero's mark says: plain information, a problem, or work in progress.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HeroKind {
    #[default]
    Info,
    Error,
    Busy,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Hero {
    pub title: String,
    pub body: String,
    pub kind: HeroKind,
}

#[derive(Clone, Debug, Default)]
pub struct Page {
    pub hero: Option<Hero>,
    pub facts: Vec<(String, String)>,
    pub rows: Vec<Item>,
    /// One calm status line above the footer (radio progress or problem).
    pub status: Option<String>,
}
impl Page {
    pub(crate) fn rows(rows: Vec<Item>) -> Self {
        Self {
            rows,
            ..Default::default()
        }
    }
    pub(crate) fn hero(title: impl Into<String>, body: impl Into<String>) -> Self {
        Self {
            hero: Some(Hero {
                title: title.into(),
                body: body.into(),
                kind: HeroKind::Info,
            }),
            ..Default::default()
        }
    }
    /// A hero for a problem: the mark is a warning.
    pub(crate) fn failed(title: impl Into<String>, body: impl Into<String>) -> Self {
        Self::hero_of(HeroKind::Error, title, body)
    }
    /// A hero for work in progress: the mark is the spinner.
    pub(crate) fn busy(title: impl Into<String>, body: impl Into<String>) -> Self {
        Self::hero_of(HeroKind::Busy, title, body)
    }
    fn hero_of(kind: HeroKind, title: impl Into<String>, body: impl Into<String>) -> Self {
        let mut page = Self::hero(title, body);
        if let Some(hero) = &mut page.hero {
            hero.kind = kind;
        }
        page
    }
    pub(crate) fn with_rows(mut self, rows: Vec<Item>) -> Self {
        self.rows = rows;
        self
    }
    fn fact(mut self, label: &str, value: impl Into<String>) -> Self {
        self.facts.push((label.into(), value.into()));
        self
    }
}

/// Home (UI v4): the places a listener starts from, in the listener's order (Y2Reborn #53):
/// Audiobooks once the library holds a book (Beta 8.19, can be switched off), any Music lists
/// pinned, and Home's own places unless taken off (#52, #55). Now Playing stays first, Settings
/// last. `shelves` is whether the library holds a book and a film (`Ui::home_shelves`);
/// Navidrome and Audiobookshelf stand there once their account exists (`accounts`).
pub(crate) fn home_rows(
    s: &Settings,
    shelves: (bool, bool),
    accounts: impl Into<reborn_core::Accounts> + Copy,
) -> Vec<Item> {
    let (has_books, has_videos) = shelves;
    let mut rows = vec![row("Now Playing", "now_playing", "")];
    rows.extend(
        s.home_places()
            .into_iter()
            .filter(|(key, _)| s.home_place_shown(key, has_books, has_videos, accounts))
            .map(|(key, label)| row(label, key, "")),
    );
    rows.push(row("Settings", "settings", ""));
    rows
}

fn format_cast_summary(app: &str, what: &str, target: &str) -> String {
    match (what.is_empty(), target.is_empty()) {
        (false, false) => format!("{app}: {what} · {target}"),
        (false, true) => format!("{app}: {what}"),
        (true, false) => format!("{app} · {target}"),
        (true, true) => app.to_owned(),
    }
}

fn active_cast_summary(ui: &Ui, m: &AppModel) -> Option<String> {
    if ui.cast_video.active {
        let app = match ui.cast_video.service {
            reborn_core::video_player::VideoService::Jellyfin => "Jellyfin",
            reborn_core::video_player::VideoService::Plex => "Plex",
        };
        return Some(format_cast_summary(
            app,
            &ui.cast_video.title,
            &ui.cast_video.target_name,
        ));
    }
    if ui.jf.remote.active {
        return Some(format_cast_summary(
            "Jellyfin",
            &ui.jf.remote.title,
            &ui.jf.remote.target_name,
        ));
    }
    if ui.plex.remote.active {
        return Some(format_cast_summary(
            "Plex",
            &ui.plex.remote.title,
            &ui.plex.remote.target_name,
        ));
    }
    if ui.immich.slideshow.active && !ui.immich.slideshow.target_id.is_empty() {
        let what = ui
            .immich
            .slideshow
            .assets
            .get(ui.immich.slideshow.index)
            .map_or("Slideshow", |a| {
                if a.title.is_empty() {
                    "Photo"
                } else {
                    a.title.as_str()
                }
            });
        return Some(format_cast_summary(
            "Immich",
            what,
            &ui.immich.slideshow.target_name,
        ));
    }
    if let Some(dev) = m.cast_target.device() {
        let what = m.current().map_or("", |t| t.title.as_str());
        return Some(if what.is_empty() {
            dev.name.clone()
        } else {
            format_cast_summary("Music", what, &dev.name)
        });
    }
    None
}

fn home(ui: &Ui, m: &AppModel, tracks: &[Track]) -> Page {
    let mut rows = home_rows(&m.settings, ui.home_shelves(tracks), ui.accounts());
    if ui.immich_takeover(m) {
        let ss = &ui.immich.slideshow;
        let title = ss
            .assets
            .get(ss.index)
            .map_or("Slideshow", |a| a.title.as_str());
        if let Some(np) = rows.iter_mut().find(|r| r.key == "now_playing") {
            np.secondary = format_cast_summary("Immich", title, &ss.target_name);
        }
    } else if ui.video_takeover(m) {
        let v = &ui.cast_video;
        let app = match v.service {
            reborn_core::video_player::VideoService::Jellyfin => "Jellyfin",
            reborn_core::video_player::VideoService::Plex => "Plex",
        };
        if let Some(np) = rows.iter_mut().find(|r| r.key == "now_playing") {
            np.secondary = format_cast_summary(app, &v.title, &v.target_name);
        }
    }
    if let Some(summary) = active_cast_summary(ui, m) {
        if let Some(cast_row) = rows.iter_mut().find(|r| r.key == "cast") {
            cast_row.secondary = summary;
        } else {
            let pos = usize::from(!rows.is_empty());
            rows.insert(pos, row("Cast", "cast", summary));
        }
    }
    Page::rows(rows)
}

/// Customize > Home Menu: every place Home can show, in Home's order, each switched on or off; hold
/// Select to move one (Y2Reborn #53). Audiobooks and Videos say when Home leaves them out for an
/// empty shelf, so a switch that is on does not look broken (Y2Reborn #195).
fn home_menu(ui: &Ui, m: &AppModel, tracks: &[Track]) -> Page {
    let carried = ui.home_moving.map(|c| c.to);
    let (has_books, has_videos) = ui.home_shelves(tracks);
    let rows = ui
        .home_menu_places(m)
        .into_iter()
        .enumerate()
        .map(|(place, (key, label))| {
            let (row_key, on) = if key == "audiobooks" {
                ("home_audiobooks".to_owned(), m.settings.audiobooks_on_home)
            } else if HOME_PINNABLE.iter().any(|(k, _)| *k == key) {
                (
                    format!("home_pin:{key}"),
                    m.settings.home_pins.iter().any(|p| p == key),
                )
            } else {
                (format!("home_show:{key}"), m.settings.home_shows(key))
            };
            let note = match key {
                _ if carried == Some(place) => "Moving",
                reborn_core::NAVIDROME_PLACE if !ui.navidrome.signed_in => "Not signed in",
                reborn_core::AUDIOBOOKSHELF_PLACE if !ui.audiobookshelf.signed_in => {
                    "Not signed in"
                }
                reborn_core::SUBWAVE_PLACE if ui.radio.subwave_stations.is_empty() => {
                    "No station yet"
                }
                reborn_core::JELLYFIN_PLACE if !ui.jf.signed_in => "Not signed in",
                reborn_core::PLEX_PLACE if !ui.plex.signed_in => "Not signed in",
                reborn_core::IMMICH_PLACE if !ui.immich.signed_in => "Not signed in",
                "audiobooks" if !has_books => "No books yet",
                "videos" if !has_videos => "No videos yet",
                _ => "",
            };
            row(label, &row_key, note).with_kind(RowKind::Toggle(on))
        });
    let mut page = Page::rows(rows.collect());
    page.status = Some("Hold the centre button on an item to move it.".into());
    page
}

/// Music: the library's lists, each with how much it holds.
fn music(ui: &Ui, m: &AppModel, tracks: &[Track]) -> Vec<Item> {
    let [artists, albums, songs, genres] = ui.library_counts(m, tracks);
    let counted = |n: usize, one: &str, many: &str| {
        if n == 0 {
            String::new()
        } else {
            crate::components::count(n, one, many)
        }
    };
    vec![
        row("Artists", "artists", counted(artists, "artist", "artists")),
        row("Albums", "albums", counted(albums, "album", "albums")),
        row("Songs", "tracks", counted(songs, "song", "songs")),
        row("Genres", "genres", counted(genres, "genre", "genres")),
        row("Folders", "folders", ""),
    ]
    .into_iter()
    // Recently Added, Recently Played, Most Played (Y2Reborn #109, #158).
    .chain(
        crate::play_options::LISTS
            .iter()
            .map(|(filter, title)| row(title, &format!("list:{filter}"), "")),
    )
    // Playlists and Search taken off Home stay at hand here.
    .chain(
        [("playlists", "Playlists"), ("search", "Search")]
            .into_iter()
            .filter(|(key, _)| !m.settings.home_shows(key))
            .map(|(key, label)| row(label, key, "")),
    )
    .collect()
}

/// Customize's Home Menu value: "Standard", the pinned lists, what is
/// hidden, or how many of each.
pub(crate) fn home_summary(m: &AppModel) -> String {
    let pinned: Vec<&str> = HOME_PINNABLE
        .iter()
        .filter(|(key, _)| m.settings.home_pins.iter().any(|p| p == key))
        .map(|(_, label)| *label)
        .collect();
    let mut hidden: Vec<&str> = HOME_HIDEABLE
        .iter()
        .filter(|(key, _)| !m.settings.home_shows(key))
        .map(|(_, label)| *label)
        .collect();
    if !m.settings.audiobooks_on_home {
        hidden.insert(usize::from(!m.settings.home_shows("music")), "Audiobooks");
    }
    match (pinned.len(), hidden.len()) {
        (0, 0) => "Standard".into(),
        (1 | 2, 0) => pinned.join(", "),
        (n, 0) => format!("{n} lists added"),
        (0, 1 | 2) => format!("{} hidden", hidden.join(", ")),
        (0, n) => format!("{n} hidden"),
        (p, h) => format!("{p} added, {h} hidden"),
    }
}

pub(crate) fn row(label: &str, key: &str, secondary: impl Into<String>) -> Item {
    Item::new(label, key).with_secondary(secondary)
}
fn on_off(on: bool) -> &'static str {
    if on {
        "On"
    } else {
        "Off"
    }
}
fn disabled(mut item: Item, enabled: bool) -> Item {
    item.enabled = enabled;
    item
}

/// The screen's page; on a settings page the line under it says what the row in focus does
/// (`settings_help`), unless the page has something of its own to say there.
/// Storage's filter for its usage charts on their own page (a skin's `storage_usage`).
pub(crate) const STORAGE_USAGE: &str = "usage";

pub fn page(ui: &Ui, m: &AppModel, tracks: &[Track]) -> Page {
    let mut page = page_of(ui, m, tracks);
    crate::app_menus::arrange(ui, m, &mut page);
    if page.status.is_none() && crate::settings_help::explained(m) {
        page.status = page
            .rows
            .get(m.navigation.focus)
            .and_then(|r| crate::settings_help::hint(&r.key))
            .map(str::to_owned);
    }
    page
}

fn page_of(ui: &Ui, m: &AppModel, tracks: &[Track]) -> Page {
    match m.screen {
        Screen::Home => home(ui, m, tracks),
        Screen::Music => Page::rows(music(ui, m, tracks)),
        Screen::HomeMenu => home_menu(ui, m, tracks),
        Screen::NowPlaying if ui.video_takeover(m) => Page::default(),
        Screen::NowPlaying if ui.immich_takeover(m) => immich::viewer(ui),
        Screen::NowPlaying if m.current().is_none() => Page::hero(
            "Nothing Playing",
            "Choose an album, artist or song to start listening.",
        )
        .with_rows(vec![Item::new("Browse Music", "home")]),
        Screen::NowPlaying => Page::default(),
        Screen::TrackInfo => track_info(m, tracks),
        Screen::Settings => settings(ui, m, tracks),
        Screen::Wifi => radio_firmware(m, "Wi-Fi").unwrap_or_else(|| wifi(ui)),
        Screen::Radio => radio::radio_menu(ui, m.navigation.filter == crate::RADIO_INTERNET),
        Screen::RadioStations => radio::radio_stations(ui),
        Screen::RadioCategories => radio::radio_categories(ui),
        Screen::RadioInfo => radio::radio_info(ui),
        Screen::SubWave => radio::subwave(ui),
        Screen::SubWaveStations => radio::subwave_stations(ui),
        Screen::SubWaveRequest => radio::subwave_request(ui),
        Screen::NavidromeRoot
        | Screen::NavidromeArtists
        | Screen::NavidromeArtist
        | Screen::NavidromeAlbums
        | Screen::NavidromeAlbumList
        | Screen::NavidromeAlbum
        | Screen::NavidromePlaylists
        | Screen::NavidromePlaylist
        | Screen::NavidromeSynced
        | Screen::NavidromeSearch => navidrome::page(ui, m),
        Screen::AudiobookshelfRoot
        | Screen::AudiobookshelfList
        | Screen::AudiobookshelfBook
        | Screen::AudiobookshelfChapters
        | Screen::AudiobookshelfSearch => abs_browse::page(ui, m),
        Screen::JellyfinRoot
        | Screen::JellyfinList
        | Screen::JellyfinItem
        | Screen::JellyfinTargets
        | Screen::JellyfinRemote
        | Screen::JellyfinSearch => jellyfin::page(ui, m),
        Screen::PlexRoot
        | Screen::PlexList
        | Screen::PlexItem
        | Screen::PlexTargets
        | Screen::PlexRemote
        | Screen::PlexSearch => plex::page(ui, m),
        Screen::PlezyHosts | Screen::PlezyRemote => plezy::page(ui, m),
        Screen::MediaInfo => Page::rows(crate::media_info::rows(ui, m)),
        Screen::VideoOptions => crate::views_video_cast::options_page(ui, m),
        Screen::WebSetup => web_setup(ui),
        Screen::WifiSsh => wifi_ssh(ui),
        Screen::ImmichRoot | Screen::ImmichList | Screen::ImmichViewer | Screen::ImmichTargets => {
            immich::page(ui, m)
        }
        Screen::Bluetooth if m.navigation.filter == BT_CODECS => Page::rows(codec_rows(ui, m)),
        Screen::Bluetooth => radio_firmware(m, "Bluetooth").unwrap_or_else(|| bluetooth(ui, m)),
        Screen::PcTransfer => pc_transfer(m),
        Screen::SettingsAudio => sound(ui, m),
        Screen::Spotify => spotify(ui),
        Screen::SpotifyList => spotify_list(ui, m),
        Screen::LastFm => lastfm(ui, m),
        Screen::Navidrome => navidrome(ui, &m.navigation.filter),
        Screen::Audiobookshelf => audiobookshelf(ui, m),
        Screen::JellyfinAccount => media_account(ui, MediaAccount::Jellyfin, &m.navigation.filter),
        Screen::PlexAccount => media_account(ui, MediaAccount::Plex, &m.navigation.filter),
        Screen::ImmichAccount => media_account(ui, MediaAccount::Immich, &m.navigation.filter),
        Screen::SubWaveAccount => subwave_account(ui),
        Screen::Equalizer => equalizer(ui, m),
        Screen::Crossfade => crossfade(m),
        Screen::Balance => balance(m),
        Screen::ScreenTimeout => screen_timeout(m),
        Screen::Output => output(ui, m),
        Screen::Cast => cast(ui, m),
        Screen::HeadphoneLevel => headphone_level(m),
        Screen::DacFilter => dac_filter(m),
        Screen::ErrorReports => error_reports(m),
        Screen::Theme => theme(ui, m),
        // Sound > Playback: how one song leads to the next (Shuffle and Repeat are on Now Playing).
        Screen::SettingsPlayback => Page::rows(vec![
            row("Gapless Playback", "gapless", "")
                .with_kind(RowKind::Toggle(m.settings.gapless_enabled)),
            row(
                "Crossfade",
                "crossfade",
                crate::crossfade_label(m.settings.crossfade_ms),
            )
            .with_kind(RowKind::Chevron),
        ]),
        Screen::SettingsLibrary => library::page(ui, m, tracks),
        Screen::SettingsDisplay if m.navigation.filter == crate::BATTERY_SAVER => battery_saver(m),
        Screen::SettingsDisplay => {
            let mut rows = vec![];
            if m.platform.brightness_available {
                rows.push(row(
                    "Brightness",
                    "brightness",
                    format!("{}%", m.settings.brightness),
                ));
            }
            rows.push(
                row(
                    "Screen Off After",
                    "screen_timeout",
                    crate::timeout_label(m.settings.screen_timeout_seconds),
                )
                .with_kind(RowKind::Chevron),
            );
            // Settings v2: the look lives with the screen (Skin was a place of its own).
            rows.push(row("Skin", "theme", skin_name(ui)).with_kind(RowKind::Chevron));
            rows.push(
                row("Smooth Scrolling", "smooth_scrolling", "")
                    .with_kind(RowKind::Toggle(m.settings.smooth_scrolling)),
            );
            Page::rows(rows)
        }
        Screen::Customize => crate::customize::page(ui, m),
        Screen::TimeZone => Page::rows(crate::time_zone::rows(ui, m)),
        Screen::DateTime => {
            // Settings v2: the time zone is part of the clock (it was a row of its own on System).
            let mut rows = vec![row("Time Zone", "time_zone", crate::time_zone::summary(m))
                .with_kind(RowKind::Chevron)];
            rows.extend(crate::date_time::rows(ui, m));
            let mut page = Page::rows(rows);
            page.status = Some(crate::date_time::hint(m).into());
            page
        }
        Screen::SettingsSystem => system(ui, m),
        Screen::Battery if m.navigation.filter == "standby" => standby_page(ui, m),
        Screen::Battery => battery(m),
        Screen::Sleep => sleep(m),
        // A skin that draws the usage charts on their own page (`storage_usage`): Storage keeps
        // its actions, and a row opens the charts.
        Screen::Storage if m.navigation.filter == STORAGE_USAGE => Page::default(),
        Screen::Storage => {
            let mut page = storage(m);
            if ui
                .skin
                .as_ref()
                .is_some_and(|s| s.layout(crate::skin::STORAGE_USAGE_LAYOUT).is_some())
            {
                page.rows.insert(
                    0,
                    row("Storage Usage", crate::skin::STORAGE_USAGE_LAYOUT, "")
                        .with_kind(RowKind::Chevron),
                );
            }
            page
        }
        Screen::Update if m.navigation.filter == SOFTWARE_UPDATE => update_status(ui, m),
        Screen::Update => system_menu(ui, m),
        Screen::About => Page::default()
            .fact(
                "System",
                m.platform
                    .snapshot
                    .info
                    .release_version
                    .as_deref()
                    .map(|v| format!("Y2Linux {}", reborn_core::display_release(v)))
                    .unwrap_or_else(|| "Y2Linux".into()),
            )
            .fact("Device", "Innioasis Y2")
            .with_rows(about_rows()),
        Screen::Maintenance => Page::rows(vec![
            row(
                "Reset Reborn Settings",
                "confirm:reset_settings",
                "Music and playlists stay",
            ),
            row(
                "Forget Wi-Fi Networks",
                "confirm:forget_wifi",
                "Saved passwords are removed",
            ),
            row(
                "Remove Bluetooth Pairings",
                "confirm:forget_bluetooth",
                "Pair your devices again",
            ),
            row(
                "Rebuild Music Library",
                "confirm:rebuild_library",
                "Re-read every music file",
            ),
            row(
                "Clear Cache",
                "confirm:clear_cache",
                "Removes saved artwork copies",
            ),
        ]),
        _ => Page::default(),
    }
}

/// System > About's rows: the version (tapped seven times: the service menu) and the licenses.
/// The player's name moved to System itself (Settings v2).
fn about_rows() -> Vec<Item> {
    vec![
        row("Version", "version", short_version(reborn_core::VERSION)),
        Item::new("Licenses", "value:Licenses\u{1f}Reborn is free software under the MIT license. The system includes open-source components under their own licenses; their texts are installed with the system software."),
    ]
}

pub fn output_name(ui: &Ui, m: &AppModel) -> String {
    match &m.output {
        reborn_core::AudioOutput::Wired if m.speaker_active => "Speaker".into(),
        reborn_core::AudioOutput::Wired => "Headphone Jack".into(),
        reborn_core::AudioOutput::Bluetooth(address) => ui
            .bluetooth
            .devices
            .iter()
            .find(|d| &d.address == address)
            .map(|d| d.name.clone())
            .unwrap_or_else(|| output_label(&m.output)),
        // The receiver's own name while it is the cast target (it is, whenever this output is).
        reborn_core::AudioOutput::AirPlay(_) => match &m.cast_target {
            reborn_core::CastTarget::AirPlay1(device)
            | reborn_core::CastTarget::AirPlay2(device) => device.name.clone(),
            _ => output_label(&m.output),
        },
    }
}

/// The look in use, by name.
fn skin_name(ui: &Ui) -> &str {
    ui.skin
        .as_deref()
        .map_or(if ui.light { "Reborn Light" } else { "Reborn" }, |s| {
            s.name.as_str()
        })
}

/// Settings: eight places that fit on one screen, each answering one question (Settings v2,
/// docs/ui/REBORN-SETTINGS-MAP.md): the radios, the sound, the screen and its look, the buttons
/// and the wheel, your music (Library), the battery and the player itself (System). A new
/// setting goes where its question is: find the place first, then add the setting.
fn settings(ui: &Ui, m: &AppModel, tracks: &[Track]) -> Page {
    let eq = if m.settings.eq_enabled || m.settings.eq_profile_on {
        eq_summary(m)
    } else {
        "Equalizer off".to_owned()
    };
    let songs = ui.library_counts(m, tracks)[2];
    let update = match update_summary(m) {
        summary if summary.is_empty() || summary == "Up to date" => {
            short_version(reborn_core::VERSION)
        }
        summary => summary,
    };
    Page::rows(vec![
        row("Bluetooth", "bluetooth", ui.bluetooth_summary()).with_kind(RowKind::Chevron),
        row("Wi-Fi", "wifi", ui.wifi_summary()).with_kind(RowKind::Chevron),
        row(
            "Web Setup",
            "web_setup",
            if ui.web_setup.address.is_empty() {
                "Sign into services over HTTPS"
            } else {
                "Active"
            },
        )
        .with_kind(RowKind::Chevron),
        row("Sound", "audio", eq).with_kind(RowKind::Chevron),
        row("Display & Skin", "display", skin_name(ui)).with_kind(RowKind::Chevron),
        row(
            "Buttons & Wheel",
            "customize",
            m.settings.buttons.active_name(),
        )
        .with_kind(RowKind::Chevron),
        row(
            "Library",
            "library",
            crate::components::count(songs, "song", "songs"),
        )
        .with_kind(RowKind::Chevron),
        row("Battery", "battery", battery_summary(m)).with_kind(RowKind::Chevron),
        row("System", "update", update).with_kind(RowKind::Chevron),
    ])
}

fn web_setup(ui: &Ui) -> Page {
    let ws = &ui.web_setup;
    if !ws.address.is_empty() {
        let activity = if ws.saved == 0 {
            String::new()
        } else {
            crate::components::count(ws.saved as usize, "service saved", "services saved")
        };
        return Page::rows(vec![row("Stop Web Setup", "web_setup_stop", activity)]);
    }
    let body = ws.error.clone().unwrap_or_else(|| {
        "Open an HTTPS setup page on Wi-Fi to sign into Navidrome, Audiobookshelf, SubWave, Jellyfin, and Plex from your phone.".into()
    });
    Page::hero("Web Setup", body).with_rows(vec![row("Start Web Setup", "web_setup_start", "")])
}

fn wifi_ssh(ui: &Ui) -> Page {
    let s = &ui.wifi_ssh;
    let body = if let Some(err) = &s.error {
        err.clone()
    } else if s.enabled {
        if s.password_enabled {
            format!("{} · Password: {}", s.address, s.password)
        } else {
            format!("{} · Key-only (~/.ssh/y2linux_ed25519)", s.address)
        }
    } else {
        "Off — enable to SSH over Wi-Fi. Stays awake while connected.".into()
    };
    let pw_note = if s.password_enabled {
        s.password.as_str()
    } else {
        "Key only"
    };
    Page::hero("Wi-Fi SSH", body).with_rows(vec![
        row("Wi-Fi SSH", "wifi_ssh_toggle", "").with_kind(RowKind::Toggle(s.enabled)),
        row("Allow Password", "wifi_ssh_pw_toggle", pw_note)
            .with_kind(RowKind::Toggle(s.password_enabled)),
    ])
}

/// Settings > Last.fm: sign-in (a QR code while it runs), the account's
/// switches, what waits to be sent, and the scrobbler log.
fn lastfm(ui: &Ui, m: &AppModel) -> Page {
    let l = &ui.lastfm;
    let log = row("Also Write .scrobbler.log", "scrobble_log", "")
        .with_kind(RowKind::Toggle(m.settings.scrobble_log));
    if l.approval.is_some() {
        return Page::hero(
            "Scan to Sign In",
            "Open the code with your phone's camera and allow Y2Reborn. This page continues by itself.",
        )
        .with_rows(vec![row("Cancel", "lastfm_cancel", "")]);
    }
    if !l.available {
        return Page::hero(
            "Last.fm Isn't Available",
            "This build of Reborn has no Last.fm key. The scrobbler log still works.",
        )
        .with_rows(vec![log]);
    }
    let Some(user) = &l.user else {
        // Plays kept from a session Last.fm ended go out after signing in.
        let connect = if l.busy {
            "Starting…".to_owned()
        } else if l.waiting > 0 {
            crate::components::count(l.waiting, "play", "plays") + " waiting"
        } else {
            "Scan a code".to_owned()
        };
        return Page::rows(vec![
            row("Connect with Your Phone", "lastfm_connect", connect).with_kind(RowKind::Chevron),
            row("Sign In with Password", "lastfm_password", "").with_kind(RowKind::Chevron),
            log,
        ]);
    };
    let waiting = match l.waiting {
        0 => "Nothing waiting".to_owned(),
        n => crate::components::count(n, "play", "plays") + " waiting",
    };
    Page::rows(vec![
        row("Account", "lastfm_account", user.clone()),
        row("Scrobble", "lastfm_scrobble", "")
            .with_kind(RowKind::Toggle(m.settings.lastfm_scrobble)),
        row("Show Now Playing", "lastfm_now_playing", "")
            .with_kind(RowKind::Toggle(m.settings.lastfm_now_playing)),
        row(
            "Send Now",
            "lastfm_send",
            if l.busy {
                "Sending…".to_owned()
            } else {
                waiting
            },
        ),
        log,
        row("Disconnect", "lastfm_disconnect", ""),
    ])
}

fn header_rows(ui: &Ui, service: reborn_core::NetService) -> Page {
    let slug = service.state_name();
    let net = &ui.net_views[service.index()];
    let mut rows: Vec<Item> = net
        .headers
        .iter()
        .map(|h| {
            row(
                &format!("Remove {h}"),
                &format!("svc_hdr_del:{slug}\u{1f}{h}"),
                "Saved",
            )
        })
        .collect();
    rows.push(row("Add Header", &format!("svc_hdr_add:{slug}"), "").with_kind(RowKind::Chevron));
    Page::rows(rows)
}

fn net_extra_rows(ui: &Ui, service: reborn_core::NetService, with_backup: bool) -> Vec<Item> {
    let slug = service.state_name();
    let net = &ui.net_views[service.index()];
    let none = |s: &str| {
        if s.is_empty() {
            "None".to_owned()
        } else {
            s.to_owned()
        }
    };
    let hdr_summary = if net.headers.is_empty() {
        "None".to_owned()
    } else {
        crate::components::count(net.headers.len(), "header", "headers")
    };
    let mut rows = Vec::new();
    if with_backup {
        rows.push(
            row(
                "Backup Address",
                &format!("svc_bak:{slug}"),
                none(&net.backup),
            )
            .with_kind(RowKind::Chevron),
        );
    }
    rows.extend([
        row("Custom Headers", &format!("svc_hdrs:{slug}"), hdr_summary).with_kind(RowKind::Chevron),
        row(
            "Local Switching",
            &format!("svc_sw:{slug}"),
            if net.auto_switch { "On" } else { "Off" },
        ),
        row(
            "Local Address",
            &format!("svc_lurl:{slug}"),
            none(&net.local_url),
        )
        .with_kind(RowKind::Chevron),
        row(
            "Local Wi-Fi",
            &format!("svc_lssid:{slug}"),
            none(&net.local_ssid),
        )
        .with_kind(RowKind::Chevron),
        row("Use Current Wi-Fi", &format!("svc_wifi:{slug}"), ""),
    ]);
    rows
}

/// Settings > Navidrome: the account, a connection test, the quality settings and the cache.
/// Without an account the page says how to add one.
fn navidrome(ui: &Ui, filter: &str) -> Page {
    let n = &ui.navidrome;
    if !n.signed_in {
        return Page::hero(
            "No Navidrome Account",
            "Copy a Navidrome.json file (url, user, password) to the player's storage. \
             It is read and deleted, and the password isn't kept.",
        )
        .with_rows(vec![
            row("Sign In", "navidrome_sign_in", "").with_kind(RowKind::Chevron)
        ]);
    }
    if filter == "headers" {
        return header_rows(ui, reborn_core::NetService::Navidrome);
    }
    let test = if n.busy {
        "Testing…".to_owned()
    } else {
        n.status.clone().unwrap_or_default()
    };
    let mut rows = vec![
        row("Server", "navidrome_server", n.server.clone()).with_kind(RowKind::Chevron),
        row("User", "navidrome_user", n.user.clone()).with_kind(RowKind::Chevron),
        row("Test Connection", "navidrome_test", test),
    ];
    rows.extend(net_extra_rows(ui, reborn_core::NetService::Navidrome, true));
    rows.extend([
        row("Streaming Quality", "navidrome_quality", n.quality.clone()),
        row(
            "Sync Format",
            "navidrome_sync_format",
            n.sync_format.clone(),
        ),
        row("Downloaded Only", "navidrome_downloaded_only", "")
            .with_kind(RowKind::Toggle(n.downloaded_only)),
        row("Update Downloads Daily", "navidrome_auto_refresh", "")
            .with_kind(RowKind::Toggle(n.auto_refresh)),
        row("Send plays to Navidrome", "navidrome_send_plays", "")
            .with_kind(RowKind::Toggle(n.send_plays)),
        row("Cache Size", "navidrome_cache_size", n.cache_size.clone()),
        row("Clear Cache", "navidrome_clear_cache", ""),
        row("Sign Out", "confirm:navidrome_sign_out", ""),
    ]);
    Page::rows(rows)
}

/// Settings > Audiobookshelf: the account, a connection test, the libraries to show, the
/// cache and the download settings. Without an account the page says how to add one.
fn audiobookshelf(ui: &Ui, m: &AppModel) -> Page {
    let a = &ui.audiobookshelf;
    if m.navigation.filter == crate::ABS_LIBRARIES && a.signed_in {
        return abs_libraries(a);
    }
    if m.navigation.filter == "headers" && a.signed_in {
        return header_rows(ui, reborn_core::NetService::Audiobookshelf);
    }
    if !a.signed_in {
        let how = if a.busy {
            "Signing in…"
        } else {
            "Copy an Audiobookshelf.json file (url, user, password) to the player's \
             storage. It is read and deleted, and the password isn't kept."
        };
        return Page {
            status: a.status.clone().filter(|_| !a.busy),
            ..Page::hero("No Audiobookshelf Account", how).with_rows(vec![row(
                "Sign In",
                "audiobookshelf_sign_in",
                "",
            )
            .with_kind(RowKind::Chevron)])
        };
    }
    let test = if a.busy {
        "Testing…".to_owned()
    } else {
        a.status.clone().unwrap_or_default()
    };
    let shown = a.libraries.iter().filter(|l| l.2).count();
    let alt = if a.alt_server.is_empty() {
        "None".to_owned()
    } else {
        a.alt_server.clone()
    };
    let mut user = row("User", "audiobookshelf_user", a.user.clone());
    user.enabled = false;
    let mut rows = vec![
        row("Server", "audiobookshelf_server", a.server.clone()).with_kind(RowKind::Chevron),
        row("Alternate Address", "audiobookshelf_alt_server", alt).with_kind(RowKind::Chevron),
        user,
        row("Test Connection", "audiobookshelf_test", test),
        row(
            "Libraries",
            "audiobookshelf_libraries",
            format!("{shown} of {}", a.libraries.len()),
        )
        .with_kind(RowKind::Chevron),
    ];
    rows.extend(net_extra_rows(
        ui,
        reborn_core::NetService::Audiobookshelf,
        false,
    ));
    rows.extend([
        row(
            "Cache Size",
            "audiobookshelf_cache_size",
            a.cache_size.clone(),
        ),
        row("Clear Cache", "audiobookshelf_clear_cache", ""),
        row(
            "Download Location",
            "audiobookshelf_location",
            a.location.clone(),
        ),
        row(
            "Keep Next Books Offline",
            "audiobookshelf_keep_next",
            a.keep_next.to_string(),
        ),
        row("Downloaded Only", "audiobookshelf_downloaded_only", "")
            .with_kind(RowKind::Toggle(a.downloaded_only)),
        row("Continue to Next Book", "audiobookshelf_smart_continue", "")
            .with_kind(RowKind::Toggle(a.smart_continue)),
        row("Auto-download Podcasts", "audiobookshelf_auto_podcasts", "")
            .with_kind(RowKind::Toggle(a.auto_podcasts)),
        row("Collapse Series", "audiobookshelf_collapse_series", "")
            .with_kind(RowKind::Toggle(a.collapse_series)),
        row("Sign Out", "confirm:audiobookshelf_sign_out", ""),
    ]);
    Page::rows(rows)
}

/// Which libraries the browse pages show: one switch each.
fn abs_libraries(a: &crate::AudiobookshelfView) -> Page {
    if a.libraries.is_empty() {
        return Page::hero(
            "No Libraries",
            "The server has none yet. Test the connection to read them again.",
        );
    }
    Page::rows(
        a.libraries
            .iter()
            .map(|(id, name, shown)| {
                row(name, &format!("abs_library:{id}"), "").with_kind(RowKind::Toggle(*shown))
            })
            .collect(),
    )
}

/// The media services whose account page only signs out (the sign-in is in Web Setup).
#[derive(Clone, Copy)]
pub(crate) enum MediaAccount {
    Jellyfin,
    Plex,
    Immich,
}

impl MediaAccount {
    fn name(self) -> &'static str {
        match self {
            Self::Jellyfin => "Jellyfin",
            Self::Plex => "Plex",
            Self::Immich => "Immich",
        }
    }

    fn signed_in(self, ui: &Ui) -> bool {
        match self {
            Self::Jellyfin => ui.jf.signed_in,
            Self::Plex => ui.plex.signed_in,
            Self::Immich => ui.immich.signed_in,
        }
    }

    fn place(self) -> &'static str {
        match self {
            Self::Jellyfin => reborn_core::JELLYFIN_PLACE,
            Self::Plex => reborn_core::PLEX_PLACE,
            Self::Immich => reborn_core::IMMICH_PLACE,
        }
    }

    fn net_service(self) -> reborn_core::NetService {
        match self {
            Self::Jellyfin => reborn_core::NetService::Jellyfin,
            Self::Plex => reborn_core::NetService::Plex,
            Self::Immich => reborn_core::NetService::Immich,
        }
    }

    fn sign_out(self) -> &'static str {
        match self {
            Self::Jellyfin => "confirm:jellyfin_sign_out",
            Self::Plex => "confirm:plex_sign_out",
            Self::Immich => "confirm:immich_sign_out",
        }
    }
}

/// The hero a service shows until its account is added in Web Setup: the same words and the
/// same one action on Settings and on the service's own screen.
pub(crate) fn no_account(name: &str) -> Page {
    Page::hero(
        format!("No {name} Account"),
        "Add your server in Settings \u{203a} Web Setup.",
    )
    .with_rows(vec![
        row("Set Up in Web Setup", "web_setup", "").with_kind(RowKind::Chevron)
    ])
}

/// A media service's list or item that could not be read: why, and the way on (Wi-Fi when the
/// player is offline, else another try with the service's own `retry` key).
pub(crate) fn read_failed(title: &str, why: &str, retry: &str) -> Page {
    // "Sign in to <service> first": the server turned the saved login away.
    if why.starts_with("Sign in to ") {
        return Page::failed(
            "Sign-in Ended",
            "The server no longer accepts this account.",
        )
        .with_rows(vec![
            row("Set Up in Web Setup", "web_setup", "").with_kind(RowKind::Chevron)
        ]);
    }
    let rows = if why == crate::navidrome_browse::OFFLINE {
        vec![row("Connect to Wi-Fi", "svc_wifi", "").with_kind(RowKind::Chevron)]
    } else {
        vec![row("Try Again", retry, "")]
    };
    Page::failed(title, why).with_rows(rows)
}

/// The screen a media service's shortcut row opens (Web Setup, Wi-Fi), whichever service's
/// screen it stands on.
pub(crate) fn service_shortcut(key: &str) -> Option<Screen> {
    match key {
        "web_setup" => Some(Screen::WebSetup),
        "svc_wifi" => Some(Screen::Wifi),
        _ => None,
    }
}

/// Settings > Jellyfin / Plex / Immich: on-device setup, Radarr-style networking, Web Setup
/// and Sign Out.
fn media_account(ui: &Ui, service: MediaAccount, filter: &str) -> Page {
    let name = service.name();
    let ns = service.net_service();
    let slug = ns.state_name();
    if !service.signed_in(ui) {
        let sign_in_label = match service {
            MediaAccount::Plex => "Sign In (URL & Token)",
            _ => "Sign In",
        };
        return Page::rows(vec![
            row(sign_in_label, &format!("svc_signin:{slug}"), "").with_kind(RowKind::Chevron),
            row("Set Up in Web Setup", "web_setup", "").with_kind(RowKind::Chevron),
        ]);
    }
    let net = &ui.net_views[ns.index()];
    if filter == "headers" {
        let mut rows: Vec<Item> = net
            .headers
            .iter()
            .map(|h| {
                row(
                    &format!("Remove {h}"),
                    &format!("svc_hdr_del:{slug}\u{1f}{h}"),
                    "Saved",
                )
            })
            .collect();
        rows.push(
            row("Add Header", &format!("svc_hdr_add:{slug}"), "").with_kind(RowKind::Chevron),
        );
        return Page::rows(rows);
    }
    let detail = match service {
        MediaAccount::Plex => ui.plex.server_name.clone(),
        _ => String::new(),
    };
    let none = |s: &str| {
        if s.is_empty() {
            "None".to_owned()
        } else {
            s.to_owned()
        }
    };
    let hdr_summary = if net.headers.is_empty() {
        "None".to_owned()
    } else {
        crate::components::count(net.headers.len(), "header", "headers")
    };
    let test_detail = if net.test_status.is_empty() {
        "Tap to test".to_owned()
    } else {
        net.test_status.clone()
    };
    let cred_label = match service {
        MediaAccount::Jellyfin => "Update Sign-In",
        MediaAccount::Plex => "Update Token",
        MediaAccount::Immich => "Update API Key",
    };
    Page::rows(vec![
        row(&format!("Open {name}"), service.place(), detail).with_kind(RowKind::Chevron),
        row(
            "Primary Address",
            &format!("svc_pri:{slug}"),
            net.primary.clone(),
        )
        .with_kind(RowKind::Chevron),
        row(
            "Backup Address",
            &format!("svc_bak:{slug}"),
            none(&net.backup),
        )
        .with_kind(RowKind::Chevron),
        row("Custom Headers", &format!("svc_hdrs:{slug}"), hdr_summary).with_kind(RowKind::Chevron),
        row("Test Connection", &format!("svc_test:{slug}"), test_detail),
        row(
            "Local Switching",
            &format!("svc_sw:{slug}"),
            if net.auto_switch { "On" } else { "Off" },
        ),
        row(
            "Local Address",
            &format!("svc_lurl:{slug}"),
            none(&net.local_url),
        )
        .with_kind(RowKind::Chevron),
        row(
            "Local Wi-Fi",
            &format!("svc_lssid:{slug}"),
            none(&net.local_ssid),
        )
        .with_kind(RowKind::Chevron),
        row("Use Current Wi-Fi", &format!("svc_wifi:{slug}"), ""),
        row(cred_label, &format!("svc_signin:{slug}"), "").with_kind(RowKind::Chevron),
        row("Set Up in Web Setup", "web_setup", "").with_kind(RowKind::Chevron),
        row("Sign Out", service.sign_out(), ""),
    ])
}

/// Settings > SUB/WAVE: add a station on-device, manage stations, Open and Web Setup.
fn subwave_account(ui: &Ui) -> Page {
    let stations = &ui.radio.subwave_stations;
    let mut rows = vec![row("Add Station", "sw_add_station", "").with_kind(RowKind::Chevron)];
    if !stations.is_empty() {
        rows.push(
            row(
                "Stations",
                "subwave_stations",
                crate::components::count(stations.len(), "station", "stations"),
            )
            .with_kind(RowKind::Chevron),
        );
        rows.push(row("Open SUB/WAVE", reborn_core::SUBWAVE_PLACE, "").with_kind(RowKind::Chevron));
    }
    rows.push(row("Set Up in Web Setup", "web_setup", "").with_kind(RowKind::Chevron));
    Page::rows(rows)
}

/// A service's row on Settings > Library: Signed in, or Not set up.
fn signed_summary(signed_in: bool) -> String {
    if signed_in { "Signed in" } else { "Not set up" }.to_owned()
}

/// SUB/WAVE's row on Settings > Library: how many stations, or Not set up.
fn subwave_summary(ui: &Ui) -> String {
    match ui.radio.subwave_stations.len() {
        0 => "Not set up".to_owned(),
        n => crate::components::count(n, "station", "stations"),
    }
}

/// Audiobookshelf's row on Settings > Library: the account, or Off.
fn audiobookshelf_summary(ui: &Ui) -> String {
    if ui.audiobookshelf.signed_in {
        ui.audiobookshelf.user.clone()
    } else {
        "Off".to_owned()
    }
}

/// Navidrome's row on Settings > Library: the account, or Off.
fn navidrome_summary(ui: &Ui) -> String {
    if ui.navidrome.signed_in {
        ui.navidrome.user.clone()
    } else {
        "Off".to_owned()
    }
}

/// Spotify: sign-in (a QR code while it runs), then the library.
fn spotify(ui: &Ui) -> Page {
    let s = &ui.spotify;
    if s.busy {
        let message = if s.waiting_for_clock {
            "Waiting for network time. Sign-in will continue automatically."
        } else {
            "Requesting a code from Spotify..."
        };
        return Page::hero("Connect Spotify", message).with_rows(vec![row(
            "Cancel",
            "spotify_cancel",
            "",
        )]);
    }
    if s.approval.is_some() {
        return Page::hero(
            "Scan to Connect Spotify",
            format!(
                "Scan with your phone or enter {} at spotify.com/pair.",
                s.user_code
            ),
        )
        .with_rows(vec![row("Cancel", "spotify_cancel", "")]);
    }
    if !s.available {
        return Page::hero(
            "Spotify Isn't Installed",
            "This build of Y2Linux has no Spotify player (spotifyd).",
        );
    }
    let online = ui.radio.online;
    let wifi = || {
        row(
            "Connect to Wi-Fi",
            "spotify_wifi",
            "Spotify needs the internet",
        )
    };
    if !s.signed_in {
        let mut page = Page::hero(
            "Listen to Spotify",
            "Connect Spotify Premium with your phone.",
        );
        let mut rows = vec![];
        if !online {
            rows.push(wifi());
        }
        rows.push(
            row("Connect with Your Phone", "spotify_connect", "Scan a code")
                .with_kind(RowKind::Chevron),
        );
        rows.push(row("Set Up in Web Setup", "web_setup", "").with_kind(RowKind::Chevron));
        page.rows = rows;
        return page;
    }
    let mut rows = vec![];
    if let Some((title, artist)) = &s.song {
        rows.push(row(title, "spotify_now", artist.clone()));
    }
    if !online {
        rows.push(wifi());
    }
    rows.extend([
        row("Playlists", "spotify_open:playlists", "").with_kind(RowKind::Chevron),
        row("Liked Songs", "spotify_open:liked-songs", "").with_kind(RowKind::Chevron),
        row("Albums", "spotify_open:saved-albums", "").with_kind(RowKind::Chevron),
        row("Artists", "spotify_open:followed-artists", "").with_kind(RowKind::Chevron),
        row("Search", "spotify_search", "").with_kind(RowKind::Chevron),
        row("Account", "spotify_account", "").with_kind(RowKind::Chevron),
    ]);
    let mut page = Page::rows(rows);
    page.status = s.problem.clone();
    page
}

/// One Spotify list: loading, a problem, its rows and "More" while Spotify
/// has another page. An artist is a menu of three lists.
fn spotify_list(ui: &Ui, m: &AppModel) -> Page {
    let key = crate::spotify_filter(&m.navigation.filter).0;
    let (kind, id) = crate::spotify_list_kind(key);
    if kind == "account" {
        return Page::rows(vec![
            row("Web Setup", "web_setup", "").with_kind(RowKind::Chevron),
            row("Disconnect", "spotify_disconnect", "").with_kind(RowKind::Chevron),
        ]);
    }
    if kind == "disconnect" {
        return Page::hero(
            "Disconnect Spotify?",
            "This signs you out on this player and stops Spotify playback.",
        )
        .with_rows(vec![
            row("Cancel", "spotify_keep", ""),
            row("Disconnect", "spotify_confirm_disconnect", ""),
        ]);
    }
    if kind == "artist" {
        let saved = ui.spotify_saved(&format!("spotify:artist:{id}"), "followed-artists");
        return Page::rows(vec![
            row(
                "Top Songs",
                &format!("spotify_artist:artist-top-tracks:{id}"),
                "",
            )
            .with_kind(RowKind::Chevron),
            row("Albums", &format!("spotify_artist:artist-albums:{id}"), "")
                .with_kind(RowKind::Chevron),
            row(
                "All Songs",
                &format!("spotify_artist:artist-all-tracks:{id}"),
                "",
            )
            .with_kind(RowKind::Chevron),
            row(
                if saved {
                    "Unfollow Artist"
                } else {
                    "Follow Artist"
                },
                "spotify_follow",
                "",
            ),
        ]);
    }
    let Some(list) = ui.spotify.lists.get(key) else {
        return Page::hero("Loading…", "Asking Spotify.");
    };
    if list.loading && list.rows.is_empty() {
        return Page::hero("Loading…", "Asking Spotify.");
    }
    if let Some(error) = &list.error {
        if list.rows.is_empty() {
            return Page::hero("Couldn't Load This List", error.clone()).with_rows(vec![row(
                "Try Again",
                "spotify_retry",
                "",
            )]);
        }
    }
    if list.rows.is_empty() {
        if list.next.is_some() {
            return Page::rows(vec![row("More", "spotify_more", "")]);
        }
        if kind == "search" {
            return Page::hero("No Spotify Results", "Try another song, album or artist.")
                .with_rows(vec![row("Search Again", "spotify_search", "")]);
        }
        let body = match kind {
            "playlists" => "Playlists you make or follow in Spotify appear here.",
            "liked-songs" => "Songs you like in Spotify appear here.",
            "saved-albums" => "Albums you save in Spotify appear here.",
            "followed-artists" => "Artists you follow in Spotify appear here.",
            _ => "Spotify has nothing to show here.",
        };
        return Page::hero("Nothing Here Yet", body);
    }
    let rows = ui
        .window(m)
        .map(|rows| rows.range(0, rows.len()).map(|(_, r)| r).collect())
        .unwrap_or_default();
    let mut page = Page::rows(rows);
    page.status = list.error.clone();
    page
}

/// Names of the equalizer presets and their gains (dB) per band
/// (60 Hz, 250 Hz, 1 kHz, 4 kHz, 12 kHz).
pub const EQ_PRESETS: [(&str, &str, [i8; 5]); 4] = [
    ("Flat", "flat", [0, 0, 0, 0, 0]),
    ("Bass Boost", "bass", [6, 4, 0, 0, 0]),
    ("Vocal", "vocal", [-2, 0, 4, 3, 0]),
    ("Treble Boost", "treble", [0, 0, 0, 4, 6]),
];

pub(crate) fn eq_gains(m: &AppModel) -> [i8; 5] {
    let mut out = [0i8; 5];
    for (slot, band) in out.iter_mut().zip(&m.settings.eq_bands) {
        *slot = band.gain_db.round().clamp(-12., 12.) as i8;
    }
    out
}

/// The preset the equalizer currently matches, `Custom` otherwise.
pub(crate) fn eq_preset_name(m: &AppModel) -> &'static str {
    if !m.settings.eq_enabled {
        return "Flat";
    }
    let gains = eq_gains(m);
    EQ_PRESETS
        .iter()
        .find(|(_, _, preset)| *preset == gains)
        .map_or("Custom", |(name, _, _)| name)
}

/// What the Equalizer row says: the headphone profile when it plays, else
/// the preset.
pub(crate) fn eq_summary(m: &AppModel) -> String {
    match &m.settings.eq_profile {
        Some(p) if m.settings.eq_profile_on => p.name.clone(),
        _ => eq_preset_name(m).into(),
    }
}

fn sound(ui: &Ui, m: &AppModel) -> Page {
    let normalise = m.settings.replay_gain != reborn_core::ReplayGainMode::Off;
    Page::rows(vec![
        row("Equalizer", "equalizer", eq_summary(m)).with_kind(RowKind::Chevron),
        row("Normalize Volume", "replay_gain", "").with_kind(RowKind::Toggle(normalise)),
        row("Balance", "balance", balance_label(m.settings.balance)).with_kind(RowKind::Chevron),
        row("Playback", "playback", playback_summary(m)).with_kind(RowKind::Chevron),
        row("Output", "output_page", output_line(ui, m)).with_kind(RowKind::Chevron),
    ])
}

/// Sound's Output row: where music plays, and over Bluetooth in which codec (the card that said
/// so became a row in Settings v2, to leave room for the line under the page).
fn output_line(ui: &Ui, m: &AppModel) -> String {
    let codec = match &m.output {
        reborn_core::AudioOutput::Bluetooth(address) => ui
            .bluetooth
            .devices
            .iter()
            .find(|d| &d.address == address)
            .and_then(|d| d.codec.clone()),
        reborn_core::AudioOutput::Wired | reborn_core::AudioOutput::AirPlay(_) => None,
    };
    match codec {
        Some(codec) => format!("{} · {codec}", output_name(ui, m)),
        None => output_name(ui, m),
    }
}

/// Sound > Playback's value: how one song leads to the next.
fn playback_summary(m: &AppModel) -> String {
    match m.settings.crossfade_ms {
        0 if m.settings.gapless_enabled => "Gapless".into(),
        0 => String::new(),
        ms => format!("Crossfade {}", crate::crossfade_label(ms)),
    }
}

/// Keep the chosen output checked even while discovery is refreshing.
fn cast(ui: &Ui, m: &AppModel) -> Page {
    let chosen = ui.cast_receiver(m);
    let mut rows = Vec::new();
    let active_cast: Option<(&str, &str)> = if ui.cast_video.active {
        let app = match ui.cast_video.service {
            reborn_core::video_player::VideoService::Jellyfin => "Jellyfin",
            reborn_core::video_player::VideoService::Plex => "Plex",
        };
        Some((app, ui.cast_video.target_name.as_str()))
    } else if ui.jf.remote.active {
        Some(("Jellyfin", ui.jf.remote.target_name.as_str()))
    } else if ui.plex.remote.active {
        Some(("Plex", ui.plex.remote.target_name.as_str()))
    } else if let Some(name) = ui.immich.video_target.as_deref() {
        Some(("Immich", name))
    } else if ui.immich.slideshow.active && !ui.immich.slideshow.target_id.is_empty() {
        Some(("Immich", ui.immich.slideshow.target_name.as_str()))
    } else {
        None
    };
    if let Some((app, target_name)) = active_cast {
        let note = if target_name.is_empty() {
            app.to_owned()
        } else {
            format!("{app} · {target_name}")
        };
        rows.push(row("Stop Casting", "cast_stop_video", &note));
    }
    let this_note = if chosen.is_some() { "Disconnect" } else { "" };
    rows.push(
        row("This Player", "cast_set:this", this_note).with_kind(RowKind::Check(chosen.is_none())),
    );
    let searching = ui.cast.phase == CastPhase::Searching;
    let offline = ui.cast.phase == CastPhase::Offline;
    rows.push(if offline {
        match ui.wifi.status {
            WifiStatus::Connecting(_) | WifiStatus::GettingAddress(_) => {
                row("Wi-Fi Settings", "wifi", "Connecting…")
            }
            _ => row("Connect to Wi-Fi", "wifi", ""),
        }
        .with_kind(RowKind::Chevron)
    } else {
        row(
            "Refresh",
            "cast_refresh",
            if searching { "Searching…" } else { "" },
        )
    });
    if let Some(device) = chosen.filter(|d| !ui.cast.devices.iter().any(|e| e.device.id == d.id)) {
        rows.push(
            row(
                &device.name,
                &format!("cast_set:{}", device.id),
                device.kind.label(),
            )
            .with_kind(RowKind::Check(true)),
        );
    }
    ui.receiver_rows(m, &mut rows);
    let mut page = Page::rows(rows);
    page.status = match ui.cast.phase {
        CastPhase::Offline => Some(
            match ui.wifi.status {
                WifiStatus::Connecting(_) => "Connecting to Wi-Fi…",
                WifiStatus::GettingAddress(_) => "Getting network address…",
                _ => "Connect to Wi-Fi first",
            }
            .into(),
        ),
        CastPhase::Searching => Some("Searching for devices…".into()),
        CastPhase::Empty => Some("No devices found".into()),
        CastPhase::Found => Some("Hold Select for device options".into()),
    };
    page
}

impl Ui {
    pub(crate) fn cast_receiver<'a>(
        &'a self,
        m: &'a AppModel,
    ) -> Option<&'a reborn_core::CastDevice> {
        m.cast_target.device().or(self.video_output.as_ref())
    }

    pub(crate) fn open_cast(&self, m: &mut AppModel) {
        Self::go(m, Screen::Cast, "");
        // Stop Casting and the scan controls can change the position of the checked row.
        m.navigation.focus = cast(self, m)
            .rows
            .iter()
            .position(|row| matches!(row.kind, RowKind::Check(true)))
            .unwrap_or(0);
    }

    /// Discovery can insert rows above the wheel selection between a turn and Select.
    pub fn update_cast(&mut self, m: &mut AppModel, view: CastView) {
        self.update_cast_endpoints(m, view, Vec::new());
    }

    pub fn update_cast_endpoints(
        &mut self,
        m: &mut AppModel,
        view: CastView,
        endpoints: Vec<crate::CastEndpoint>,
    ) {
        if m.screen != Screen::Cast {
            self.cast_endpoints = endpoints;
            self.cast = view;
            return;
        }
        let old = cast(self, m);
        let key = old.rows.get(m.navigation.focus).map(|r| &r.key);
        let modal_key = self
            .cast_options(m)
            .get(m.navigation.modal_focus)
            .map(|r| r.key.clone());
        self.cast_endpoints = endpoints;
        self.cast = view;
        if m.navigation.modal == Some(reborn_core::Modal::ContextMenu) {
            let options = self.cast_options(m);
            if options.is_empty() {
                Self::close_modal(m);
            } else {
                m.navigation.modal_focus = options
                    .iter()
                    .position(|r| Some(&r.key) == modal_key.as_ref())
                    .unwrap_or(0);
            }
        }
        let peer = key
            .and_then(|k| k.strip_prefix("cast_set:"))
            .and_then(|id| self.cast_peer(id))
            .map(|id| format!("cast_set:{id}"));
        let page = cast(self, m);
        m.navigation.focus = page
            .rows
            .iter()
            .position(|r| r.enabled && (Some(&r.key) == key || Some(&r.key) == peer.as_ref()))
            .or_else(|| {
                page.rows
                    .iter()
                    .position(|r| matches!(r.key.as_str(), "cast_refresh" | "wifi"))
            })
            .unwrap_or(0);
    }
}

/// Where music plays (the current one checked), then the headphone jack's
/// own settings, which only matter for wired playback.
fn output(ui: &Ui, m: &AppModel) -> Page {
    let mut rows = vec![row("Headphone Jack", "output_set:wired", "")
        .with_kind(RowKind::Check(m.output == reborn_core::AudioOutput::Wired))];
    // #28: the jack output plays on the speaker while nothing is plugged in.
    rows.push(row("Speaker", "speaker", "").with_kind(RowKind::Toggle(m.settings.speaker)));
    rows.extend(ui.bluetooth.devices.iter().filter(|d| d.usable_audio()).map(|d| {
        let current = matches!(&m.output, reborn_core::AudioOutput::Bluetooth(a) if a.eq_ignore_ascii_case(&d.address));
        row(&d.name, &format!("output_set:{}", d.path), "Bluetooth")
            .with_kind(RowKind::Check(current))
    }));
    rows.push(
        row("Headphone Level", "hp_level", m.settings.hp_level.label()).with_kind(RowKind::Chevron),
    );
    rows.push(
        row("DAC Filter", "dac_filter", m.settings.dac_filter.label()).with_kind(RowKind::Chevron),
    );
    Page::rows(rows)
}

fn headphone_level(m: &AppModel) -> Page {
    let mut page = Page::rows(
        reborn_core::HpLevel::ALL
            .into_iter()
            .map(|level| {
                row(level.label(), &format!("hp_level_set:{}", level.key()), "")
                    .with_kind(RowKind::Check(m.settings.hp_level == level))
            })
            .collect(),
    );
    page.status = Some(
        "Low suits earphones and IEMs, Medium most headphones, High hard-to-drive \
         headphones. The volume changes with it, so the music stays as loud."
            .into(),
    );
    page
}

fn dac_filter(m: &AppModel) -> Page {
    let mut page = Page::rows(
        reborn_core::DacFilter::ALL
            .into_iter()
            .map(|filter| {
                row(
                    filter.label(),
                    &format!("dac_filter_set:{}", filter.key()),
                    "",
                )
                .with_kind(RowKind::Check(m.settings.dac_filter == filter))
            })
            .collect(),
    );
    page.status =
        Some("How the headphone DAC filters between samples. Fast is the usual choice.".into());
    page
}

fn crossfade(m: &AppModel) -> Page {
    Page::rows(
        [0u32, 2, 4, 6, 8, 12]
            .into_iter()
            .map(|s| {
                let label = if s == 0 {
                    "Off".to_owned()
                } else {
                    format!("{s} seconds")
                };
                row(&label, &format!("crossfade_set:{}", s * 1000), "")
                    .with_kind(RowKind::Check(m.settings.crossfade_ms == s * 1000))
            })
            .collect(),
    )
}

/// "Center", "Left +2 dB": the louder side and by how much.
pub(crate) fn balance_label(balance: i8) -> String {
    match balance.signum() {
        -1 => format!("Left +{} dB", balance.unsigned_abs()),
        1 => format!("Right +{balance} dB"),
        _ => "Center".into(),
    }
}

/// Left +10 dB at the top, Center in the middle, Right +10 dB at the bottom:
/// the louder side is raised by lowering the other (a hearing difference
/// between the ears; user request).
fn balance(m: &AppModel) -> Page {
    let max = reborn_core::MAX_BALANCE;
    Page::rows(
        (-max..=max)
            .map(|b| {
                row(&balance_label(b), &format!("balance_set:{b}"), "")
                    .with_kind(RowKind::Check(m.settings.balance == b))
            })
            .collect(),
    )
}

fn screen_timeout(m: &AppModel) -> Page {
    let labels = [
        (15u32, "15 seconds"),
        (30, "30 seconds"),
        (60, "1 minute"),
        (120, "2 minutes"),
        (0, "Never"),
    ];
    let mut page = Page::rows(
        labels
            .into_iter()
            .map(|(s, label)| {
                row(label, &format!("timeout_set:{s}"), "")
                    .with_kind(RowKind::Check(m.settings.screen_timeout_seconds == s))
            })
            .collect(),
    );
    page.status = Some(
        if m.settings.screen_timeout_seconds == 0 {
            "Never keeps the screen on while music plays and drains the battery faster."
        } else {
            "The screen turns off after this long without a button press."
        }
        .into(),
    );
    page
}

/// Settings → Display → Battery Saver: Off, At 15 %, On.
fn battery_saver(m: &AppModel) -> Page {
    let mut page = Page::rows(
        reborn_core::BatterySaver::ALL
            .into_iter()
            .map(|s| {
                row(s.label(), &format!("saver_set:{}", s.key()), "")
                    .with_kind(RowKind::Check(m.settings.battery_saver == s))
            })
            .collect(),
    );
    page.status = Some(
        match m.settings.battery_saver {
            reborn_core::BatterySaver::Off => "The screen and animations stay as you set them.",
            reborn_core::BatterySaver::Automatic => {
                "Turns on by itself at 15 % on the battery: a dimmer screen, off after 15 s."
            }
            reborn_core::BatterySaver::On => {
                "A dimmer screen, off after 15 s, and no animation. The music is unchanged."
            }
        }
        .into(),
    );
    page
}

/// The skin picker: Reborn's own look first, then every installed skin.
fn theme(ui: &Ui, m: &AppModel) -> Page {
    let light = crate::theme::REBORN_LIGHT;
    let mut rows = vec![
        row("Reborn", "theme_set:", "").with_kind(RowKind::Check(m.settings.theme.is_empty())),
        row("Reborn Light", &format!("theme_set:{light}"), "")
            .with_kind(RowKind::Check(m.settings.theme == light)),
    ];
    for skin in &ui.themes {
        // A skin's swatch says more than its author; only a problem is told.
        // A skin that can't be used stays selectable: Select shows the whole reason (#161).
        let detail = skin
            .problem
            .as_ref()
            .map(|_| "Can't be used · Select for why".to_owned())
            .unwrap_or_default();
        rows.push(
            row(&skin.name, &format!("theme_set:{}", skin.id), detail)
                .with_kind(RowKind::Check(m.settings.theme == skin.id)),
        );
    }
    let mut page = Page::rows(rows);
    page.status = Some(if ui.themes.is_empty() {
        "Copy a skin folder into Skins on Internal Storage or the SD card.".into()
    } else {
        "Add skins by copying their folder into Skins on Internal Storage or the SD card.".into()
    });
    page
}

/// Wi-Fi and Bluetooth before the owner's one-time firmware copy (Y2Linux 49+):
/// what to do, while it installs, and when the file was not the right one.
fn radio_firmware(m: &AppModel, radio: &str) -> Option<Page> {
    use reborn_core::platform::RadioFirmware;
    let s = &m.platform.snapshot;
    let how = if s.firmware_in_internal {
        "Connect the player to a computer and copy system.img from the Innioasis Y2 firmware package into the Firmware folder on Internal Storage."
    } else {
        "Connect the player to a computer and copy system.img from the Innioasis Y2 firmware package to the Firmware drive."
    };
    Some(match s.radio_firmware {
        RadioFirmware::Missing if s.firmware_no_space => Page::hero(
            "Not Enough Space for That File",
            "Use system.img from the Innioasis zip (about 520 MB), or copy it into a folder named Firmware on the SD card.",
        ),
        RadioFirmware::Missing => Page::hero(format!("{radio} Needs the Radio Firmware"), how),
        RadioFirmware::Installing => Page::hero(
            "Installing the Radio Firmware…",
            "This takes a few seconds. Wi-Fi and Bluetooth start by themselves.",
        ),
        RadioFirmware::Failed => Page::hero(
            "That File Isn't the Y2 Firmware",
            "Use system.img from the Innioasis Y2 firmware package (v3.2.0). Delete the copied file and copy the right one.",
        ),
        RadioFirmware::Ready | RadioFirmware::Unknown => return None,
    })
}

fn wifi(ui: &Ui) -> Page {
    let w = &ui.wifi;
    if !w.available {
        return Page::hero(
            "Wi-Fi Is Starting…",
            "Wi-Fi becomes available a few seconds after the player starts.",
        );
    }
    if !w.powered {
        return Page::hero(
            "Wi-Fi Is Off",
            "Turn it on to sync the clock and get updates.",
        )
        .with_rows(vec![
            row("Wi-Fi", "wifi_power", "").with_kind(RowKind::Toggle(false))
        ]);
    }
    let mut rows = vec![row("Wi-Fi", "wifi_power", "").with_kind(RowKind::Toggle(true))];
    let connected = w.status.network();
    let checking = w
        .join
        .as_ref()
        .filter(|j| j.outcome == crate::WifiJoinOutcome::Checking)
        .map(|j| j.ssid.as_str());
    for n in &w.networks {
        let state = if checking == Some(n.ssid.as_str()) {
            // Tried before it is saved (Y2Reborn #20).
            if n.saved_id.is_some() || !n.security.password() {
                "Connecting…".into()
            } else {
                "Checking password…".into()
            }
        } else if w.problem == Some(WifiProblem::WrongPassword)
            && w.problem_network.as_deref() == Some(n.ssid.as_str())
        {
            "Wrong password".into()
        } else if connected == Some(n.ssid.as_str()) && w.problem.is_some() {
            "Couldn't Connect".into()
        } else if connected == Some(n.ssid.as_str()) {
            match &w.status {
                WifiStatus::Connecting(_) => "Connecting…".into(),
                WifiStatus::GettingAddress(_) => "Getting network address…".into(),
                WifiStatus::NoInternet(_) => "Connected · No internet".into(),
                _ => "Connected".into(),
            }
        } else {
            network_detail(n)
        };
        let key = match n.saved_id {
            Some(id) => format!("saved:{id}"),
            None => format!("ssid:{}", n.ssid),
        };
        rows.push(disabled(row(&n.ssid, &key, state), n.security.joinable()));
    }
    // A network that is not broadcast never shows above (Y2Reborn #61).
    rows.push(row("Other Network…", "wifi_other", ""));
    let scanning = w.scan.active();
    rows.push(disabled(
        row(
            if scanning {
                "Searching…"
            } else {
                "Search Again"
            },
            "wifi_scan",
            "",
        ),
        !scanning,
    ));
    let mut page = Page::rows(rows);
    page.status = wifi_status_line(ui);
    page
}

/// Saved, Secured, Open or why it can't be joined (Y2Linux #91); bars show the signal (UI v4).
fn network_detail(n: &NetworkView) -> String {
    use reborn_core::platform::{NetworkSecurity as Security, UnsupportedSecurity as Why};
    match (n.saved_id.is_some(), n.security) {
        (_, Security::Unsupported(Why::Wpa3)) => "WPA3 only · Not supported".into(),
        (_, Security::Unsupported(Why::Login)) => "Needs a login · Not supported".into(),
        (_, Security::Unsupported(Why::Wep)) => "WEP · Not supported".into(),
        (_, Security::Unsupported(Why::Other)) => "Unsupported security".into(),
        (true, _) if !n.visible => "Saved · Not in range".into(),
        (true, _) => "Saved".into(),
        (false, Security::Password) => "Secured".into(),
        (false, Security::Open) => "Open".into(),
    }
}

pub fn wifi_status_line(ui: &Ui) -> Option<String> {
    let w = &ui.wifi;
    if let Some(problem) = w.problem {
        let name = w
            .status
            .network()
            .or(w.problem_network.as_deref())
            .map(|n| format!(" to {n}"))
            .unwrap_or_default();
        return Some(match problem {
            WifiProblem::WrongPassword => {
                format!("Couldn't connect{name}. Check the password and try again.")
            }
            WifiProblem::NoAddress => {
                "Connected to Wi-Fi, but couldn't get a network address.".into()
            }
            WifiProblem::NoInternetNames => {
                "Network connected, but internet name lookup isn't working.".into()
            }
            WifiProblem::NetworkNotFound => "Network not found. Move closer and try again.".into(),
            WifiProblem::Other => format!("Couldn't connect{name}. Try again."),
        });
    }
    match w.scan {
        reborn_core::RadioScan::Starting | reborn_core::RadioScan::Scanning => {
            Some("Searching for networks…".into())
        }
        reborn_core::RadioScan::Complete { found: 0 } => {
            Some("No networks found. Move closer to your router and search again.".into())
        }
        reborn_core::RadioScan::Failed { .. } => Some("Couldn't search. Try again.".into()),
        _ => None,
    }
}

fn bluetooth(ui: &Ui, m: &AppModel) -> Page {
    let b = &ui.bluetooth;
    if !b.available {
        return Page::hero(
            "Bluetooth Is Starting…",
            "Bluetooth becomes available a few seconds after the player starts.",
        );
    }
    if !b.powered {
        return Page::hero(
            "Bluetooth Is Off",
            "Turn it on to listen with wireless headphones.",
        )
        .with_rows(vec![
            row("Bluetooth", "bt_power", "").with_kind(RowKind::Toggle(false))
        ]);
    }
    let mut rows = vec![row("Bluetooth", "bt_power", "").with_kind(RowKind::Toggle(true))];
    let mut devices: Vec<&BluetoothDeviceView> = b.devices.iter().collect();
    devices.sort_by_key(|d| (!d.connected, !d.saved_pairing()));
    for d in devices {
        rows.push(row(
            &d.name,
            &format!("bt_device:{}", d.path),
            d.description(),
        ));
    }
    let scanning = b.scan.active();
    rows.push(disabled(
        row(
            if scanning {
                "Searching…"
            } else {
                "Search for Devices"
            },
            "bt_scan",
            "",
        ),
        !scanning,
    ));
    if !b.codec_choices.is_empty() {
        rows.push(
            row(
                "Sound Quality",
                "bt_codecs",
                m.settings.codec_preference.label(),
            )
            .with_kind(RowKind::Chevron),
        );
    }
    let quality = m.platform.snapshot.bluetooth_quality;
    let mut page = Page::rows(rows);
    page.status = if quality.pending_restart {
        Some("Saved. It applies when nothing plays; headphones reconnect once.".into())
    } else if let Some(problem) = &b.problem {
        Some(problem.clone())
    } else {
        match b.scan {
            // A search also leaves the player visible for 2 minutes (y2-radiod), for a car
            // that pairs from its side (Y2Linux #116).
            reborn_core::RadioScan::Starting | reborn_core::RadioScan::Scanning => Some(format!(
                "Searching… Put your headphones in pairing mode. A car can find this player \
                     as “{}” for 2 minutes.",
                b.name.as_deref().unwrap_or("Y2Linux")
            )),
            reborn_core::RadioScan::Complete { found: 0 } => {
                Some("No devices found. Put your headphones in pairing mode.".into())
            }
            _ if b.devices.is_empty() => Some(
                "No Bluetooth audio device connected. Pair a device to listen wirelessly.".into(),
            ),
            _ => None,
        }
    };
    page
}

/// Bluetooth > Sound Quality (Settings v2; it was in the service menu): the codec to prefer and
/// each codec's quality and Auto Rate the headphones offer.
fn codec_rows(ui: &Ui, m: &AppModel) -> Vec<Item> {
    let b = &ui.bluetooth;
    let quality = m.platform.snapshot.bluetooth_quality;
    let mut rows: Vec<Item> = vec![];
    if !b.codec_choices.is_empty() {
        rows.push(row(
            "Codec Preference",
            "codec_preference",
            m.settings.codec_preference.label(),
        ));
    }
    // SBC has one quality (standard); XQ and XQ+ went with Y2Reborn #123.
    let sbc_abr = quality.sbc_abr_supported && b.sbc_quality_available;
    if let Some(abr) = quality.requested_sbc_abr.filter(|_| sbc_abr) {
        rows.push(disabled(
            row("SBC Auto Rate", "sbc_abr", on_off(abr)),
            m.platform.busy.is_none(),
        ));
    }
    if b.codec_choices.contains(&reborn_core::CodecPreference::Aac) {
        if quality.aac_supported {
            if let Some(q) = quality.requested_aac {
                rows.push(disabled(
                    row("AAC Quality", "aac_quality", q.label()),
                    m.platform.busy.is_none(),
                ));
            }
        }
        if quality.aac_abr_supported {
            if let Some(abr) = quality.requested_aac_abr {
                rows.push(disabled(
                    row("AAC Auto Rate", "aac_abr", on_off(abr)),
                    m.platform.busy.is_none(),
                ));
            }
        }
    }
    if b.codec_choices
        .contains(&reborn_core::CodecPreference::Ldac)
    {
        if quality.ldac_supported {
            if let Some(q) = quality.requested_quality {
                rows.push(disabled(
                    row("LDAC Quality", "ldac_quality", q.label()),
                    m.platform.busy.is_none(),
                ));
            }
        }
        if quality.abr_supported {
            if let Some(abr) = quality.requested_abr {
                rows.push(disabled(
                    row("LDAC Auto Rate", "ldac_abr", on_off(abr)),
                    m.platform.busy.is_none(),
                ));
            }
        }
    }
    rows
}

fn pc_transfer(m: &AppModel) -> Page {
    let free = free_text(&m.platform.snapshot.storage.internal);
    let page = if m.library.scanning && m.platform.snapshot.usb != UsbTransfer::Copying {
        Page::hero(
            "Refreshing Music…",
            "Your music will appear when the scan finishes.",
        )
    } else {
        match m.platform.snapshot.usb {
            UsbTransfer::Ready => Page::hero(
                "USB File Transfer",
                "Open Y2 on your computer to copy music.",
            ),
            UsbTransfer::Copying => Page::hero(
                "Copying Files…",
                "Keep the cable connected until your computer finishes.",
            ),
            UsbTransfer::Developer => Page::hero(
                "Advanced USB Transfer",
                "Use your configured file-transfer client to copy music.",
            ),
            UsbTransfer::Starting => {
                Page::hero("Preparing PC Transfer…", "Keep the USB cable connected.")
            }
            UsbTransfer::Error => Page::hero(
                "File Transfer Interrupted",
                "Check storage space. Reconnect the USB cable and retry the copy.",
            ),
            UsbTransfer::Disconnected => Page::hero(
                "Connect to a Computer",
                "Connect Y2 to a computer with a USB cable to transfer music.",
            ),
            UsbTransfer::Unknown => Page::hero(
                "Checking Connection…",
                "Connect Y2 to a computer with a USB cable to transfer music.",
            ),
        }
    };
    // The SD card is a drive of its own on the computer (SD Card as a USB Stick).
    let page = if m.platform.snapshot.storage.sd == SdCard::OnComputer {
        page.fact("SD Card", "A drive on the computer")
    } else {
        page
    };
    match free {
        Some(free) => page.fact("Internal Storage", free),
        None => page,
    }
    .with_rows(vec![Item::new("Scan for Music", "scan_library")])
}

/// Settings > Library: your music, where it is kept, and where your listening goes (owner,
/// 9.2.10: Scan for Music sat in Storage, Last.fm at the top).
/// Last.fm's row: the account, the log file, or Off.
fn lastfm_summary(ui: &Ui, m: &AppModel) -> String {
    match &ui.lastfm.user {
        Some(user) => user.clone(),
        None if m.settings.scrobble_log => "Log file".to_owned(),
        None => "Off".to_owned(),
    }
}

/// The hidden service menu: everything an owner or developer needs that a
/// listener does not. Reached by tapping the version in About & Updates.
fn system(ui: &Ui, m: &AppModel) -> Page {
    let s = &m.platform.snapshot;
    let _ = ui;
    let mut rows: Vec<Item> = vec![];
    rows.extend(vec![
        row("Sleep", "sleep", "Pause and rest the player"),
        row(
            "Storage",
            "storage",
            free_text(&s.storage.internal).unwrap_or_default(),
        ),
        // Software Update is System's sub-page (9.2.10); "update" opens System.
        row("Software Update", "software_update", update_row_summary(m)),
        row("About", "about", short_version(reborn_core::VERSION)),
        row("Reset & Maintenance", "maintenance", ""),
        row(
            "Remote Access",
            "wifi_ssh",
            if ui.wifi_ssh.enabled {
                ui.wifi_ssh.address.as_str()
            } else {
                "Off"
            },
        )
        .with_kind(RowKind::Chevron),
        row(
            "Diagnostics",
            "diagnostics",
            match s.health {
                HealthLevel::Degraded => "Needs attention",
                HealthLevel::Failed => "Problem detected",
                _ => "",
            },
        ),
        Item::new("Restart", "confirm:reboot"),
        Item::new("Power Off", "confirm:power_off"),
    ]);
    Page::rows(rows)
}

pub fn battery_summary(m: &AppModel) -> String {
    let b = m.platform.battery;
    let state = match b.charging {
        ChargingState::Charging => "Charging",
        ChargingState::Full => "Fully charged",
        ChargingState::OnBattery | ChargingState::Unknown => "",
    };
    match (b.percent, state) {
        (Some(p), "") => format!("{p}%"),
        (Some(p), s) => format!("{p}% · {s}"),
        (None, s) => s.into(),
    }
}

fn battery(m: &AppModel) -> Page {
    let b = m.platform.battery;
    let page = match b.level {
        LowBattery::Low => Page::hero("Low Battery", "Connect a charger soon."),
        LowBattery::Critical => Page::hero(
            "Battery Critically Low",
            "Connect a charger now. The player turns off to protect the battery.",
        ),
        LowBattery::ShuttingDown => Page::hero("Shutting Down", "The battery is empty."),
        LowBattery::Normal => Page::default(),
    };
    let page = match b.percent {
        Some(p) => page.fact(
            if b.estimated {
                "Estimated Charge"
            } else {
                "Charge"
            },
            format!("{p}%"),
        ),
        None => page,
    };
    // Automatic says when it has turned the saver on.
    let saver = match m.settings.battery_saver {
        reborn_core::BatterySaver::Automatic if m.battery_saver_active() => "On now",
        choice => choice.label(),
    };
    page.fact(
        "Status",
        match b.charging {
            ChargingState::Charging => "Charging",
            ChargingState::Full => "Fully charged",
            ChargingState::OnBattery => "On battery",
            ChargingState::Unknown => "Checking…",
        },
    )
    .with_rows(vec![
        row("Battery Saver", "battery_saver", saver).with_kind(RowKind::Chevron),
        row("Battery & Sleep", "standby", "").with_kind(RowKind::Chevron),
    ])
}

pub(crate) fn eq_frequency(hz: f32) -> String {
    if hz >= 1_000. {
        format!("{} kHz", hz / 1_000.)
    } else {
        format!("{hz:.0} Hz")
    }
}

/// The headphone profiles on the storage, the one playing checked; a saved
/// profile whose file is gone stays listed.
fn eq_profiles(ui: &Ui, m: &AppModel) -> Page {
    let playing = m
        .settings
        .eq_profile
        .as_ref()
        .filter(|_| m.settings.eq_profile_on)
        .map(|p| p.name.as_str());
    let mut rows: Vec<Item> = ui
        .eq_profiles
        .iter()
        .enumerate()
        .map(|(index, file)| {
            row(&file.name, &format!("eq_profile_file:{index}"), "")
                .with_kind(RowKind::Check(playing == Some(file.name.as_str())))
        })
        .collect();
    if let Some(name) = playing.filter(|n| !ui.eq_profiles.iter().any(|f| f.name == *n)) {
        rows.insert(
            0,
            row(name, "eq_profile_saved", "Saved").with_kind(RowKind::Check(true)),
        );
    }
    let mut page = Page::rows(rows);
    page.status = Some(
        "More: AutoEQ ParametricEQ.txt files in an EQ folder on Internal Storage or the SD card."
            .into(),
    );
    page
}

fn equalizer(ui: &Ui, m: &AppModel) -> Page {
    if m.navigation.filter == "profile" {
        return eq_profiles(ui, m);
    }
    if m.navigation.filter == "custom" {
        let defaults = reborn_core::flat_eq_bands();
        let bands = if m.settings.eq_bands.is_empty() {
            &defaults
        } else {
            &m.settings.eq_bands
        };
        let mut rows = vec![];
        rows.extend(bands.iter().take(8).enumerate().map(|(index, band)| {
            row(
                &eq_frequency(band.frequency_hz),
                &format!("eq_band:{index}"),
                format!("{:+.0} dB", band.gain_db),
            )
        }));
        rows.push(Item::new("Reset to Flat", "eq_reset"));
        return Page::rows(rows);
    }
    let profile = m.settings.eq_profile_on && m.settings.eq_profile.is_some();
    let current = if profile { "" } else { eq_preset_name(m) };
    let mut rows: Vec<Item> = EQ_PRESETS
        .iter()
        .map(|(name, key, _)| {
            row(name, &format!("eq_preset:{key}"), "").with_kind(RowKind::Check(current == *name))
        })
        .collect();
    rows.push(
        row("Custom", "eq_custom", "").with_kind(if current == "Custom" {
            RowKind::Check(true)
        } else {
            RowKind::Chevron
        }),
    );
    rows.push(
        row("Headphone Profile", "eq_profile", "").with_kind(if profile {
            RowKind::Check(true)
        } else {
            RowKind::Chevron
        }),
    );
    Page::rows(rows)
}

fn sleep(m: &AppModel) -> Page {
    let s = m.platform.snapshot.sleep;
    let (title, body) = match s.phase {
        SleepPhase::SleepRequested | SleepPhase::SleepPreparing => ("Preparing to Sleep…", "The player is checking that it can sleep safely."),
        SleepPhase::Sleeping => ("Sleeping", "Press Power to wake the player."),
        SleepPhase::Waking => ("Waking…", "Restoring your player."),
        SleepPhase::Restored => ("Ready", match s.wake {
            WakeReason::Power => "The Power button woke your player.",
            WakeReason::Rtc => "The wake timer woke your player.",
            WakeReason::Unknown => "Your player is awake again.",
        }),
        SleepPhase::RestoreFailed => ("Wake Needs Attention", "Save your place and restart the player. Diagnostics has the last sleep result."),
        SleepPhase::SleepRefused => ("Player Stayed Awake", match s.problem {
            Some(SleepProblem::ChargerActive) => "Sleep needs the charger disconnected, so Power turned off the screen instead.",
            Some(SleepProblem::PlaybackActive) => "Pause music before putting the player to sleep. Power can turn off the screen while music plays.",
            Some(SleepProblem::QualificationPending) => "Sleep is not available yet, so Power turned off the screen instead. You can also power off.",
            Some(SleepProblem::Busy) => "The player is finishing another task. Try again when it finishes.",
            _ => "The player could not sleep safely. Try again or power off.",
        }),
        SleepPhase::Awake => ("Sleep", "Power sleeps the player when music is paused. During playback, it turns off the screen."),
    };
    let busy = m.platform.busy.is_some()
        || matches!(
            s.phase,
            SleepPhase::SleepRequested
                | SleepPhase::SleepPreparing
                | SleepPhase::Sleeping
                | SleepPhase::Waking
        );
    Page::hero(title, body).with_rows(vec![
        disabled(Item::new("Sleep Now", "task:sleep"), !busy),
        Item::new("Turn Off Screen", "screen_off"),
        Item::new("Power Off", "confirm:power_off"),
    ])
}

pub fn free_text(v: &VolumeSpace) -> Option<String> {
    match (v.free_bytes, v.total_bytes) {
        (Some(free), Some(total)) if total > 0 => Some(format!(
            "{} free of {}",
            human_bytes(free),
            human_bytes(total)
        )),
        (Some(free), _) => Some(format!("{} free", human_bytes(free))),
        _ => None,
    }
}

/// What the computer connection is doing; empty without a cable.
fn usb_summary(m: &AppModel) -> &'static str {
    match m.platform.snapshot.usb {
        UsbTransfer::Ready => "Ready",
        UsbTransfer::Copying => "Copying Files…",
        UsbTransfer::Developer => "Advanced Transfer",
        UsbTransfer::Starting => "Preparing…",
        UsbTransfer::Error => "Reconnect cable",
        UsbTransfer::Disconnected | UsbTransfer::Unknown => "",
    }
}

fn storage(m: &AppModel) -> Page {
    let s = &m.platform.snapshot;
    if !s.observed {
        return Page::hero("Checking Storage…", "This takes a moment.");
    }
    let internal = &s.storage.internal;
    let mut page = match internal.state {
        VolumeState::AlmostFull => Page::hero(
            "Storage Almost Full",
            "Remove some music using a computer to keep the library up to date.",
        ),
        VolumeState::LowSpace => Page::hero(
            "Storage Running Low",
            "Remove some music using a computer when convenient.",
        ),
        VolumeState::ReadOnly | VolumeState::Error => Page::hero(
            "Storage Problem",
            "Internal storage can't be written. Restart the player.",
        ),
        _ => Page::default(),
    };
    // Scan for Music is Library's (9.2.10).
    // The computer page opens by itself when a cable is connected; Storage
    // leads back to it only while one is (UI v4: no idle "From a Computer").
    if !usb_summary(m).is_empty() {
        page.rows.push(
            row("From a Computer", "pc_transfer", usb_summary(m)).with_kind(RowKind::Chevron),
        );
    }
    // Y2Linux sets Internal Storage up by itself at start; a real library on
    // the old storage waits for the listener (it is erased).
    use reborn_core::platform::InternalSetup;
    if let InternalSetup::Waiting { files, bytes } = s.internal_setup {
        page.rows.push(
            row(
                "Set Up Internal Storage",
                "confirm:internal_setup",
                if files == 0 {
                    // The platform could not read the old storage (nothing to copy off).
                    "Old storage can't be read".to_owned()
                } else {
                    format!(
                        "{} old {} · {}",
                        files,
                        if files == 1 { "file" } else { "files" },
                        reborn_core::platform::human_bytes(bytes)
                    )
                },
            )
            .with_kind(RowKind::Chevron),
        );
    }
    // Y2Linux 8.27: a card whose check found errors plays read-only; the
    // owner may repair it here (it can shorten or remove damaged files).
    if s.storage.sd.repairable() {
        page.rows.push(
            row(
                "Repair SD Card",
                "confirm:sd_repair",
                match s.storage.sd {
                    SdCard::NeedsRepair => "Not playing · Has errors",
                    SdCard::Unchecked(_) => "Not checked yet · Playing only",
                    _ => "Has errors · Playing only",
                },
            )
            .with_kind(RowKind::Chevron),
        );
    }
    // The SD card as a drive on a computer instead of a second Music Transfer storage
    // (Y2Linux docs/planning/SD-DISK-MODE-PLAN.md); only on a platform that has it.
    if let Some(on) = s.sd_disk {
        page.rows
            .push(row("SD Card as a USB Stick", "sd_disk", "").with_kind(RowKind::Toggle(on)));
    }
    page = page.fact(
        "Internal Storage",
        match s.internal_setup {
            InternalSetup::Pending(wait) => crate::views_settings::pending_note(wait).into(),
            InternalSetup::Running => "Setting up…".into(),
            InternalSetup::Waiting { .. } => "Not set up · Old files kept".into(),
            _ => free_text(internal).unwrap_or_else(|| "Checking…".into()),
        },
    );
    page = page.fact(
        "SD Card",
        match &s.storage.sd {
            SdCard::Ready(space) => free_text(space).unwrap_or_else(|| "Ready".into()),
            SdCard::Absent => "No SD card".into(),
            SdCard::Error => "SD card error · Reinsert the card".into(),
            SdCard::NeedsRepair => "Needs repair · Check it on a computer".into(),
            SdCard::CheckTimedOut => "Check took too long · Insert it again".into(),
            SdCard::ReadOnly(_) => "Has errors · Playing only".into(),
            SdCard::Unchecked(_) => "Not checked · Playing only".into(),
            SdCard::OnComputer => "On the computer · Eject it there".into(),
            SdCard::Unknown => "Checking…".into(),
        },
    );
    page
}

/// The Software Update row's summary: the fork's notice while official updates are off.
fn update_row_summary(m: &AppModel) -> String {
    if reborn_core::OFFICIAL_UPDATES {
        update_summary(m)
    } else {
        reborn_core::UPDATES_OFF_TEXT.into()
    }
}

pub fn update_summary(m: &AppModel) -> String {
    let s = &m.platform.snapshot;
    // The live record also covers a download Reborn found running after a restart.
    if m.platform.busy.is_some_and(PlatformTask::is_update_stage)
        || s.update.phase == UpdatePhase::Downloading
    {
        return match &m.platform.download {
            Some(l) if l.verifying => format!("Checking · {}%", (l.fraction() * 100.) as u32),
            Some(l) => format!("Downloading · {}%", (l.fraction() * 100.) as u32),
            None => "Downloading…".into(),
        };
    }
    if m.platform.busy == Some(PlatformTask::UpdateCheck) {
        return "Working…".into();
    }
    match &s.update.phase {
        UpdatePhase::UpToDate => "Up to date".into(),
        UpdatePhase::Available { .. } => "Update available".into(),
        UpdatePhase::ReadyToInstall => "Ready to install".into(),
        UpdatePhase::Installing => "Finishing…".into(),
        UpdatePhase::Restoring => "Restore pending".into(),
        _ => String::new(),
    }
}

/// "1.0.0-beta.6.3" reads as "1.0 Beta 6.3", "1.0.0" as "1.0", and a
/// development build "1.0.0-platform-v1-power-final-candidate.35" as "1.0.0 (35)".
pub fn short_version(version: &str) -> String {
    let release = |base: &str| {
        base.strip_suffix(".0")
            .filter(|b| b.contains('.'))
            .unwrap_or(base)
            .to_owned()
    };
    if let Some((base, beta)) = version.split_once("-beta.") {
        let numbered = beta
            .split('.')
            .all(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
        if numbered {
            return format!("{} Beta {beta}", release(base));
        }
    }
    if !version.contains('-') && version.split('.').count() == 3 {
        return release(version);
    }
    match (version.split('-').next(), version.rsplit('.').next()) {
        (Some(base), Some(build))
            if version.contains('-') && build.chars().all(|c| c.is_ascii_digit()) =>
        {
            format!("{base} ({build})")
        }
        _ => version.to_owned(),
    }
}

/// Software Update is System's page of that name (`Screen::Update` with this filter).
pub(crate) const SOFTWARE_UPDATE: &str = "software";
/// The filter of `Screen::Bluetooth` that is its Sound Quality page.
pub(crate) const BT_CODECS: &str = "codecs";

/// A settings page that is another page's sub-page (its screen and filter, so a session saved on
/// it reads in older versions): Customize's pages and pickers, System's Software Update.
pub(crate) fn sub_page(key: &str) -> Option<(Screen, String)> {
    match key {
        "standby" => Some((Screen::Battery, "standby".into())),
        "software_update" => Some((Screen::Update, SOFTWARE_UPDATE.into())),
        "bt_codecs" => Some((Screen::Bluetooth, BT_CODECS.into())),
        _ => crate::customize::opens(key).map(|filter| (Screen::Customize, filter)),
    }
}

/// Settings > System: the player itself (owner, 9.2.10: About & Updates grew Error Reports, the
/// version and a reset; the clock sat in Display).
fn system_menu(ui: &Ui, m: &AppModel) -> Page {
    let mut rows = vec![
        row("Software Update", "software_update", update_row_summary(m))
            .with_kind(RowKind::Chevron),
    ];
    // The player's Bluetooth name (#217), when the platform tells it: Settings v2 took it out of
    // About, where nobody looked for it.
    if let Some(name) = &ui.bluetooth.name {
        rows.push(row("Name", "device_name", name));
    }
    // #53: a player without Wi-Fi keeps the time set here; the time zone is on its page.
    rows.push(
        row("Date & Time", "date_time", crate::date_time::summary(ui, m))
            .with_kind(RowKind::Chevron),
    );
    if let Some(reports) = &m.platform.snapshot.reports {
        rows.push(
            row(
                "Error Reports",
                "error_reports",
                match reports.enabled {
                    _ if !reports.upload => "",
                    Some(true) => "On",
                    Some(false) => "Off",
                    None => "Not Set",
                },
            )
            .with_kind(RowKind::Chevron),
        );
    }
    rows.push(
        row(
            "Remote Access",
            "wifi_ssh",
            if ui.wifi_ssh.enabled {
                ui.wifi_ssh.address.as_str()
            } else {
                "Off"
            },
        )
        .with_kind(RowKind::Chevron),
    );
    rows.push(row("Reset & Maintenance", "maintenance", "").with_kind(RowKind::Chevron));
    rows.push(
        row("About", "about", short_version(reborn_core::VERSION)).with_kind(RowKind::Chevron),
    );
    Page::rows(rows)
}

fn standby_page(ui: &Ui, m: &AppModel) -> Page {
    use reborn_core::platform::{SleepPhase, WakeReason};
    let minutes = |n| {
        if n == 0 {
            "Never".to_owned()
        } else {
            format!("{n} min")
        }
    };
    let time = |s: u64| {
        if s < 60 {
            format!("{s}s")
        } else {
            format!("{}h {}m", s / 3600, s / 60 % 60)
        }
    };
    let policy = m.settings.standby;
    let sleep = &m.platform.snapshot.sleep;
    let status = match sleep.phase {
        SleepPhase::SleepRefused => "Refused",
        SleepPhase::RestoreFailed => "Wake failed",
        SleepPhase::Restored => "Restored",
        SleepPhase::SleepPreparing | SleepPhase::SleepRequested => "Preparing",
        SleepPhase::Sleeping => "Asleep",
        SleepPhase::Waking => "Waking",
        SleepPhase::Awake => "Awake",
    };
    let mut rows = vec![
        row(
            "Battery",
            "charge_level",
            m.platform
                .battery
                .percent
                .map_or_else(|| "—".into(), |p| format!("{p}%")),
        ),
        row(
            "Auto Shutdown",
            "standby_off",
            if policy.shutdown_hours == 0 {
                "Never".to_owned()
            } else {
                format!("{}h asleep", policy.shutdown_hours)
            },
        ),
        row(
            "End Idle Cast",
            "standby_cast",
            minutes(policy.cast_minutes),
        ),
        row(
            "Headset Hold",
            "standby_headset",
            if policy.headset_minutes == 0 {
                "Off".to_owned()
            } else {
                minutes(policy.headset_minutes)
            },
        ),
        row("Sleep status", "sleep_status", status),
        row(
            "Keeps awake",
            "sleep_hold",
            ui.standby_blocker.unwrap_or("None"),
        ),
        row(
            "Last wake",
            "sleep_wake",
            match sleep.wake {
                WakeReason::Power => "Power",
                WakeReason::Rtc => "Alarm",
                WakeReason::Unknown => "—",
            },
        ),
    ];
    if let Some(hold) = &ui.playback_hold {
        rows.push(row("Last playback", "last_playback_hold", hold.clone()));
    }
    if let Some(s) = &ui.sleep_stats {
        if let Some((asleep, awake)) = s.last {
            rows.push(row("Last sleep", "last_sleep", time(asleep)));
            rows.push(row("Awake during", "sleep_awake", time(awake)));
            rows.push(row(
                "Est. drain",
                "sleep_drain",
                s.drain_tenths.map_or_else(
                    || "Need 3h".into(),
                    |n| format!("{}.{:01} mA", n / 10, n % 10),
                ),
            ));
        }
        rows.push(row("Asleep this boot", "sleep_total", time(s.asleep)));
        rows.push(row("Dark idle", "dark_idle", time(s.idle)));
        rows.push(row("Dark playback", "dark_playing", time(s.dark_playing)));
        rows.push(row(
            "Top awake reason",
            "sleep_cause",
            s.main_hold.unwrap_or("—"),
        ));
    } else {
        rows.push(row("Sleep history", "sleep_history", "Pending"));
    }
    if let Some(hold) = &ui.previous_playback_hold {
        rows.push(row(
            "Prev. playback",
            "previous_playback_hold",
            hold.clone(),
        ));
    }
    if let Some(s) = &ui.previous_sleep_stats {
        rows.push(row(
            "Previous boot",
            "previous_sleep",
            if s.asleep == 0 {
                "No sleep".to_owned()
            } else {
                format!("{} asleep", time(s.asleep))
            },
        ));
        rows.push(row("Prev. dark idle", "previous_idle", time(s.idle)));
        rows.push(row(
            "Prev. dark playback",
            "previous_playing",
            time(s.dark_playing),
        ));
        rows.push(row(
            "Prev. awake reason",
            "previous_reason",
            s.main_hold.unwrap_or("—"),
        ));
        if let Some((asleep, awake)) = s.last {
            rows.push(row("Prev. last sleep", "previous_last", time(asleep)));
            rows.push(row("Prev. awake during", "previous_awake", time(awake)));
            if let Some(n) = s.drain_tenths {
                rows.push(row(
                    "Prev. est. drain",
                    "previous_drain",
                    format!("{}.{:01} mA", n / 10, n % 10),
                ));
            }
        }
    }
    Page::rows(rows)
}

/// While a report is made: no rows (nothing to press); the view draws the
/// live progress (`views_settings::report_progress`), this hero is its text.
pub(crate) fn report_preparing(m: &AppModel) -> Option<Page> {
    matches!(
        m.platform.busy,
        Some(PlatformTask::ReportSend | PlatformTask::ReportSave(..))
    )
    .then(|| {
        Page::hero(
            "Preparing the Report…",
            "The player collects its logs and removes personal details. This takes about ten seconds.",
        )
    })
}

/// About & Updates > Error Reports (Y2Linux ERROR-REPORTS-PLAN): the switch,
/// what is sent, a report now, the install ID and the last report. Until the
/// platform uploads, only Save Report: a file on storage the owner sends.
fn error_reports(m: &AppModel) -> Page {
    let upload = m
        .platform
        .snapshot
        .reports
        .as_ref()
        .is_some_and(|r| r.upload);
    if m.navigation.filter == "info" {
        return if upload {
            Page::hero(
                "What Is Sent",
                "The player's logs, settings and hardware details. Never your music, names, \
                 Wi-Fi, Bluetooth or accounts. Sent encrypted over Wi-Fi, kept 180 days.",
            )
        } else {
            Page::hero(
                "What Is Saved",
                "The player's logs, settings and hardware details. Never your music, names, \
                 Wi-Fi, Bluetooth or accounts. Attach the file to an issue on GitHub.",
            )
        };
    }
    if let Some(page) = report_preparing(m) {
        return page;
    }
    let Some(r) = &m.platform.snapshot.reports else {
        let mut page = Page::rows(vec![
            row("What Is Sent", "report_info", "").with_kind(RowKind::Chevron)
        ]);
        page.status = Some("Checking…".into());
        return page;
    };
    let idle = m.platform.busy.is_none();
    if m.navigation.filter == "save" {
        if r.destinations.is_empty() {
            return Page::hero(
                "No Storage Available",
                "Internal Storage and the SD card can't be written right now.",
            );
        }
        return Page::rows(
            r.destinations
                .iter()
                .map(|d| {
                    disabled(
                        row(d.label(), &format!("report_dest:{}", d.argument()), ""),
                        idle,
                    )
                })
                .collect(),
        );
    }
    let save = disabled(
        row("Save Report", "report_save", "").with_kind(RowKind::Chevron),
        idle,
    );
    let saved = r.last.as_ref().filter(|l| l.state == "saved").map(|l| {
        format!(
            "Last report saved to {}, Error Reports folder.",
            l.destination.map_or("storage", |d| d.label())
        )
    });
    if !upload {
        let mut page = Page::rows(vec![
            save,
            row("What Is Saved", "report_info", "").with_kind(RowKind::Chevron),
        ]);
        page.status = Some(saved.unwrap_or_else(|| {
            "Saves the logs to Internal Storage or the SD card for you to send.".into()
        }));
        return page;
    }
    let on = r.enabled == Some(true);
    let mut rows = vec![
        disabled(
            row("Send Error Reports", "report_toggle", "").with_kind(RowKind::Toggle(on)),
            idle,
        ),
        row("What Is Sent", "report_info", "").with_kind(RowKind::Chevron),
        disabled(row("Send Report Now", "report_send", ""), on && idle),
        save,
    ];
    if let Some(id) = r.short_id().filter(|_| on) {
        rows.push(disabled(
            row("Install ID", "confirm:report_new_id", id),
            idle,
        ));
    }
    let mut page = Page::rows(rows);
    page.status = Some(match (&r.last, on) {
        _ if saved.is_some() => saved.unwrap_or_default(),
        (_, false) => "Off: nothing is collected or sent.".into(),
        (None, true) => "On: a report is made when something goes wrong.".into(),
        (Some(last), true) => {
            let what = report_trigger_label(&last.trigger);
            match last.state.as_str() {
                "sent" => format!("Last report ({what}) sent."),
                // Refused by the receiver, or still unsent after three days.
                "dropped" => format!("Last report ({what}) couldn't be sent."),
                "failed" => format!("Last report ({what}) couldn't be sent yet."),
                _ if r.queued > 1 => {
                    format!("Last report ({what}) waiting to send, {} in all.", r.queued)
                }
                _ => format!("Last report ({what}) waiting to send."),
            }
        }
    });
    page
}

/// What an automatic or manual report was about, in plain words.
fn report_trigger_label(trigger: &str) -> &'static str {
    match trigger {
        "manual" => "sent by you",
        "kernel_crash" => "system crash",
        "kernel_warning" => "system warning",
        "unclean_restart" => "unexpected restart",
        "reborn_crash" => "player app crash",
        "reborn_failure" => "player app problem",
        "update_failure" => "update problem",
        "sleep_failure" => "sleep problem",
        "radio_failure" => "Wi-Fi or Bluetooth problem",
        "display_failure" => "display problem",
        "storage_error" => "storage problem",
        _ => "problem",
    }
}

/// Software Update, with the Update Notifications toggle (Y2Reborn #97) under every page that
/// has something to choose (none while a check, download or install runs).
fn update_status(ui: &Ui, m: &AppModel) -> Page {
    let mut page = update_page(ui, m);
    if !page.rows.is_empty() {
        page.rows.push(
            row("Update Notifications", "update_notifications", "")
                .with_kind(RowKind::Toggle(m.settings.update_notifications)),
        );
        // This version's release notes, and whether they open by themselves after an update
        // (Y2Linux #128; off unless turned on).
        page.rows
            .push(row("What's New", "whats_new", "").with_kind(RowKind::Chevron));
        page.rows.push(
            row(
                "Show What's New After Updates",
                "whats_new_after_update",
                "",
            )
            .with_kind(RowKind::Toggle(m.settings.whats_new_after_update)),
        );
    }
    page
}

fn update_page(ui: &Ui, m: &AppModel) -> Page {
    let s = &m.platform.snapshot;
    let u = &s.update;
    let busy = m.platform.busy;
    if busy == Some(PlatformTask::UpdateCheck) {
        return Page::hero("Checking for Updates…", "This takes a moment.");
    }
    if busy.is_some_and(PlatformTask::is_update_stage) || u.phase == UpdatePhase::Downloading {
        return match &m.platform.download {
            Some(l) if l.verifying => Page::hero(
                format!("Checking the Update… {}%", (l.fraction() * 100.) as u32),
                "Making sure the download is complete and genuine.",
            ),
            Some(l) => Page::hero(
                format!("Downloading Update… {}%", (l.fraction() * 100.) as u32),
                "Keep Wi-Fi on.",
            ),
            None => Page::hero("Downloading Update…", "Keep Wi-Fi on."),
        };
    }
    if !s.observed {
        return Page::hero("Software Update", "Checking the installed version…");
    }
    if !s.enabled("ota") {
        return Page::hero(
            "Updates Are Installed with a Computer",
            "Connect the player to a computer to install new software.",
        );
    }
    // Without Wi-Fi a check or a download waited ~30 s for the server; the way to Wi-Fi
    // takes their place (Y2Reborn #96).
    let wifi = || row("Connect to Wi-Fi", "wifi", "Updates need the internet");
    let check = if ui.online() {
        disabled(
            Item::new("Check for Updates", "task:update_check"),
            u.can_check && busy.is_none(),
        )
    } else {
        wifi()
    };
    match &u.phase {
        UpdatePhase::UpToDate => Page::hero(
            "Up to Date",
            match &s.info.release_version {
                Some(v) => format!("{} is the latest version.", short_version(v)),
                None => format!("Reborn {} is the latest version.", reborn_core::VERSION),
            },
        )
        .with_rows(vec![check]),
        // One step (Beta 7.1): Update Now downloads, checks and restarts to
        // install without a second confirmation.
        UpdatePhase::Available { version } => Page::hero(
            "Update Available",
            match u.download_bytes {
                Some(bytes) => format!(
                    "Version {} ({} MB) downloads and installs in one go; the player restarts at the end.",
                    short_version(version),
                    bytes.div_ceil(1_000_000)
                ),
                None => format!(
                    "Version {} downloads and installs in one go; the player restarts at the end.",
                    short_version(version)
                ),
            },
        )
        .with_rows(vec![if ui.online() {
            disabled(
                Item::new("Update Now", "update_now"),
                u.can_download && busy.is_none(),
            )
        } else {
            wifi()
        }]),
        UpdatePhase::ReadyToInstall => Page::hero(
            "Ready to Install",
            match &u.queued_version {
                Some(version) => format!(
                    "Version {} is downloaded. The player restarts to install it. \
                     It takes about a minute.",
                    short_version(version)
                ),
                None => "The player restarts to install. It takes about a minute.".into(),
            },
        )
        .with_rows(vec![
            disabled(
                Item::new("Install Now", "update_install"),
                u.can_install && busy.is_none(),
            ),
            disabled(
                Item::new("Cancel Update", "confirm:update_cancel"),
                u.can_cancel && busy.is_none(),
            ),
        ]),
        UpdatePhase::Installing => Page::hero(
            "Finishing the Update…",
            "The new version is checking itself. This takes a minute.",
        ),
        UpdatePhase::Restoring => Page::hero(
            "Restoring the Previous Version",
            "The update didn't start properly. Turn the player off, then press Power.",
        ),
        UpdatePhase::Checking | UpdatePhase::Downloading => {
            Page::hero("Working…", "This takes a moment.")
        }
        UpdatePhase::Failed(problem) => match problem {
            // Also after a wake while Wi-Fi was still reconnecting: it may be on.
            UpdateProblem::NeedsNetwork => Page::hero(
                "Couldn't Reach the Update Server",
                "Make sure Wi-Fi is connected, then check again.",
            )
            .with_rows(if ui.online() {
                vec![Item::new("Wi-Fi", "wifi"), check]
            } else {
                vec![check]
            }),
            UpdateProblem::NoUpdateSource | UpdateProblem::NeedsComputer => Page::hero(
                "Updates Are Installed with a Computer",
                "Connect the player to a computer to install new software.",
            ),
            UpdateProblem::NotEnoughSpace => Page::hero(
                "Not Enough Space for the Update",
                match u.space_needed_mb {
                    Some(mb) => format!(
                        "The player cleared what it could, but the update needs {mb} MB of system space. Your music is not affected. Connect the player to a computer to update."
                    ),
                    None => "The player cleared what it could. Your music is not affected. Connect the player to a computer to update.".into(),
                },
            )
            .with_rows(vec![check]),
            UpdateProblem::NeedsCharge => Page::hero(
                "Connect the Charger",
                "Installing needs the charger or at least half a battery.",
            )
            .with_rows(vec![check]),
            UpdateProblem::VerificationFailed => Page::hero(
                "Update Couldn't Be Verified",
                "Nothing was changed on your player.",
            )
            .with_rows(vec![check]),
            UpdateProblem::Other => Page::hero(
                "Update Didn't Finish",
                "Nothing was changed on your player.",
            )
            .with_rows(vec![check]),
        },
        UpdatePhase::Unknown => Page::hero(
            "Software Update",
            "See whether a newer version is available.",
        )
        .with_rows(vec![check]),
    }
}

fn track_info(m: &AppModel, tracks: &[Track]) -> Page {
    let track = m
        .navigation
        .filter
        .parse::<usize>()
        .ok()
        .and_then(|i| tracks.get(i))
        .or_else(|| m.current());
    let Some(t) = track else {
        return Page::hero(
            "Song Not Found",
            "It may be on an SD card that was removed.",
        );
    };
    let format = match (t.codec.is_empty(), t.sample_rate) {
        (true, _) => String::new(),
        (false, 0) => t.codec.to_uppercase(),
        (false, rate) => format!("{} · {}", t.codec.to_uppercase(), khz(rate)),
    };
    // "MP3 · 44.1 kHz · 320 kbps" (Y2Linux #87).
    let format = match crate::views_playing::bitrate_label(t) {
        Some(rate) if !format.is_empty() => format!("{format} · {rate}"),
        _ => format,
    };
    let location = m
        .sources
        .iter()
        .find(|s| s.id == t.source_id)
        .map(|s| match s.kind {
            MediaSource::Internal => "Internal Storage",
            MediaSource::SdCard(_) => "SD Card",
        })
        .unwrap_or("");
    let mut page = Page::default()
        .fact("Title", crate::track_title(t))
        .fact("Artist", crate::names_or_unknown(&t.artist))
        .fact("Album", crate::display_or_unknown(&t.album))
        .fact("Length", crate::components::time(t.duration_ms));
    if !format.is_empty() {
        page = page.fact("Format", format);
    }
    page = page.fact("File", reborn_core::redact::url_secrets(&t.filename));
    if !location.is_empty() {
        page = page.fact("Location", location);
    }
    page
}

pub fn khz(rate: u32) -> String {
    if rate.is_multiple_of(1000) {
        format!("{} kHz", rate / 1000)
    } else {
        format!("{:.1} kHz", rate as f32 / 1000.)
    }
}
