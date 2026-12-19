//! The video player Now Playing shows while a Plex or Jellyfin video is cast to a Chromecast or
//! AirPlay receiver: its state, the choices it offers (audio, subtitles, chapters, quality,
//! speed, episodes) and the pure rules behind them (Ends at, which player Now Playing shows).

use crate::video_cast::TransportCommand;

/// The server a cast video comes from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VideoService {
    #[default]
    Plex,
    Jellyfin,
}

/// An audio or subtitle stream of the video. `id` is Plex's stream id or Jellyfin's stream
/// index, as text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VideoStream {
    pub id: String,
    pub label: String,
    pub selected: bool,
}

/// A chapter mark.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Chapter {
    pub title: String,
    pub start_ms: u64,
}

/// What the server says of the video being cast.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VideoDetails {
    pub item_id: String,
    pub title: String,
    pub subtitle: String,
    pub duration_ms: u64,
    /// Plex's media part (stream choices are saved on it); empty for Jellyfin.
    pub part_id: String,
    pub audio: Vec<VideoStream>,
    pub subtitles: Vec<VideoStream>,
    pub chapters: Vec<Chapter>,
    /// The episodes before and after this one, in the show's order.
    pub previous: Option<String>,
    pub next: Option<String>,
}

/// The stream quality asked of the server.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Quality {
    /// The original, capped at 1080p H.264 for the Default Media Receiver.
    #[default]
    Original,
    Mbps8,
    Mbps4,
    Mbps2,
}

impl Quality {
    pub const ALL: [Quality; 4] = [Self::Original, Self::Mbps8, Self::Mbps4, Self::Mbps2];

    pub fn label(self) -> &'static str {
        match self {
            Self::Original => "Original",
            Self::Mbps8 => "8 Mbps 1080p",
            Self::Mbps4 => "4 Mbps 720p",
            Self::Mbps2 => "2 Mbps 480p",
        }
    }

    /// The bitrate cap in kbit/s; none for the original.
    pub fn max_kbps(self) -> Option<u32> {
        match self {
            Self::Original => None,
            Self::Mbps8 => Some(8_000),
            Self::Mbps4 => Some(4_000),
            Self::Mbps2 => Some(2_000),
        }
    }

    /// The largest picture, width by height.
    pub fn max_size(self) -> (u32, u32) {
        match self {
            Self::Original | Self::Mbps8 => (1920, 1080),
            Self::Mbps4 => (1280, 720),
            Self::Mbps2 => (854, 480),
        }
    }

    /// The key a menu row carries.
    pub fn key(self) -> &'static str {
        match self {
            Self::Original => "original",
            Self::Mbps8 => "8",
            Self::Mbps4 => "4",
            Self::Mbps2 => "2",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|q| q.key() == key)
    }
}

/// How a cast stream is asked for: quality and the audio and subtitle streams (`None` subtitle:
/// off; `None` audio: the server's choice).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CastOptions {
    pub quality: Quality,
    pub audio: Option<String>,
    pub subtitle: Option<String>,
}

/// Playback speeds offered, in percent.
pub const SPEEDS: [u16; 6] = [50, 75, 100, 125, 150, 200];

/// "1.25×", "1×".
pub fn speed_label(percent: u16) -> String {
    let whole = percent / 100;
    let rest = percent % 100;
    if rest == 0 {
        format!("{whole}×")
    } else if rest.is_multiple_of(10) {
        format!("{whole}.{}×", rest / 10)
    } else {
        format!("{whole}.{rest:02}×")
    }
}

/// What the video player asks the runtime to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VideoCommand {
    Transport(TransportCommand),
    SeekMs(u64),
    /// The next episode (`true`) or the one before.
    Episode(bool),
    ReceiverTrack {
        audio: bool,
        id: Option<i64>,
    },
    Audio(String),
    Subtitle(Option<String>),
    Quality(Quality),
    /// Percent.
    Speed(u16),
    Stop,
}

/// A video starting on a receiver.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VideoStart {
    pub service: VideoService,
    pub target_id: String,
    pub target_name: String,
    pub item_id: String,
    pub title: String,
    pub subtitle: String,
    pub start_ms: u64,
    pub duration_ms: u64,
}

/// The cast video's live state, shown by Now Playing while it plays.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VideoPlayer {
    pub active: bool,
    pub service: VideoService,
    pub target_id: String,
    pub target_name: String,
    pub item_id: String,
    pub title: String,
    pub subtitle: String,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub paused: bool,
    pub volume: u8,
    /// Percent.
    pub speed: u16,
    pub options: CastOptions,
    pub auto_next: bool,
    /// Speed is sent to Chromecast receivers only.
    pub supports_speed: bool,
    pub receiver_tracks: Vec<ReceiverTrack>,
    pub details: Option<VideoDetails>,
    /// When this video last took Now Playing (see [`video_wins`]).
    pub seq: u64,
}

impl Default for VideoPlayer {
    fn default() -> Self {
        Self {
            active: false,
            service: VideoService::Plex,
            target_id: String::new(),
            target_name: String::new(),
            item_id: String::new(),
            title: String::new(),
            subtitle: String::new(),
            position_ms: 0,
            duration_ms: 0,
            paused: false,
            volume: 50,
            speed: 100,
            options: CastOptions::default(),
            auto_next: true,
            supports_speed: false,
            receiver_tracks: Vec::new(),
            details: None,
            seq: 0,
        }
    }
}

impl VideoPlayer {
    /// A new video starts: what the server says of it comes later.
    pub fn start(&mut self, start: VideoStart) {
        let keep = self.active && self.target_id == start.target_id;
        self.active = true;
        self.service = start.service;
        self.receiver_tracks.clear();
        self.supports_speed = start.target_id.starts_with("cc:");
        self.target_id = start.target_id;
        self.target_name = start.target_name;
        self.item_id = start.item_id;
        self.title = start.title;
        self.subtitle = start.subtitle;
        self.position_ms = start.start_ms;
        self.duration_ms = start.duration_ms;
        self.paused = false;
        self.details = None;
        // Another episode keeps the quality; its own streams are its own.
        self.options.audio = None;
        self.options.subtitle = None;
        if !keep {
            self.speed = 100;
        }
    }

    /// The server's answer for the video playing (a late answer for another is dropped).
    pub fn apply_details(&mut self, details: VideoDetails) {
        if details.item_id != self.item_id {
            return;
        }
        if !details.title.is_empty() {
            self.title = details.title.clone();
            self.subtitle = details.subtitle.clone();
        }
        if details.duration_ms > 0 {
            self.duration_ms = details.duration_ms;
        }
        self.details = Some(details);
    }

    /// The chapter the position is in.
    pub fn chapter_at(&self) -> Option<usize> {
        let chapters = &self.details.as_ref()?.chapters;
        chapters
            .iter()
            .rposition(|c| c.start_ms <= self.position_ms)
    }

    pub fn has_episode(&self, next: bool) -> bool {
        self.details.as_ref().is_some_and(|d| {
            if next {
                d.next.is_some()
            } else {
                d.previous.is_some()
            }
        })
    }
}

/// Seconds from now until the video ends at `speed` percent: what is left, played faster or
/// slower. Paused, the end moves on with the clock, so it is still counted from now.
pub fn ends_in_secs(position_ms: u64, duration_ms: u64, speed: u16) -> u64 {
    let left = duration_ms.saturating_sub(position_ms);
    let speed = u64::from(speed.max(1));
    (left * 100 / speed).div_ceil(1000)
}

/// Whether Now Playing shows the cast video rather than the music: a video plays, and it
/// started (or was chosen) after the music did, or no music plays.
pub fn video_wins(video_active: bool, video_seq: u64, music_playing: bool, music_seq: u64) -> bool {
    video_active && (!music_playing || video_seq >= music_seq)
}

/// Where in a show's ordered episodes the neighbours of `id` are.
pub fn neighbours(ids: &[String], id: &str) -> (Option<String>, Option<String>) {
    let Some(at) = ids.iter().position(|i| i == id) else {
        return (None, None);
    };
    let previous = at.checked_sub(1).and_then(|i| ids.get(i)).cloned();
    (previous, ids.get(at + 1).cloned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ends_at_counts_what_is_left_at_the_speed() {
        assert_eq!(ends_in_secs(0, 60_000, 100), 60);
        assert_eq!(ends_in_secs(30_000, 60_000, 200), 15);
        assert_eq!(ends_in_secs(0, 60_000, 50), 120);
        assert_eq!(ends_in_secs(90_000, 60_000, 100), 0);
        assert_eq!(ends_in_secs(0, 1_500, 100), 2);
    }

    #[test]
    fn the_most_recent_start_takes_now_playing() {
        assert!(!video_wins(false, 9, false, 0));
        assert!(video_wins(true, 1, false, 5));
        assert!(video_wins(true, 6, true, 5));
        assert!(!video_wins(true, 4, true, 5));
    }

    #[test]
    fn neighbours_are_found_in_order() {
        let ids: Vec<String> = ["a", "b", "c"].iter().map(|s| (*s).to_owned()).collect();
        assert_eq!(neighbours(&ids, "a"), (None, Some("b".into())));
        assert_eq!(neighbours(&ids, "b"), (Some("a".into()), Some("c".into())));
        assert_eq!(neighbours(&ids, "c"), (Some("b".into()), None));
        assert_eq!(neighbours(&ids, "x"), (None, None));
    }

    #[test]
    fn speeds_and_qualities_read_as_labels() {
        assert_eq!(speed_label(100), "1×");
        assert_eq!(speed_label(125), "1.25×");
        assert_eq!(speed_label(50), "0.5×");
        assert_eq!(Quality::from_key("4"), Some(Quality::Mbps4));
        assert_eq!(Quality::Mbps2.max_size(), (854, 480));
        assert_eq!(Quality::Original.max_kbps(), None);
    }

    #[test]
    fn details_for_another_video_are_dropped() {
        let mut p = VideoPlayer::default();
        p.start(VideoStart {
            target_id: "cc:1".into(),
            item_id: "9".into(),
            ..VideoStart::default()
        });
        p.apply_details(VideoDetails {
            item_id: "8".into(),
            ..VideoDetails::default()
        });
        assert!(p.details.is_none());
        p.apply_details(VideoDetails {
            item_id: "9".into(),
            duration_ms: 5,
            chapters: vec![Chapter {
                title: "One".into(),
                start_ms: 0,
            }],
            ..VideoDetails::default()
        });
        assert_eq!(p.duration_ms, 5);
        assert_eq!(p.chapter_at(), Some(0));
    }
}

/// Track IDs belong only to the current Cast media session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReceiverTrack {
    pub id: i64,
    pub audio: bool,
    pub label: String,
    pub selected: bool,
}
