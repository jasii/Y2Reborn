//! The cast video player on Now Playing (poster, title, episode, progress, Ends at) and its
//! options pages.

use crate::{
    canvas::{Canvas, Icon},
    components,
    pages::Page,
    text::{self, Face},
    theme::{color, HEIGHT, WIDTH},
    time_zone, Item, RowKind, Ui,
};
use reborn_core::clock;
use reborn_core::video_player::{
    ends_in_secs, speed_label, Quality, VideoPlayer, VideoService, SPEEDS,
};
use reborn_core::AppModel;
use reborn_graphics::{Quad, Tex};

/// What the app fetches a poster by: `vposter:plex:<id>` or `vposter:jf:<id>`.
pub const POSTER_PREFIX: &str = "vposter:";

/// The cache key and address of an item's poster.
pub fn poster_address(service: VideoService, item_id: &str) -> (u64, String) {
    let service = match service {
        VideoService::Plex => "plex",
        VideoService::Jellyfin => "jf",
    };
    let address = format!("{POSTER_PREFIX}{service}:{item_id}");
    (reborn_core::logo_key(&address), address)
}

fn clock_of(ms: u64) -> String {
    let secs = ms / 1000;
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// "Ends at 21:40": the local time the video ends at this speed.
fn ends_at(ui: &Ui, m: &AppModel, v: &VideoPlayer) -> Option<String> {
    if v.duration_ms == 0 {
        return None;
    }
    let rule = time_zone::rule(m);
    let left = i64::try_from(ends_in_secs(v.position_ms, v.duration_ms, v.speed)).ok()?;
    let local = rule.local(time_zone::now(ui).saturating_add(left));
    let twelve = clock::twelve_hour(&m.settings.time_zone);
    Some(format!("Ends at {}", clock::clock_text(&local, twelve)))
}

fn poster(c: &mut Canvas, ui: &Ui, v: &VideoPlayer, x: f32, y: f32, w: f32, h: f32) {
    let (key, address) = poster_address(v.service, &v.item_id);
    if ui.thumb_resident(key) {
        c.draw.push(Quad {
            tex: Tex::Thumb(key),
            ..Quad::rect(x, y, w, h, color::TEXT)
        });
        return;
    }
    ui.want_logo(key, &address);
    c.rrect(x, y, w, h, 6., 0xFFFFFF18);
    c.icon(Icon::Play, x + w / 2., y + h / 2., 28., color::MUTED);
}

/// Now Playing while a cast video holds it.
pub fn player(c: &mut Canvas, ui: &Ui, m: &AppModel) {
    let v = &ui.cast_video;
    components::status_bar(c, ui, m, "", true);
    let (px, py, pw, ph) = (16., 44., 120., 180.);
    poster(c, ui, v, px, py, pw, ph);
    let tx = px + pw + 14.;
    let tw = WIDTH - tx - 16.;
    let mut y = py + 14.;
    let tag = format!("Casting to {}", v.target_name);
    c.text(
        tx,
        y,
        &text::fit(Face::R11, &tag, tw),
        Face::R11,
        ui.accent(),
    );
    y += 26.;
    for line in text::wrap(Face::S15, &v.title, tw, 3).iter() {
        c.text(tx, y, line, Face::S15, color::TEXT);
        y += 20.;
    }
    if !v.subtitle.is_empty() {
        y += 2.;
        let sub = text::fit(Face::S13, &v.subtitle, tw);
        c.text(tx, y, &sub, Face::S13, color::MUTED);
        y += 20.;
    }
    if let Some(chapter) = v
        .chapter_at()
        .and_then(|i| v.details.as_ref()?.chapters.get(i))
    {
        let line = text::fit(Face::R11, &chapter.title, tw);
        c.text(tx, y, &line, Face::R11, color::MUTED);
        y += 18.;
    }
    if v.speed != 100 {
        c.text(tx, y, &speed_label(v.speed), Face::R11, color::MUTED);
    }
    let icon = if v.paused { Icon::Play } else { Icon::Pause };
    c.icon(icon, tx + 12., py + ph - 12., 22., color::TEXT);
    let duration = v.duration_ms.max(1);
    let done = (v.position_ms.min(duration) as f32 / duration as f32).clamp(0., 1.);
    let (bar_x, bar_w, bar_y) = (16., WIDTH - 32., HEIGHT - 44.);
    c.rrect(bar_x, bar_y, bar_w, 4., 2., 0xFFFFFF30);
    c.rrect(bar_x, bar_y, (bar_w * done).max(4.), 4., 2., ui.accent());
    let state = if v.paused { "Paused · " } else { "" };
    let now = format!("{state}{}", clock_of(v.position_ms));
    c.text(16., HEIGHT - 22., &now, Face::R11, color::MUTED);
    if v.duration_ms > 0 {
        let total = clock_of(v.duration_ms);
        c.text_right(WIDTH - 16., HEIGHT - 22., &total, Face::R11, color::MUTED);
    }
    if let Some(ends) = ends_at(ui, m, v) {
        c.text_center(WIDTH / 2., HEIGHT - 22., &ends, Face::R11, color::MUTED);
    }
}

/// The title of a video options page.
pub fn options_title(filter: &str) -> &'static str {
    match filter {
        "audio" => "Audio",
        "subs" => "Subtitles",
        "chapters" => "Chapters",
        "speed" => "Speed",
        "quality" => "Quality",
        _ => "Video",
    }
}

fn check(label: impl Into<String>, key: impl Into<String>, on: bool) -> Item {
    Item::new(label, key).with_kind(RowKind::Check(on))
}

fn open(label: &str, list: &str, value: impl Into<String>) -> Item {
    Item::new(label, format!("vp_open:{list}"))
        .with_secondary(value)
        .with_kind(RowKind::Chevron)
}

/// `Screen::VideoOptions`: the player's options, or one of its lists.
pub fn options_page(ui: &Ui, m: &AppModel) -> Page {
    let v = &ui.cast_video;
    let d = v.details.as_ref();
    let rows = match m.navigation.filter.as_str() {
        "audio" => d.map_or_else(Vec::new, |d| {
            d.audio
                .iter()
                .map(|s| {
                    let on = v.options.audio.as_deref().map_or(s.selected, |a| a == s.id);
                    check(s.label.clone(), format!("vp_audio:{}", s.id), on)
                })
                .collect()
        }),
        "subs" => {
            let chosen = v.options.subtitle.as_deref();
            let mut rows = vec![check("Off", "vp_sub_off", chosen.is_none())];
            for s in d.map_or(&[][..], |d| &d.subtitles[..]) {
                let on = chosen == Some(s.id.as_str());
                rows.push(check(s.label.clone(), format!("vp_sub:{}", s.id), on));
            }
            rows
        }
        "chapters" => d.map_or_else(Vec::new, |d| {
            d.chapters
                .iter()
                .map(|ch| {
                    Item::new(ch.title.clone(), format!("vp_chapter:{}", ch.start_ms))
                        .with_secondary(clock_of(ch.start_ms))
                })
                .collect()
        }),
        "speed" => SPEEDS
            .iter()
            .map(|&s| check(speed_label(s), format!("vp_speed:{s}"), s == v.speed))
            .collect(),
        "quality" => Quality::ALL
            .iter()
            .map(|q| {
                let key = format!("vp_quality:{}", q.key());
                check(q.label(), key, *q == v.options.quality)
            })
            .collect(),
        _ => main_rows(ui, m),
    };
    if rows.is_empty() {
        return Page::hero(options_title(&m.navigation.filter), "Loading…");
    }
    Page::default().with_rows(rows)
}

fn main_rows(ui: &Ui, m: &AppModel) -> Vec<Item> {
    let v = &ui.cast_video;
    let d = v.details.as_ref();
    let audio = d
        .and_then(|d| {
            d.audio
                .iter()
                .find(|s| v.options.audio.as_deref().map_or(s.selected, |a| a == s.id))
        })
        .map_or(String::new(), |s| s.label.clone());
    let subs = d
        .zip(v.options.subtitle.as_deref())
        .and_then(|(d, id)| d.subtitles.iter().find(|s| s.id == id))
        .map_or("Off".to_owned(), |s| s.label.clone());
    let mut rows = vec![
        open("Audio", "audio", audio),
        open("Subtitles", "subs", subs),
    ];
    if d.is_some_and(|d| !d.chapters.is_empty()) {
        rows.push(open("Chapters", "chapters", ""));
    }
    if v.supports_speed {
        rows.push(open("Speed", "speed", speed_label(v.speed)));
    }
    rows.push(open("Quality", "quality", v.options.quality.label()));
    if v.has_episode(true) {
        rows.push(Item::new("Next Episode", "vp_next"));
    }
    if v.has_episode(false) {
        rows.push(Item::new("Previous Episode", "vp_previous"));
    }
    rows.push(Item::new("Auto Play Next", "vp_auto_next").with_kind(RowKind::Toggle(v.auto_next)));
    if m.current().is_some() {
        rows.push(Item::new("Music", "vp_music"));
    }
    rows.push(Item::new("Stop Casting", "vp_stop"));
    rows
}
