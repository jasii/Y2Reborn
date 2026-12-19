//! The cast video player on Now Playing: which player Now Playing shows, the click wheel on it,
//! and its options (audio, subtitles, chapters, speed, quality, episodes, Stop Casting).

use crate::{Action, AppModel, Effect, Screen, Ui};
use reborn_core::buttons::{Command, Control, Gesture, Layer};
use reborn_core::video_cast::{CastTarget, MediaItem, TransportCommand};
use reborn_core::video_player::{video_wins, Quality, VideoCommand, VideoService, VideoStart};
use std::time::{Duration, Instant};

/// Seconds Previous and Next move through the video.
pub(crate) const SKIP_BACK_SECS: i32 = 10;
pub(crate) const SKIP_FORWARD_SECS: i32 = 30;
/// A held Previous/Next repeats; one hold changes the episode once.
const EPISODE_HOLD_GAP: Duration = Duration::from_millis(1500);
const VOLUME_STEP: u8 = 3;

/// A Chromecast or AirPlay receiver: the video plays on Now Playing.
pub(crate) fn is_video_target(target_id: &str) -> bool {
    target_id.starts_with("cc:") || target_id.starts_with("ap:")
}

/// What a button does on the video player.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VideoKey {
    PlayPause,
    SkipBack,
    SkipForward,
    PreviousEpisode,
    NextEpisode,
    /// Detents, clockwise positive.
    Wheel(i32),
}

/// The click wheel on the video player: Play/Pause plays and pauses, Previous/Next skip back and
/// forward, held they change the episode, the wheel turns the volume (or scrubs). Select opens
/// the options (see `Ui::select`).
pub(crate) fn video_key(action: Action) -> Option<VideoKey> {
    match action {
        Action::PlayPause => Some(VideoKey::PlayPause),
        Action::PreviousTrack => Some(VideoKey::SkipBack),
        Action::NextTrack => Some(VideoKey::SkipForward),
        Action::SeekBackward => Some(VideoKey::PreviousEpisode),
        Action::SeekForward => Some(VideoKey::NextEpisode),
        Action::WheelClockwise(n) => Some(VideoKey::Wheel(i32::from(n))),
        Action::WheelCounterClockwise(n) => Some(VideoKey::Wheel(-i32::from(n))),
        _ => None,
    }
}

/// The wheel as volume (`Some(level)`) or as a scrub (`None`): a receiver without volume, or a
/// Now Playing wheel set to seek, scrubs.
pub(crate) fn wheel_volume(volume: u8, detents: i32, scrub: bool) -> Option<u8> {
    if scrub {
        return None;
    }
    let step = detents.unsigned_abs().min(10) as u8 * VOLUME_STEP;
    Some(if detents > 0 {
        volume.saturating_add(step).min(100)
    } else {
        volume.saturating_sub(step)
    })
}

impl Ui {
    /// Whether Now Playing shows the cast video rather than the music.
    pub fn video_takeover(&self, m: &AppModel) -> bool {
        video_wins(
            self.cast_video.active,
            self.cast_video.seq,
            m.current().is_some(),
            self.music_seq,
        )
    }

    /// Local music started: it takes Now Playing.
    pub fn music_started(&mut self) {
        self.np_seq += 1;
        self.music_seq = self.np_seq;
    }

    /// Whether Now Playing shows the Immich slideshow rather than music or cast video.
    pub fn immich_takeover(&self, m: &AppModel) -> bool {
        let ss = &self.immich.slideshow;
        if !ss.active || (!ss.auto_advance && ss.target_id.is_empty()) {
            return false;
        }
        if self.video_takeover(m) && self.cast_video.seq >= ss.seq {
            return false;
        }
        m.current().is_none() || ss.seq >= self.music_seq
    }

    /// Immich slideshow takes Now Playing.
    pub fn immich_began(&mut self) {
        self.np_seq += 1;
        self.immich.slideshow.seq = self.np_seq;
    }

    /// The cast video takes Now Playing.
    pub fn video_began(&mut self) {
        self.np_seq += 1;
        self.cast_video.seq = self.np_seq;
    }

    /// A Plex or Jellyfin video starts on a Chromecast or AirPlay receiver: Now Playing shows it.
    pub(crate) fn start_video_cast(
        &mut self,
        m: &mut AppModel,
        service: VideoService,
        target: &CastTarget,
        item: Option<&MediaItem>,
        item_id: &str,
        start_ms: u64,
    ) {
        self.cast_video.start(VideoStart {
            service,
            target_id: target.id.clone(),
            target_name: target.name.clone(),
            item_id: item_id.to_owned(),
            title: item.map(|i| i.title.clone()).unwrap_or_default(),
            subtitle: item.map(|i| i.subtitle.clone()).unwrap_or_default(),
            start_ms,
            duration_ms: item.map_or(0, |i| i.duration_ticks / 10_000),
        });
        self.video_began();
        Self::go(m, Screen::NowPlaying, "");
    }

    /// The video player's answer to a button, before the usual Now Playing handling.
    pub(crate) fn video_player_action(&mut self, m: &AppModel, action: Action) -> Option<Effect> {
        let command = match video_key(action)? {
            VideoKey::PlayPause => {
                self.cast_video.paused = !self.cast_video.paused;
                VideoCommand::Transport(TransportCommand::PlayPause)
            }
            VideoKey::SkipBack => {
                VideoCommand::Transport(TransportCommand::SkipSeconds(-SKIP_BACK_SECS))
            }
            VideoKey::SkipForward => {
                VideoCommand::Transport(TransportCommand::SkipSeconds(SKIP_FORWARD_SECS))
            }
            VideoKey::PreviousEpisode | VideoKey::NextEpisode => {
                let next = video_key(action) == Some(VideoKey::NextEpisode);
                let now = Instant::now();
                if self
                    .video_hold_at
                    .is_some_and(|at| now.duration_since(at) < EPISODE_HOLD_GAP)
                {
                    return Some(Effect::None);
                }
                self.video_hold_at = Some(now);
                if !self.cast_video.has_episode(next) {
                    self.flash(if next {
                        "No next episode"
                    } else {
                        "No previous episode"
                    });
                    return Some(Effect::None);
                }
                VideoCommand::Episode(next)
            }
            VideoKey::Wheel(detents) => return Some(self.video_wheel(m, detents)),
        };
        Some(Effect::Video(command))
    }

    fn video_wheel(&mut self, m: &AppModel, detents: i32) -> Effect {
        let control = if detents > 0 {
            Control::WheelForward
        } else {
            Control::WheelBack
        };
        let seek = matches!(
            m.settings
                .buttons
                .layout()
                .resolve(Layer::NowPlaying, control, Gesture::Press),
            Command::SeekForward | Command::SeekBack
        );
        let scrub = seek || !self.cast_video.target_id.starts_with("cc:");
        match wheel_volume(self.cast_video.volume, detents, scrub) {
            Some(level) => {
                self.cast_video.volume = level;
                Effect::Video(VideoCommand::Transport(TransportCommand::SetVolume(level)))
            }
            None => self.preview_wheel(crate::scrub::Output::Cast, detents),
        }
    }

    /// A row of the video options (`Screen::VideoOptions`) or Now Playing's "Video on" row.
    pub(crate) fn video_select(&mut self, m: &mut AppModel, key: &str) -> Effect {
        if let Some(list) = key.strip_prefix("vp_open:") {
            Self::go(m, Screen::VideoOptions, list);
            m.navigation.focus = crate::views_video_cast::open_focus(self, m);
            return Effect::None;
        }
        let command = match key {
            "vp_show" => {
                self.video_began();
                Self::go(m, Screen::NowPlaying, "");
                return Effect::None;
            }
            "vp_music" => {
                self.music_started();
                Self::go(m, Screen::NowPlaying, "");
                return Effect::None;
            }
            "vp_auto_next" => {
                self.cast_video.auto_next = !self.cast_video.auto_next;
                return Effect::None;
            }
            "vp_next" => VideoCommand::Episode(true),
            "vp_previous" => VideoCommand::Episode(false),
            "vp_sub_off" => VideoCommand::Subtitle(None),
            "vp_stop" => {
                self.cast_video.active = false;
                self.jf.remote.active = false;
                self.plex.remote.active = false;
                Self::go(m, Screen::NowPlaying, "");
                return Effect::Video(VideoCommand::Stop);
            }
            _ => match video_choice(key) {
                Some(command) => command,
                None => return Effect::None,
            },
        };
        // A choice is made: back to the player.
        Self::go(m, Screen::NowPlaying, "");
        Effect::Video(command)
    }
}

/// A row choosing a stream, chapter, speed or quality.
fn video_choice(key: &str) -> Option<VideoCommand> {
    if key == "vp_tv_off" {
        return Some(VideoCommand::ReceiverTrack {
            audio: false,
            id: None,
        });
    }
    for (audio, prefix) in [(true, "vp_tv_audio:"), (false, "vp_tv_text:")] {
        if let Some(id) = key.strip_prefix(prefix) {
            return Some(VideoCommand::ReceiverTrack {
                audio,
                id: Some(id.parse().ok()?),
            });
        }
    }
    if let Some(id) = key.strip_prefix("vp_audio:") {
        return Some(VideoCommand::Audio(id.to_owned()));
    }
    if let Some(id) = key.strip_prefix("vp_sub:") {
        return Some(VideoCommand::Subtitle(Some(id.to_owned())));
    }
    if let Some(ms) = key.strip_prefix("vp_chapter:") {
        return ms.parse().ok().map(VideoCommand::SeekMs);
    }
    if let Some(pct) = key.strip_prefix("vp_speed:") {
        return pct.parse().ok().map(VideoCommand::Speed);
    }
    key.strip_prefix("vp_quality:")
        .and_then(Quality::from_key)
        .map(VideoCommand::Quality)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_click_wheel_drives_the_video() {
        assert_eq!(video_key(Action::PlayPause), Some(VideoKey::PlayPause));
        assert_eq!(video_key(Action::PreviousTrack), Some(VideoKey::SkipBack));
        assert_eq!(video_key(Action::NextTrack), Some(VideoKey::SkipForward));
        assert_eq!(
            video_key(Action::SeekBackward),
            Some(VideoKey::PreviousEpisode)
        );
        assert_eq!(video_key(Action::SeekForward), Some(VideoKey::NextEpisode));
        assert_eq!(
            video_key(Action::WheelClockwise(2)),
            Some(VideoKey::Wheel(2))
        );
        assert_eq!(
            video_key(Action::WheelCounterClockwise(1)),
            Some(VideoKey::Wheel(-1))
        );
        assert_eq!(video_key(Action::Select), None);
        assert_eq!(video_key(Action::Back), None);
    }

    #[test]
    fn the_wheel_is_volume_unless_it_scrubs() {
        assert_eq!(wheel_volume(50, 2, false), Some(56));
        assert_eq!(wheel_volume(2, -1, false), Some(0));
        assert_eq!(wheel_volume(99, 5, false), Some(100));
        assert_eq!(wheel_volume(50, 1, true), None);
    }

    #[test]
    fn choices_read_from_their_rows() {
        assert_eq!(
            video_choice("vp_audio:7"),
            Some(VideoCommand::Audio("7".into()))
        );
        assert_eq!(
            video_choice("vp_chapter:300000"),
            Some(VideoCommand::SeekMs(300_000))
        );
        assert_eq!(video_choice("vp_speed:150"), Some(VideoCommand::Speed(150)));
        assert_eq!(
            video_choice("vp_quality:4"),
            Some(VideoCommand::Quality(Quality::Mbps4))
        );
        assert_eq!(video_choice("vp_other"), None);
    }

    #[test]
    fn the_newest_start_takes_now_playing() {
        let mut ui = Ui::default();
        let m = AppModel::default();
        ui.cast_video.active = true;
        ui.video_began();
        assert!(ui.video_takeover(&m));
        ui.cast_video.active = false;
        assert!(!ui.video_takeover(&m));
    }

    #[test]
    fn stop_casting_from_options_or_cast_menu_emits_video_stop() {
        let mut ui = Ui::default();
        let mut m = AppModel::default();
        ui.cast_video.active = true;
        ui.cast_video.target_id = "cc:tv".into();
        ui.jf.remote.active = true;

        assert_eq!(
            ui.video_select(&mut m, "vp_stop"),
            Effect::Video(VideoCommand::Stop)
        );
        assert!(!ui.cast_video.active);
        assert!(!ui.jf.remote.active);

        ui.cast_video.active = true;
        ui.plex.remote.active = true;
        assert_eq!(
            ui.setting(&mut m, "cast_stop_video"),
            Some(Effect::Video(VideoCommand::Stop))
        );
        assert!(!ui.cast_video.active);
        assert!(!ui.plex.remote.active);
    }
}
