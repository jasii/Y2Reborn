//! Plex pages: Root, List, Item, Targets (Plex Companion), and Remote Control.

use crate::navidrome_browse::Load;
use crate::pages::Page;
use crate::{AppModel, Item, RowKind, Screen, Ui};
use reborn_core::video_cast::{ticks_clock, MediaItem, MediaKind, PlexRecent, PLEX_SERVERS_ROW};

fn row(label: impl Into<String>, key: impl Into<String>, secondary: impl Into<String>) -> Item {
    Item::new(label, key).with_secondary(secondary)
}

pub fn page(ui: &Ui, m: &AppModel) -> Page {
    match m.screen {
        Screen::PlexRoot => root(ui, m),
        Screen::PlexList => list(ui, m, &m.navigation.filter),
        Screen::PlexItem => item_page(ui, &m.navigation.filter),
        Screen::PlexTargets => targets(ui),
        Screen::PlexRemote => remote(ui),
        _ => Page::default(),
    }
}

fn root(ui: &Ui, m: &AppModel) -> Page {
    let plezy = row("Plezy Remote", "pz_open", "").with_kind(RowKind::Chevron);
    if !ui.plex.signed_in {
        return Page::hero(
            "Plex",
            "Sign in with Plex in Web Setup, or copy Plex.json to Internal Storage.",
        )
        .with_rows(vec![plezy]);
    }
    let target_name = ui
        .plex
        .target
        .as_ref()
        .map_or("None selected", |t| t.name.as_str());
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
    let mut rows = vec![
        row("Continue Watching", "px_continue", "").with_kind(RowKind::Chevron),
        row("Libraries", "px_libraries", "").with_kind(RowKind::Chevron),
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
    if m.settings.plex_row_shown(PLEX_SERVERS_ROW) {
        rows.push(row("Servers", "px_servers", "").with_kind(RowKind::Chevron));
    }
    rows.extend([
        row("Cast Target", "px_targets", target_name).with_kind(RowKind::Chevron),
        plezy,
        row("Switch User", "px_users", user).with_kind(RowKind::Chevron),
        row(server, "px_reprobe", &ui.plex.reach),
    ]);
    if ui.plex.remote.active {
        let state = if ui.plex.remote.paused {
            "Paused"
        } else {
            "Playing"
        };
        rows.push(
            row(
                "Remote Control",
                "px_remote",
                format!("{} · {state}", ui.plex.remote.title),
            )
            .with_kind(RowKind::Chevron),
        );
        rows.push(row("Stop Casting", "px_stop", &ui.plex.remote.target_name));
    }
    rows.push(row("Customize", "px_customize", "").with_kind(RowKind::Chevron));
    Page::rows(rows)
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
fn servers(items: &[MediaItem]) -> Page {
    Page::rows(
        items
            .iter()
            .map(|s| {
                let key = format!("px_server:{}\u{1f}{}", s.id, s.title);
                row(&s.title, key, &s.subtitle).with_kind(RowKind::Chevron)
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
        None | Some(Load::Loading) => Page::hero("Loading…", "Asking the Plex server."),
        Some(Load::Failed(why)) => Page::hero("Couldn't Reach Plex", why.clone()),
        Some(Load::Ready(items)) if items.is_empty() => {
            Page::hero("Nothing Here", "This list is empty.")
        }
        Some(Load::Ready(items)) if key == PLEX_SERVERS_ROW => servers(items),
        Some(Load::Ready(items)) => {
            let mut rows: Vec<Item> = items.iter().map(media_row).collect();
            rows.extend(ui.plex.pages.more_row(&ui.plex.entries, key, "px_more"));
            Page::rows(rows)
        }
    }
}

fn users(ui: &Ui) -> Page {
    match ui.plex.users.as_ref().unwrap_or(&Load::Loading) {
        Load::Loading => Page::hero("Loading…", "Asking plex.tv for Plex Home users."),
        Load::Failed(why) => Page::hero("Couldn't List Users", why.clone()),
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

fn media_row(item: &MediaItem) -> Item {
    let row_key = media_key(item);
    let detail = if item.resume_ticks > 0 {
        format!("{} · {}", item.subtitle, item.resume_clock())
            .trim_start_matches(" · ")
            .to_owned()
    } else {
        item.subtitle.clone()
    };
    row(&item.title, row_key, detail).with_kind(RowKind::Chevron)
}

fn item_page(ui: &Ui, filter: &str) -> Page {
    let id = filter.split('\u{1f}').next().unwrap_or(filter);
    match ui.plex.items.get(id) {
        None | Some(Load::Loading) => Page::hero("Loading…", "Reading item details."),
        Some(Load::Failed(why)) => Page::hero("Couldn't Load Item", why.clone()),
        Some(Load::Ready(item)) => {
            let target_name = ui
                .plex
                .target
                .as_ref()
                .map_or("Pick a Target", |t| t.name.as_str());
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
            rows.push(row("Cast Target", "px_targets", target_name).with_kind(RowKind::Chevron));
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
        Load::Loading => Page::hero("Searching…", "Looking for Plex Companion players."),
        Load::Failed(why) => Page::hero("Couldn't List Targets", why.clone()),
        Load::Ready(list) if list.is_empty() => Page::hero(
            "No Active Players",
            "Open Plex on your TV, Apple TV, or desktop, then try again. For Plezy, use Plezy Remote.",
        ),
        Load::Ready(list) => {
            let current = ui.plex.target.as_ref().map(|t| t.id.as_str());
            let mut rows = Vec::new();
            if let Some(t) = &ui.plex.target {
                rows.push(row("Disconnect Target", "px_target_clear", &t.name));
            }
            rows.extend(list.iter().map(|t| {
                let mark = if current == Some(t.id.as_str()) {
                    format!("{} · Active", t.client)
                } else {
                    t.client.clone()
                };
                row(&t.name, format!("px_target:{}", t.id), mark)
            }));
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
        "Scrub (±15s)"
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
        row("Stop Casting", "px_stop", &r.target_name),
    ];
    Page::hero(&r.title, format!("{} · {}", r.target_name, r.subtitle)).with_rows(rows)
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
