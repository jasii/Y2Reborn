//! Plex pages: Root, List, Item, Targets (Plex Companion), and Remote Control.

use crate::navidrome_browse::Load;
use crate::pages::{self, Page};
use crate::{AppModel, Item, RowKind, Screen, Ui};
use reborn_core::video_cast::{ticks_clock, MediaItem, MediaKind, PlexRecent, PLEX_SERVERS_ROW};

fn row(label: impl Into<String>, key: impl Into<String>, secondary: impl Into<String>) -> Item {
    Item::new(label, key).with_secondary(secondary)
}

pub fn page(ui: &Ui, m: &AppModel) -> Page {
    match m.screen {
        Screen::PlexRoot => root(ui, m),
        Screen::PlexList => list(ui, m, &m.navigation.filter),
        Screen::PlexItem => item_page(ui, m, &m.navigation.filter),
        Screen::PlexTargets => targets(ui),
        Screen::PlexRemote => remote(ui),
        _ => Page::default(),
    }
}

fn root(ui: &Ui, m: &AppModel) -> Page {
    let plezy =
        row("Plezy Remote", "pz_open", "Only for the Plezy app").with_kind(RowKind::Chevron);
    if !ui.plex.signed_in {
        let mut page = pages::no_account("Plex");
        page.rows.push(plezy);
        return page;
    }
    let mut rows = vec![
        row(
            "Continue Watching",
            "px_continue",
            if !ui.online() {
                "Offline"
            } else if ui.plex.continue_stale {
                "Refresh failed · Retry"
            } else {
                ""
            },
        )
        .with_kind(RowKind::Chevron),
        row("Libraries", "px_libraries", "").with_kind(RowKind::Chevron),
        row("Search", "svc_search", "").with_kind(RowKind::Chevron),
    ];
    rows.extend(
        PlexRecent::ALL
            .into_iter()
            .filter(|list| m.settings.plex_row_shown(list.key()))
            .map(|list| {
                row(list.title(), format!("px_recent:{}", list.key()), "")
                    .with_kind(RowKind::Chevron)
            }),
    );
    rows.extend(play_on_rows(ui, m));
    rows.extend(service_rows(ui, m));
    rows.push(row("Customize", "px_customize", "").with_kind(RowKind::Chevron));
    Page::rows(rows)
}

/// Where videos play: the chosen device, and what plays there now with Stop Casting.
fn play_on_rows(ui: &Ui, m: &AppModel) -> Vec<Item> {
    let target_name = ui
        .plex
        .target
        .as_ref()
        .map(|t| t.name.as_str())
        .or_else(|| ui.cast_receiver(m).map(|d| d.name.as_str()))
        .unwrap_or("Choose a device");
    let mut rows = vec![row("Play On", "px_targets", target_name).with_kind(RowKind::Chevron)];
    let remote = &ui.plex.remote;
    if remote.active {
        let state = if remote.paused { "Paused" } else { "Playing" };
        rows.push(
            row(
                format!("Playing on {}", remote.target_name),
                "px_remote",
                format!("{} \u{b7} {state}", remote.title),
            )
            .with_kind(RowKind::Chevron),
        );
        rows.push(row("Stop Casting", "px_stop", ""));
    }
    rows
}

/// The rows only Plex has: its other servers, the Home user and the server in use.
fn service_rows(ui: &Ui, m: &AppModel) -> Vec<Item> {
    let server = if ui.plex.server_name.is_empty() {
        "Server"
    } else {
        ui.plex.server_name.as_str()
    };
    let user = if ui.plex.user_title.is_empty() {
        "Account owner"
    } else {
        ui.plex.user_title.as_str()
    };
    let mut rows = Vec::new();
    if m.settings.plex_row_shown(PLEX_SERVERS_ROW) {
        rows.push(row("Servers", "px_servers", "").with_kind(RowKind::Chevron));
    }
    rows.push(row("Switch User", "px_users", user).with_kind(RowKind::Chevron));
    rows.push(row(server, "px_reprobe", &ui.plex.reach));
    rows
}

/// Which rows the Plex main screen shows: a switch each.
fn customize(m: &AppModel) -> Page {
    let lists = PlexRecent::ALL.into_iter().map(|l| (l.key(), l.title()));
    let rows = lists
        .chain(std::iter::once((PLEX_SERVERS_ROW, "Servers")))
        .map(|(key, title)| {
            let on = m.settings.plex_row_shown(key);
            row(title, format!("px_show:{key}"), "").with_kind(RowKind::Toggle(on))
        });
    // Selecting View cycles List, Cover and the three grid sizes.
    let covers = row("View", "px_view", m.settings.plex_view().title());
    Page::rows(std::iter::once(covers).chain(rows).collect())
}

/// The account's other servers: each opens its libraries.
fn servers(ui: &Ui, items: &[MediaItem]) -> Page {
    Page::rows(
        items
            .iter()
            .map(|s| {
                let key = format!("px_server:{}\u{1f}{}", s.id, s.title);
                let current = !ui.plex.server_name.is_empty() && s.title == ui.plex.server_name;
                let detail = match (current, s.subtitle.is_empty()) {
                    (true, true) => "In use".to_owned(),
                    (true, false) => format!("In use \u{b7} {}", s.subtitle),
                    (false, _) => s.subtitle.clone(),
                };
                row(&s.title, key, detail).with_kind(RowKind::Chevron)
            })
            .collect(),
    )
}

fn list(ui: &Ui, m: &AppModel, filter: &str) -> Page {
    let key = filter.split('\u{1f}').next().unwrap_or(filter);
    if key == crate::plex::USERS_KEY {
        return users(ui);
    }
    if key == crate::plex::CUSTOMIZE_KEY {
        return customize(m);
    }
    match ui.plex.entries.get(key) {
        None | Some(Load::Loading) => Page::busy("Loading…", "Asking the Plex server."),
        Some(Load::Failed(why)) => pages::read_failed("Couldn't Reach Plex", why, "px_retry"),
        Some(Load::Ready(items))
            if items.is_empty() && key == "continue" && ui.plex.continue_stale =>
        {
            pages::read_failed("Refresh Failed", "Try again when connected.", "px_retry")
        }
        Some(Load::Ready(items)) if items.is_empty() => {
            Page::hero("Nothing Here", "This list is empty.")
        }
        Some(Load::Ready(items)) if key == PLEX_SERVERS_ROW => servers(ui, items),
        Some(Load::Ready(items)) => {
            let mut rows: Vec<Item> = items.iter().map(media_row).collect();
            rows.extend(ui.plex.pages.more_row(&ui.plex.entries, key, "px_more"));
            Page::rows(rows)
        }
    }
}

fn users(ui: &Ui) -> Page {
    match ui.plex.users.as_ref().unwrap_or(&Load::Loading) {
        Load::Loading => Page::busy("Loading…", "Asking Plex for users."),
        Load::Failed(why) => pages::read_failed("Couldn't List Users", why, "px_retry"),
        Load::Ready(list) if list.is_empty() => {
            Page::hero("No Plex Home", "This account has no other users.")
        }
        Load::Ready(list) => Page::rows(
            list.iter()
                .map(|u| {
                    let mut tags = Vec::new();
                    if u.uuid == ui.plex.user_uuid || (ui.plex.user_uuid.is_empty() && u.admin) {
                        tags.push("Active");
                    }
                    if u.protected {
                        tags.push("PIN");
                    }
                    row(&u.title, format!("px_user:{}", u.uuid), tags.join(" · "))
                })
                .collect(),
        ),
    }
}

pub(super) fn media_row(item: &MediaItem) -> Item {
    let row_key = media_key(item);
    let detail = if item.resume_ticks > 0 {
        if item.duration_ticks > item.resume_ticks {
            format!(
                "{} left · {}",
                reborn_core::video_cast::ticks_clock(item.duration_ticks - item.resume_ticks),
                item.subtitle
            )
            .trim_end_matches(" · ")
            .to_owned()
        } else {
            format!("{} · {}", item.subtitle, item.resume_clock())
        }
        .trim_start_matches(" · ")
        .to_owned()
    } else {
        item.subtitle.clone()
    };
    row(&item.title, row_key, detail).with_kind(RowKind::Chevron)
}

fn item_page(ui: &Ui, m: &AppModel, filter: &str) -> Page {
    let id = filter.split('\u{1f}').next().unwrap_or(filter);
    match ui.plex.items.get(id) {
        None | Some(Load::Loading) => Page::busy("Loading…", "Reading item details."),
        Some(Load::Failed(why)) => pages::read_failed("Couldn't Load Item", why, "px_retry"),
        Some(Load::Ready(item)) => {
            let target_name = ui
                .plex
                .target
                .as_ref()
                .map(|t| t.name.as_str())
                .or_else(|| ui.cast_receiver(m).map(|d| d.name.as_str()))
                .unwrap_or("Choose a device");
            let mut rows = Vec::new();
            if item.resume_ticks > 0 {
                rows.push(row(
                    format!("Resume ({})", item.resume_clock()),
                    format!("px_resume:{}", item.id),
                    "",
                ));
            }
            rows.push(row(
                "Play from Beginning",
                format!("px_play:{}", item.id),
                "",
            ));
            rows.push(row("Play On", "px_targets", target_name).with_kind(RowKind::Chevron));
            let body = if item.duration_ticks > 0 {
                format!("{} · {}", item.subtitle, item.duration_clock())
                    .trim_start_matches(" · ")
                    .to_owned()
            } else {
                item.subtitle.clone()
            };
            Page::hero(&item.title, body).with_rows(rows)
        }
    }
}

fn targets(ui: &Ui) -> Page {
    match &ui.plex.targets {
        Load::Loading => Page::busy("Searching…", "Looking for players on your network."),
        Load::Failed(why) => pages::read_failed("Couldn't List Players", why, "px_retry"),
        Load::Ready(list) if list.is_empty() => Page::hero(
            "No Players Found",
            "Open Plex on your TV, or use Cast for AirPlay or Chromecast.",
        )
        .with_rows(vec![
            row("Try Again", "px_retry", ""),
            row("Connect to Wi-Fi", "svc_wifi", "").with_kind(RowKind::Chevron),
        ]),
        Load::Ready(list) => {
            let current = ui.plex.target.as_ref().map(|t| t.id.as_str());
            let mut rows = Vec::new();
            rows.extend(list.iter().map(|t| {
                let mark = if current == Some(t.id.as_str()) {
                    format!("{} \u{b7} Selected", t.client)
                } else {
                    t.client.clone()
                };
                row(&t.name, format!("px_target:{}", t.id), mark)
            }));
            if let Some(t) = &ui.plex.target {
                rows.push(row("Clear Selection", "px_target_clear", &t.name));
            }
            Page::rows(rows)
        }
    }
}

fn remote(ui: &Ui) -> Page {
    let r = &ui.plex.remote;
    let status = if r.paused { "Paused" } else { "Playing" };
    let time = if r.duration_ticks > 0 {
        format!(
            "{} / {}",
            ticks_clock(r.position_ticks),
            ticks_clock(r.duration_ticks)
        )
    } else {
        ticks_clock(r.position_ticks)
    };
    let wheel_mode = if ui.plex.scrub_mode {
        "Scrub"
    } else {
        "Volume"
    };
    let rows = vec![
        row(
            if r.paused { "Play" } else { "Pause" },
            "px_play_pause",
            status,
        ),
        row("Skip Forward 30s", "px_skip_fwd", time),
        row("Skip Back 15s", "px_skip_back", ""),
        row(
            "Wheel Mode",
            "px_toggle_scrub",
            format!("{wheel_mode} · Vol {}%", r.volume),
        ),
        row("Stop Casting", "px_stop", ""),
    ];
    Page::hero(
        &r.title,
        format!("Playing on {} \u{b7} {}", r.target_name, r.subtitle),
    )
    .with_rows(rows)
}

/// The key that opens an item as browsing does: a library, its children or the item.
pub(crate) fn media_key(item: &MediaItem) -> String {
    match item.kind {
        Some(MediaKind::Library) => format!("px_lib:{}\u{1f}{}", item.id, item.title),
        Some(MediaKind::Series | MediaKind::Season) => {
            format!("px_children:{}\u{1f}{}", item.id, item.title)
        }
        _ => format!("px_item:{}\u{1f}{}", item.id, item.title),
    }
}
