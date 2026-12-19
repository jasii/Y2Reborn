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

impl Ui {
    /// Scope both the in-memory texture and disk filename. Leave the fetch
    /// address untouched so server-local item IDs remain valid.
    pub(crate) fn scoped_poster(&self, (key, address): (u64, String)) -> (u64, String) {
        let scope = match address
            .strip_prefix(POSTER_PREFIX)
            .and_then(|s| s.split_once(':'))
        {
            Some(("plex" | "plexs" | "plexw", _)) => self.plex.poster_scope,
            Some(("jf" | "jfs" | "jfw", _)) => self.jf.poster_scope,
            _ => 0,
        };
        (key ^ scope.rotate_left(17), address)
    }
}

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

/// "Ends at 21:40": the local time the video ends at this speed. Paused, the time keeps
/// moving, so it is left out until the video plays again.
fn ends_at(ui: &Ui, m: &AppModel, v: &VideoPlayer) -> Option<String> {
    if v.duration_ms == 0 || v.paused {
        return None;
    }
    let rule = time_zone::rule(m);
    let left = i64::try_from(ends_in_secs(v.position_ms, v.duration_ms, v.speed)).ok()?;
    let local = rule.local(time_zone::now(ui).saturating_add(left));
    let twelve = clock::twelve_hour(&m.settings.time_zone);
    Some(format!("Ends at {}", clock::clock_text(&local, twelve)))
}

/// The cache key and address of a picture fetched by its public address (an avatar).
pub fn picture_address(url: &str) -> (u64, String) {
    let address = format!("{POSTER_PREFIX}url:{url}");
    (reborn_core::logo_key(&address), address)
}

pub(crate) fn poster(c: &mut Canvas, ui: &Ui, v: &VideoPlayer, x: f32, y: f32, w: f32, h: f32) {
    let (key, address) = ui.scoped_poster(poster_address(v.service, &v.item_id));
    if ui.thumb_resident(key) {
        c.draw.push(Quad {
            tex: Tex::Thumb(key),
            ..Quad::rect(x, y, w, h, color::TEXT)
        });
        return;
    }
    ui.want_logo(key, &address);
    // Reuse a resident browser poster until the larger image arrives.
    let small = match v.service {
        VideoService::Plex => crate::views_plex::thumb_address,
        VideoService::Jellyfin => crate::views_jellyfin::thumb_address,
    };
    let (thumb, _) = ui.scoped_poster(small(&v.item_id, false));
    if ui.thumb_resident(thumb) {
        c.draw.push(Quad {
            tex: Tex::Thumb(thumb),
            ..Quad::rect(x, y, w, h, color::TEXT)
        });
        return;
    }
    if crate::components::service_fallback(c, ui, Some(key), (x, y, w, h)) {
        return;
    }
    c.rrect(x, y, w, h, 6., 0xFFFFFF18);
    c.icon(Icon::Play, x + w / 2., y + h / 2., w * 0.25, color::MUTED);
}

/// Where the player's parts stand on the 480 x 360 screen.
pub(crate) struct PlayerLayout {
    /// The poster: x, y, width, height (2:3).
    pub poster: (f32, f32, f32, f32),
    /// The text column: left edge and width.
    pub text_x: f32,
    pub text_w: f32,
    /// The progress bar: x, y, width, height.
    pub bar: (f32, f32, f32, f32),
    /// The baseline of the times under the bar.
    pub times_y: f32,
}

pub(crate) const PLAYER: PlayerLayout = PlayerLayout {
    poster: (16., 44., 160., 240.),
    text_x: 192.,
    text_w: WIDTH - 192. - 16.,
    bar: (16., HEIGHT - 50., WIDTH - 32., 6.),
    times_y: HEIGHT - 16.,
};

/// The line under the title: "Playing · 12:03 / 45:00".
fn state_line(v: &VideoPlayer) -> String {
    let state = if v.paused { "Paused" } else { "Playing" };
    if v.duration_ms > 0 {
        let (at, total) = (clock_of(v.position_ms), clock_of(v.duration_ms));
        format!("{state} · {at} / {total}")
    } else {
        format!("{state} · {}", clock_of(v.position_ms))
    }
}

fn done(v: &VideoPlayer) -> f32 {
    let duration = v.duration_ms.max(1);
    (v.position_ms.min(duration) as f32 / duration as f32).clamp(0., 1.)
}

/// Now Playing while a cast video holds it.
pub fn player(c: &mut Canvas, ui: &Ui, m: &AppModel, interactive: bool) {
    let v = &ui.cast_video;
    let l = &PLAYER;
    components::status_bar(c, ui, m, "", true);
    let (px, py, pw, ph) = l.poster;
    poster(c, ui, v, px, py, pw, ph);
    let (tx, tw) = (l.text_x, l.text_w);
    // The text stops above the play icon at the poster's foot.
    let text_bottom = py + ph - 40.;
    let mut y = py + 18.;
    let tag = format!("Casting to {}", v.target_name);
    c.text(
        tx,
        y,
        &text::fit(Face::R13, &tag, tw),
        Face::R13,
        ui.accent(),
    );
    y += 32.;
    for line in text::wrap(Face::S20, &v.title, tw, 3).iter() {
        c.text(tx, y, line, Face::S20, color::TEXT);
        y += 26.;
    }
    let mut extra = Vec::new();
    if !v.subtitle.is_empty() {
        extra.push((v.subtitle.clone(), Face::S15));
    }
    if let Some(chapter) = v
        .chapter_at()
        .and_then(|i| v.details.as_ref()?.chapters.get(i))
    {
        extra.push((chapter.title.clone(), Face::R13));
    }
    if v.speed != 100 {
        extra.push((speed_label(v.speed), Face::R13));
    }
    for (line, face) in extra {
        y += 2.;
        if y > text_bottom {
            break;
        }
        c.text(tx, y, &text::fit(face, &line, tw), face, color::MUTED);
        y += 22.;
    }
    transport(c, ui, (tx, py + ph - 22.), interactive);
    let (bar_x, bar_y, bar_w, bar_h) = l.bar;
    c.rrect(bar_x, bar_y, bar_w, bar_h, bar_h / 2., 0xFFFFFF30);
    let fill = (bar_w * done(v)).max(bar_h);
    c.rrect(bar_x, bar_y, fill, bar_h, bar_h / 2., ui.accent());
    let state = if v.paused { "Paused · " } else { "" };
    let now = format!("{state}{}", clock_of(v.position_ms));
    c.text(bar_x, l.times_y, &now, Face::R15, color::MUTED);
    if v.duration_ms > 0 {
        let total = clock_of(v.duration_ms);
        c.text_right(bar_x + bar_w, l.times_y, &total, Face::R15, color::MUTED);
    }
    if let Some(ends) = ends_at(ui, m, v) {
        c.text_center(WIDTH / 2., l.times_y, &ends, Face::R15, color::MUTED);
    }
}

/// The play/pause control at the poster's foot, as Now Playing draws it (a disc with the
/// icon, wearing the focus), and what the other buttons do beside it.
fn transport(c: &mut Canvas, ui: &Ui, (x, cy): (f32, f32), interactive: bool) {
    let v = &ui.cast_video;
    let at = c.draw.len();
    c.disc(x + 20., cy, 20., color::TEXT);
    if interactive {
        c.mark_focus(at);
    }
    let icon = if v.paused {
        Icon::PlayLarge
    } else {
        Icon::PauseLarge
    };
    c.icon(icon, x + 21., cy, 20., color::INK);
    let hint_x = x + 56.;
    let w = WIDTH - 16. - hint_x;
    let skip = format!(
        "Prev {}s \u{b7} Next {}s",
        crate::video_player::SKIP_BACK_SECS,
        crate::video_player::SKIP_FORWARD_SECS
    );
    c.text_mid(hint_x, cy - 10., w, &skip, Face::R13, color::MUTED);
    c.text_mid(
        hint_x,
        cy + 10.,
        w,
        "Select for Options",
        Face::R13,
        color::MUTED,
    );
}

/// Home's card beside the menu while a cast video holds Now Playing: its poster, title,
/// whether it plays, where it is and when it ends. `cx` is the card's centre.
pub(crate) fn home_card(c: &mut Canvas, ui: &Ui, m: &AppModel, cx: f32, width: f32) {
    let v = &ui.cast_video;
    let (pw, ph) = (120., 180.);
    c.glow(cx, 150., 130., 150., 0xFFFFFF14);
    poster(c, ui, v, cx - pw / 2., 52., pw, ph);
    let tag = format!("Casting to {}", v.target_name);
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
        &text::fit(Face::S15, &v.title, width),
        Face::S15,
        color::TEXT,
    );
    let line = text::fit(Face::R11, &state_line(v), width);
    c.text_center(
        cx,
        282. + Face::R11.mid_offset(),
        &line,
        Face::R11,
        color::MUTED,
    );
    let (bar_x, bar_w) = (cx - width / 2. + 16., width - 32.);
    c.rrect(bar_x, 296., bar_w, 4., 2., 0xFFFFFF30);
    c.rrect(bar_x, 296., (bar_w * done(v)).max(4.), 4., 2., ui.accent());
    if let Some(ends) = ends_at(ui, m, v) {
        let ends = text::fit(Face::R11, &ends, width);
        c.text_center(
            cx,
            312. + Face::R11.mid_offset(),
            &ends,
            Face::R11,
            color::MUTED,
        );
    }
}

/// The title of a video options page.
pub fn options_title(filter: &str) -> &'static str {
    match filter {
        "tv_audio" => "TV Audio",
        "tv_text" => "TV Subtitles",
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
        kind @ ("tv_audio" | "tv_text") => {
            let audio = kind == "tv_audio";
            let mut rows = Vec::new();
            if !audio {
                rows.push(check(
                    "Off",
                    "vp_tv_off",
                    !v.receiver_tracks.iter().any(|t| !t.audio && t.selected),
                ));
            }
            for t in v.receiver_tracks.iter().filter(|t| t.audio == audio) {
                rows.push(check(&t.label, format!("vp_{kind}:{}", t.id), t.selected));
            }
            rows
        }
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
        let what = options_title(&m.navigation.filter).to_lowercase();
        return Page::busy("Loading…", format!("Reading {what} from the server."));
    }
    Page::default().with_rows(rows)
}

/// The row a video options list opens on: the one that is checked (the choice now in
/// force), else the first.
pub fn open_focus(ui: &Ui, m: &AppModel) -> usize {
    options_page(ui, m)
        .rows
        .iter()
        .position(|r| matches!(r.kind, RowKind::Check(true)))
        .unwrap_or(0)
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
    for (audio, key) in [(true, "tv_audio"), (false, "tv_text")] {
        let mut tracks = v.receiver_tracks.iter().filter(|t| t.audio == audio);
        if tracks.clone().next().is_some() {
            let selected = tracks
                .find(|t| t.selected)
                .map_or(if audio { "" } else { "Off" }, |t| t.label.as_str());
            rows.push(open(options_title(key), key, selected));
        }
    }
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

#[cfg(test)]
mod layout_tests {
    use super::*;

    #[test]
    fn the_player_fills_the_screen_and_stays_on_it() {
        let l = &PLAYER;
        let (px, py, pw, ph) = l.poster;
        assert!(px >= 0. && py >= 36. && px + pw <= l.text_x);
        assert!((pw * 1.5 - ph).abs() < 0.5, "posters are 2:3");
        assert!(ph >= HEIGHT / 2., "the poster fills the screen's height");
        assert!(l.text_x + l.text_w <= WIDTH - 16.);
        let (bx, by, bw, bh) = l.bar;
        assert!(by > py + ph, "the bar is under the poster");
        assert!(bx >= 0. && bx + bw <= WIDTH && by + bh < l.times_y - 12.);
        assert!(l.times_y <= HEIGHT - 8.);
    }

    #[test]
    fn the_state_line_says_playing_and_where() {
        let v = VideoPlayer {
            position_ms: 61_000,
            duration_ms: 3_600_000,
            ..VideoPlayer::default()
        };
        assert_eq!(state_line(&v), "Playing · 1:01 / 1:00:00");
        let paused = VideoPlayer {
            paused: true,
            ..VideoPlayer::default()
        };
        assert_eq!(state_line(&paused), "Paused · 0:00");
        assert!((done(&v) - 61. / 3600.).abs() < 1e-4);
    }
}
