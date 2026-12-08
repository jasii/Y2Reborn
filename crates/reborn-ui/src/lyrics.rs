//! Native lyrics composition. File reads, parsing and wrapping finish before publication.
use crate::{
    canvas::Canvas,
    motion,
    text::{self, Face},
    theme::{color, HEIGHT, WIDTH},
    Ui,
};
use reborn_core::{
    lyrics::{Key, Lyrics},
    Action, AppModel, Effect, PlaybackState, Screen,
};
use std::{cell::Cell, sync::Arc};

const TOP: f32 = 54.;
const BOTTOM: f32 = 326.;
const PITCH: f32 = 30.;

#[derive(Debug)]
struct Row {
    text: String,
    entry: usize,
    y: f32,
}

/// Fixed-metric layout built once on the reader thread, never during drawing.
#[derive(Debug)]
pub struct Prepared {
    pub document: Lyrics,
    rows: Vec<Row>,
    centers: Vec<f32>,
    total: f32,
}
impl Prepared {
    pub fn new(document: Lyrics) -> Self {
        let (mut rows, mut centers, mut y) = (Vec::new(), Vec::new(), 0.);
        for (entry, line) in document.lines.iter().enumerate() {
            let start = y;
            // Untimed lyrics: an empty line is the gap between verses.
            if line.text.is_empty() && !document.synced {
                centers.push(y);
                y += 14.;
                continue;
            }
            let text = if line.text.is_empty() {
                "Instrumental"
            } else {
                &line.text
            };
            for text in text::wrap(Face::S25, text, 424., 4096) {
                rows.push(Row { text, entry, y });
                y += PITCH;
            }
            centers.push((start + y) / 2.);
            y += 14.;
        }
        Self {
            document,
            rows,
            centers,
            total: y,
        }
    }
    fn target(&self, active: Option<usize>) -> f32 {
        active
            .and_then(|i| self.centers.get(i))
            .copied()
            .map_or(0., |y| y - (BOTTOM - TOP) / 2.)
            .clamp(0., self.maximum())
    }
    fn maximum(&self) -> f32 {
        (self.total - (BOTTOM - TOP)).max(0.)
    }
}

#[derive(Clone, Debug, Default)]
pub enum State {
    Loading,
    #[default]
    Missing,
    Ready(Arc<Prepared>),
    Failed(String),
}
#[derive(Default)]
pub struct View {
    pub key: Option<Key>,
    pub state: State,
    manual: Cell<Option<f32>>,
    shown: Cell<f32>,
    generation: Cell<Option<u64>>,
    position: Cell<Option<u64>>,
    snap: Cell<bool>,
}
impl View {
    pub fn publish(&mut self, key: Option<Key>, state: State) {
        self.key = key;
        self.state = state;
        self.follow();
        self.generation.set(None);
        self.position.set(None);
    }
    pub(crate) fn follow(&self) {
        self.manual.set(None);
        self.snap.set(true);
    }
    /// The lyrics shown, whatever they belong to (a station's lyrics have no local track).
    fn ready(&self) -> Option<&Prepared> {
        match &self.state {
            State::Ready(prepared) => Some(prepared),
            _ => None,
        }
    }
    fn prepared(&self, model: &AppModel) -> Option<&Prepared> {
        let track = model.current()?;
        if !reborn_core::lyrics::available(track, &model.sources)
            || !self.key.as_ref()?.matches(track, &model.sources)
        {
            return None;
        }
        match &self.state {
            State::Ready(prepared) => Some(prepared),
            _ => None,
        }
    }
    pub fn active(&self, model: &AppModel) -> Option<usize> {
        self.prepared(model)?.document.active(model.position_ms)
    }
    fn scroll(&self, prepared: Option<&Prepared>, steps: i32) {
        if let Some(prepared) = prepared {
            let offset = self.manual.get().unwrap_or(self.shown.get());
            self.manual.set(Some(
                (offset + steps as f32 * PITCH).clamp(0., prepared.maximum()),
            ));
        }
    }
}

/// The lyrics of the SUB/WAVE song on air: the lines and the position the station's clock
/// gives them (there is no local track or audio position to follow).
#[derive(Default)]
pub struct StationLyrics {
    pub view: View,
    /// How far into the song the listener is, the station's timing correction included.
    pub position_ms: u64,
    /// Changes with the song: the page then follows the lines again from the top.
    pub serial: u64,
}

impl StationLyrics {
    /// The line the position is at, for the owner to see when a redraw is due.
    pub fn active(&self) -> Option<usize> {
        self.view.ready()?.document.active(self.position_ms)
    }
}

impl Ui {
    /// The new menu entry uses ordinary context-menu selection and navigation.
    pub(crate) fn lyrics_menu(&mut self, model: &mut AppModel, key: &str) -> Option<Effect> {
        if key != "lyrics" || model.screen != Screen::NowPlaying {
            return None;
        }
        Self::go(model, Screen::Lyrics, "");
        self.lyrics.follow();
        Some(Effect::None)
    }
    /// Wheel browsing is local to Lyrics; physical playback actions retain their normal routing.
    pub(crate) fn lyrics_action(&mut self, model: &AppModel, action: Action) -> Option<Effect> {
        let station = match model.screen {
            Screen::Lyrics => false,
            Screen::SubWaveLyrics => true,
            _ => return None,
        };
        if model.screen_off
            || model.navigation.modal.is_some()
            || self.keyboard.is_some()
            || self.alert.is_some()
            || self.update_run
            || model.platform.busy.is_some()
            || model.platform.shutting_down.is_some()
        {
            return None;
        }
        let (view, prepared) = if station {
            (&self.station_lyrics.view, self.station_lyrics.view.ready())
        } else {
            (&self.lyrics, self.lyrics.prepared(model))
        };
        match action {
            Action::WheelClockwise(n) => view.scroll(prepared, i32::from(n.max(1))),
            Action::WheelCounterClockwise(n) => view.scroll(prepared, -i32::from(n.max(1))),
            Action::Select => view.follow(),
            Action::SeekForward
            | Action::SeekBackward
            | Action::PreviousTrack
            | Action::NextTrack => {
                view.follow();
                return None;
            }
            _ => return None,
        }
        Some(Effect::None)
    }
}

/// What the lines follow: the audible position, the song (a new one starts at the top) and
/// whether the music runs (paused lyrics stay where they are).
struct Clock {
    position_ms: u64,
    generation: u64,
    playing: bool,
}

/// The SUB/WAVE station's lyrics page.
pub(crate) fn draw_station(c: &mut Canvas, ui: &Ui, model: &AppModel) {
    let station = &ui.station_lyrics;
    let view = &station.view;
    let clock = Clock {
        position_ms: station.position_ms,
        generation: station.serial,
        playing: model.playback == PlaybackState::Playing,
    };
    if let Some(prepared) = view.ready() {
        draw_lines(c, ui, view, prepared, &clock);
    } else {
        let (title, body) = match &view.state {
            State::Loading => ("Loading lyrics…", ""),
            State::Failed(reason) => ("Can't show lyrics", reason.as_str()),
            _ => ("No lyrics for this song", "The station has none for it."),
        };
        c.text_center(240., 164., title, Face::S25, color::TEXT);
        for (i, row) in text::wrap(Face::R15, body, 390., 4).iter().enumerate() {
            c.text_center(240., 199. + i as f32 * 21., row, Face::R15, color::MUTED);
        }
    }
    let title = match (&ui.radio.song, &ui.radio.now) {
        (Some((title, _)), _) => title.as_str(),
        (None, Some(now)) => now.name.as_str(),
        (None, None) => "On Air",
    };
    let back = view.ready().is_none().then_some("Back · SubWave");
    frame(c, model, title, view, back);
}

pub(crate) fn draw(c: &mut Canvas, ui: &Ui, model: &AppModel) {
    let view = &ui.lyrics;
    if let Some(prepared) = view.prepared(model) {
        let clock = Clock {
            position_ms: model.position_ms,
            generation: model.generation,
            playing: model.playback == PlaybackState::Playing,
        };
        draw_lines(c, ui, view, prepared, &clock);
    } else {
        let same = model.current().is_some_and(|t| {
            view.key
                .as_ref()
                .is_some_and(|key| key.matches(t, &model.sources))
        });
        let (title, body) = match &view.state {
            State::Loading if same => ("Loading lyrics…", ""),
            State::Failed(reason) if same => ("Unable to read lyrics", reason.as_str()),
            _ => (
                "No lyrics found",
                "Add an .lrc file beside your song, or lyrics to its tags, to see them here.",
            ),
        };
        c.text_center(240., 164., title, Face::S25, color::TEXT);
        for (i, row) in text::wrap(Face::R15, body, 390., 4).iter().enumerate() {
            c.text_center(240., 199. + i as f32 * 21., row, Face::R15, color::MUTED);
        }
    }
    let title = model
        .current()
        .map(crate::track_title)
        .unwrap_or("Now Playing");
    let back = view
        .prepared(model)
        .is_none()
        .then_some("Back · Now Playing");
    frame(c, model, title, view, back);
}

/// The bands over the lines: the title, the playback state and the hint.
fn frame(c: &mut Canvas, model: &AppModel, title: &str, view: &View, back: Option<&str>) {
    // The same opaque bands as native list windows clip text under the context and controls.
    c.rect(0., 0., WIDTH, TOP, color::BG);
    c.rect(0., BOTTOM, WIDTH, HEIGHT - BOTTOM, color::BG);
    c.text(20., 20., "LYRICS", Face::S10, color::ACCENT);
    c.text_mid(20., 38., 405., title, Face::S13, color::TEXT);
    let status = match model.playback {
        PlaybackState::Playing => "",
        PlaybackState::Paused => "Paused",
        PlaybackState::Buffering => "Starting…",
        PlaybackState::Stopped => "Stopped",
        PlaybackState::Error => "Playback stopped",
    };
    c.text_right(460., 20., status, Face::R11, color::MUTED);
    let hint = if let Some(back) = back {
        back
    } else if view.ready().is_some_and(|p| !p.document.synced) {
        "Wheel · Browse lyrics"
    } else if view.manual.get().is_some() {
        "Browsing · Centre to follow"
    } else {
        "Wheel · Browse lyrics     Centre · Follow"
    };
    c.text_center(240., 348., hint, Face::R11, color::MUTED);
}

fn draw_lines(c: &mut Canvas, ui: &Ui, view: &View, prepared: &Prepared, clock: &Clock) {
    let active = prepared.document.active(clock.position_ms);
    let changed = view.generation.replace(Some(clock.generation)) != Some(clock.generation);
    let jumped = view
        .position
        .replace(Some(clock.position_ms))
        .is_some_and(|old| old.abs_diff(clock.position_ms) > 1500);
    if changed || jumped {
        view.follow();
    }
    let target = view.manual.get().unwrap_or_else(|| prepared.target(active));
    if view.snap.replace(false) || !clock.playing {
        ui.motion.reset("lyrics-scroll", target);
    }
    let offset = ui.ease("lyrics-scroll", None, target, motion::CALM, 0.3);
    view.shown.set(offset);
    let stamp = active.map(|i| prepared.document.lines[i].at_ms);
    let first = prepared.rows.partition_point(|row| row.y + PITCH <= offset);
    for row in &prepared.rows[first..] {
        let y = TOP + row.y - offset;
        if y >= BOTTOM {
            break;
        }
        // A row whose baseline went under the title band would show only its descenders below
        // the band's edge (seen on the player): it is gone.
        if y + 23. < TOP + 2. {
            continue;
        }
        let at = prepared.document.lines[row.entry].at_ms;
        let color = if stamp == Some(at) {
            color::ACCENT
        } else if prepared.document.synced {
            color::MUTED
        } else {
            color::TEXT
        };
        c.text(28., y + 23., &row.text, Face::S25, color);
        if stamp == Some(at) {
            c.rect(14., y + 4., 3., 23., color::ACCENT);
        }
    }
}

#[cfg(test)]
#[path = "lyrics_tests.rs"]
mod tests;
