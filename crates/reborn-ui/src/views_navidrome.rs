//! The Navidrome library: lists of artists, albums, playlists and search results with their
//! covers, and an album's or a playlist's page. Menus, loading and error states are ordinary
//! pages (`views_system`).
use crate::{
    canvas::{Canvas, Icon, Moving},
    components::{self, initials_tile},
    navidrome_browse::{self as nd, id_and_name, Load},
    pages,
    screens::screen_title,
    text::{self, Face},
    theme::{color, WIDTH},
    views_system, Item, Ui,
};
use reborn_core::{AppModel, Screen, Track};

pub fn screen(c: &mut Canvas, ui: &Ui, m: &AppModel, tracks: &[Track], interactive: bool) {
    if let Some(rows) = ui.window(m) {
        let id = id_and_name(&m.navigation.filter).0;
        if m.screen == Screen::NavidromeAlbum
            || (m.screen == Screen::NavidromePlaylist
                && !id.is_empty()
                && nd::tracks_page(id).is_none())
        {
            return songs(c, ui, m, &rows, interactive);
        }
        return list(c, ui, m, &rows, interactive);
    }
    let page = pages::page(ui, m, tracks);
    if page.hero.is_some() {
        views_system::page(c, ui, m, tracks, interactive);
        return;
    }
    match m.screen {
        Screen::NavidromeSynced | Screen::NavidromeSearch => {
            if let Some(rows) =
                pages::window::Window::new(page.rows.len(), |i| page.rows[i].clone())
            {
                list(c, ui, m, &rows, interactive);
            }
        }
        _ => views_system::page(c, ui, m, tracks, interactive),
    }
}

/// A cover from the server, or a tile with the name's initials until (or unless) it arrives.
pub(crate) fn cover(
    c: &mut Canvas,
    ui: &Ui,
    cover: Option<&str>,
    name: &str,
    x: f32,
    y: f32,
    size: f32,
) {
    if let Some(id) = cover {
        let (key, address) = nd::cover_address(id);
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

/// Request only art already identified by the catalog, preferring a resident portrait.
pub(crate) fn artist_art(ui: &Ui, m: &AppModel, id: &str, index: usize) -> Option<u64> {
    let artist = if m.screen == Screen::NavidromeArtists {
        let Load::Ready(artists) = ui.nd.artists()? else {
            return None;
        };
        artists.get(index)?
    } else {
        ui.nd.find_artist(id)?
    };
    artist_picture(ui, artist)
}

pub(crate) fn artist_picture(ui: &Ui, artist: &nd::NdArtist) -> Option<u64> {
    let resident = |id: &str| components::portrait_key(ui, nd::cover_address(id));
    artist
        .cover
        .as_deref()
        .filter(|id| !id.is_empty())
        .and_then(resident)
        .or_else(|| ui.nd.artist_cover(artist).and_then(resident))
}

pub(crate) fn album_at<'a>(ui: &'a Ui, m: &AppModel, i: usize) -> Option<&'a nd::NdAlbum> {
    let filter = &m.navigation.filter;
    match m.screen {
        Screen::NavidromeAlbumList => ui
            .nd
            .list(reborn_core::AlbumKind::from_key(filter)?)?
            .albums
            .get(i),
        Screen::NavidromeArtist => match ui.nd.artist_albums(id_and_name(filter).0)? {
            Load::Ready(albums) => albums.get(i),
            _ => None,
        },
        _ => None,
    }
}

const ROW_H: f32 = 53.;
const ROWS: usize = 6;

/// The tile in front of a row, by what the row opens.
fn tile(c: &mut Canvas, ui: &Ui, row: &Item, x: f32, y: f32) {
    if let Some(id) = row.key.strip_prefix("nd_album:") {
        let found = ui.nd.find_album(id);
        cover(
            c,
            ui,
            found.and_then(|a| a.cover.as_deref()),
            &row.label,
            x,
            y,
            38.,
        );
    } else if let Some(id) = row.key.strip_prefix("nd_synced:album:") {
        let found = ui.nd.find_album(id);
        cover(
            c,
            ui,
            found.and_then(|a| a.cover.as_deref()),
            &row.label,
            x,
            y,
            38.,
        );
    } else if row.key.starts_with("nd_playlist:") || row.key.starts_with("nd_synced:playlist:") {
        components::icon_tile(c, x, y, 38., 8., 0x6EA0FFFF, Icon::Note, 20.);
    } else if row.key == "nd_next_tracks" {
        c.icon(Icon::Chevron, x + 19., y + 19., 18., color::MUTED);
    } else if row.key.starts_with("nd_song:") {
        components::icon_tile(c, x, y, 38., 8., color::MUTED, Icon::Note, 18.);
    } else {
        components::icon_tile(c, x, y, 38., 8., 0x6EA0FFFF, Icon::Search, 18.);
    }
}

/// Artists, an artist's albums, an album list, playlists and results: one row each, 38 px
/// tile and two lines.
fn list(
    c: &mut Canvas,
    ui: &Ui,
    m: &AppModel,
    rows: &pages::window::Window<'_>,
    interactive: bool,
) {
    let accent = ui.accent();
    components::status_bar(c, ui, m, &screen_title(m), true);
    let focus = m.navigation.focus.min(rows.len().saturating_sub(1));
    let first = components::list_window(m, focus, ROWS);
    let (from, shown) = components::scroll_rows(ui, first, ROWS, rows.len());
    let rows_start = c.draw.len();
    for (i, row) in rows.range(from, shown) {
        let y = 38. + (i as f32 - first as f32) * ROW_H;
        let selected = interactive && i == focus;
        if row.key.starts_with("nd_head:") {
            // A section's name: Artists, Albums, Songs.
            components::section_label(c, 24., y + ROW_H - 14., &row.label);
            continue;
        }
        if selected {
            components::focus_row(c, 10., y + 1., WIDTH - 24., ROW_H - 3.);
        }
        if row.key.starts_with("nd_song:")
            && m.screen == Screen::NavidromePlaylist
            && nd::tracks_page(id_and_name(&m.navigation.filter).0).is_some()
        {
            c.text_center(39., y + 30., &(i + 1).to_string(), Face::R13, color::MUTED);
        } else if let Some(id) = row.key.strip_prefix("nd_artist:") {
            let key = artist_art(ui, m, id, i);
            components::portrait_row(c, key, &row.label, 20., y + 7., selected);
        } else if let Some(album) = album_at(ui, m, i) {
            cover(c, ui, album.cover.as_deref(), &row.label, 20., y + 7., 38.);
        } else if !crate::search_art::draw(c, ui, m, &row, 20., y + 7., 38.) {
            tile(c, ui, &row, 20., y + 7.);
        }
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
        let synced = [
            row.key
                .strip_prefix("nd_album:")
                .map(|id| format!("album:{id}")),
            row.key
                .strip_prefix("nd_playlist:")
                .map(|id| format!("playlist:{id}")),
        ]
        .into_iter()
        .flatten()
        .any(|key| ui.nd.sync.has(&key));
        if synced {
            // On this player: a check beside the chevron.
            c.icon(Icon::Check, WIDTH - 60., y + ROW_H / 2., 16., accent);
        }
        if row.key.starts_with("nd_artist:")
            || row.key.starts_with("nd_album:")
            || row.key.starts_with("nd_playlist:")
            || row.key.starts_with("nd_synced:")
        {
            c.icon(Icon::Chevron, WIDTH - 36., y + ROW_H / 2., 16., color::DIM);
        }
    }
    for i in components::art_ahead(ui, m, from, shown, rows.len()) {
        if m.screen == Screen::NavidromeArtists {
            artist_art(ui, m, "", i);
            continue;
        }
        if let Some(id) = album_at(ui, m, i).and_then(|a| a.cover.as_deref()) {
            let (key, address) = nd::cover_address(id);
            if !ui.thumb_resident(key) {
                ui.want_logo(key, &address);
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
    if rows.len() > ROWS {
        components::scroll_rail(c, 44., 286., first, rows.len(), ROWS, accent);
    }
    if Ui::lettered(m) && ui.nd_letter(m, focus).is_some() {
        crate::views_library::letter_bubble(c, ui, m, &[], focus);
    }
}

/// An album's or a playlist's page: the cover and what the header says stay, the songs under
/// them scroll.
fn songs(
    c: &mut Canvas,
    ui: &Ui,
    m: &AppModel,
    rows: &pages::window::Window<'_>,
    interactive: bool,
) {
    let accent = ui.accent();
    components::status_bar(c, ui, m, &screen_title(m), true);
    let (id, name) = id_and_name(&m.navigation.filter);
    let page = match m.screen {
        Screen::NavidromeAlbum => ui.nd.album(id),
        _ => ui.nd.playlist(id),
    };
    let Some(Load::Ready(page)) = page else {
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
        let number = page
            .songs
            .get(i)
            .and_then(|s| s.track)
            .filter(|_| m.screen == Screen::NavidromeAlbum)
            .unwrap_or(i as u32 + 1);
        c.text_mid_center(
            34.,
            y + components::PAGE_ROW / 2.,
            &number.to_string(),
            Face::R13,
            color::DIM,
        );
        let face = if selected { Face::S15 } else { Face::R15 };
        crate::skin::service_text(
            c,
            selected && !ui.motion_fixed,
            (56., y + 18., 360.),
            &row.label,
            face,
            color::TEXT,
        );
        crate::skin::service_text(
            c,
            selected && !ui.motion_fixed,
            (56., y + 36., 360.),
            &row.secondary,
            Face::R11,
            color::MUTED,
        );
    }
    components::header_list_motion(c, rows_at, first, count, accent);
    // The header over the list: a song gliding up passes under it.
    c.rect(0., 38., WIDTH, components::PAGE_LIST_TOP - 38., color::BG);
    let size = 104.;
    components::cover_shadow(c, 24., 48., size);
    cover(c, ui, page.cover.as_deref(), name, 24., 48., size);
    c.text_mid(
        144.,
        70.,
        316.,
        &text::fit(Face::S20, name, 316.),
        Face::S20,
        color::TEXT,
    );
    let seconds = ui.nd.seconds(id, m.screen == Screen::NavidromePlaylist);
    let mut facts = vec![components::count(page.songs.len(), "song", "songs")];
    if seconds > 0 {
        facts.push(minutes(seconds));
    }
    c.text_mid(144., 96., 316., &facts.join(" · "), Face::R15, color::TEXT);
    let mut byline = vec![];
    if !page.artist.is_empty() {
        byline.push(page.artist.clone());
    }
    if let Some(year) = page.year.filter(|y| *y > 0) {
        byline.push(year.to_string());
    }
    if m.screen == Screen::NavidromePlaylist && !id.is_empty() {
        byline.insert(0, "Playlist".to_owned());
    }
    let key = match m.screen {
        Screen::NavidromeAlbum => format!("album:{id}"),
        _ => format!("playlist:{id}"),
    };
    if ui.nd.sync.has(&key) {
        byline.push("On this player".to_owned());
    }
    c.text_mid(
        144.,
        118.,
        316.,
        &byline.join(" · "),
        Face::R11,
        color::MUTED,
    );
}

/// "42 min", "1 h 5 min".
fn minutes(seconds: u32) -> String {
    let min = seconds.div_ceil(60);
    if min >= 60 {
        format!("{} h {} min", min / 60, min % 60)
    } else {
        format!("{min} min")
    }
}
