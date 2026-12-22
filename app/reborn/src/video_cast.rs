//! Chromecast and AirPlay 1/2 video casting controller shared by Jellyfin and Plex.

use crate::Runtime;
use reborn_core::video_cast::{CastTarget, CastTargetKind, TransportCommand};
use reborn_observability::Level;
use reborn_platform::airplay_video::{AirPlayVideo, Mode as AirPlayMode, PlaybackInfo};
use reborn_platform::chromecast::{
    Event, Item, Load, Media, PlayerState, Reply, Request, Timing, Worker,
};
use reborn_platform::jellyfin::{PlaybackEvent, PlaybackReport};
use reborn_platform::plex;
use reborn_platform::raop::airplay2::{self as two, Pairing};
use reborn_platform::subsonic::redact;
use serde_json::json;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

mod airplay;
use airplay::airplay_worker;
mod monitor;
#[cfg(test)]
mod recovery_tests;
mod seeking;
mod slides;
mod still;
use monitor::Monitor;
use reborn_platform::cast_discovery::VideoHints;
use seeking::Timeline;

const PROGRESS_REPORT_INTERVAL: Duration = Duration::from_secs(10);
const AIRPLAY_POLL_INTERVAL: Duration = Duration::from_secs(3);
const TICKS_PER_MS: u64 = 10_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum VideoSource {
    /// `play_session`: the id the stream and every playback report carry.
    Jellyfin {
        item_id: String,
        media_source_id: String,
        play_session: String,
    },
    Plex {
        item_id: String,
        session: String,
        duration_ms: u64,
    },
    Photo,
    ImmichVideo,
}

impl VideoSource {
    fn jellyfin_report(&self, ms: u64, paused: bool) -> Option<PlaybackReport> {
        let Self::Jellyfin {
            item_id,
            media_source_id,
            play_session,
        } = self
        else {
            return None;
        };
        Some(PlaybackReport {
            item_id: item_id.clone(),
            media_source_id: media_source_id.clone(),
            play_session: play_session.clone(),
            position_ticks: ms.saturating_mul(TICKS_PER_MS),
            paused,
        })
    }
}

#[derive(Clone)]
pub(crate) struct VideoLoad {
    pub url: String,
    pub content_type: String,
    pub title: String,
    pub subtitle: String,
    pub thumb: String,
    pub start_ms: u64,
    pub duration_ms: u64,
    pub source: VideoSource,
}

enum AirPlayJob {
    Play {
        hints: VideoHints,
        epoch: u64,
        mode: AirPlayMode,
        address: Ipv4Addr,
        port: u16,
        pairing: Option<Pairing>,
        url: String,
        start_ms: u64,
        duration_ms: u64,
    },
    Photo {
        hints: VideoHints,
        epoch: u64,
        mode: AirPlayMode,
        address: Ipv4Addr,
        port: u16,
        pairing: Option<Pairing>,
        jpeg: Vec<u8>,
    },
    Preload(u64, Vec<u8>),
    Command(u64, TransportCommand),
    Poll(u64),
    WaitForAudio(Receiver<()>),
    Stop(Option<Sender<()>>),
}

/// Keep the exact pending media while the receiver asks for a PIN.
enum PendingMedia {
    Photo(Vec<u8>, VideoHints),
    Video {
        hints: VideoHints,
        url: String,
        start_ms: u64,
        duration_ms: u64,
    },
}
pub(crate) struct VideoPin {
    media: PendingMedia,
    epoch: u64,
    address: Ipv4Addr,
    port: u16,
}

enum AirPlayReply {
    PhotoUnavailable(u64),
    PhotoShown(u64),
    PhotoFallback(u64, &'static str, String),
    Route(u64, bool),
    NeedsPin(VideoPin),
    Disconnected(u64, String),
    Preparing(u64),
    Ended(u64),
    PollMissed {
        epoch: u64,
    },
    Info {
        epoch: u64,
        info: PlaybackInfo,
    },
    /// Fatal errors end the session. A failed command alone does not.
    Failed {
        epoch: u64,
        why: String,
        fatal: bool,
    },
    Stopped {
        epoch: u64,
    },
}

pub(crate) struct VideoCast {
    pub(crate) diagnostic: Option<(String, String)>,
    diagnostic_error: bool,
    queue: Option<bool>,
    requests: reborn_platform::chromecast::Commands,
    replies: Receiver<Reply>,
    ap_requests: Sender<AirPlayJob>,
    ap_replies: Receiver<AirPlayReply>,
    pub(crate) epoch: u64,
    active_target: Option<String>,
    source: Option<VideoSource>,
    last_report: Instant,
    plex_state: plex::PlaybackState,
    last_ap_poll: Instant,
    poll_pending: Option<u64>,
    // Only an explicit Play can issue another URL load after losing control.
    ap_load: Option<VideoLoad>,
    ap_disconnected: bool,
    recovering: Option<u64>,
    pub(crate) position_ms: u64,
    paused: bool,
    /// Content type of the last chromecast load, for failure logs.
    content_type: String,
    /// Playback rate to set once the receiver reports the new load (a load resets it).
    pending_rate: Option<f32>,
}

impl VideoCast {
    fn airplay_id(&self) -> Option<&str> {
        self.active_target.as_deref()?.strip_prefix("ap:")
    }
    fn record_status(&mut self, msg: &str) {
        if let Some(id) = self.airplay_id() {
            self.diagnostic = Some((id.to_owned(), msg.to_owned()));
            self.diagnostic_error = false;
        }
    }
    fn record_error(&mut self, msg: &str) {
        let method = match self.queue {
            Some(true) => "Queue",
            Some(false) => "HTTP",
            None => "AirPlay",
        };
        self.record_status(&format!("{method} • {msg}"));
        self.diagnostic_error = true;
    }

    /// One Cast connection follows the selected TV across music, books and video.
    /// Each handoff gets fresh reply routing even when both items use entry 1.
    pub(crate) fn open_chromecast(
        &mut self,
        address: SocketAddr,
        id: &str,
    ) -> Option<(u64, reborn_platform::chromecast::Commands)> {
        self.epoch += 1;
        self.recovering = None;
        self.poll_pending = None;
        self.requests
            .send(Request::Open {
                epoch: self.epoch,
                address,
                receiver_id: id.to_owned(),
            })
            .ok()?;
        Some((self.epoch, self.requests.clone()))
    }

    pub(crate) fn release_chromecast(&self) {
        let _ = self.requests.send(Request::Release { epoch: self.epoch });
    }

    pub(crate) fn current_chromecast(&self) -> Option<&str> {
        self.active_target
            .as_deref()
            .filter(|id| id.starts_with("cc:"))
    }

    pub(crate) fn service_name(&self) -> &'static str {
        match self.source {
            Some(VideoSource::Plex { .. }) => "Plex",
            Some(VideoSource::Jellyfin { .. }) => "Jellyfin",
            Some(VideoSource::Photo | VideoSource::ImmichVideo) => "Immich",
            None => "Video",
        }
    }

    pub(crate) fn playing_video(&self) -> bool {
        self.has_target()
            && !self.paused
            && !self.ap_disconnected
            && !matches!(self.source, None | Some(VideoSource::Photo))
    }

    pub(crate) fn has_target(&self) -> bool {
        self.active_target.is_some()
    }

    pub(crate) fn new() -> Self {
        let (req_tx, req_rx) = reborn_platform::chromecast::request_channel();
        let (rep_tx, rep_rx) = channel();
        let worker = Worker {
            requests: req_rx,
            replies: rep_tx,
            timing: Timing::default(),
        };
        let _ = std::thread::Builder::new()
            .name("video-cast".into())
            .spawn(move || worker.run());
        let (ap_tx, ap_rx) = channel();
        let (ap_rep_tx, ap_rep_rx) = channel();
        let _ = std::thread::Builder::new()
            .name("airplay-video".into())
            .spawn(move || airplay_worker(ap_rx, ap_rep_tx));
        Self {
            requests: req_tx,
            replies: rep_rx,
            ap_requests: ap_tx,
            ap_replies: ap_rep_rx,
            epoch: 0,
            diagnostic: None,
            diagnostic_error: false,
            queue: None,
            active_target: None,
            source: None,
            last_report: Instant::now(),
            plex_state: plex::PlaybackState::Stopped,
            last_ap_poll: Instant::now(),
            poll_pending: None,
            ap_load: None,
            ap_disconnected: false,
            recovering: None,
            position_ms: 0,
            paused: false,
            content_type: String::new(),
            pending_rate: None,
        }
    }
}

// AirPlay status lacks a content ID. Reject a different duration after a
// control outage, allowing for rounding and HLS segment boundaries.
fn compatible_duration(expected: u64, actual: u64) -> bool {
    expected == 0 || (actual > 0 && expected.abs_diff(actual) <= 5_000)
}

/// Which app is claiming the single active cast slot.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum CastOwner {
    Music,
    Jellyfin,
    Plex,
    Immich,
}

impl Runtime {
    /// Discovered Chromecast devices formatted as `CastTarget`s (`cc:<id>`).
    pub(crate) fn chromecast_cast_targets(&self) -> Vec<CastTarget> {
        self.cast
            .chromecasts()
            .into_iter()
            .filter(|d| d.can_show_video())
            .map(|d| CastTarget {
                id: format!("cc:{}", d.id),
                name: d.name,
                client: "Chromecast".into(),
                kind: CastTargetKind::Chromecast,
                supports_volume: true,
            })
            .collect()
    }

    /// Discovered AirPlay 1 & 2 devices formatted as `CastTarget`s (`ap:<id>`).
    pub(crate) fn airplay_cast_targets(&self) -> Vec<CastTarget> {
        self.airplay_screens(false)
    }

    pub(crate) fn airplay_screens(&self, include_photos: bool) -> Vec<CastTarget> {
        self.cast
            .airplays()
            .into_iter()
            .filter(|d| d.can_show_video() || (include_photos && d.can_show_photo()))
            .map(|d| CastTarget {
                id: format!("ap:{}", d.id),
                name: d.name.clone(),
                client: if d.paired_video() {
                    "AirPlay 2"
                } else {
                    "AirPlay 1"
                }
                .into(),
                kind: CastTargetKind::AirPlay,
                supports_volume: false,
            })
            .collect()
    }

    /// Enforce single-active-cast across apps: stop any cast owned by a different app
    /// before starting a new cast (or when returning Music to This Player).
    /// When `next_target` is the same `cc:<id>` Chromecast, close the outgoing sender
    /// without stopping the receiver app so the incoming cast is not killed by a race.
    pub(crate) fn stop_other_casts_for(&mut self, owner: CastOwner, next_target: Option<&str>) {
        self.watch.revise();
        let keep_session = |tid: &str| {
            next_target == Some(tid)
                && (tid.starts_with("cc:") || (owner != CastOwner::Music && tid.starts_with("ap:")))
        };
        if owner != CastOwner::Music {
            self.watch.select();
            self.ui.video_output = None;
            if matches!(
                self.model.playback,
                reborn_core::PlaybackState::Playing | reborn_core::PlaybackState::Buffering
            ) {
                self.pause();
            }
            if !matches!(self.model.cast_target, reborn_core::CastTarget::ThisPlayer) {
                let keep_app = matches!(
                    &self.model.cast_target,
                    reborn_core::CastTarget::Chromecast(dev)
                        if next_target.and_then(|t| t.strip_prefix("cc:")) == Some(dev.id.as_str())
                );
                let resume = self.cast_stop_with(!keep_app);
                if let Err(error) = self.airplay_leave() {
                    self.fail("cast", error);
                }
                self.model.cast_target = reborn_core::CastTarget::ThisPlayer;
                if let Some(resume) = resume {
                    self.cast_resume_local(crate::cast_play::Resume {
                        position_ms: resume.position_ms,
                        playing: false,
                    });
                }
            }
        }
        if owner != CastOwner::Immich
            && (self.ui.immich.slideshow.active || self.ui.immich.video_target.is_some())
        {
            let keep = self
                .video_cast
                .active_target
                .as_deref()
                .is_some_and(keep_session);
            self.immich_detach(!keep);
        }
        if owner != CastOwner::Jellyfin && self.ui.jf.remote.active {
            let tid = self.ui.jf.remote.target_id.clone();
            self.ui.jf.remote.active = false;
            if tid.starts_with("cc:") || tid.starts_with("ap:") {
                self.video_cast_stop(&tid, !keep_session(&tid));
            } else {
                self.jellyfin_stop_remote(&tid);
            }
        }
        if owner != CastOwner::Plex && self.ui.plex.remote.active {
            let tid = self.ui.plex.remote.target_id.clone();
            self.ui.plex.remote.active = false;
            if tid.starts_with("cc:") || tid.starts_with("ap:") {
                self.video_cast_stop(&tid, !keep_session(&tid));
            } else {
                self.plex_stop_remote(&tid);
            }
        }
        if self.ui.cast_video.active {
            let same_video = matches!(
                (owner, self.ui.cast_video.service),
                (
                    CastOwner::Jellyfin,
                    reborn_core::video_player::VideoService::Jellyfin
                ) | (
                    CastOwner::Plex,
                    reborn_core::video_player::VideoService::Plex
                )
            );
            if !same_video {
                let tid = self.ui.cast_video.target_id.clone();
                self.ui.cast_video.active = false;
                self.video_cast_stop(&tid, !keep_session(&tid));
            }
        }
        if owner == CastOwner::Music {
            if let Some(tid) = self.video_cast.active_target.clone() {
                self.video_cast_stop(&tid, !keep_session(&tid));
            }
        }
    }

    /// When audio playback (Music, Audiobookshelf, Navidrome, Radio) starts while another
    /// app is casting, stop that app's cast and take over its Chromecast/AirPlay receiver
    /// so playback continues on the active cast stream.
    /// The caller owns the new load, even when the previous queue was paused.
    pub(crate) fn takeover_cast_for_audio(&mut self, offline_local: bool) -> Result<(), String> {
        let other_active = crate::playback_watch::slides_own_playback(&self.ui)
            || self.ui.cast_video.active
            || self.ui.jf.remote.active
            || self.ui.plex.remote.active
            || self.video_cast.active_target.is_some();
        if !other_active && self.ui.video_output.is_none() {
            return Ok(());
        }
        // A downloaded track can start even if the previous video or photo
        // receiver has disappeared from discovery.
        if offline_local {
            self.stop_other_casts_for(CastOwner::Music, None);
            self.ui.video_output = None;
            self.ui.sync_cast_target(None);
            return Ok(());
        }
        let active_tid = self
            .video_cast
            .active_target
            .as_deref()
            .or_else(|| {
                (self.ui.immich.slideshow.active && !self.ui.immich.slideshow.target_id.is_empty())
                    .then_some(self.ui.immich.slideshow.target_id.as_str())
            })
            .or_else(|| {
                self.ui
                    .cast_video
                    .active
                    .then_some(self.ui.cast_video.target_id.as_str())
            })
            .or_else(|| {
                self.ui
                    .jf
                    .remote
                    .active
                    .then_some(self.ui.jf.remote.target_id.as_str())
            })
            .or_else(|| {
                self.ui
                    .plex
                    .remote
                    .active
                    .then_some(self.ui.plex.remote.target_id.as_str())
            })
            .map(str::to_owned);
        let device = self
            .cast
            .audio_receiver_for(self.ui.video_output.as_ref(), active_tid.as_deref())?;
        if let Some(device) = device {
            self.route_audio(reborn_core::CastTarget::of(device.clone()), true);
            if self.model.cast_target.device() != Some(&device) {
                return Err("Could not switch to the selected receiver".into());
            }
            return Ok(());
        }
        self.stop_other_casts_for(CastOwner::Music, active_tid.as_deref());
        Ok(())
    }

    /// Start casting a Jellyfin or Plex video URL to a discovered Chromecast (`cc:<id>`).
    pub(crate) fn video_cast_chromecast(&mut self, target_id: &str, video: VideoLoad) {
        let raw_id = target_id.strip_prefix("cc:").unwrap_or(target_id);
        let Some(dev) = self.cast.found_chromecast(raw_id) else {
            self.ui.flash("Chromecast not found — scan again");
            return;
        };
        let addr = SocketAddr::new(std::net::IpAddr::V4(dev.address), dev.port);
        let _ = self.video_cast.ap_requests.send(AirPlayJob::Stop(None));
        self.video_cast.pending_rate = None;
        let Some((epoch, _)) = self.video_cast.open_chromecast(addr, raw_id) else {
            self.ui.flash("Chromecast player unavailable");
            return;
        };
        self.video_cast.active_target = Some(target_id.to_owned());
        let label = match &video.source {
            VideoSource::Plex { .. } => "Plex • HLS",
            VideoSource::Jellyfin { .. } => "Jellyfin • HLS",
            VideoSource::ImmichVideo if self.immich.has_photo_host() => "Immich • MP4 relay",
            VideoSource::ImmichVideo => "Immich • MP4 direct",
            VideoSource::Photo => "Sending photo",
        };
        self.video_cast.diagnostic_error = false;
        self.video_cast.diagnostic = Some((raw_id.to_owned(), label.into()));
        self.video_cast_set_source(Some(video.source), video.start_ms);
        self.ui.cast_video.receiver_tracks.clear();
        self.video_cast.content_type = video.content_type.clone();
        self.video_cast.position_ms = video.start_ms;
        self.video_cast.paused = false;
        self.video_cast.last_report = Instant::now();

        let media = Media {
            url: video.url,
            content_type: video.content_type,
            live: false,
            title: video.title,
            artist: video.subtitle,
            album: String::new(),
            album_artist: String::new(),
            track_number: 0,
            disc_number: 0,
            duration_ms: video.duration_ms,
            images: if video.thumb.is_empty() {
                Vec::new()
            } else {
                vec![video.thumb]
            },
        };
        let _ = self.video_cast.requests.send(Request::Load {
            epoch,
            load: Box::new(Load {
                current: Item { entry: 1, media },
                next: None,
                start_ms: video.start_ms,
                autoplay: true,
            }),
        });
    }

    /// Start casting a Jellyfin or Plex video URL to an AirPlay 1 or 2 receiver (`ap:<id>`).
    pub(crate) fn video_cast_airplay(&mut self, target_id: &str, video: VideoLoad) {
        let raw_id = target_id.strip_prefix("ap:").unwrap_or(target_id);
        let Some(dev) = self.cast.found_airplay(raw_id) else {
            self.ui.flash("AirPlay receiver not found — scan again");
            return;
        };
        let mut hints = dev.video_hints();
        hints.prefer_queue = self.cast.routes.video_preference(raw_id);
        self.video_cast.queue = None;
        self.video_cast.diagnostic_error = false;
        let mode = if dev.paired_video() {
            AirPlayMode::AirPlay2
        } else {
            AirPlayMode::AirPlay1
        };
        self.video_cast.diagnostic = Some((
            raw_id.to_owned(),
            if mode == AirPlayMode::AirPlay1 {
                "Video • HTTP /play"
            } else {
                "Starting video"
            }
            .into(),
        ));
        let (address, port) = dev.video_endpoint();
        let pairing = if mode == AirPlayMode::AirPlay2 {
            self.airplay.pairing(raw_id)
        } else {
            None
        };
        // Switching device stops the film on the old Chromecast too.
        let _ = self
            .video_cast
            .requests
            .send(Request::Close { stop_app: true });
        self.video_cast.pending_rate = None;
        self.video_cast.epoch += 1;
        let epoch = self.video_cast.epoch;
        self.video_cast.active_target = Some(target_id.to_owned());
        let resume = video.clone();
        self.video_cast_set_source(Some(video.source), video.start_ms);
        self.video_cast.ap_load = Some(resume);
        self.video_cast.ap_disconnected = false;
        self.video_cast.position_ms = video.start_ms;
        self.video_cast.paused = false;
        self.video_cast.last_report = Instant::now();
        self.video_cast.last_ap_poll = Instant::now();

        self.wait_for_audio_release();
        self.video_cast.poll_pending = None;
        self.video_cast.recovering = None;
        let _ = self.video_cast.ap_requests.send(AirPlayJob::Play {
            epoch,
            mode,
            address,
            port,
            pairing,
            hints,
            url: video.url,
            start_ms: video.start_ms,
            duration_ms: video.duration_ms,
        });
    }

    pub(crate) fn preload_airplay_photo(&self, target: &str, jpeg: Vec<u8>) {
        if self.video_cast.active_target.as_deref() == Some(target)
            && matches!(self.video_cast.source, Some(VideoSource::Photo))
        {
            let _ = self
                .video_cast
                .ap_requests
                .send(AirPlayJob::Preload(self.video_cast.epoch, jpeg));
        }
    }

    /// Display a JPEG photo on an AirPlay 1 or 2 receiver (`ap:<id>`).
    pub(crate) fn video_cast_photo_airplay(&mut self, target_id: &str, jpeg: Vec<u8>) {
        let raw_id = target_id.strip_prefix("ap:").unwrap_or(target_id);
        let Some(dev) = self.cast.found_airplay(raw_id) else {
            self.ui.flash("AirPlay receiver not found");
            return;
        };
        let mut hints = dev.video_hints();
        self.cast.routes.photo_hints(raw_id, &mut hints);
        hints.prefer_queue = self.cast.routes.video_preference(raw_id);
        let mode = if dev.paired_video() {
            AirPlayMode::AirPlay2
        } else {
            AirPlayMode::AirPlay1
        };
        let (address, port) = dev.video_endpoint();
        let pairing = if mode == AirPlayMode::AirPlay2 {
            self.airplay.pairing(raw_id)
        } else {
            None
        };
        let _ = self
            .video_cast
            .requests
            .send(Request::Close { stop_app: true });
        self.video_cast.epoch += 1;
        let epoch = self.video_cast.epoch;
        self.video_cast.active_target = Some(target_id.to_owned());
        self.video_cast.queue = None;
        self.video_cast.diagnostic_error = false;
        self.video_cast.diagnostic = Some((raw_id.to_owned(), "Sending photo".into()));
        self.video_cast_set_source(Some(VideoSource::Photo), 0);
        self.video_cast.poll_pending = None;
        self.video_cast.recovering = None;
        self.wait_for_audio_release();
        let _ = self.video_cast.ap_requests.send(AirPlayJob::Photo {
            hints,
            epoch,
            mode,
            address,
            port,
            pairing,
            jpeg,
        });
    }

    fn wait_for_audio_release(&self) {
        if let Some(done) = self.airplay.take_release() {
            let _ = self
                .video_cast
                .ap_requests
                .send(AirPlayJob::WaitForAudio(done));
        }
    }

    pub(crate) fn release_airplay_video(&self) {
        let (done, released) = channel();
        if self
            .video_cast
            .ap_requests
            .send(AirPlayJob::Stop(Some(done)))
            .is_ok()
        {
            self.airplay.after_release(released);
        }
    }

    /// Whether `target_id` is the device a cast is currently running on.
    pub(crate) fn video_cast_is_active(&self, target_id: &str) -> bool {
        self.video_cast.active_target.as_deref() == Some(target_id)
    }

    pub(crate) fn video_cast_active_target(&self) -> Option<String> {
        self.video_cast.active_target.clone()
    }

    pub(crate) fn video_cast_stop(&mut self, target_id: &str, stop_app: bool) {
        if self.remote.is_some()
            || self
                .video_cast
                .active_target
                .as_deref()
                .is_some_and(|id| id != target_id)
        {
            return;
        }
        self.video_cast.epoch += 1;
        self.video_cast.active_target = None;
        self.video_cast_set_source(None, 0);
        if target_id.starts_with("ap:") {
            if stop_app {
                self.release_airplay_video();
            }
        } else if target_id.starts_with("cc:") {
            let _ = self.video_cast.requests.send(if stop_app {
                Request::Close { stop_app }
            } else {
                Request::Pause
            });
        }
    }

    pub(crate) fn video_cast_command(&mut self, target_id: &str, command: &TransportCommand) {
        if matches!(command, TransportCommand::Stop) {
            self.ui.video_output = None;
            self.video_cast_stop(target_id, true);
            return;
        }
        if !self.video_cast_is_active(target_id) {
            self.ui.flash("Nothing playing on that device");
            return;
        }
        let command = match command {
            TransportCommand::PlayPause
                if self.ui.cast_video.active && self.ui.cast_video.paused =>
            {
                &TransportCommand::Pause
            }
            TransportCommand::PlayPause if self.ui.cast_video.active => &TransportCommand::Play,
            other => other,
        };
        self.watch
            .command(target_id, command, self.video_cast.paused);
        if self
            .video_cast
            .active_target
            .as_deref()
            .is_some_and(|id| id.starts_with("ap:"))
        {
            if self.video_cast.ap_disconnected {
                if matches!(
                    command,
                    TransportCommand::Play | TransportCommand::PlayPause
                ) {
                    if let Some(mut load) = self.video_cast.ap_load.clone() {
                        load.start_ms = self.video_cast.position_ms;
                        self.video_cast_airplay(target_id, load);
                    }
                } else {
                    self.ui.flash("Press Play to resume AirPlay");
                }
                return;
            }
            let _ = self
                .video_cast
                .ap_requests
                .send(AirPlayJob::Command(self.video_cast.epoch, command.clone()));
            if matches!(command, TransportCommand::Stop) {
                self.video_cast.active_target = None;
                self.video_cast_set_source(None, 0);
            }
            return;
        }
        match command {
            TransportCommand::PlayPause | TransportCommand::Play | TransportCommand::Pause => {
                let playing = matches!(command, TransportCommand::Play)
                    || (matches!(command, TransportCommand::PlayPause) && self.video_cast.paused);
                let _ = self.video_cast.requests.send(Request::Transport {
                    epoch: self.video_cast.epoch,
                    revision: self.watch.video_revision,
                    playing,
                });
            }
            TransportCommand::Stop => {
                let _ = self
                    .video_cast
                    .requests
                    .send(Request::Close { stop_app: true });
                self.video_cast.active_target = None;
                self.video_cast_set_source(None, 0);
            }
            TransportCommand::SeekTicks(ticks) => {
                let _ = self
                    .video_cast
                    .requests
                    .send(Request::Seek(ticks / TICKS_PER_MS));
            }
            TransportCommand::SkipSeconds(delta) => {
                let _ = self.video_cast.requests.send(Request::SkipSeconds(*delta));
            }
            TransportCommand::SetVolume(vol) => {
                let _ = self
                    .video_cast
                    .requests
                    .send(Request::Volume(f32::from(*vol) / 100.0));
            }
            TransportCommand::Next | TransportCommand::Previous => {}
        }
    }

    pub(crate) fn video_cast_track(&self, audio: bool, id: Option<i64>) {
        if self.video_cast.current_chromecast().is_some() {
            let _ = self.video_cast.requests.send(Request::Track {
                epoch: self.video_cast.epoch,
                audio,
                id,
            });
        }
    }

    /// Chromecast playback speed (`percent` of normal), best effort: not every receiver app
    /// honours it.
    pub(crate) fn video_cast_rate(&mut self, percent: u16) {
        if self
            .video_cast
            .active_target
            .as_deref()
            .is_some_and(|id| id.starts_with("cc:"))
        {
            let rate = f32::from(percent) / 100.0;
            if self.video_cast.pending_rate.is_some() {
                self.video_cast.pending_rate = Some(rate);
            } else {
                let _ = self.video_cast.requests.send(Request::Rate(rate));
            }
        }
    }

    /// Set the speed again when the receiver reports the load just sent.
    pub(crate) fn video_cast_rate_after_load(&mut self, percent: u16) {
        self.video_cast.pending_rate = Some(f32::from(percent) / 100.0);
    }

    /// The source being reported on (its duration may arrive late).
    pub(crate) fn video_cast_source_mut(&mut self) -> Option<&mut VideoSource> {
        self.video_cast.source.as_mut()
    }

    /// The video being reported on changes: Jellyfin hears the old one's play session stop
    /// (where it stood, so its resume place and watched mark follow) and the new one's start.
    pub(crate) fn video_cast_set_source(&mut self, source: Option<VideoSource>, start_ms: u64) {
        if !matches!(source, Some(VideoSource::Photo)) {
            self.watch.new_video();
        }
        if source.is_none() && !self.video_cast.diagnostic_error {
            self.video_cast.diagnostic = None;
        }
        self.video_cast.ap_load = None;
        self.video_cast.ap_disconnected = false;
        if self.video_cast.source == source && source.is_some() {
            // The same stream loaded again (a seek past what the receiver holds).
            return;
        }
        self.report_plex_state(plex::PlaybackState::Stopped);
        if let Some(report) = self.video_cast.source.as_ref().and_then(|old| {
            old.jellyfin_report(self.video_cast.position_ms, self.video_cast.paused)
        }) {
            self.jellyfin_report(PlaybackEvent::Stopped, report);
        }
        if let Some(report) = source
            .as_ref()
            .and_then(|new| new.jellyfin_report(start_ms, false))
        {
            self.jellyfin_report(PlaybackEvent::Started, report);
        }
        self.video_cast.source = source;
        if matches!(self.video_cast.source, Some(VideoSource::Plex { .. })) {
            self.video_cast.position_ms = start_ms;
            self.video_cast.plex_state = plex::PlaybackState::Buffering;
            self.report_plex_state(self.video_cast.plex_state);
        }
    }

    fn report_plex_state(&self, state: plex::PlaybackState) {
        if let Some(VideoSource::Plex {
            item_id,
            duration_ms,
            session,
        }) = &self.video_cast.source
        {
            self.plex_report_progress(
                item_id,
                plex::PlaybackReport {
                    session: session.clone(),
                    time_ms: self.video_cast.position_ms,
                    duration_ms: *duration_ms,
                    state,
                },
            );
        }
    }

    fn receiver_state(&mut self, state: plex::PlaybackState) {
        if state == plex::PlaybackState::Playing {
            if let Some(device) = &self.ui.video_output {
                self.cast.played(device);
            }
        }
        self.video_cast.paused = state == plex::PlaybackState::Paused;
        if self.video_cast.plex_state != state
            && matches!(self.video_cast.source, Some(VideoSource::Plex { .. }))
        {
            self.video_cast.plex_state = state;
            self.video_cast.last_report = Instant::now();
            self.report_plex_state(state);
        }
    }

    /// Report the position to the server now (before another video takes the reports).
    pub(crate) fn video_cast_report_now(&mut self) {
        if self.video_cast.recovering == Some(self.video_cast.epoch) {
            return;
        }
        let pos_ms = self.video_cast.position_ms;
        let paused = self.video_cast.paused;
        match self.video_cast.source.clone() {
            Some(source @ VideoSource::Jellyfin { .. }) => {
                if let Some(report) = source.jellyfin_report(pos_ms, paused) {
                    self.jellyfin_report(PlaybackEvent::Progress, report);
                }
            }
            Some(VideoSource::Plex { .. }) => {
                self.report_plex_state(self.video_cast.plex_state);
            }
            Some(VideoSource::Photo | VideoSource::ImmichVideo) | None => {}
        }
    }

    pub(crate) fn video_cast_tick(&mut self) {
        let mut changed = false;
        while let Ok(reply) = self.video_cast.replies.try_recv() {
            if self.remote.is_some() {
                self.cast_reply(reply);
                continue;
            }
            if reply.epoch != self.video_cast.epoch
                || self.video_cast.current_chromecast().is_none()
            {
                continue;
            }
            match reply.event {
                Event::VerifiedPeer(ip) => {
                    if matches!(
                        self.video_cast.source,
                        Some(VideoSource::Photo | VideoSource::ImmichVideo)
                    ) {
                        if let Some((old, new)) = self.immich.rejoin_relay(ip) {
                            let _ = self.video_cast.requests.send(Request::Rebind {
                                epoch: reply.epoch,
                                entry: 1,
                                old,
                                new,
                            });
                        }
                    }
                }
                Event::Reconnecting => {
                    self.cast_network_event("video_cast_reconnecting");
                    self.video_cast.recovering = Some(reply.epoch);
                    self.ui.flash("Reconnecting to Chromecast…");
                    changed = true;
                }
                Event::SpeedSupported(yes) => {
                    self.ui.cast_video.supports_speed = yes;
                    changed = true;
                }
                Event::Transport {
                    revision,
                    playing,
                    accepted,
                } => {
                    if !playing {
                        if let Some(id) = self.video_cast.active_target.as_deref() {
                            self.watch.finish_pause(id, revision);
                        }
                    }
                    if !accepted && revision == self.watch.video_revision {
                        self.ui.flash("TV refused playback change");
                        changed = true;
                    }
                }
                Event::ControlRefused(why) => {
                    self.ui.flash(why);
                    changed = true;
                }
                Event::Tracks(tracks) => {
                    self.ui.cast_video.receiver_tracks = tracks;
                    changed = true;
                }
                Event::Status(st) => {
                    if !matches!(self.video_cast.source, Some(VideoSource::Photo)) {
                        if let Some(target) = self.video_cast.active_target.as_deref() {
                            if !self.watch.accept(target, st.state == PlayerState::Paused) {
                                continue;
                            }
                        }
                        if st.state == PlayerState::Playing {
                            if let Some(ms) = st.reported_ms {
                                self.watch.video.position(ms, Instant::now());
                            }
                        }
                    }
                    if matches!(st.state, PlayerState::Playing | PlayerState::Paused)
                        && st.rate_milli > 0
                        && self.video_cast.pending_rate.is_none()
                    {
                        self.ui.cast_video.speed = (st.rate_milli / 10) as u16;
                    }
                    if self.video_cast.recovering.take().is_some() {
                        self.cast_network_event("video_cast_rejoined");
                    }
                    if matches!(st.state, PlayerState::Playing | PlayerState::Paused) {
                        if let Some(rate) = self.video_cast.pending_rate.take() {
                            let _ = self.video_cast.requests.send(Request::Rate(rate));
                        }
                        self.immich_photo_shown(reply.epoch);
                    }
                    self.video_cast.position_ms = st.position_ms;
                    self.receiver_state(match st.state {
                        PlayerState::Paused => plex::PlaybackState::Paused,
                        PlayerState::Playing => plex::PlaybackState::Playing,
                        PlayerState::Buffering | PlayerState::Idle => {
                            plex::PlaybackState::Buffering
                        }
                    });
                    self.sync_remote_ui(
                        st.position_ms * TICKS_PER_MS,
                        None,
                        self.video_cast.paused,
                    );
                    changed = true;
                }
                Event::Volume(v) => {
                    let pct = (v * 100.0).round().clamp(0.0, 100.0) as u8;
                    match &self.video_cast.source {
                        Some(VideoSource::Jellyfin { .. }) => self.ui.jf.remote.volume = pct,
                        Some(VideoSource::Plex { .. }) => self.ui.plex.remote.volume = pct,
                        Some(VideoSource::Photo | VideoSource::ImmichVideo) | None => {}
                    }
                    if self.ui.cast_video.active {
                        self.ui.cast_video.volume = pct;
                    }
                    changed = true;
                }
                Event::Ended { .. } => {
                    if self.ui.cast_video.paused || self.video_cast.paused {
                        self.clear_remote_ui();
                        changed = true;
                        continue;
                    }
                    self.video_cast_report_now();
                    if let Some(VideoSource::Jellyfin { item_id, .. }) = &self.video_cast.source {
                        self.jellyfin_mark_played(item_id);
                    }
                    if !self.video_cast_finished() {
                        self.clear_remote_ui();
                    }
                    changed = true;
                }
                Event::Stopped { .. } => {
                    self.clear_remote_ui();
                    changed = true;
                }
                Event::Lost(loss) => {
                    self.log.emit(
                        Level::Warn,
                        "cast",
                        "video_cast_lost",
                        "Chromecast control ended",
                        None,
                        json!({
                            "reason": redact(&format!("{loss:?}")),
                            "network": self.cast_network_snapshot()
                        }),
                    );
                    self.ui.video_output = None;
                    self.clear_remote_ui();
                    changed = true;
                }
                Event::Failed { message, .. } => {
                    let message = redact(&message);
                    let kind = match &self.video_cast.source {
                        Some(VideoSource::Plex { .. }) => "plex",
                        Some(VideoSource::Jellyfin { .. }) => "jellyfin",
                        Some(VideoSource::Photo) => "photo",
                        Some(VideoSource::ImmichVideo) => "immich_video",
                        None => "none",
                    };
                    self.log.emit(
                        Level::Warn,
                        "cast",
                        "video_cast_failed",
                        "The receiver could not play the video or photo",
                        None,
                        json!({
                            "message": message,
                            "source": kind,
                            "content_type": self.video_cast.content_type,
                        }),
                    );
                    if matches!(self.video_cast.source, Some(VideoSource::Photo))
                        && self.retry_cast_slide(reply.epoch, &message)
                    {
                        changed = true;
                        continue;
                    }
                    self.video_cast.diagnostic_error = true;
                    if let Some((_, detail)) = &mut self.video_cast.diagnostic {
                        detail.push_str(&format!(" • {message}"));
                    }
                    self.clear_remote_ui();
                    let hint = if matches!(kind, "plex" | "jellyfin")
                        && message.starts_with("LOAD_FAILED")
                    {
                        "TV couldn't open HLS. Check Cast details".to_owned()
                    } else {
                        format!("Cast failed: {message}")
                    };
                    self.ui.flash(hint);
                    changed = true;
                }
                Event::Advanced { .. } | Event::SeekFailed { .. } => {}
            }
        }
        while let Ok(ap_reply) = self.video_cast.ap_replies.try_recv() {
            match ap_reply {
                AirPlayReply::Route(epoch, queue) if epoch == self.video_cast.epoch => {
                    self.video_cast.queue = Some(queue);
                    self.video_cast.record_status(if queue {
                        "Video • Play queue"
                    } else {
                        "Video • HTTP /play"
                    });
                }
                AirPlayReply::PhotoFallback(epoch, route, codes)
                    if epoch == self.video_cast.epoch =>
                {
                    let detail = format!("{route} • {codes}");
                    self.video_cast.record_status(&detail);
                    self.immich_photo_shown(epoch);
                }
                AirPlayReply::PhotoUnavailable(epoch) if epoch == self.video_cast.epoch => {
                    if let Some(id) = self.video_cast.airplay_id() {
                        self.cast.routes.remember_native(id, false, &self.root);
                    }
                }
                AirPlayReply::PhotoShown(epoch) if epoch == self.video_cast.epoch => {
                    if let Some(id) = self.video_cast.airplay_id() {
                        self.cast.routes.remember_native(id, true, &self.root);
                    }
                    self.video_cast.record_status("Photo • JPEG");
                    self.immich_photo_shown(epoch);
                }
                AirPlayReply::NeedsPin(pin) if self.video_pin_current(&pin) => {
                    self.request_video_pin(pin);
                    changed = true;
                }
                AirPlayReply::Disconnected(epoch, why) if epoch == self.video_cast.epoch => {
                    let why = redact(&why);
                    self.video_cast.record_error(&why);
                    self.log.emit(
                        Level::Warn,
                        "cast",
                        "airplay_video_interrupted",
                        "AirPlay video status interrupted",
                        None,
                        json!({"reason": why}),
                    );
                    if matches!(self.video_cast.source, Some(VideoSource::ImmichVideo)) {
                        self.clear_remote_ui();
                        self.ui.flash(why);
                        changed = true;
                        continue;
                    }
                    self.video_cast.ap_disconnected = true;
                    self.video_cast.poll_pending = None;
                    self.video_cast.recovering = None;
                    self.receiver_state(plex::PlaybackState::Paused);
                    self.sync_remote_ui(
                        self.video_cast.position_ms.saturating_mul(TICKS_PER_MS),
                        None,
                        true,
                    );
                    self.video_cast_report_now();
                    self.video_cast.recovering = Some(epoch);
                    self.ui.flash(format!("{why}. Press Play to retry"));
                    changed = true;
                }
                AirPlayReply::Preparing(epoch) if epoch == self.video_cast.epoch => {
                    self.video_cast.poll_pending = None;
                }
                AirPlayReply::PollMissed { epoch } if epoch == self.video_cast.epoch => {
                    self.video_cast.poll_pending = None;
                    if self.video_cast.recovering != Some(epoch) {
                        self.cast_network_event("airplay_video_poll_missed");
                        self.ui.flash("Checking AirPlay connection…");
                        self.video_cast.recovering = Some(epoch);
                        changed = true;
                    }
                }
                AirPlayReply::Info { epoch, info } if epoch == self.video_cast.epoch => {
                    self.video_cast.poll_pending = None;
                    if !matches!(self.video_cast.source, Some(VideoSource::Photo)) {
                        if let Some(target) = self.video_cast.active_target.as_deref() {
                            if !self.watch.accept(target, info.paused) {
                                continue;
                            }
                        }
                        if !info.paused && info.active {
                            if info.has_position {
                                self.watch.video.position(info.position_ms, Instant::now());
                            } else if info.has_rate {
                                self.watch.video.clockless(Instant::now(), false);
                            }
                        }
                    }
                    if self.video_cast.recovering.take().is_some() {
                        self.cast_network_event("airplay_video_rejoined");
                        if let Some(queue) = self.video_cast.queue {
                            self.video_cast.record_status(if queue {
                                "Video • Play queue"
                            } else {
                                "Video • HTTP /play"
                            });
                        }
                    }
                    if !info.paused && info.active && (info.has_rate || info.has_position) {
                        if let (Some(queue), Some(id)) =
                            (self.video_cast.queue, self.video_cast.airplay_id())
                        {
                            self.cast.routes.remember_video(id, queue, &self.root);
                        }
                    }
                    self.video_cast.position_ms = info.position_ms;
                    self.receiver_state(if info.paused {
                        plex::PlaybackState::Paused
                    } else {
                        plex::PlaybackState::Playing
                    });
                    let dur = (info.duration_ms > 0).then_some(info.duration_ms * TICKS_PER_MS);
                    self.sync_remote_ui(info.position_ms * TICKS_PER_MS, dur, info.paused);
                    changed = true;
                }
                AirPlayReply::Failed { epoch, why, fatal } if epoch == self.video_cast.epoch => {
                    // A seek failure cannot acknowledge an outstanding Pause.
                    self.video_cast.recovering = Some(epoch);
                    self.video_cast.record_error(&redact(&why));
                    self.ui.flash(redact(&why));
                    if fatal {
                        self.ui.video_output = None;
                        self.clear_remote_ui();
                    }
                    changed = true;
                }
                AirPlayReply::Ended(epoch) if epoch == self.video_cast.epoch => {
                    if self.ui.cast_video.paused || self.video_cast.paused {
                        self.clear_remote_ui();
                        changed = true;
                        continue;
                    }
                    self.video_cast_report_now();
                    if let Some(VideoSource::Jellyfin { item_id, .. }) = &self.video_cast.source {
                        self.jellyfin_mark_played(item_id);
                    }
                    if !self.video_cast_finished() {
                        self.clear_remote_ui();
                    }
                    changed = true;
                }
                AirPlayReply::Stopped { epoch } if epoch == self.video_cast.epoch => {
                    self.clear_remote_ui();
                    changed = true;
                }
                _ => {}
            }
        }
        if changed {
            self.dirty.mark_both();
        }
        if self
            .video_cast
            .active_target
            .as_deref()
            .is_some_and(|id| id.starts_with("ap:"))
            && !matches!(self.video_cast.source, Some(VideoSource::Photo))
            && !self.video_cast.ap_disconnected
            && self.video_cast.poll_pending != Some(self.video_cast.epoch)
            && self.video_cast.last_ap_poll.elapsed() >= AIRPLAY_POLL_INTERVAL
        {
            self.video_cast.poll_pending = Some(self.video_cast.epoch);
            self.video_cast.last_ap_poll = Instant::now();
            let _ = self
                .video_cast
                .ap_requests
                .send(AirPlayJob::Poll(self.video_cast.epoch));
        }
        if self.video_cast.active_target.is_some()
            && self.video_cast.recovering != Some(self.video_cast.epoch)
            && self.video_cast.last_report.elapsed() >= PROGRESS_REPORT_INTERVAL
        {
            self.video_cast.last_report = Instant::now();
            self.video_cast_report_now();
        }
    }

    fn sync_remote_ui(&mut self, pos_ticks: u64, dur_ticks: Option<u64>, paused: bool) {
        if self.ui.cast_video.active {
            let v = &mut self.ui.cast_video;
            v.position_ms = pos_ticks / TICKS_PER_MS;
            if let Some(d) = dur_ticks.filter(|d| *d > 0) {
                v.duration_ms = d / TICKS_PER_MS;
            }
            v.paused = paused;
        }
        match &self.video_cast.source {
            Some(VideoSource::Jellyfin { .. }) => {
                self.ui.jf.remote.position_ticks = pos_ticks;
                if let Some(d) = dur_ticks {
                    self.ui.jf.remote.duration_ticks = d;
                }
                self.ui.jf.remote.paused = paused;
            }
            Some(VideoSource::Plex { .. }) => {
                self.ui.plex.remote.position_ticks = pos_ticks;
                if let Some(d) = dur_ticks {
                    self.ui.plex.remote.duration_ticks = d;
                }
                self.ui.plex.remote.paused = paused;
            }
            Some(VideoSource::Photo | VideoSource::ImmichVideo) | None => {}
        }
    }

    pub(crate) fn video_pin_current(&self, pin: &VideoPin) -> bool {
        pin.epoch == self.video_cast.epoch && self.video_cast.active_target.is_some()
    }

    fn request_video_pin(&mut self, pin: VideoPin) {
        let found = self
            .video_cast
            .active_target
            .as_deref()
            .and_then(|id| id.strip_prefix("ap:"))
            .and_then(|id| self.cast.found_airplay(id))
            .filter(|d| d.video_endpoint() == (pin.address, pin.port));
        let Some(found) = found else {
            self.clear_remote_ui();
            self.ui.flash("AirPlay receiver changed. Scan again.");
            return;
        };
        let device = reborn_core::CastDevice {
            name: found.name.clone(),
            id: found.id.clone(),
            kind: reborn_core::CastKind::AirPlay2,
        };
        let target = two::Target {
            address: pin.address,
            port: pin.port,
            volume: 0,
        };
        self.video_cast.poll_pending = Some(pin.epoch);
        self.start_pin_for(device, target, "", Some(pin));
    }

    pub(crate) fn finish_video_pin(&mut self, pin: VideoPin, pairing: Option<Pairing>) {
        if !self.video_pin_current(&pin) {
            return;
        }
        self.video_cast.poll_pending = None;
        if let Some(pairing) = pairing {
            self.video_cast.last_ap_poll = Instant::now();
            if matches!(pin.media, PendingMedia::Photo(..)) {
                self.immich_photo_sent(pin.epoch);
            }
            let job = match pin.media {
                PendingMedia::Photo(jpeg, hints) => AirPlayJob::Photo {
                    hints,
                    epoch: pin.epoch,
                    mode: AirPlayMode::AirPlay2,
                    address: pin.address,
                    port: pin.port,
                    pairing: Some(pairing),
                    jpeg,
                },
                PendingMedia::Video {
                    hints,
                    url,
                    start_ms,
                    duration_ms,
                } => AirPlayJob::Play {
                    epoch: pin.epoch,
                    mode: AirPlayMode::AirPlay2,
                    address: pin.address,
                    port: pin.port,
                    pairing: Some(pairing),
                    hints,
                    url,
                    start_ms,
                    duration_ms,
                },
            };
            if self.video_cast.ap_requests.send(job).is_ok() {
                return;
            }
            self.ui.flash("AirPlay worker unavailable");
        }
        self.ui.video_output = None;
        self.clear_remote_ui();
    }

    fn clear_remote_ui(&mut self) {
        // Release the controller only. The TV may already belong to another sender.
        if self.video_cast.current_chromecast().is_some() {
            self.video_cast.release_chromecast();
        }
        if matches!(
            self.video_cast.source,
            Some(VideoSource::Photo | VideoSource::ImmichVideo)
        ) {
            self.video_cast.active_target = None;
            self.immich_detach(true);
        }
        match &self.video_cast.source {
            Some(VideoSource::Jellyfin { .. }) => self.ui.jf.remote.active = false,
            Some(VideoSource::Plex { .. }) => self.ui.plex.remote.active = false,
            Some(VideoSource::Photo | VideoSource::ImmichVideo) | None => {}
        }
        if self.video_cast.source.is_some() {
            self.ui.cast_video.active = false;
        }
        self.video_cast.active_target = None;
        self.video_cast_set_source(None, 0);
    }
}
