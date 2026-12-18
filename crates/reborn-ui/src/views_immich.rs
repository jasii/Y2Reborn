//! Immich photo lists and slideshow viewer with live thumbnails.
use crate::{
    canvas::{Canvas, Icon, Moving},
    components::{self, tinted_tile},
    immich::cover_address,
    navidrome_browse::Load,
    pages,
    screens::screen_title,
    text::{self, Face},
    theme::{color, HEIGHT, WIDTH},
    views_system, Item, Ui,
};
use reborn_core::{AppModel, Screen, Track};

const ROW_H: f32 = 53.;
const ROWS: usize = 6;

pub fn screen(c: &mut Canvas, ui: &Ui, m: &AppModel, tracks: &[Track], interactive: bool) {
    if m.screen == Screen::ImmichList {
        if let Some(rows) = ui.window(m) {
            return grid(c, ui, m, &rows, interactive);
        }
    }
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
        if components::service_fallback(c, ui, Some(key), (x, y, size, size)) {
            return;
        }
    } else if components::service_fallback(c, ui, None, (x, y, size, size)) {
        return;
    }
    tinted_tile(c, label, x, y, size);
}

/// The asset behind an `im_photo:<list>\u{1f}<idx>` row, once its list is loaded.
pub(crate) fn photo_asset_id<'a>(ui: &'a Ui, row: &Item) -> Option<&'a str> {
    let (list_key, idx_str) = row.key.strip_prefix("im_photo:")?.split_once('\u{1f}')?;
    let idx = idx_str.parse::<usize>().ok()?;
    match ui.immich.lists.get(list_key) {
        Some(Load::Ready(assets)) => assets.get(idx).map(|a| a.id.as_str()),
        _ => None,
    }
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
    if row.key.starts_with("im_photo:") {
        cover(c, ui, photo_asset_id(ui, row), &row.label, x, y, 38.);
        return;
    }
    tinted_tile(c, &row.label, x, y, 38.);
}

// Photo grid: square tiles in COLS columns under the status bar. Rows before the
// first photo (the slideshow action) are full-width banner lines above the tiles, so
// focus stays the index into `page.rows`.
const COLS: usize = 4;
const TILE: f32 = 100.;
const GAP: f32 = 4.;
const GRID_X: f32 = 16.;
const GRID_TOP: f32 = 42.;
const GRID_AREA: f32 = 360. - GRID_TOP;
const BANNER_H: f32 = 48.;
const SCREEN_H: f32 = 360.;

/// Line geometry of the grid: `headers` banner lines, then `photos` tiles, COLS a line.
#[derive(Clone, Copy)]
struct Grid {
    headers: usize,
    photos: usize,
}

impl Grid {
    fn new(total: usize, banner: bool) -> Self {
        let headers = usize::from(banner);
        Self {
            headers,
            photos: total - headers,
        }
    }

    fn lines(self) -> usize {
        self.headers + self.photos.div_ceil(COLS)
    }

    /// The (line, column) of row `index`; a banner is column 0 of its own line.
    fn cell(self, index: usize) -> (usize, usize) {
        if index < self.headers {
            return (index, 0);
        }
        let n = index - self.headers;
        (self.headers + n / COLS, n % COLS)
    }

    fn line_top(self, line: usize) -> f32 {
        let banners = line.min(self.headers) as f32;
        banners * (BANNER_H + GAP) + line.saturating_sub(self.headers) as f32 * (TILE + GAP)
    }

    fn line_height(self, line: usize) -> f32 {
        if line < self.headers {
            BANNER_H
        } else {
            TILE
        }
    }

    /// First line shown so the focused line is in view: one line of context above it,
    /// without leaving blank space under the last line.
    fn first_line(self, focus_line: usize) -> usize {
        let lines = self.lines();
        let end = self.line_top(lines) - GAP;
        let mut last_first = lines.saturating_sub(1);
        while last_first > 0 && end - self.line_top(last_first - 1) <= GRID_AREA {
            last_first -= 1;
        }
        let mut first = focus_line.saturating_sub(1).min(last_first);
        while first < focus_line
            && self.line_top(focus_line) + self.line_height(focus_line) - self.line_top(first)
                > GRID_AREA
        {
            first += 1;
        }
        first
    }

    /// Whole lines that fit the area from `first`.
    fn visible_lines(self, first: usize) -> usize {
        let mut n = 0;
        while first + n < self.lines()
            && self.line_top(first + n) + self.line_height(first + n) - self.line_top(first)
                <= GRID_AREA
        {
            n += 1;
        }
        n.max(1)
    }
}

fn grid(
    c: &mut Canvas,
    ui: &Ui,
    m: &AppModel,
    rows: &pages::window::Window<'_>,
    interactive: bool,
) {
    let accent = ui.accent();
    let hint = !ui.immich.photo_hint_seen
        && rows.get(m.navigation.focus).is_some_and(|r| {
            ui.media_actions(&r.key)
                .is_some_and(|items| items.iter().any(|r| r.key == "im_slide"))
        });
    let title = if hint {
        "Hold Select for slideshow".into()
    } else {
        screen_title(m)
    };
    components::status_bar(c, ui, m, &title, true);
    let g = Grid::new(
        rows.len(),
        rows.get(0).is_some_and(|r| r.key == "im_slideshow_here"),
    );
    let focus = m.navigation.focus.min(rows.len().saturating_sub(1));
    if let Some(id) = rows
        .get(focus)
        .as_ref()
        .and_then(|row| photo_asset_id(ui, row))
    {
        let (key, address) = cover_address(id);
        if !ui.thumb_resident(key) {
            ui.want_logo(key, &address);
        }
    }
    let first = g.first_line(g.cell(focus).0);
    let width = COLS as f32 * TILE + (COLS - 1) as f32 * GAP;
    let mut chosen = None;
    for line in first..g.lines() {
        let y = GRID_TOP + g.line_top(line) - g.line_top(first);
        if y >= SCREEN_H {
            break;
        }
        if line < g.headers {
            let Some(row) = rows.get(line) else {
                continue;
            };
            let selected = interactive && line == focus;
            if selected {
                components::focus_row(c, GRID_X, y, width, BANNER_H);
            }
            components::icon_tile(c, GRID_X + 8., y + 5., 38., 8., accent, Icon::Play, 18.);
            let face = if selected { Face::S15 } else { Face::R15 };
            c.text_mid(
                GRID_X + 58.,
                y + BANNER_H / 2.,
                220.,
                &row.label,
                face,
                color::TEXT,
            );
            c.text_mid_right(
                GRID_X + width - 12.,
                y + BANNER_H / 2.,
                &row.secondary,
                Face::R11,
                color::MUTED,
            );
            continue;
        }
        for col in 0..COLS {
            let index = g.headers + (line - g.headers) * COLS + col;
            let Some(row) = rows.get(index) else { break };
            let x = GRID_X + col as f32 * (TILE + GAP);
            if interactive && index == focus {
                chosen = Some((x, y, row));
                continue;
            }
            grid_tile(c, ui, &row, x, y, TILE);
        }
    }
    // The focused tile last: a little larger, with an accent outline, over its neighbours.
    if let Some((x, y, row)) = chosen {
        grid_tile(c, ui, &row, x - 2., y - 2., TILE + 4.);
        c.rrect_outline(x - 3., y - 3., TILE + 6., TILE + 6., 12., 3., accent);
    }
    if interactive
        && crate::immich::timeline(m)
        && ui
            .fast_scroll_until
            .is_some_and(|until| until > std::time::Instant::now())
    {
        if let Some(label) = ui.immich.date_label(m) {
            c.rrect(157., 152., 166., 56., 16., 0x0E1014F5);
            c.text_center(
                240.,
                180. + Face::S20.mid_offset(),
                &label,
                Face::S20,
                accent,
            );
        }
    }
    let visible = g.visible_lines(first);
    if g.lines() > visible {
        components::scroll_rail(c, 44., 286., first, g.lines(), visible, accent);
    }
}

fn grid_tile(c: &mut Canvas, ui: &Ui, row: &Item, x: f32, y: f32, size: f32) {
    cover(c, ui, photo_asset_id(ui, row), &row.label, x, y, size);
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
            crate::skin::service_text(
                c,
                selected && !ui.motion_fixed,
                (72., y + ROW_H / 2., 320.),
                &row.label,
                face,
                tint,
            );
        } else {
            crate::skin::service_text(
                c,
                selected && !ui.motion_fixed,
                (72., y + 18., 320.),
                &row.label,
                face,
                tint,
            );
            crate::skin::service_text(
                c,
                selected && !ui.motion_fixed,
                (72., y + 36., 320.),
                &row.secondary,
                Face::R11,
                color::MUTED,
            );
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

pub(crate) fn home_card(c: &mut Canvas, ui: &Ui, cx: f32, width: f32) {
    let ss = &ui.immich.slideshow;
    let cur = ss.assets.get(ss.index);
    let title = cur.map_or("Slideshow", |a| a.title.as_str());
    c.glow(cx, 150., 150., 160., 0xFFFFFF14);
    cover(
        c,
        ui,
        cur.map(|a| a.id.as_str()),
        title,
        cx - 90.,
        58.,
        180.,
    );
    let tag = if ss.target_id.is_empty() {
        "Immich Slideshow".to_owned()
    } else {
        format!("Casting to {}", ss.target_name)
    };
    c.text_center(
        cx,
        244. + Face::R11.mid_offset(),
        &text::fit(Face::R11, &tag, width),
        Face::R11,
        ui.accent(),
    );
    c.text_center(
        cx,
        263. + Face::S15.mid_offset(),
        &text::fit(Face::S15, title, width),
        Face::S15,
        color::TEXT,
    );
    let status = if ss.paused { "Paused" } else { "Playing" };
    let line = if ss.assets.is_empty() {
        status.to_owned()
    } else {
        format!(
            "Photo {} of {} \u{b7} {status}",
            ss.index + 1,
            ss.assets.len()
        )
    };
    c.text_center(
        cx,
        282. + Face::R11.mid_offset(),
        &text::fit(Face::R11, &line, width),
        Face::R11,
        color::MUTED,
    );
}

pub(crate) fn viewer(c: &mut Canvas, ui: &Ui, m: &AppModel, rows: &[Item], interactive: bool) {
    let ss = &ui.immich.slideshow;
    let cur = ss.assets.get(ss.index);
    let title = cur.map_or("Slideshow", |a| a.title.as_str());
    if ss.target_id.is_empty() {
        c.rect(0., 0., WIDTH, HEIGHT, 0x000000FF);
        if ui.video.width > 0 {
            let (x, y, w, h) = crate::views_videos::frame(ui.video.width, ui.video.height);
            c.draw.push(reborn_graphics::Quad {
                tex: reborn_graphics::Tex::Video,
                ..reborn_graphics::Quad::rect(x, y, w, h, color::TEXT)
            });
        } else if let Some((key, _)) = cur
            .map(|a| cover_address(&a.id))
            .filter(|(key, _)| ui.thumb_resident(*key))
        {
            // Show the resident tile immediately without starting a second download.
            c.draw.push(reborn_graphics::Quad {
                tex: reborn_graphics::Tex::Thumb(key),
                ..reborn_graphics::Quad::rect(
                    (WIDTH - HEIGHT) / 2.,
                    0.,
                    HEIGHT,
                    HEIGHT,
                    color::TEXT,
                )
            });
        } else {
            c.text_mid_center(WIDTH / 2., HEIGHT / 2., "Loading…", Face::S13, color::MUTED);
        }
        if ss.paused {
            c.rect(0., HEIGHT - 44., WIDTH, 44., 0x000000B8);
            c.text_mid(
                16.,
                HEIGHT - 22.,
                WIDTH - 180.,
                title,
                Face::S13,
                color::TEXT,
            );
            let pos = if ss.assets.is_empty() {
                "Paused".to_owned()
            } else {
                format!("{} / {} · Paused", ss.index + 1, ss.assets.len())
            };
            c.text_right(
                WIDTH - 16.,
                HEIGHT - 22. + Face::R13.mid_offset(),
                &pos,
                Face::R13,
                color::MUTED,
            );
        }
        return;
    }
    components::status_bar(c, ui, m, &screen_title(m), true);
    let size = 240.;
    components::cover_shadow(c, 12., 46., size);
    cover(c, ui, cur.map(|a| a.id.as_str()), title, 12., 46., size);
    let pos = if ss.assets.is_empty() {
        String::new()
    } else {
        format!("Photo {} of {}", ss.index + 1, ss.assets.len())
    };
    let status = if ui.immich.loading_photo {
        "Loading…".to_owned()
    } else if ss.paused {
        "Paused".to_owned()
    } else if ss.auto_advance {
        format!("Playing ({}s)", ui.immich_slide_secs())
    } else {
        "On screen".to_owned()
    };
    let (x, w) = (264., WIDTH - 264. - 12.);
    c.text_mid(x, 62., w, title, Face::S15, color::TEXT);
    // One caption size, 13 px, so the lines read from across a table.
    c.text_mid(x, 86., w, &ss.target_name, Face::R13, color::MUTED);
    let state = format!("{pos} \u{b7} {status}");
    c.text_mid(
        x,
        106.,
        w,
        &text::fit(Face::R13, &state, w),
        Face::R13,
        color::MUTED,
    );

    let focus = m.navigation.focus.min(rows.len().saturating_sub(1));
    let row_h = 40.;
    let top = 130.;
    for (i, row) in rows.iter().enumerate().take(4) {
        let y = top + i as f32 * row_h;
        let selected = interactive && i == focus;
        if selected {
            // The focus keeps 12 px from the screen's edge, the text 8 px inside it.
            components::focus_row(c, x - 8., y + 1., w + 8., row_h - 2.);
        }
        let face = if selected { Face::S15 } else { Face::R15 };
        if row.secondary.is_empty() {
            crate::skin::service_text(
                c,
                selected && !ui.motion_fixed,
                (x, y + row_h / 2., w - 8.),
                &row.label,
                face,
                color::TEXT,
            );
        } else {
            crate::skin::service_text(
                c,
                selected && !ui.motion_fixed,
                (x, y + 13., w - 8.),
                &row.label,
                face,
                color::TEXT,
            );
            crate::skin::service_text(
                c,
                selected && !ui.motion_fixed,
                (x, y + 29., w - 8.),
                &row.secondary,
                Face::R13,
                color::MUTED,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(key: &str) -> Item {
        Item::new("x", key)
    }

    fn rows(headers: usize, photos: usize) -> Vec<Item> {
        let mut v: Vec<Item> = (0..headers).map(|_| item("im_slideshow_here")).collect();
        v.extend((0..photos).map(|i| item(&format!("im_photo:recent\u{1f}{i}"))));
        v
    }

    #[test]
    fn deep_immich_grid_uses_only_visible_thumbnails_and_prioritizes_focus() {
        let mut ui = Ui::default();
        let mut m = AppModel {
            screen: Screen::ImmichList,
            ..Default::default()
        };
        m.navigation.filter = "recent\u{1f}Recent".into();
        let assets = (0..5000)
            .map(|n| reborn_core::video_cast::ImmichAsset {
                id: n.to_string(),
                title: format!("Photo {n}"),
                ..Default::default()
            })
            .collect();
        ui.immich.apply_assets("recent", Ok(assets));
        m.navigation.focus = 4501;
        let grid = ui.window(&m).expect("window");
        assert_eq!(grid.len(), 5001);
        assert_eq!(grid.get(4501).expect("cell").label, "Photo 4500");
        drop(grid);
        ui.draw(&m, &[], true);
        let wanted = ui.take_wanted_logos();
        assert_eq!(wanted.first(), Some(&cover_address("4500")));
        assert!(wanted.len() <= 16);
    }

    #[test]
    fn focus_maps_row_major_after_the_banner() {
        let r = rows(1, 10);
        let g = Grid::new(r.len(), true);
        assert_eq!((g.headers, g.photos, g.lines()), (1, 10, 4));
        assert_eq!(g.cell(0), (0, 0));
        assert_eq!(g.cell(1), (1, 0));
        assert_eq!(g.cell(4), (1, 3));
        assert_eq!(g.cell(5), (2, 0));
        assert_eq!(g.cell(10), (3, 1));
        assert_eq!(Grid::new(10, false).cell(0), (0, 0));
    }

    #[test]
    fn window_keeps_the_focused_line_in_view_and_never_blank_at_the_end() {
        let r = rows(1, 40);
        let g = Grid::new(r.len(), true);
        assert_eq!(g.first_line(0), 0);
        assert_eq!(g.first_line(1), 0);
        for focus in 0..r.len() {
            let line = g.cell(focus).0;
            let first = g.first_line(line);
            assert!(first <= line);
            let bottom = g.line_top(line) + g.line_height(line) - g.line_top(first);
            assert!(bottom <= GRID_AREA, "focus {focus} below the screen");
        }
        let last = g.lines() - 1;
        let first = g.first_line(last);
        assert!(g.line_top(g.lines()) - GAP - g.line_top(first) <= GRID_AREA);
        assert!(g.visible_lines(first) >= 2);
        // Short lists never scroll.
        assert_eq!(Grid::new(5, true).first_line(1), 0);
    }

    #[test]
    fn viewer_draws_without_a_slideshow() {
        let ui = Ui::default();
        let m = AppModel {
            screen: Screen::ImmichViewer,
            ..Default::default()
        };
        let quads = ui.draw(&m, &[], false);
        assert!(!quads.is_empty());
    }
}
