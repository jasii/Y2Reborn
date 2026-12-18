//! Jellyfin remote/cast pages: Root, List, Item, Targets, and Remote Control.

use crate::navidrome_browse::Load;
use crate::pages::{self, Page};
use crate::{AppModel, Item, RowKind, Screen, Ui};
use reborn_core::video_cast::{ticks_clock, MediaItem, MediaKind, RecentList};

fn row(label: impl Into<String>, key: impl Into<String>, secondary: impl Into<String>) -> Item {
    Item::new(label, key).with_secondary(secondary)
}

pub fn page(ui: &Ui, m: &AppModel) -> Page {
    match m.screen {
        Screen::JellyfinRoot => root(ui, m),
        Screen::JellyfinList => list(ui, m, &m.navigation.filter),
        Screen::JellyfinItem => item_page(ui, m, &m.navigation.filter),
        Screen::JellyfinTargets => targets(ui),
        Screen::JellyfinRemote => remote(ui),
        _ => Page::default(),
    }
}

fn root(ui: &Ui, m: &AppModel) -> Page {
    if !ui.jf.signed_in {
        return pages::no_account("Jellyfin");
    }
    let mut rows = vec![
        row(
            "Continue Watching",
            "jf_continue",
            if !ui.online() {
                "Offline"
            } else if ui.jf.continue_stale {
                "Refresh failed · Retry"
            } else {
                ""
            },
        )
        .with_kind(RowKind::Chevron),
        row("Libraries", "jf_libraries", "").with_kind(RowKind::Chevron),
        row("Search", "svc_search", "").with_kind(RowKind::Chevron),
    ];
    rows.extend(
        RecentList::ALL
            .into_iter()
            .filter(|list| m.settings.jellyfin_row_shown(list.key()))
            .map(|list| {
                row(list.title(), format!("jf_recent:{}", list.key()), "")
                    .with_kind(RowKind::Chevron)
            }),
    );
    rows.extend(play_on_rows(ui, m));
    rows.push(row("Customize", "jf_customize", "").with_kind(RowKind::Chevron));
    Page::rows(rows)
}

/// Where videos play: the chosen device, and what plays there now with Stop Casting.
fn play_on_rows(ui: &Ui, m: &AppModel) -> Vec<Item> {
    let target_name = ui
        .jf
        .target
        .as_ref()
        .map(|t| t.name.as_str())
        .or_else(|| ui.cast_receiver(m).map(|d| d.name.as_str()))
        .unwrap_or("Choose a device");
    let mut rows = vec![row("Play On", "jf_targets", target_name).with_kind(RowKind::Chevron)];
    let remote = &ui.jf.remote;
    if remote.active {
        let state = if remote.paused { "Paused" } else { "Playing" };
        rows.push(
            row(
                format!("Playing on {}", remote.target_name),
                "jf_remote",
                format!("{} \u{b7} {state}", remote.title),
            )
            .with_kind(RowKind::Chevron),
        );
        rows.push(row("Stop Casting", "jf_stop", ""));
    }
    rows
}

/// Which rows the Jellyfin main screen shows: a switch each.
fn customize(m: &AppModel) -> Page {
    // Selecting View cycles List, Cover and the three grid sizes.
    let covers = row("View", "jf_view", m.settings.jellyfin_view().title());
    let rows = RecentList::ALL.into_iter().map(|list| {
        let on = m.settings.jellyfin_row_shown(list.key());
        row(list.title(), format!("jf_show:{}", list.key()), "").with_kind(RowKind::Toggle(on))
    });
    Page::rows(std::iter::once(covers).chain(rows).collect())
}

fn list(ui: &Ui, m: &AppModel, filter: &str) -> Page {
    let key = filter.split('\u{1f}').next().unwrap_or(filter);
    if key == crate::jellyfin::CUSTOMIZE_KEY {
        return customize(m);
    }
    match ui.jf.entries.get(key) {
        None | Some(Load::Loading) => Page::busy("Loading…", "Asking the Jellyfin server."),
        Some(Load::Failed(why)) => pages::read_failed("Couldn't Reach Jellyfin", why, "jf_retry"),
        Some(Load::Ready(items))
            if items.is_empty() && key == "continue" && ui.jf.continue_stale =>
        {
            pages::read_failed("Refresh Failed", "Try again when connected.", "jf_retry")
        }
        Some(Load::Ready(items)) if items.is_empty() => {
            Page::hero("Nothing Here", "This list is empty.")
        }
        Some(Load::Ready(items)) => {
            let series_ctx = key.strip_prefix("series:");
            let mut rows: Vec<Item> = items.iter().map(|it| media_row(it, series_ctx)).collect();
            rows.extend(ui.jf.pages.more_row(&ui.jf.entries, key, "jf_more"));
            Page::rows(rows)
        }
    }
}

pub(super) fn media_row(item: &MediaItem, series_ctx: Option<&str>) -> Item {
    let row_key = media_key(item, series_ctx);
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
    match ui.jf.items.get(id) {
        None | Some(Load::Loading) => Page::busy("Loading…", "Reading item details."),
        Some(Load::Failed(why)) => pages::read_failed("Couldn't Load Item", why, "jf_retry"),
        Some(Load::Ready(item)) => {
            let target_name = ui
                .jf
                .target
                .as_ref()
                .map(|t| t.name.as_str())
                .or_else(|| ui.cast_receiver(m).map(|d| d.name.as_str()))
                .unwrap_or("Choose a device");
            let mut rows = Vec::new();
            if item.resume_ticks > 0 {
                rows.push(row(
                    format!("Resume ({})", item.resume_clock()),
                    format!("jf_resume:{}", item.id),
                    "",
                ));
            }
            rows.push(row(
                "Play from Beginning",
                format!("jf_play:{}", item.id),
                "",
            ));
            rows.push(row("Play On", "jf_targets", target_name).with_kind(RowKind::Chevron));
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
    match &ui.jf.targets {
        Load::Loading => Page::busy("Searching…", "Looking for players on your server."),
        Load::Failed(why) => pages::read_failed("Couldn't List Players", why, "jf_retry"),
        Load::Ready(list) if list.is_empty() => Page::hero(
            "No Players Found",
            "Open Jellyfin on your TV, or use Cast for AirPlay or Chromecast.",
        )
        .with_rows(vec![
            row("Try Again", "jf_retry", ""),
            row("Connect to Wi-Fi", "svc_wifi", "").with_kind(RowKind::Chevron),
        ]),
        Load::Ready(list) => {
            let current = ui.jf.target.as_ref().map(|t| t.id.as_str());
            let mut rows = Vec::new();
            rows.extend(list.iter().map(|t| {
                let mark = if current == Some(t.id.as_str()) {
                    format!("{} \u{b7} Selected", t.client)
                } else {
                    t.client.clone()
                };
                row(&t.name, format!("jf_target:{}", t.id), mark)
            }));
            if let Some(t) = &ui.jf.target {
                rows.push(row("Clear Selection", "jf_target_clear", &t.name));
            }
            Page::rows(rows)
        }
    }
}

fn remote(ui: &Ui) -> Page {
    let r = &ui.jf.remote;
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
    let wheel_mode = if ui.jf.scrub_mode { "Scrub" } else { "Volume" };
    let rows = vec![
        row(
            if r.paused { "Play" } else { "Pause" },
            "jf_play_pause",
            status,
        ),
        row("Skip Forward 30s", "jf_skip_fwd", time.clone()),
        row("Skip Back 15s", "jf_skip_back", ""),
        row(
            "Wheel Mode",
            "jf_toggle_scrub",
            format!("{wheel_mode} · Vol {}%", r.volume),
        ),
        row("Stop Casting", "jf_stop", ""),
    ];
    Page::hero(
        &r.title,
        format!("Playing on {} \u{b7} {}", r.target_name, r.subtitle),
    )
    .with_rows(rows)
}

/// The key that opens an item as browsing does: a library, a series, a season or the item.
pub(crate) fn media_key(item: &MediaItem, series_ctx: Option<&str>) -> String {
    match item.kind {
        Some(MediaKind::Library) => format!("jf_lib:{}\u{1f}{}", item.id, item.title),
        Some(MediaKind::Series) => format!("jf_series:{}\u{1f}{}", item.id, item.title),
        Some(MediaKind::Season) => {
            let sid = item.series_id.as_deref().or(series_ctx).unwrap_or("");
            format!("jf_season:{sid}\u{1f}{}\u{1f}{}", item.id, item.title)
        }
        _ => format!("jf_item:{}\u{1f}{}", item.id, item.title),
    }
}
