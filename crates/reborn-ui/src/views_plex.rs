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
            c.text_mid(72., y + ROW_H / 2., 360., &row.label, face, color::TEXT);
        } else {
            c.text_mid(72., y + 18., 360., &row.label, face, color::TEXT);
            c.text_mid(72., y + 36., 360., &row.secondary, Face::R11, color::MUTED);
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
