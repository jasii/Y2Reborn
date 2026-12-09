//! Immich photo lists and slideshow viewer with live thumbnails.
use crate::{
    canvas::{Canvas, Icon, Moving},
    components::{self, initials_tile},
    immich::cover_address,
    navidrome_browse::Load,
    pages,
    screens::screen_title,
    text::Face,
    theme::{color, WIDTH},
    views_system, Item, Ui,
};
use reborn_core::{AppModel, Screen, Track};

const ROW_H: f32 = 53.;
const ROWS: usize = 6;

pub fn screen(c: &mut Canvas, ui: &Ui, m: &AppModel, tracks: &[Track], interactive: bool) {
    let page = pages::page(ui, m, tracks);
    match m.screen {
        Screen::ImmichList if page.hero.is_none() => list(c, ui, m, &page.rows, interactive),
        Screen::ImmichViewer => viewer(c, ui, m, &page.rows, interactive),
        _ => views_system::page(c, ui, m, tracks, interactive),
    }
}

fn cover(c: &mut Canvas, ui: &Ui, asset_id: Option<&str>, label: &str, x: f32, y: f32, size: f32) {
    if let Some(id) = asset_id.filter(|s| !s.is_empty()) {
        let (key, address) = cover_address(id);
        if ui.thumb_resident(key) {
            c.draw.push(reborn_graphics::Quad {
                tex: reborn_graphics::Tex::Thumb(key),
                ..reborn_graphics::Quad::rect(x, y, size, size, color::TEXT)
            });
            return;
        }
        ui.want_logo(key, &address);
    }
    initials_tile(c, label, x, y, size);
}

fn tile(c: &mut Canvas, ui: &Ui, row: &Item, x: f32, y: f32, accent: u32) {
    if row.key == "im_slideshow_here" {
        components::icon_tile(c, x, y, 38., 8., accent, Icon::Play, 18.);
        return;
    }
    if let Some(rest) = row.key.strip_prefix("im_album:") {
        let album_id = rest.split('\u{1f}').next().unwrap_or(rest);
        let thumb = match &ui.immich.albums {
            Load::Ready(albums) => albums
                .iter()
                .find(|a| a.id == album_id)
                .and_then(|a| a.thumb_id.as_deref()),
            _ => None,
        };
        cover(c, ui, thumb, &row.label, x, y, 38.);
        return;
    }
    if let Some(rest) = row.key.strip_prefix("im_photo:") {
        if let Some((list_key, idx_str)) = rest.split_once('\u{1f}') {
            let idx = idx_str.parse::<usize>().ok();
            let asset_id = idx.and_then(|i| match ui.immich.lists.get(list_key) {
                Some(Load::Ready(assets)) => assets.get(i).map(|a| a.id.as_str()),
                _ => None,
            });
            cover(c, ui, asset_id, &row.label, x, y, 38.);
            return;
        }
    }
    initials_tile(c, &row.label, x, y, 38.);
}

fn list(c: &mut Canvas, ui: &Ui, m: &AppModel, rows: &[Item], interactive: bool) {
    let accent = ui.accent();
    components::status_bar(c, ui, m, &screen_title(m), true);
    let focus = m.navigation.focus.min(rows.len().saturating_sub(1));
    let first = components::list_window(m, focus, ROWS);
    let (from, shown) = components::scroll_rows(ui, first, ROWS, rows.len());
    let rows_start = c.draw.len();
    for (i, row) in rows.iter().enumerate().skip(from).take(shown) {
        let y = 38. + (i as f32 - first as f32) * ROW_H;
        let selected = interactive && i == focus;
        if selected {
            components::focus_row(c, 10., y + 1., WIDTH - 24., ROW_H - 3.);
        }
        tile(c, ui, row, 20., y + 7., accent);
        let tint = if row.enabled { color::TEXT } else { color::DIM };
        let face = if selected { Face::S15 } else { Face::R15 };
        if row.secondary.is_empty() {
            c.text_mid(72., y + ROW_H / 2., 320., &row.label, face, tint);
        } else {
            c.text_mid(72., y + 18., 320., &row.label, face, tint);
            c.text_mid(72., y + 36., 320., &row.secondary, Face::R11, color::MUTED);
        }
        if row.key.starts_with("im_album:") {
            c.icon(Icon::Chevron, WIDTH - 36., y + ROW_H / 2., 16., color::DIM);
        }
    }
    c.mark_moving(Moving::List {
        start: rows_start,
        end: c.draw.len(),
        top: 38.,
        bottom: 38. + ROWS as f32 * ROW_H,
        row_h: ROW_H,
        first,
    });
    if rows.len() > ROWS {
        components::scroll_rail(c, 44., 286., first, rows.len(), ROWS, accent);
    }
}

fn viewer(c: &mut Canvas, ui: &Ui, m: &AppModel, rows: &[Item], interactive: bool) {
    components::status_bar(c, ui, m, &screen_title(m), true);
    let ss = &ui.immich.slideshow;
    let cur = ss.assets.get(ss.index);
    let title = cur.map_or("Slideshow", |a| a.title.as_str());
    let size = 112.;
    components::cover_shadow(c, 24., 48., size);
    cover(c, ui, cur.map(|a| a.id.as_str()), title, 24., 48., size);
    let pos = if ss.assets.is_empty() {
        String::new()
    } else {
        format!("Photo {} of {}", ss.index + 1, ss.assets.len())
    };
    let status = if ss.paused { "Paused" } else { "Playing (10s)" };
    c.text_mid(152., 62., WIDTH - 172., title, Face::S15, color::TEXT);
    c.text_mid(
        152.,
        92.,
        WIDTH - 172.,
        &ss.target_name,
        Face::R11,
        color::MUTED,
    );
    c.text_mid(
        152.,
        116.,
        WIDTH - 172.,
        &format!("{pos} · {status}"),
        Face::R11,
        color::DIM,
    );

    let focus = m.navigation.focus.min(rows.len().saturating_sub(1));
    let row_h = 34.;
    let top = 176.;
    for (i, row) in rows.iter().enumerate().take(4) {
        let y = top + i as f32 * row_h;
        let selected = interactive && i == focus;
        if selected {
            components::focus_row(c, 14., y + 1., WIDTH - 28., row_h - 2.);
        }
        let face = if selected { Face::S15 } else { Face::R15 };
        c.text_mid(26., y + row_h / 2., 240., &row.label, face, color::TEXT);
        if !row.secondary.is_empty() {
            c.text_mid_right(
                WIDTH - 26.,
                y + row_h / 2.,
                &row.secondary,
                Face::R11,
                color::MUTED,
            );
        }
    }
}
