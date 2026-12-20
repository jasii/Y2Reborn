//! The Audiobookshelf library on the screen: lists of books, authors, series and results with
//! covers, a book's page and its chapters. Menus, loading and error states are ordinary pages
//! (`views_system`).
use crate::{
    audiobookshelf_browse::{cover_address, hours, AbsBookPage},
    audiobookshelf_select::cover_of_key,
    canvas::{Canvas, Icon, Moving},
    components::{self, initials_tile},
    pages,
    screens::screen_title,
    text::{self, Face},
    theme::{color, WIDTH},
    views_system, Item, Ui,
};
use reborn_core::{AbsRead, AppModel, Screen, Track};

pub fn screen(c: &mut Canvas, ui: &Ui, m: &AppModel, tracks: &[Track], interactive: bool) {
    if let Some(rows) = ui.abs_rows(m) {
        return list(
            c,
            ui,
            m,
            tracks,
            rows.len(),
            |i| Some((rows.get(i)?, rows.series_count(i), rows.first_book(i))),
            interactive,
        );
    }
    let page = pages::page(ui, m, tracks);
    if page.hero.is_some() || is_plain(m) {
        views_system::page(c, ui, m, tracks, interactive);
        return;
    }
    match m.screen {
        Screen::AudiobookshelfBook => book(c, ui, m, &page.rows, interactive),
        Screen::AudiobookshelfList
        | Screen::AudiobookshelfChapters
        | Screen::AudiobookshelfSearch => list(
            c,
            ui,
            m,
            tracks,
            page.rows.len(),
            |i| Some((page.rows.get(i)?.clone(), None, None)),
            interactive,
        ),
        _ => views_system::page(c, ui, m, tracks, interactive),
    }
}

/// The pages that are a menu: the root, the library picker and the sorts of Books.
fn is_plain(m: &AppModel) -> bool {
    m.screen == Screen::AudiobookshelfRoot
        || (m.screen == Screen::AudiobookshelfList
            && matches!(m.navigation.filter.as_str(), "libraries" | "sorts"))
}

/// A cover from the server (`what`: `item:ID` or `author:ID`), or a tile with the name's initials
/// until (or unless) it arrives.
pub(crate) fn cover(
    c: &mut Canvas,
    ui: &Ui,
    what: Option<&str>,
    name: &str,
    x: f32,
    y: f32,
    size: f32,
) {
    if let Some(what) = what {
        let (key, address) = cover_address(what);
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
    initials_tile(c, name, x, y, size);
}

const ROW_H: f32 = 53.;
const ROWS: usize = 6;

/// The tile in front of a row, by what the row opens.
fn tile(c: &mut Canvas, ui: &Ui, row: &Item, x: f32, y: f32, selected: bool) {
    if let Some(src) = ui.skin_header_picture(&row.key) {
        components::skin_picture(c, src, x, y, 38.);
    } else if let Some(what) = cover_of_key(&row.key) {
        if what.starts_with("author:") {
            let key = components::portrait_key(ui, cover_address(&what));
            components::portrait_row(c, key, &row.label, x, y, selected);
        } else {
            cover(c, ui, Some(&what), &row.label, x, y, 38.);
        }
    } else if let Some(n) = row.key.strip_prefix("abs_chapter:") {
        let n = n.parse::<usize>().map_or(0, |i| i + 1);
        components::icon_tile(c, x, y, 38., 8., color::MUTED, Icon::Note, 0.);
        c.text_mid_center(x + 19., y + 19., &n.to_string(), Face::R13, color::TEXT);
    } else if row.key.starts_with("abs_stat:") {
        components::icon_tile(c, x, y, 38., 8., color::ACCENT, Icon::Trend, 18.);
    } else if row.key.starts_with("abs_episode:") || row.key == "abs_follow" {
        components::icon_tile(c, x, y, 38., 8., color::MUTED, Icon::Note, 18.);
    } else if let Some(AbsRead::Narrator(_)) = row
        .key
        .strip_prefix("abs_list:")
        .and_then(AbsRead::from_filter)
    {
        initials_tile(c, &row.label, x, y, 38.);
    } else if row.key.starts_with("abs_list:") {
        components::icon_tile(c, x, y, 38., 8., 0x6EA0FFFF, Icon::Book, 20.);
    } else {
        components::icon_tile(c, x, y, 38., 8., 0x6EA0FFFF, Icon::Search, 18.);
    }
}

/// Whether a row opens another page (a chevron at its end).
fn opens(row: &Item) -> bool {
    row.key.starts_with("abs_list:") || row.key.starts_with("abs_book:")
}

/// One row each, 38 px tile and two lines. A row marked as on the player (or the chapter being
/// listened to) carries a check.
fn list<'a>(
    c: &mut Canvas,
    ui: &Ui,
    m: &AppModel,
    tracks: &[Track],
    count: usize,
    get: impl Fn(usize) -> Option<(Item, Option<u32>, Option<&'a str>)>,
    interactive: bool,
) {
    let accent = ui.accent();
    components::status_bar(c, ui, m, &screen_title(m), true);
    let focus = m.navigation.focus.min(count.saturating_sub(1));
    let first = components::list_window(m, focus, ROWS);
    let (from, shown) = components::scroll_rows(ui, first, ROWS, count);
    let rows_start = c.draw.len();
    for i in from..from + shown {
        let Some((row, series_count, first_book)) = get(i) else {
            continue;
        };
        let y = 38. + (i as f32 - first as f32) * ROW_H;
        let selected = interactive && i == focus;
        if row.key.starts_with("abs_head:") {
            // A section's name: Books, Authors, Series.
            components::section_label(c, 24., y + ROW_H - 14., &row.label);
            continue;
        }
        if selected {
            components::focus_row(c, 10., y + 1., WIDTH - 24., ROW_H - 3.);
        }
        if let Some(id) = first_book {
            cover(
                c,
                ui,
                Some(&format!("item:{id}")),
                &row.label,
                20.,
                y + 7.,
                38.,
            );
        } else if !crate::search_art::draw(c, ui, m, &row, 20., y + 7., 38.) {
            tile(c, ui, &row, 20., y + 7., selected);
        }
        let width = if let Some(count) = series_count {
            let label = if count > 999 {
                "999+".to_owned()
            } else {
                count.to_string()
            };
            c.rrect(WIDTH - 94., y + 15., 40., 22., 10., accent);
            c.text_mid_center(WIDTH - 74., y + 26., &label, Face::R13, color::BG);
            WIDTH - 176.
        } else {
            320.
        };
        if m.navigation.filter.starts_with("shelf:continue-listening") {
            if let Some(p) = crate::audiobookshelf_select::book_id_of_key(&row.key)
                .and_then(|id| ui.abs.find_book(&id))
                .and_then(|b| b.progress.as_ref())
            {
                c.rect(72., y + ROW_H - 4., width, 2., color::DIM);
                c.rect(
                    72.,
                    y + ROW_H - 4.,
                    width * f32::from(p.percent.min(100)) / 100.,
                    2.,
                    accent,
                );
            }
        }
        let tint = if row.enabled { color::TEXT } else { color::DIM };
        let face = if selected { Face::S15 } else { Face::R15 };
        if row.secondary.is_empty() {
            crate::skin::service_text(
                c,
                selected && !ui.motion_fixed,
                (72., y + ROW_H / 2., width),
                &row.label,
                face,
                tint,
            );
        } else {
            crate::skin::service_text(
                c,
                selected && !ui.motion_fixed,
                (72., y + 18., width),
                &row.label,
                face,
                tint,
            );
            crate::skin::service_text(
                c,
                selected && !ui.motion_fixed,
                (72., y + 36., width),
                &row.secondary,
                Face::R11,
                color::MUTED,
            );
        }
        if matches!(row.kind, crate::RowKind::Check(true)) {
            c.icon(Icon::Check, WIDTH - 60., y + ROW_H / 2., 16., accent);
        }
        if opens(&row) {
            c.icon(Icon::Chevron, WIDTH - 36., y + ROW_H / 2., 16., color::DIM);
        }
    }
    for i in components::art_ahead(ui, m, from, shown, count) {
        if let Some((row, _, book)) = get(i) {
            if let Some(what) = book
                .map(|id| format!("item:{id}"))
                .or_else(|| cover_of_key(&row.key))
            {
                let (key, address) = cover_address(&what);
                if !ui.thumb_resident(key) {
                    ui.want_logo(key, &address);
                }
            }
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
    if count > ROWS {
        components::scroll_rail(c, 44., 286., first, count, ROWS, accent);
    }
    if Ui::abs_lettered(m) {
        crate::views_library::letter_bubble(c, ui, m, tracks, focus);
    }
}

/// A book's page: the cover and what the header says stay, the actions under them scroll.
fn book(c: &mut Canvas, ui: &Ui, m: &AppModel, rows: &[Item], interactive: bool) {
    let accent = ui.accent();
    components::status_bar(c, ui, m, &screen_title(m), true);
    let Some(AbsRead::Book(id)) = AbsRead::from_filter(&m.navigation.filter) else {
        return;
    };
    let Some(page) = ui.abs.book_page(&id) else {
        return;
    };
    let count = rows.len();
    let focus = m.navigation.focus.min(count.saturating_sub(1));
    let first = components::header_list_first(focus, 0, count, m.navigation.scroll);
    let range = components::header_list_rows(ui, first, 0, count);
    let rows_at = c.draw.len();
    for i in range {
        let Some(row) = rows.get(i) else { break };
        let y = components::header_list_y(i, 0, first);
        let selected = interactive && i == focus;
        if selected {
            components::focus_row(c, 10., y + 1., WIDTH - 24., components::PAGE_ROW - 3.);
        }
        let face = if selected { Face::S15 } else { Face::R15 };
        if row.secondary.is_empty() {
            c.text_mid(
                28.,
                y + components::PAGE_ROW / 2.,
                380.,
                &row.label,
                face,
                color::TEXT,
            );
        } else {
            crate::skin::service_text(
                c,
                selected && !ui.motion_fixed,
                (28., y + 18., 380.),
                &row.label,
                face,
                color::TEXT,
            );
            crate::skin::service_text(
                c,
                selected && !ui.motion_fixed,
                (28., y + 36., 380.),
                &row.secondary,
                Face::R11,
                color::MUTED,
            );
        }
        if row.key == "abs_chapters" {
            c.icon(
                Icon::Chevron,
                WIDTH - 36.,
                y + components::PAGE_ROW / 2.,
                16.,
                color::DIM,
            );
        }
    }
    components::header_list_motion(c, rows_at, first, count, accent);
    // The header over the list: a row gliding up passes under it.
    c.rect(0., 38., WIDTH, components::PAGE_LIST_TOP - 38., color::BG);
    header(c, ui, page);
}

fn header(c: &mut Canvas, ui: &Ui, page: &AbsBookPage) {
    let book = &page.book;
    let size = 104.;
    components::cover_shadow(c, 24., 48., size);
    let what = format!("item:{}", book.id);
    cover(c, ui, Some(&what), &book.title, 24., 48., size);
    let fit = |s: &str, face: Face| text::fit(face, s, 316.);
    c.text_mid(
        144.,
        66.,
        316.,
        &fit(&book.title, Face::S20),
        Face::S20,
        color::TEXT,
    );
    c.text_mid(
        144.,
        90.,
        316.,
        &fit(&book.author, Face::R15),
        Face::R15,
        color::TEXT,
    );
    let mut byline = Vec::new();
    if !book.narrator.is_empty() {
        byline.push(format!("Narrated by {}", book.narrator));
    }
    c.text_mid(
        144.,
        112.,
        316.,
        &fit(&byline.join(" \u{b7} "), Face::R11),
        Face::R11,
        color::MUTED,
    );
    let mut facts = Vec::new();
    if !book.series.is_empty() {
        let place = if book.sequence.is_empty() {
            book.series.clone()
        } else {
            format!("{} #{}", book.series, book.sequence)
        };
        facts.push(place);
    }
    let length = hours(book.seconds);
    if !length.is_empty() {
        facts.push(length);
    }
    c.text_mid(
        144.,
        130.,
        316.,
        &fit(&facts.join(" \u{b7} "), Face::R11),
        Face::R11,
        color::MUTED,
    );
    let line = page.progress_line();
    if !line.is_empty() {
        c.text_mid(
            144.,
            148.,
            316.,
            &fit(&line, Face::R11),
            Face::R11,
            ui.accent(),
        );
    }
}
