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
const COVER: f32 = 104.;

pub fn screen(c: &mut Canvas, ui: &Ui, m: &AppModel, tracks: &[Track], interactive: bool) {
    let Some(now) = ui.radio.now.as_ref().filter(|now| now.subwave) else {
        views_system::page(c, ui, m, tracks, interactive);
        return;
    };
    components::status_bar(c, ui, m, &now.name, true);
    let (cx, cy) = (24., 50.);
    components::cover_shadow(c, cx, cy, COVER);
    station_logo(c, ui, now, cx, cy, COVER);
    let x = cx + COVER + 18.;
    let room = WIDTH - x - 18.;
    let mut y = cy + 10.;
    live_pill(c, x, y, "LIVE");
    y += 20.;
    let r = &ui.radio;
    let (title, lines): (String, Vec<&str>) = match (&r.song, &r.segment) {
        (Some((title, artist)), _) => (title.clone(), vec![artist, &r.album]),
        (None, Some(segment)) => (segment.dj.clone(), vec![&segment.show]),
        (None, None) => ("On Air".to_owned(), vec![]),
    };
    for line in text::wrap(Face::S17, &title, room, 2) {
        c.text(x, y + 14., &line, Face::S17, color::TEXT);
        y += 22.;
    }
    for line in lines.into_iter().filter(|line| !line.is_empty()).take(2) {
        c.text_mid(x, y + 8., room, line, Face::R13, color::MUTED);
        y += 19.;
    }
    let page = pages::page(ui, m, tracks);
    let focus = m.navigation.focus.min(page.rows.len().saturating_sub(1));
    let top = (cy + COVER + 16.).max(HEIGHT - 6. - 3. * ROW_H);
    // Four rows (Like, Lyrics, Request and the name) are a little closer together.
    let row_h = ROW_H.min((HEIGHT - 6. - top) / page.rows.len().max(1) as f32);
    for (i, row) in page.rows.iter().enumerate() {
        let (tint, icon) = match row.key.as_str() {
            "subwave_like" if matches!(ui.subwave.like, crate::LikeView::Liked { .. }) => {
                (0xFF5A7AFF, Icon::HeartOn)
            }
            "subwave_like" => (0xFF5A7AFF, Icon::Heart),
            "subwave_lyrics" => (0xA07BFFFF, Icon::Note),
            "subwave_name" => (0x8FD6A8FF, Icon::Person),
            _ => (0x6EA0FFFF, Icon::Search),
        };
        let y = top + i as f32 * row_h;
        components::menu_entry(c, row, y, row_h, tint, icon, interactive && i == focus);
    }
}
