//! Now Playing's seek screen ("Scrub Track", a command the Buttons pages offer; Reborn Default
//! binds it nowhere). The wheel picks a time while the song plays on; Select seeks there, Back
//! leaves without seeking. A skin may draw it with its `scrub` layout.
//!
//! From Monty Anderson's y2k fork of Reborn (MIT).
use crate::{
    canvas::Canvas, components, text::Face, theme::color, Action, AppModel, Effect, Screen, Ui,
};
use reborn_core::{QueueEntryId, Track};

#[derive(Clone, Copy)]
pub(crate) struct Scrub {
    entry: QueueEntryId,
    generation: u64,
    start: u64,
    target: u64,
}

impl Ui {
    /// Now Playing with nothing over it: the only place the seek screen shows.
    fn scrub_screen(&self, m: &AppModel) -> bool {
        m.screen == Screen::NowPlaying
            && !m.screen_off
            && m.navigation.modal.is_none()
            && self.alert.is_none()
            && self.pairing.is_none()
            && self.keyboard.is_none()
            && !self.update_run
            && !matches!(
                m.platform.busy,
                Some(crate::PlatformTask::UpdateApply | crate::PlatformTask::UpdateRollback)
            )
            && m.platform.shutting_down.is_none()
    }

    /// Opens the seek screen at the playing position. A station or a song of unknown length has
    /// nothing to seek in: its options open instead.
    pub(crate) fn start_scrub(&mut self, m: &mut AppModel, tracks: &[Track]) {
        if self.scrub_screen(m) && self.video_takeover(m) {
            self.preview_wheel(Output::Cast, 0);
            return;
        }
        if !self.scrub_screen(m) || self.immich_takeover(m) {
            return;
        }
        let Some((track, entry)) = m.current().zip(m.current_entry_id()) else {
            return;
        };
        if track.is_radio() || track.duration_ms == 0 {
            self.open_context(m, tracks);
            return;
        }
        let start = m.position_ms.min(track.duration_ms - 1);
        self.volume_until = None;
        self.scrub = Some(Scrub {
            entry,
            generation: m.generation,
            start,
            target: start,
        });
    }

    /// The seek screen shows: still the same song, still on a bare Now Playing.
    pub(crate) fn scrubbing(&self, m: &AppModel) -> bool {
        self.scrub.is_some_and(|s| {
            m.current_entry_id() == Some(s.entry)
                && m.generation == s.generation
                && self.scrub_screen(m)
                && !self.video_takeover(m)
                && !self.immich_takeover(m)
        })
    }

    /// The wheel moves the picked time, Select seeks to it, Back cancels; anything else closes
    /// the seek screen and goes on as usual. `None`: not scrubbing, or the action is not ours.
    pub(crate) fn scrub_action(&mut self, m: &AppModel, action: Action) -> Option<Effect> {
        if let Some(effect) = self.preview_action(m, action) {
            return Some(effect);
        }
        let active = self.scrubbing(m);
        let mut s = self.scrub.take()?;
        if !active {
            return None;
        }
        let duration = m.current()?.duration_ms;
        let (forward, speed) = match action {
            Action::WheelClockwise(n) => (true, n),
            Action::WheelCounterClockwise(n) => (false, n),
            Action::Select if s.target != s.start => return Some(Effect::SeekTo(s.target)),
            Action::Select | Action::Back => return Some(Effect::None),
            _ => return None,
        };
        // One second for a precise nudge; a fast spin crosses a long song in larger steps.
        let step = match speed {
            0 | 1 => 1000,
            2 => 3000,
            _ => (duration / 60).clamp(5000, 60_000),
        };
        s.target = if forward {
            s.target
                .saturating_add(step)
                .min(duration.saturating_sub(1))
        } else {
            s.target.saturating_sub(step)
        };
        self.scrub = Some(s);
        Some(Effect::None)
    }

    /// The picked time while the seek screen shows.
    pub(crate) fn scrub_target(&self, m: &AppModel) -> Option<u64> {
        self.scrub.filter(|_| self.scrubbing(m)).map(|s| s.target)
    }

    /// Reborn's own seek screen, for Reborn and for skins without a `scrub` layout.
    pub(crate) fn draw_scrub(&self, c: &mut Canvas, m: &AppModel) {
        if let Some(v) = self
            .video_preview
            .as_ref()
            .filter(|v| self.preview_matches(m, v))
        {
            let chapters = self
                .cast_video
                .details
                .as_ref()
                .filter(|_| v.output == Output::Cast)
                .map(|d| d.chapters.as_slice())
                .unwrap_or_default();
            let title = chapters
                .iter()
                .rev()
                .find(|ch| ch.start_ms <= v.target)
                .map_or("Video Position", |ch| ch.title.as_str());
            draw_position(c, title, v.target, v.duration);
            markers(c, v.duration, chapters.iter().map(|ch| ch.start_ms));
            return;
        }
        let (Some(target), Some(track)) = (self.scrub_target(m), m.current()) else {
            return;
        };
        let chapter = m.book_part().and_then(|(book, part)| {
            let n = book.chapter_at(part, target)?;
            Some(format!("{} · {}", n + 1, book.chapters[n].title))
        });
        draw_position(
            c,
            chapter.as_deref().unwrap_or("Track Position"),
            target,
            track.duration_ms,
        );
        if let Some((book, part)) = m.book_part() {
            markers(
                c,
                track.duration_ms,
                book.chapters
                    .iter()
                    .filter(|ch| ch.part == part)
                    .map(|ch| ch.start_ms),
            );
        }
    }
}

fn markers(c: &mut Canvas, duration: u64, times: impl Iterator<Item = u64>) {
    let mut last = 24.;
    for t in times {
        let x = 24. + 432. * components::progress(t, duration);
        if x >= last + 4. && x < 456. {
            c.rect(x, 310., 1., 5., color::MUTED);
            last = x;
        }
    }
}

fn draw_position(c: &mut Canvas, label: &str, target: u64, duration: u64) {
    let label = crate::text::fit(Face::S20, label, 190.);
    c.rect(0., 244., 480., 116., color::BG);
    c.rect(0., 244., 480., 1., color::RULE);
    c.text(20., 274., &label, Face::S20, color::TEXT);
    let at = format!(
        "{} / {}",
        components::time(target),
        components::time(duration)
    );
    c.text_right(460., 274., &at, Face::S20, color::TEXT);
    let fraction = components::progress(target, duration);
    components::slider(c, 24., 300., 432., fraction, color::ACCENT, true);
    c.text_center(
        240.,
        339.,
        "Turn to seek  ·  Select to confirm  ·  Back to cancel",
        Face::R15,
        color::MUTED,
    );
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Output {
    Cast,
    Plex,
    Jellyfin,
}

pub(crate) struct VideoPreview {
    output: Output,
    receiver: String,
    item: String,
    seq: u64,
    duration: u64,
    target: u64,
}

impl Ui {
    fn preview_matches(&self, m: &AppModel, v: &VideoPreview) -> bool {
        if m.screen_off
            || m.navigation.modal.is_some()
            || self.alert.is_some()
            || self.keyboard.is_some()
            || self.pairing.is_some()
            || self.update_run
        {
            return false;
        }
        match v.output {
            Output::Cast => {
                m.screen == Screen::NowPlaying
                    && self.video_takeover(m)
                    && v.seq == self.cast_video.seq
                    && v.receiver == self.cast_video.target_id
                    && v.item == self.cast_video.item_id
            }
            other => {
                let (screen, r) = if other == Output::Plex {
                    (Screen::PlexRemote, &self.plex.remote)
                } else {
                    (Screen::JellyfinRemote, &self.jf.remote)
                };
                m.screen == screen
                    && r.active
                    && v.receiver == r.target_id
                    && v.item == r.title
                    && v.duration == r.duration_ticks / 10_000
            }
        }
    }

    pub(crate) fn preview_wheel(&mut self, output: Output, steps: i32) -> Effect {
        let (receiver, item, seq, start, duration) = match output {
            Output::Cast => {
                let v = &self.cast_video;
                (
                    &v.target_id,
                    &v.item_id,
                    v.seq,
                    v.position_ms,
                    v.duration_ms,
                )
            }
            other => {
                let r = if other == Output::Plex {
                    &self.plex.remote
                } else {
                    &self.jf.remote
                };
                (
                    &r.target_id,
                    &r.title,
                    0,
                    r.position_ticks / 10_000,
                    r.duration_ticks / 10_000,
                )
            }
        };
        if duration == 0 {
            self.flash("Duration unavailable");
            return Effect::None;
        }
        let v = self.video_preview.get_or_insert_with(|| VideoPreview {
            output,
            receiver: receiver.clone(),
            item: item.clone(),
            seq,
            target: start,
            duration,
        });
        let step = if steps.unsigned_abs() >= 3 {
            (duration / 100).clamp(45_000, 300_000)
        } else {
            15_000 * steps.unsigned_abs() as u64
        };
        v.target = v
            .target
            .saturating_add_signed(i64::from(steps.signum()) * step as i64)
            .min(duration - 1);
        Effect::None
    }

    fn preview_action(&mut self, m: &AppModel, action: Action) -> Option<Effect> {
        let v = self.video_preview.take()?;
        if !self.preview_matches(m, &v) {
            // A confirmation meant for an old receiver must not activate a new remote's Play row.
            return (matches!(
                m.screen,
                Screen::PlexRemote | Screen::JellyfinRemote | Screen::NowPlaying
            ) && m.navigation.modal.is_none()
                && self.alert.is_none()
                && self.pairing.is_none()
                && self.keyboard.is_none()
                && matches!(action, Action::Select))
            .then_some(Effect::None);
        }
        use reborn_core::video_cast::TransportCommand::SeekTicks;
        let command = SeekTicks(v.target.saturating_mul(10_000));
        match action {
            Action::WheelClockwise(_) | Action::WheelCounterClockwise(_) => {
                self.video_preview = Some(v);
                None
            }
            Action::Back => Some(Effect::None),
            Action::Select => Some(match v.output {
                Output::Cast => {
                    Effect::Video(reborn_core::video_player::VideoCommand::SeekMs(v.target))
                }
                Output::Plex => self.px_cmd(command),
                Output::Jellyfin => self.jf_cmd(command),
            }),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn video_wheel_previews_then_sends_one_absolute_seek() {
        let mut ui = Ui::default();
        let mut m = AppModel {
            screen: Screen::NowPlaying,
            ..Default::default()
        };
        ui.cast_video.active = true;
        ui.cast_video.target_id = "ap:tv".into();
        ui.cast_video.duration_ms = 180_000;
        ui.cast_video.position_ms = 5_000;
        for _ in 0..2 {
            assert_eq!(
                ui.action(&mut m, &[], Action::WheelClockwise(1)),
                Effect::None
            );
        }
        assert_eq!(ui.cast_video.position_ms, 5_000);
        assert_eq!(
            ui.action(&mut m, &[], Action::Select),
            Effect::Video(reborn_core::video_player::VideoCommand::SeekMs(35_000))
        );
        ui.action(&mut m, &[], Action::WheelClockwise(1));
        assert_eq!(ui.action(&mut m, &[], Action::Back), Effect::None);
        assert_eq!(m.screen, Screen::NowPlaying);
        assert!(ui.video_preview.is_none());
    }
    #[test]
    fn remote_seek_is_bound_to_receiver_and_converts_ticks() {
        let mut ui = Ui::default();
        let mut m = AppModel {
            screen: Screen::PlexRemote,
            ..Default::default()
        };
        ui.plex.remote.active = true;
        ui.plex.remote.target_id = "tv".into();
        ui.plex.remote.duration_ticks = 900_000_000;
        ui.plex.scrub_mode = true;
        assert_eq!(
            ui.action(&mut m, &[], Action::WheelClockwise(1)),
            Effect::None
        );
        assert!(matches!(
            ui.action(&mut m, &[], Action::Select),
            Effect::Plex(reborn_core::video_cast::PlexRequest::Command {
                command: reborn_core::video_cast::TransportCommand::SeekTicks(150_000_000),
                ..
            })
        ));
        ui.action(&mut m, &[], Action::WheelClockwise(1));
        ui.plex.remote.target_id = "other".into();
        assert_eq!(ui.preview_action(&m, Action::Select), Some(Effect::None));
        assert!(ui.video_preview.is_none());
    }
}
