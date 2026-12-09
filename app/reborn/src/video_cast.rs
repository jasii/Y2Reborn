//! Chromecast video casting controller shared by Jellyfin and Plex.

use crate::Runtime;
use reborn_core::video_cast::{CastTarget, CastTargetKind, TransportCommand};
use reborn_platform::chromecast::{
    Event, Item, Load, Media, PlayerState, Reply, Request, Timing, Worker,
};
use std::net::SocketAddr;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

const PROGRESS_REPORT_INTERVAL: Duration = Duration::from_secs(10);
const TICKS_PER_MS: u64 = 10_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum VideoSource {
    Jellyfin { item_id: String },
    Plex { item_id: String, duration_ms: u64 },
}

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

pub(crate) struct VideoCast {
    requests: Sender<Request>,
    replies: Receiver<Reply>,
    epoch: u64,
    active_target: Option<String>,
    source: Option<VideoSource>,
    last_report: Instant,
    position_ms: u64,
    paused: bool,
}

impl VideoCast {
    pub(crate) fn new() -> Self {
        let (req_tx, req_rx) = channel();
        let (rep_tx, rep_rx) = channel();
        let worker = Worker {
            requests: req_rx,
            replies: rep_tx,
            timing: Timing::default(),
        };
        let _ = std::thread::Builder::new()
            .name("video-cast".into())
            .spawn(move || worker.run());
        Self {
            requests: req_tx,
            replies: rep_rx,
            epoch: 0,
            active_target: None,
            source: None,
            last_report: Instant::now(),
            position_ms: 0,
            paused: false,
        }
    }
}

impl Runtime {
    /// Discovered Chromecast devices formatted as `CastTarget`s (`cc:<id>`).
    pub(crate) fn chromecast_cast_targets(&self) -> Vec<CastTarget> {
        self.cast
            .chromecasts()
            .into_iter()
            .map(|d| CastTarget {
                id: format!("cc:{}", d.id),
                name: d.name,
                client: "Chromecast".into(),
                kind: CastTargetKind::Chromecast,
                supports_volume: true,
            })
            .collect()
    }

    /// Start casting a Jellyfin or Plex video URL to a discovered Chromecast (`cc:<id>`).
    pub(crate) fn video_cast_chromecast(&mut self, target_id: &str, video: VideoLoad) {
        let raw_id = target_id.strip_prefix("cc:").unwrap_or(target_id);
        let Some(dev) = self.cast.found_chromecast(raw_id) else {
            self.ui.flash("Chromecast not found — scan again");
            return;
        };
        let addr = SocketAddr::new(std::net::IpAddr::V4(dev.address), dev.port);
        self.video_cast.epoch += 1;
        let epoch = self.video_cast.epoch;
        self.video_cast.active_target = Some(target_id.to_owned());
        self.video_cast.source = Some(video.source);
        self.video_cast.position_ms = video.start_ms;
        self.video_cast.paused = false;
        self.video_cast.last_report = Instant::now();

        let _ = self.video_cast.requests.send(Request::Open {
            epoch,
            address: addr,
        });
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

    pub(crate) fn video_cast_command(&mut self, command: &TransportCommand) {
        match command {
            TransportCommand::PlayPause => {
                if self.video_cast.paused {
                    let _ = self.video_cast.requests.send(Request::Play);
                } else {
                    let _ = self.video_cast.requests.send(Request::Pause);
                }
            }
            TransportCommand::Play => {
                let _ = self.video_cast.requests.send(Request::Play);
            }
            TransportCommand::Pause => {
                let _ = self.video_cast.requests.send(Request::Pause);
            }
            TransportCommand::Stop => {
                let _ = self
                    .video_cast
                    .requests
                    .send(Request::Close { stop_app: true });
                self.video_cast.active_target = None;
                self.video_cast.source = None;
            }
            TransportCommand::SeekTicks(ticks) => {
                let _ = self
                    .video_cast
                    .requests
                    .send(Request::Seek(ticks / TICKS_PER_MS));
            }
            TransportCommand::SkipSeconds(delta) => {
                let next = (i64::try_from(self.video_cast.position_ms).unwrap_or(0)
                    + i64::from(*delta) * 1000)
                    .max(0) as u64;
                let _ = self.video_cast.requests.send(Request::Seek(next));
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

    pub(crate) fn video_cast_tick(&mut self) {
        let mut changed = false;
        while let Ok(reply) = self.video_cast.replies.try_recv() {
            if reply.epoch != self.video_cast.epoch {
                continue;
            }
            match reply.event {
                Event::Status(st) => {
                    self.video_cast.position_ms = st.position_ms;
                    self.video_cast.paused = st.state == PlayerState::Paused;
                    let ticks = st.position_ms * TICKS_PER_MS;
                    match &self.video_cast.source {
                        Some(VideoSource::Jellyfin { .. }) => {
                            self.ui.jf.remote.position_ticks = ticks;
                            self.ui.jf.remote.paused = self.video_cast.paused;
                        }
                        Some(VideoSource::Plex { .. }) => {
                            self.ui.plex.remote.position_ticks = ticks;
                            self.ui.plex.remote.paused = self.video_cast.paused;
                        }
                        None => {}
                    }
                    changed = true;
                }
                Event::Volume(v) => {
                    let pct = (v * 100.0).round().clamp(0.0, 100.0) as u8;
                    match &self.video_cast.source {
                        Some(VideoSource::Jellyfin { .. }) => self.ui.jf.remote.volume = pct,
                        Some(VideoSource::Plex { .. }) => self.ui.plex.remote.volume = pct,
                        None => {}
                    }
                    changed = true;
                }
                Event::Ended { .. } | Event::Lost(_) => {
                    match &self.video_cast.source {
                        Some(VideoSource::Jellyfin { .. }) => self.ui.jf.remote.active = false,
                        Some(VideoSource::Plex { .. }) => self.ui.plex.remote.active = false,
                        None => {}
                    }
                    self.video_cast.active_target = None;
                    self.video_cast.source = None;
                    changed = true;
                }
                Event::Failed { message, .. } => {
                    self.ui.flash(format!("Cast failed: {message}"));
                    changed = true;
                }
                Event::Advanced { .. } => {}
            }
        }
        if changed {
            self.dirty.mark_both();
        }
        if self.video_cast.active_target.is_some()
            && self.video_cast.last_report.elapsed() >= PROGRESS_REPORT_INTERVAL
        {
            self.video_cast.last_report = Instant::now();
            let pos_ms = self.video_cast.position_ms;
            let paused = self.video_cast.paused;
            match self.video_cast.source.clone() {
                Some(VideoSource::Jellyfin { item_id }) => {
                    self.jellyfin_report_progress(&item_id, pos_ms * TICKS_PER_MS, paused);
                }
                Some(VideoSource::Plex {
                    item_id,
                    duration_ms,
                }) => {
                    self.plex_report_progress(&item_id, pos_ms, duration_ms, paused);
                }
                None => {}
            }
        }
    }
}
