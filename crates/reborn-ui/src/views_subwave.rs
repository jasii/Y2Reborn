//! The SubWave screen: the song (or the DJ) of the SUB/WAVE station on air with its cover, then
//! a row each for Like, Lyrics and Request, as many as the station offers.
use crate::{
    canvas::{Canvas, Icon},
    components::{self, live_pill, station_logo},
    pages,
    text::{self, Face},
    theme::{color, HEIGHT, WIDTH},
    views_system, Ui,
};
use reborn_core::{AppModel, Track};

const ROW_H: f32 = 48.;
const COVER: f32 = 84.;

pub fn screen(c: &mut Canvas, ui: &Ui, m: &AppModel, tracks: &[Track], interactive: bool) {
    let Some(now) = ui.radio.now.as_ref().filter(|now| now.subwave) else {
        views_system::page(c, ui, m, tracks, interactive);
        return;
    };
    components::status_bar(c, ui, m, &now.name, true);
    let (cx, cy) = (24., 46.);
    components::cover_shadow(c, cx, cy, COVER);
    station_logo(c, ui, now, cx, cy, COVER);
    let x = cx + COVER + 18.;
    let room = WIDTH - x - 18.;
    let mut y = cy + 2.;
    live_pill(c, x, y, "LIVE");
    y += 18.;
    let r = &ui.radio;
    let (title, lines): (String, Vec<&str>) = match (&r.song, &r.segment) {
        (Some((title, artist)), _) => (title.clone(), vec![artist, &r.album]),
        (None, Some(segment)) => (segment.dj.clone(), vec![&segment.show]),
        (None, None) => ("On Air".to_owned(), vec![]),
    };
    for line in text::wrap(Face::S17, &title, room, 1) {
        c.text(x, y + 14., &line, Face::S17, color::TEXT);
        y += 22.;
    }
    for line in lines.into_iter().filter(|line| !line.is_empty()).take(2) {
        c.text_mid(x, y + 8., room, line, Face::R13, color::MUTED);
        y += 19.;
    }
    let page = pages::page(ui, m, tracks);
    let focus = m.navigation.focus.min(page.rows.len().saturating_sub(1));
    let top = cy + COVER + 10.;
    // Full-height rows; when they do not all fit, the window follows the focus.
    let visible = (((HEIGHT - 4. - top) / ROW_H).floor() as usize).max(1);
    let first = focus
        .saturating_sub(visible - 1)
        .min(page.rows.len().saturating_sub(visible));
    components::scroll_rail(
        c,
        top + 4.,
        visible as f32 * ROW_H - 8.,
        first,
        page.rows.len(),
        visible,
        color::ACCENT,
    );
    for (i, row) in page.rows.iter().enumerate().skip(first).take(visible) {
        let (tint, icon) = match row.key.as_str() {
            "subwave_like" if matches!(ui.subwave.like, crate::LikeView::Liked { .. }) => {
                (0xFF5A7AFF, Icon::HeartOn)
            }
            "subwave_like" => (0xFF5A7AFF, Icon::Heart),
            "subwave_lyrics" => (0xA07BFFFF, Icon::Note),
            "subwave_name" => (0x8FD6A8FF, Icon::Person),
            "subwave_stations" => (0xFFB45AFF, Icon::Broadcast),
            _ => (0x6EA0FFFF, Icon::Search),
        };
        let y = top + (i - first) as f32 * ROW_H;
        components::menu_entry(c, row, y, ROW_H, tint, icon, interactive && i == focus);
    }
}
