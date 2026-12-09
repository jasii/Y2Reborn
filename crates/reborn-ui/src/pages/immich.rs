//! Immich photo browsing, slideshow, and casting pages.

use crate::navidrome_browse::Load;
use crate::pages::Page;
use crate::{AppModel, Item, RowKind, Screen, Ui};

fn row(label: impl Into<String>, key: impl Into<String>, secondary: impl Into<String>) -> Item {
    Item::new(label, key).with_secondary(secondary)
}

pub fn page(ui: &Ui, m: &AppModel) -> Page {
    match m.screen {
        Screen::ImmichRoot => root(ui),
        Screen::ImmichList => list(ui, &m.navigation.filter),
        Screen::ImmichViewer => viewer(ui),
        Screen::ImmichTargets => targets(ui),
        _ => Page::default(),
    }
}

fn root(ui: &Ui) -> Page {
    if !ui.immich.signed_in {
        return Page::hero(
            "Immich",
            "Configure Immich in Settings → Library → Web Setup or copy Immich.json.",
        );
    }
    let target_name = ui
        .immich
        .target
        .as_ref()
        .map_or("None selected", |t| t.name.as_str());
    let ss_on = if ui.immich.charging_screensaver {
        "On"
    } else {
        "Off"
    };
    let mut rows = vec![
        row("Recent Photos", "im_recent", "").with_kind(RowKind::Chevron),
        row("Favorites", "im_favorites", "").with_kind(RowKind::Chevron),
        row("Albums", "im_albums", "").with_kind(RowKind::Chevron),
        row("Cast Target", "im_targets", target_name).with_kind(RowKind::Chevron),
        row("Charging Screensaver", "im_screensaver", ss_on),
    ];
    if ui.immich.slideshow.active {
        rows.push(
            row(
                "Active Slideshow",
                "im_slideshow_here",
                &ui.immich.slideshow.target_name,
            )
            .with_kind(RowKind::Chevron),
        );
        rows.push(row(
            "Stop Casting",
            "im_ss_stop",
            &ui.immich.slideshow.target_name,
        ));
    }
    Page::rows(rows)
}

fn list(ui: &Ui, filter: &str) -> Page {
    let key = filter.split('\u{1f}').next().unwrap_or(filter);
    if key == "albums" {
        return match &ui.immich.albums {
            Load::Loading => Page::hero("Loading…", "Asking Immich for albums."),
            Load::Failed(why) => Page::hero("Couldn't Reach Immich", why.clone()),
            Load::Ready(albums) if albums.is_empty() => {
                Page::hero("No Albums", "Your Immich library has no albums.")
            }
            Load::Ready(albums) => Page::rows(
                albums
                    .iter()
                    .map(|a| {
                        row(
                            &a.name,
                            format!("im_album:{}\u{1f}{}", a.id, a.name),
                            crate::components::count(a.count as usize, "photo", "photos"),
                        )
                        .with_kind(RowKind::Chevron)
                    })
                    .collect(),
            ),
        };
    }
    match ui.immich.lists.get(key) {
        None | Some(Load::Loading) => Page::hero("Loading…", "Fetching photos from Immich."),
        Some(Load::Failed(why)) => Page::hero("Couldn't Reach Immich", why.clone()),
        Some(Load::Ready(assets)) if assets.is_empty() => {
            Page::hero("No Photos", "This list has no photos.")
        }
        Some(Load::Ready(assets)) => {
            let mut rows = vec![row(
                "Start Slideshow",
                "im_slideshow_here",
                crate::components::count(assets.len(), "photo", "photos"),
            )];
            rows.extend(assets.iter().enumerate().map(|(i, a)| {
                let mut detail = a.date.clone();
                if a.is_favorite {
                    detail = if detail.is_empty() {
                        "★".into()
                    } else {
                        format!("{detail} · ★")
                    };
                }
                row(&a.title, format!("im_photo:{key}\u{1f}{i}"), detail)
            }));
            Page::rows(rows)
        }
    }
}

fn targets(ui: &Ui) -> Page {
    match &ui.immich.targets {
        Load::Loading => Page::hero("Searching…", "Looking for Chromecast and AirPlay screens."),
        Load::Failed(why) => Page::hero("Couldn't List Targets", why.clone()),
        Load::Ready(list) if list.is_empty() => Page::hero(
            "No Screens Found",
            "Make sure your Chromecast or AirPlay TV is on the same Wi-Fi.",
        ),
        Load::Ready(list) => {
            let current = ui.immich.target.as_ref().map(|t| t.id.as_str());
            let mut rows = Vec::new();
            if let Some(t) = &ui.immich.target {
                rows.push(row("Disconnect Target", "im_target_clear", &t.name));
            }
            rows.extend(list.iter().map(|t| {
                let mark = if current == Some(t.id.as_str()) {
                    format!("{} · Active", t.client)
                } else {
                    t.client.clone()
                };
                row(&t.name, format!("im_target:{}", t.id), mark)
            }));
            Page::rows(rows)
        }
    }
}

fn viewer(ui: &Ui) -> Page {
    let ss = &ui.immich.slideshow;
    let cur = ss.assets.get(ss.index);
    let title = cur.map_or("Slideshow", |a| a.title.as_str());
    let pos = if ss.assets.is_empty() {
        String::new()
    } else {
        format!("Photo {} of {}", ss.index + 1, ss.assets.len())
    };
    let status = if ss.paused { "Paused" } else { "Playing (10s)" };
    let rows = vec![
        row(
            if ss.paused {
                "Resume Slideshow"
            } else {
                "Pause Slideshow"
            },
            "im_ss_pause",
            status,
        ),
        row("Next Photo", "im_ss_next", pos.clone()),
        row("Previous Photo", "im_ss_prev", ""),
        row("Stop Casting", "im_ss_stop", &ss.target_name),
    ];
    Page::hero(title, format!("{} · {}", ss.target_name, pos)).with_rows(rows)
}
