//! Grid View for Plex and Jellyfin media lists: 2:3 posters in five, four or three
//! columns (Customize > View). Focus stays the index into the page's rows, so the wheel
//! moves one poster, select and long-press act as in the list, and paging is unchanged.
//! Posters are asked for only for the rows drawn and one row ahead.
use crate::{
    canvas::Canvas,
    components::{self, initials_tile},
    screens::screen_title,
    text::Face,
    theme::color,
    views_plex::ThumbAddress,
    Item, Ui,
};
use reborn_core::video_cast::MediaItem;
use reborn_core::{AppModel, Track, VideoView};

const SCREEN_H: f32 = 360.;
/// Grid area: under the status bar, clear of the scroll rail at the right.
const LEFT: f32 = 12.;
const AREA_W: f32 = 452.;
const TOP: f32 = 42.;
const GAP: f32 = 8.;
/// Small grids show the focused title in a caption bar at the bottom.
const CAPTION_H: f32 = 26.;
const LABEL_H: f32 = 16.;

/// Where a grid size draws its posters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct GridLayout {
    pub cols: usize,
    /// Whole rows that fit the area.
    pub rows: usize,
    /// Poster size (2:3).
    pub w: f32,
    pub h: f32,
    /// Text lines under each poster (0 for Small: the caption bar names the focus).
    pub labels: usize,
}

impl GridLayout {
    pub(crate) fn of(view: VideoView) -> Option<Self> {
        let cols = view.grid_columns()?;
        let (rows, labels) = match view {
            VideoView::GridSmall => (2, 0),
            VideoView::GridMedium => (2, 1),
            _ => (1, 2),
        };
        let bottom = if labels == 0 {
            SCREEN_H - CAPTION_H
        } else {
            SCREEN_H
        };
        let cell_w = (AREA_W - (cols - 1) as f32 * GAP) / cols as f32;
        let label_h = labels as f32 * LABEL_H;
        let area_h = bottom - TOP - (rows - 1) as f32 * GAP;
        let fit_h = (area_h / rows as f32 - label_h).floor();
        let h = fit_h.min((cell_w * 1.5).floor());
        let w = (h * 2. / 3.).floor();
        Some(Self {
            cols,
            rows,
            w,
            h: w * 1.5,
            labels,
        })
    }

    fn cell_w(self) -> f32 {
        (AREA_W - (self.cols - 1) as f32 * GAP) / self.cols as f32
    }

    fn pitch(self) -> f32 {
        self.h + self.labels as f32 * LABEL_H + GAP
    }

    /// The poster rectangle of cell `index` when grid row `first` is at the top.
    pub(crate) fn rect(self, index: usize, first: usize) -> (f32, f32, f32, f32) {
        let (line, col) = (index / self.cols, index % self.cols);
        let cell_w = self.cell_w();
        let x = LEFT + col as f32 * (cell_w + GAP) + ((cell_w - self.w) / 2.).floor();
        let y = TOP + (line as f32 - first as f32) * self.pitch();
        (x, y, self.w, self.h)
    }

    pub(crate) fn lines(self, count: usize) -> usize {
        count.div_ceil(self.cols)
    }

    /// The top grid row so the focused one shows, with a row above it when it can.
    pub(crate) fn first_line(self, focus: usize, count: usize) -> usize {
        let line = focus / self.cols;
        let last_first = self.lines(count).saturating_sub(self.rows);
        line.saturating_sub(self.rows - 1).min(last_first)
    }
}

/// The posters a grid view draws for `items` (or `None`: not a grid, or episode stills).
pub(crate) fn layout_for(view: VideoView, items: &[MediaItem]) -> Option<GridLayout> {
    let stills = items
        .iter()
        .any(|i| i.kind == Some(reborn_core::video_cast::MediaKind::Episode));
    if stills {
        return None;
    }
    GridLayout::of(view)
}

fn poster(
    c: &mut Canvas,
    ui: &Ui,
    item: Option<&MediaItem>,
    row: &Item,
    rect: Rect,
    thumb: ThumbAddress,
) {
    let (x, y, w, h) = rect;
    if let Some(item) = item {
        let (key, address) = ui.scoped_poster(thumb(&item.id, false));
        if ui.thumb_resident(key) {
            c.draw.push(reborn_graphics::Quad {
                tex: reborn_graphics::Tex::Thumb(key),
                ..reborn_graphics::Quad::rect(x, y, w, h, color::TEXT)
            });
            return;
        }
        ui.want_logo(key, &address);
        if components::service_fallback(c, ui, Some(key), (x, y, w, h)) {
            return;
        }
    }
    // Loading: a dim 2:3 card with the title's initials in the middle.
    c.rrect(x, y, w, h, 6., 0xFFFFFF18);
    let size = (w * 0.7).floor();
    initials_tile(
        c,
        &row.label,
        x + (w - size) / 2.,
        y + (h - size) / 2.,
        size,
    );
}

type Rect = (f32, f32, f32, f32);

/// Draw the page's rows as a poster grid; `items` are the rows' media in order.
pub(crate) fn grid(
    c: &mut Canvas,
    ui: &Ui,
    m: &AppModel,
    (tracks, interactive): (&[Track], bool),
    (items, g): (&[MediaItem], GridLayout),
    thumb: ThumbAddress,
) {
    let Some(rows) = ui.window(m) else { return };
    let accent = ui.accent();
    components::status_bar(c, ui, m, &screen_title(m), true);
    let focus = m.navigation.focus.min(rows.len().saturating_sub(1));
    let first = g.first_line(focus, rows.len());
    let from = first * g.cols;
    let mut chosen = None;
    for (i, row) in rows.range(from, g.rows * g.cols) {
        let rect = g.rect(i, first);
        if interactive && i == focus {
            chosen = Some(rect);
        }
        poster(c, ui, items.get(i), &row, rect, thumb);
        labels(c, ui, g, &row, rect, interactive && i == focus);
    }
    if let Some((x, y, w, h)) = chosen {
        c.rrect_outline(x - 3., y - 3., w + 6., h + 6., 8., 3., accent);
    }
    if g.labels == 0 {
        if let Some(row) = rows.get(focus) {
            caption(c, ui, &row);
        }
    }
    // One row ahead is asked for (not drawn) so scrolling finds it ready.
    let line = components::art_ahead(ui, m, first, g.rows, g.lines(items.len())).next();
    let ahead = line.map_or(items.len(), |line| line * g.cols);
    for item in items.iter().skip(ahead).take(g.cols) {
        let (key, address) = ui.scoped_poster(thumb(&item.id, false));
        if !ui.thumb_resident(key) {
            ui.want_logo(key, &address);
        }
    }
    if Ui::lettered(m) {
        crate::views_library::letter_bubble(c, ui, m, tracks, focus);
    }
    let lines = g.lines(rows.len());
    if lines > g.rows {
        components::scroll_rail(c, 44., 286., first, lines, g.rows, accent);
    }
}

fn labels(c: &mut Canvas, ui: &Ui, g: GridLayout, row: &Item, (x, y, w, h): Rect, selected: bool) {
    if g.labels == 0 {
        return;
    }
    let face = if selected { Face::S13 } else { Face::R11 };
    let tint = if selected { color::TEXT } else { color::MUTED };
    let ty = y + h + LABEL_H / 2. + 2.;
    crate::skin::service_text(
        c,
        selected && !ui.motion_fixed,
        (x, ty, w),
        &row.label,
        face,
        tint,
    );
    if g.labels > 1 && !row.secondary.is_empty() {
        crate::skin::service_text(
            c,
            selected && !ui.motion_fixed,
            (x, ty + LABEL_H, w),
            &row.secondary,
            Face::R11,
            color::DIM,
        );
    }
}

/// The focused item's title (and detail) along the bottom, for the Small grid.
fn caption(c: &mut Canvas, ui: &Ui, row: &Item) {
    let cy = SCREEN_H - CAPTION_H / 2. - 2.;
    crate::skin::service_text(
        c,
        !ui.motion_fixed,
        (LEFT, cy, 300.),
        &row.label,
        Face::S13,
        color::TEXT,
    );
    c.text_mid_right(LEFT + AREA_W, cy, &row.secondary, Face::R11, color::MUTED);
}

#[cfg(test)]
mod tests {
    use super::*;

    const GRIDS: [VideoView; 3] = [
        VideoView::GridSmall,
        VideoView::GridMedium,
        VideoView::GridLarge,
    ];

    #[test]
    fn every_size_fits_the_screen_with_unstretched_posters() {
        let mut widths = Vec::new();
        for view in GRIDS {
            let g = GridLayout::of(view).expect("a grid");
            assert!((g.h - g.w * 1.5).abs() < 0.01, "{view:?} is 2:3: {g:?}");
            assert!(g.w >= 60., "{view:?} posters are not tiny: {g:?}");
            let bottom = if g.labels == 0 {
                SCREEN_H - CAPTION_H
            } else {
                SCREEN_H
            };
            for i in 0..g.rows * g.cols {
                let (x, y, w, h) = g.rect(i, 0);
                assert!(
                    x >= 0. && y >= 38.,
                    "{view:?} cell {i} under the status bar"
                );
                assert!(
                    x + w <= 480. - 16.,
                    "{view:?} cell {i} clears the scroll rail"
                );
                let text = g.labels as f32 * LABEL_H;
                assert!(y + h + text <= bottom, "{view:?} cell {i} fits: {y}+{h}");
            }
            widths.push(g.w);
        }
        assert_eq!(
            GRIDS.map(|v| GridLayout::of(v).map(|g| g.cols)),
            [Some(5), Some(4), Some(3)]
        );
        assert!(widths.windows(2).all(|w| w[0] <= w[1]), "{widths:?}");
        assert_eq!(GridLayout::of(VideoView::Cover), None);
    }

    #[test]
    fn the_focused_row_stays_in_view_and_the_end_is_never_blank() {
        for view in GRIDS {
            let g = GridLayout::of(view).expect("a grid");
            let count = 23;
            for focus in 0..count {
                let first = g.first_line(focus, count);
                let line = focus / g.cols;
                assert!(first <= line && line < first + g.rows, "{view:?} {focus}");
            }
            let last = g.first_line(count - 1, count);
            assert_eq!(last + g.rows, g.lines(count), "{view:?} fills to the end");
            assert_eq!(g.first_line(0, 2), 0, "a short list never scrolls");
        }
    }

    #[test]
    fn episodes_keep_cover_view() {
        let still = MediaItem {
            kind: Some(reborn_core::video_cast::MediaKind::Episode),
            ..MediaItem::default()
        };
        assert_eq!(layout_for(VideoView::GridLarge, &[still]), None);
        let movie = MediaItem::default();
        assert!(layout_for(VideoView::GridLarge, &[movie]).is_some());
    }
}
