//! Immich photo browsing, slideshow, and casting pages.

use crate::navidrome_browse::Load;
use crate::pages::{self, Page};
use crate::{AppModel, Item, RowKind, Screen, Ui};
use reborn_core::video_cast::{CastTarget, CastTargetKind};

fn row(label: impl Into<String>, key: impl Into<String>, secondary: impl Into<String>) -> Item {
    Item::new(label, key).with_secondary(secondary)
}

pub fn page(ui: &Ui, m: &AppModel) -> Page {
    match m.screen {
        Screen::ImmichRoot => root(ui, m),
        Screen::ImmichList => list(ui, m, &m.navigation.filter),
        Screen::ImmichViewer => viewer(ui),
        Screen::ImmichTargets => targets(ui),
        _ => Page::default(),
    }
}

fn root(ui: &Ui, m: &AppModel) -> Page {
    if !ui.immich.signed_in {
        return pages::no_account("Immich");
    }
    let target_name = ui
        .immich
        .target
        .as_ref()
        .map_or("Choose a device", |t| t.name.as_str());
    let ss_on = if m.settings.immich_charging_screensaver {
        match &m.settings.immich_screensaver_album {
            Some(album) => format!("On · {}", album.name),
            None => "On".into(),
        }
    } else {
        "Off".into()
    };
    let mut rows = vec![
        row("Recent Photos", "im_recent", "").with_kind(RowKind::Chevron),
        row("Favorites", "im_favorites", "").with_kind(RowKind::Chevron),
        row("Albums", "im_albums", "").with_kind(RowKind::Chevron),
        row("Videos", "im_videos", "").with_kind(RowKind::Chevron),
        row("Play On", "im_targets", target_name).with_kind(RowKind::Chevron),
        row(
            "Casting Mode",
            "im_cast_mode",
            m.settings.immich_cast_mode.label(),
        ),
        row("Charging Screensaver", "im_screensaver", ss_on).with_kind(RowKind::Chevron),
        row(
            "Screensaver Order",
            "im_screensaver_order",
            m.settings.immich_screensaver_order.label(),
        ),
    ];
    if ui.immich.slideshow.active {
        rows.push(
            row(
                format!("Playing on {}", ui.immich.slideshow.target_name),
                "im_slideshow_here",
                "Slideshow",
            )
            .with_kind(RowKind::Chevron),
        );
        rows.push(row("Stop Casting", "im_ss_stop", ""));
    }
    Page::rows(rows)
}

fn list(ui: &Ui, m: &AppModel, filter: &str) -> Page {
    let key = filter.split('\u{1f}').next().unwrap_or(filter);
    if key == "albums" || key == "ss_albums" {
        let picking_ss = key == "ss_albums";
        let chosen_id = m
            .settings
            .immich_screensaver_album
            .as_ref()
            .map(|a| a.id.as_str());
        return match &ui.immich.albums {
            Load::Loading => Page::busy("Loading…", "Asking Immich for albums."),
            Load::Failed(why) => pages::read_failed("Couldn't Reach Immich", why, "im_retry"),
            Load::Ready(albums) if albums.is_empty() => {
                Page::hero("No Albums", "Your Immich library has no albums.")
            }
            Load::Ready(albums) => Page::rows(
                albums
                    .iter()
                    .map(|a| {
                        let count = crate::components::count(a.count as usize, "photo", "photos");
                        let detail = if picking_ss && chosen_id == Some(a.id.as_str()) {
                            format!("{count} · Selected")
                        } else {
                            count
                        };
                        let item_key = if picking_ss {
                            format!("im_ss_album:{}\u{1f}{}", a.id, a.name)
                        } else {
                            format!("im_album:{}\u{1f}{}", a.id, a.name)
                        };
                        let r = row(&a.name, item_key, detail);
                        if picking_ss {
                            r
                        } else {
                            r.with_kind(RowKind::Chevron)
                        }
                    })
                    .collect(),
            ),
        };
    }
    match ui.immich.lists.get(key) {
        None | Some(Load::Loading) => Page::busy("Loading…", "Fetching photos from Immich."),
        Some(Load::Failed(why)) => pages::read_failed("Couldn't Reach Immich", why, "im_retry"),
        Some(Load::Ready(assets)) if assets.is_empty() => Page::hero(
            if key == "videos" {
                "No Videos"
            } else {
                "No Photos"
            },
            if key == "videos" {
                "This list has no videos."
            } else {
                "This list has no photos."
            },
        ),
        Some(Load::Ready(assets)) => {
            let photo_count = assets.iter().filter(|a| !a.is_video).count();
            let mut rows = Vec::new();
            if photo_count > 0 {
                rows.push(row(
                    "Start Slideshow",
                    "im_slideshow_here",
                    crate::components::count(photo_count, "photo", "photos"),
                ));
            }
            rows.extend(assets.iter().enumerate().map(|(i, a)| {
                let mut detail = a.date.clone();
                if a.is_video {
                    detail = if detail.is_empty() {
                        "Video".into()
                    } else {
                        format!("{detail} · Video")
                    };
                }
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

/// A screen a slideshow can show on: Chromecast and AirPlay, not a Plex player.
fn shows_photos(target: &CastTarget) -> bool {
    matches!(
        target.kind,
        CastTargetKind::Chromecast | CastTargetKind::AirPlay
    )
}

fn targets(ui: &Ui) -> Page {
    let wifi = || row("Connect to Wi-Fi", "svc_wifi", "").with_kind(RowKind::Chevron);
    match &ui.immich.targets {
        Load::Loading => Page::busy("Searching…", "Looking for Chromecast and AirPlay screens."),
        Load::Failed(why) => {
            Page::failed("Couldn't List Screens", why.clone()).with_rows(vec![wifi()])
        }
        Load::Ready(list) if !list.iter().any(shows_photos) => Page::hero(
            "No Screens Found",
            "Make sure your Chromecast or AirPlay TV is on the same Wi-Fi.",
        )
        .with_rows(vec![wifi()]),
        Load::Ready(list) => {
            let current = ui.immich.target.as_ref().map(|t| t.id.as_str());
            let mut rows = Vec::new();
            if let Some(t) = &ui.immich.target {
                rows.push(row("Clear Selection", "im_target_clear", &t.name));
            }
            rows.extend(list.iter().filter(|t| shows_photos(t)).map(|t| {
                let mark = if current == Some(t.id.as_str()) {
                    format!("{} \u{b7} Selected", t.client)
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
        row("Stop Casting", "im_ss_stop", ""),
    ];
    Page::hero(
        title,
        format!("Playing on {} \u{b7} {}", ss.target_name, pos),
    )
    .with_rows(rows)
}
