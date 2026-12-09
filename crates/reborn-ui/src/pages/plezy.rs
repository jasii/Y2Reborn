//! Plezy Remote pages: host list with connection state and actions, and the D-pad screen.

use crate::pages::Page;
use crate::plezy::ACTIONS;
use crate::{AppModel, Item, RowKind, Screen, Ui};
use reborn_core::video_cast::PlezyLink;

fn row(label: impl Into<String>, key: impl Into<String>, secondary: impl Into<String>) -> Item {
    Item::new(label, key).with_secondary(secondary)
}

pub fn page(ui: &Ui, m: &AppModel) -> Page {
    match m.screen {
        Screen::PlezyHosts => hosts(ui),
        Screen::PlezyRemote => pad(ui),
        _ => Page::default(),
    }
}

fn status(link: &PlezyLink) -> String {
    match link {
        PlezyLink::Idle => "Not connected".into(),
        PlezyLink::Searching => "Signing in to your account…".into(),
        PlezyLink::Connecting(name) => format!("Connecting to {name}…"),
        PlezyLink::Connected(name) => format!("Connected to {name}"),
        PlezyLink::Failed(why) => why.clone(),
    }
}

fn hosts(ui: &Ui) -> Page {
    let link = &ui.plex.plezy_link;
    let mut rows = Vec::new();
    if matches!(link, PlezyLink::Connected(_)) {
        rows.push(row("D-pad", "pz_pad", status(link)).with_kind(RowKind::Chevron));
        rows.extend(
            ACTIONS
                .iter()
                .map(|(key, label, _)| row(*label, format!("pz_cmd:{key}"), "")),
        );
        rows.push(row("Disconnect", "pz_disconnect", ""));
    }
    rows.extend(ui.plex.plezy_hosts.iter().map(|h| {
        row(&h.name, format!("pz_host:{}", h.id), &h.platform).with_kind(RowKind::Chevron)
    }));
    if rows.is_empty() {
        let body = match link {
            PlezyLink::Failed(why) => why.clone(),
            PlezyLink::Searching => status(link),
            _ => "Open Plezy on your TV or computer and turn on Companion Remote hosting. \
                  It must use the same Plex Home or Jellyfin user."
                .into(),
        };
        return Page::hero("Looking for Plezy…", body).with_rows(vec![row(
            "Search Again",
            "pz_rescan",
            "",
        )]);
    }
    rows.push(row("Search Again", "pz_rescan", status(link)));
    Page::rows(rows)
}

fn pad(ui: &Ui) -> Page {
    let name = ui
        .plex
        .plezy_host
        .as_ref()
        .map_or("Plezy", |h| h.name.as_str());
    Page::hero(
        name,
        format!(
            "{}\nWheel: up/down · Prev/Next: left/right · Center: select · Menu: back · \
             Hold Menu: leave",
            status(&ui.plex.plezy_link)
        ),
    )
}
