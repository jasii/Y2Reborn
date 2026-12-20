//! Plex's Switch User list: each Plex Home user with their avatar (or initials until it
//! arrives). Loading and error states are ordinary pages (`views_system`).
use crate::{
    canvas::{Canvas, Moving},
    components::{self, initials_tile},
    navidrome_browse::Load,
    pages,
    screens::screen_title,
    text::Face,
    theme::{color, WIDTH},
    views_system, Item, Ui,
};
use reborn_core::video_cast::{MediaItem, PlexRecent};
use reborn_core::{AppModel, Track};

const ROW_H: f32 = 53.;
const ROWS: usize = 6;
const AVATAR: f32 = 38.;

/// Whether the Plex list on screen is Switch User.
pub(crate) fn is_users(m: &AppModel) -> bool {
    m.navigation.filter.split('\u{1f}').next() == Some(crate::plex::USERS_KEY)
}

/// The avatar's address for a `px_user:` row, when the user has one.
fn avatar_of<'a>(ui: &'a Ui, row: &Item) -> Option<&'a str> {
    let uuid = row.key.strip_prefix("px_user:")?;
    let Some(Load::Ready(list)) = &ui.plex.users else {
        return None;
    };
    let user = list.iter().find(|u| u.uuid == uuid)?;
    (!user.thumb.is_empty()).then_some(user.thumb.as_str())
}

fn avatar(c: &mut Canvas, ui: &Ui, row: &Item, x: f32, y: f32) {
    if let Some(url) = avatar_of(ui, row) {
        let (key, address) = crate::views_video_cast::picture_address(url);
        if ui.thumb_resident(key) {
            c.draw.push(reborn_graphics::Quad {
                tex: reborn_graphics::Tex::Thumb(key),
                ..reborn_graphics::Quad::rect(x, y, AVATAR, AVATAR, color::TEXT)
            });
            return;
        }
        ui.want_logo(key, &address);
    }
    initials_tile(c, &row.label, x, y, AVATAR);
}

pub fn users(c: &mut Canvas, ui: &Ui, m: &AppModel, tracks: &[Track], interactive: bool) {
    let page = pages::page(ui, m, tracks);
    if page.hero.is_some() {
        views_system::page(c, ui, m, tracks, interactive);
        return;
    }
    let rows = &page.rows;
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
        avatar(c, ui, row, 20., y + 7.);
        let face = if selected { Face::S15 } else { Face::R15 };
        if row.secondary.is_empty() {
            crate::skin::service_text(
                c,
                selected && !ui.motion_fixed,
                (72., y + ROW_H / 2., 360.),
                &row.label,
                face,
                color::TEXT,
            );
        } else {
            crate::skin::service_text(
                c,
                selected && !ui.motion_fixed,
                (72., y + 18., 360.),
                &row.label,
                face,
                color::TEXT,
            );
            crate::skin::service_text(
                c,
                selected && !ui.motion_fixed,
                (72., y + 36., 360.),
                &row.secondary,
                Face::R11,
                color::MUTED,
            );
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
        components::scroll_rail(c, 44., 286., first, rows.len(), ROWS, ui.accent());
    }
}

// Cover View: the list on the left with a small poster per row, the focused item's
// poster large on the right. Posters are asked for only for rows drawn; the player
// fetches them off the UI thread into the disk cache and the thumbnail atlas.
const LIST_W: f32 = 296.;
const THUMB_W: f32 = 28.;
const THUMB_H: f32 = 42.;
const BIG_X: f32 = 312.;
const BIG_Y: f32 = 44.;
const BIG_W: f32 = 146.;
const BIG_H: f32 = 219.;

/// The cache key and address of an item's small Plex poster: `plexw` for an episode,
/// whose picture is a 16:9 still, `plexs` for a 2:3 poster.
pub fn thumb_address(item_id: &str, wide: bool) -> (u64, String) {
    let prefix = crate::views_video_cast::POSTER_PREFIX;
    let kind = if wide { "plexw" } else { "plexs" };
    let address = format!("{prefix}{kind}:{item_id}");
    (reborn_core::logo_key(&address), address)
}

/// Keep the browser artwork on the playback options page. Loading and errors
/// retain their standard headers.
pub(crate) fn item_header(c: &mut Canvas, ui: &Ui, m: &AppModel, page: &mut pages::Page) -> f32 {
    let id = m
        .navigation
        .filter
        .split('\u{1f}')
        .next()
        .unwrap_or_default();
    let (items, thumb): (_, ThumbAddress) = if m.screen == reborn_core::Screen::JellyfinItem {
        (&ui.jf.items, crate::views_jellyfin::thumb_address)
    } else {
        (&ui.plex.items, thumb_address)
    };
    let Some(Load::Ready(item)) = items.get(id) else {
        return 38.;
    };
    let Some(hero) = page.hero.take() else {
        return 38.;
    };
    poster(c, ui, item, (20., 44., 80., 120.), thumb);
    let width = WIDTH - 136.;
    let lines = crate::text::wrap(Face::S17, &hero.title, width, 2);
    let mut y = 92. - 11. * (lines.len() as f32 - 1.);
    for line in lines {
        c.text_mid(116., y, width, &line, Face::S17, color::TEXT);
        y += 22.;
    }
    c.text_mid(116., y, width, &hero.body, Face::R15, color::MUTED);
    170.
}

/// The media list on screen, when Cover or Grid View is on and the list holds posters.
fn cover_items<'a>(ui: &'a Ui, m: &AppModel) -> Option<&'a [MediaItem]> {
    if m.settings.plex_view() == reborn_core::VideoView::List {
        return None;
    }
    let key = m.navigation.filter.split('\u{1f}').next()?;
    let posters = key.starts_with("lib:")
        || key.starts_with("children:")
        || key == "continue"
        || PlexRecent::from_key(key).is_some();
    match ui.plex.entries.get(key) {
        Some(Load::Ready(items)) if posters && !items.is_empty() => Some(items),
        _ => None,
    }
}

/// Whether the Plex list on screen is drawn as Cover or Grid View.
pub(crate) fn is_covers(ui: &Ui, m: &AppModel) -> bool {
    cover_items(ui, m).is_some()
}

/// A poster's cache key and address by item id and whether it is a 16:9 still.
pub(crate) type ThumbAddress = fn(&str, bool) -> (u64, String);

fn poster(
    c: &mut Canvas,
    ui: &Ui,
    item: &MediaItem,
    rect: (f32, f32, f32, f32),
    thumb: ThumbAddress,
) {
    let wide = item.kind == Some(reborn_core::video_cast::MediaKind::Episode);
    let (x, y, w, h) = if wide {
        // A 16:9 still across the poster's width, centred in its box.
        let (x, y, w, h) = rect;
        let still_h = w * 9. / 16.;
        (x, y + (h - still_h) / 2., w, still_h)
    } else {
        rect
    };
    let (key, address) = ui.scoped_poster(thumb(&item.id, wide));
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

    c.rrect(x, y, w, h, 4., 0xFFFFFF18);
}

pub fn covers(c: &mut Canvas, ui: &Ui, m: &AppModel, tracks: &[Track], interactive: bool) {
    let items = cover_items(ui, m);
    let view = m.settings.plex_view();
    media_list(
        c,
        ui,
        m,
        (tracks, interactive),
        (items, view),
        thumb_address,
    );
}

/// A media list in Cover or Grid View: the grid when `view` is one and the items are
/// posters (episode stills keep Cover View), else `cover_list`.
pub(crate) fn media_list(
    c: &mut Canvas,
    ui: &Ui,
    m: &AppModel,
    screen: (&[Track], bool),
    (items, view): (Option<&[MediaItem]>, reborn_core::VideoView),
    thumb: ThumbAddress,
) {
    use crate::views_video_grid as grid;
    let key = m
        .navigation
        .filter
        .split('\u{1f}')
        .next()
        .unwrap_or_default();
    let paging = if m.screen == reborn_core::Screen::PlexList {
        &ui.plex.pages
    } else {
        &ui.jf.pages
    };
    let layout = |i: &[MediaItem]| match paging.stills.get(key) {
        Some(true) => None,
        Some(false) => grid::GridLayout::of(view),
        None => grid::layout_for(view, i),
    };
    if let Some((items, g)) = items.and_then(|i| layout(i).map(|g| (i, g))) {
        grid::grid(c, ui, m, screen, (items, g), thumb);
        return;
    }
    cover_list(c, ui, m, screen, items, thumb);
}

/// A media list in Cover View (Plex or Jellyfin): `items` are the page's rows in order,
/// `thumb` names their posters. Without items it is the ordinary page.
pub(crate) fn cover_list(
    c: &mut Canvas,
    ui: &Ui,
    m: &AppModel,
    (tracks, interactive): (&[Track], bool),
    items: Option<&[MediaItem]>,
    thumb: ThumbAddress,
) {
    let Some(items) = items else {
        views_system::page(c, ui, m, tracks, interactive);
        return;
    };
    let Some(rows) = ui.window(m) else {
        return views_system::page(c, ui, m, tracks, interactive);
    };
    components::status_bar(c, ui, m, &screen_title(m), true);
    let focus = m.navigation.focus.min(rows.len().saturating_sub(1));
    let first = components::list_window(m, focus, ROWS);
    let (from, shown) = components::scroll_rows(ui, first, ROWS, rows.len());
    // Queue the focused poster before neighbouring rows fill the download slots.
    if let Some(item) = items.get(focus) {
        poster(c, ui, item, (BIG_X, BIG_Y, BIG_W, BIG_H), thumb);
    }
    let rows_start = c.draw.len();
    for (i, row) in rows.range(from, shown) {
        let y = 38. + (i as f32 - first as f32) * ROW_H;
        let selected = interactive && i == focus;
        if selected {
            components::focus_row(c, 6., y + 1., LIST_W, ROW_H - 3.);
        }
        let text_x = match items.get(i) {
            Some(item) => {
                poster(c, ui, item, (14., y + 5., THUMB_W, THUMB_H), thumb);
                52.
            }
            None => 14.,
        };
        let face = if selected { Face::S15 } else { Face::R15 };
        let w = LIST_W - text_x;
        if let Some(item) = items
            .get(i)
            .filter(|it| it.resume_ticks > 0 && it.duration_ticks > 0)
        {
            let fraction = (item.resume_ticks as f32 / item.duration_ticks as f32).min(1.);
            c.rect(text_x, y + ROW_H - 4., w, 2., color::DIM);
            c.rect(text_x, y + ROW_H - 4., w * fraction, 2., ui.accent());
        }
        if row.secondary.is_empty() {
            crate::skin::service_text(
                c,
                selected && !ui.motion_fixed,
                (text_x, y + ROW_H / 2., w),
                &row.label,
                face,
                color::TEXT,
            );
        } else {
            crate::skin::service_text(
                c,
                selected && !ui.motion_fixed,
                (text_x, y + 18., w),
                &row.label,
                face,
                color::TEXT,
            );
            crate::skin::service_text(
                c,
                selected && !ui.motion_fixed,
                (text_x, y + 36., w),
                &row.secondary,
                Face::R11,
                color::MUTED,
            );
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
    if let Some(item) = items.get(focus) {
        let y = BIG_Y + BIG_H + 16.;
        c.text_mid(BIG_X, y, BIG_W, &item.title, Face::S15, color::TEXT);
        c.text_mid(
            BIG_X,
            y + 20.,
            BIG_W,
            &item.subtitle,
            Face::R11,
            color::MUTED,
        );
    }
    for i in components::art_ahead(ui, m, from, shown, items.len()) {
        let Some(item) = items.get(i) else { continue };
        let (key, address) = ui.scoped_poster(thumb(
            &item.id,
            item.kind == Some(reborn_core::video_cast::MediaKind::Episode),
        ));
        if !ui.thumb_resident(key) {
            ui.want_logo(key, &address);
        }
    }
    if Ui::lettered(m) {
        crate::views_library::letter_bubble(c, ui, m, tracks, focus);
    }
    if rows.len() > ROWS {
        components::scroll_rail(c, 44., 286., first, rows.len(), ROWS, ui.accent());
    }
}

/// The rectangles Cover View draws in, for layout checks: rows, row poster, big poster.
#[cfg(test)]
pub(crate) fn cover_layout() -> [(f32, f32, f32, f32); 3] {
    let rows_bottom = 38. + ROWS as f32 * ROW_H;
    [
        (6., 38., LIST_W, rows_bottom - 38.),
        (14., 38. + 5., THUMB_W, THUMB_H),
        (BIG_X, BIG_Y, BIG_W, BIG_H + 16. + 20. + 8.),
    ]
}
