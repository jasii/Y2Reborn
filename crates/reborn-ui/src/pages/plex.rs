//! Plex & Plezy Companion pages: Root, List, Item, Targets, and Remote Control.

use crate::navidrome_browse::Load;
use crate::pages::Page;
use crate::{AppModel, Item, RowKind, Screen, Ui};
use reborn_core::video_cast::{ticks_clock, MediaItem, MediaKind};

fn row(label: impl Into<String>, key: impl Into<String>, secondary: impl Into<String>) -> Item {
    Item::new(label, key).with_secondary(secondary)
}

pub fn page(ui: &Ui, m: &AppModel) -> Page {
    match m.screen {
        Screen::PlexRoot => root(ui),
        Screen::PlexList => list(ui, &m.navigation.filter),
        Screen::PlexItem => item_page(ui, &m.navigation.filter),
        Screen::PlexTargets => targets(ui),
        Screen::PlexRemote => remote(ui),
        _ => Page::default(),
    }
}

fn root(ui: &Ui) -> Page {
    if !ui.plex.signed_in {
        return Page::hero(
            "Plex",
            "Copy Plex.json to Internal Storage or the SD card to sign in.",
        );
    }
    let target_name = ui
        .plex
        .target
        .as_ref()
        .map_or("None selected", |t| t.name.as_str());
    let mut rows = vec![
        row("Continue Watching", "px_continue", "").with_kind(RowKind::Chevron),
        row("Libraries", "px_libraries", "").with_kind(RowKind::Chevron),
        row("Cast Target", "px_targets", target_name).with_kind(RowKind::Chevron),
    ];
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
    Page::rows(rows)
}

fn list(ui: &Ui, filter: &str) -> Page {
    let key = filter.split('\u{1f}').next().unwrap_or(filter);
    match ui.plex.entries.get(key) {
        None | Some(Load::Loading) => Page::hero("Loading…", "Asking the Plex server."),
        Some(Load::Failed(why)) => Page::hero("Couldn't Reach Plex", why.clone()),
        Some(Load::Ready(items)) if items.is_empty() => {
            Page::hero("Nothing Here", "This list is empty.")
        }
        Some(Load::Ready(items)) => Page::rows(items.iter().map(media_row).collect()),
    }
}

fn media_row(item: &MediaItem) -> Item {
    let row_key = match item.kind {
        Some(MediaKind::Library) => format!("px_lib:{}\u{1f}{}", item.id, item.title),
        Some(MediaKind::Series | MediaKind::Season) => {
            format!("px_children:{}\u{1f}{}", item.id, item.title)
        }
        _ => format!("px_item:{}\u{1f}{}", item.id, item.title),
    };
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
        Load::Loading => Page::hero("Searching…", "Looking for Plex & Plezy Companion players."),
        Load::Failed(why) => Page::hero("Couldn't List Targets", why.clone()),
        Load::Ready(list) if list.is_empty() => Page::hero(
            "No Active Players",
            "Open Plex or Plezy on your TV, Apple TV, or desktop, then try again.",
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
