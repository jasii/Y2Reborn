//! The cast video player's work: loading (and reloading) a Plex or Jellyfin video on a Chromecast
//! or AirPlay receiver at the chosen streams and quality, the next episode, the player's details
//! and poster from the servers, and which player Now Playing shows.

use crate::video_cast::{VideoLoad, VideoSource};
use crate::Runtime;
use reborn_core::media_info::MediaDetails;
use reborn_core::video_cast::TransportCommand;
use reborn_core::video_player::{
    CastOptions, VideoCommand, VideoDetails, VideoService, VideoStart,
};
use reborn_core::PlaybackState;
use reborn_observability::Level;
use reborn_platform::subsonic::redact;
use reborn_platform::{jellyfin, plex};
use serde_json::json;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};

const TICKS_PER_MS: u64 = 10_000;

enum Job {
    JellyfinLoad {
        client: jellyfin::Client,
        item_id: String,
        options: CastOptions,
        start_ms: u64,
        seq: u64,
    },
    /// Save the chosen streams on the part, build the stream address and let Plex decide on it.
    PlexLoad {
        client: plex::Client,
        /// The server's own id, and the id the player knows it by (another server's is scoped).
        item_id: String,
        shown_id: String,
        part_id: Option<String>,
        options: CastOptions,
        start_ms: u64,
        seq: u64,
    },
    PlexDetails {
        client: plex::Client,
        item_id: String,
        /// Another server: the next and previous episodes' ids carry it.
        scope: Option<String>,
    },
    JellyfinDetails {
        client: jellyfin::Client,
        item_id: String,
    },
    /// An item's details for its Info screen: `shown_id` is the id the UI knows it by.
    PlexInfo {
        owner: u64,
        client: plex::Client,
        item_id: String,
        shown_id: String,
    },
    JellyfinInfo {
        owner: u64,
        client: jellyfin::Client,
        item_id: String,
    },
    /// `small`: a list thumbnail (Cover View), asked for at thumbnail size.
    PlexPoster {
        client: plex::Client,
        item_id: String,
        small: Option<(u32, u32)>,
        thumb: u64,
        dest: PathBuf,
    },
    /// A picture by its public address (a Plex Home user's avatar).
    Picture {
        url: String,
        thumb: u64,
        dest: PathBuf,
    },
    JellyfinPoster {
        client: jellyfin::Client,
        item_id: String,
        /// A Cover View thumbnail of this size (the item's own picture), else the full poster.
        small: Option<(u32, u32)>,
        thumb: u64,
        dest: PathBuf,
    },
}

enum Reply {
    JellyfinLoad {
        item_id: String,
        start_ms: u64,
        seq: u64,
        result: Result<jellyfin::CastStream, String>,
    },
    PlexLoad {
        seq: u64,
        item_id: String,
        start_ms: u64,
        result: Result<plex::CastStream, String>,
    },
    Details(VideoService, Result<VideoDetails, String>),
    Info {
        owner: u64,
        service: VideoService,
        item_id: String,
        result: Result<MediaDetails, String>,
    },
    Poster {
        thumb: u64,
        ok: bool,
    },
}

pub(crate) struct VideoPlayerWork {
    jobs: Sender<Job>,
    replies: Receiver<Reply>,
    /// The newest video load; an older one's answer is dropped.
    load_seq: u64,
    artwork: Sender<Job>,
    posters_fetching: HashSet<u64>,
    pub(crate) poster_retry: crate::artwork::CoverRetries,
    /// Local music was playing at the last tick (its start takes Now Playing).
    music_playing: bool,
}

impl VideoPlayerWork {
    pub(crate) fn new() -> Self {
        let (jobs_tx, jobs_rx) = channel::<Job>();
        let (replies_tx, replies) = channel::<Reply>();
        // Browsing artwork must not queue slow HTTP requests ahead of Play.
        let (art_tx, art_rx) = channel();
        let art_replies = replies_tx.clone();
        let artwork = match std::thread::Builder::new()
            .name("video-art".into())
            .spawn(move || worker_loop(art_rx, art_replies))
        {
            Ok(_) => art_tx,
            Err(_) => jobs_tx.clone(),
        };
        let _ = std::thread::Builder::new()
            .name("video-player".into())
            .spawn(move || worker_loop(jobs_rx, replies_tx));
        Self {
            jobs: jobs_tx,
            replies,
            load_seq: 0,
            artwork,
            posters_fetching: HashSet::new(),
            poster_retry: Default::default(),
            music_playing: false,
        }
    }
}

impl VideoPlayerWork {
    /// A poster the UI asked for (`vposter:<service>:<id>`): the cached file, or fetched.
    pub(crate) fn poster(
        &mut self,
        cache: &Path,
        thumb: u64,
        what: &str,
        clients: (Option<(plex::Client, String)>, Option<jellyfin::Client>),
    ) -> Option<PathBuf> {
        let dest = cache.join(format!("vposter_{thumb:016x}.jpg"));
        if dest.is_file() {
            return Some(dest);
        }
        if self.posters_fetching.contains(&thumb) {
            return None;
        }
        if self.poster_retry.waiting(thumb) {
            return None;
        }
        // Keep the queue short when scrolling past rows.
        let (kind, id) = what.split_once(':')?;
        let small = match kind {
            "plexs" | "jfs" => Some(SMALL_POSTER),
            "plexw" | "jfw" => Some(SMALL_STILL),
            _ => None,
        };
        if small.is_some() && self.posters_fetching.len() >= MAX_THUMBS_IN_FLIGHT {
            return None;
        }
        let job = match kind {
            "plex" | "plexs" | "plexw" => clients.0.map(|(client, item_id)| Job::PlexPoster {
                client,
                item_id,
                small,
                thumb,
                dest,
            }),
            "url" if id.starts_with("https://") => Some(Job::Picture {
                url: id.to_owned(),
                thumb,
                dest,
            }),
            "jf" | "jfs" | "jfw" => clients.1.map(|client| Job::JellyfinPoster {
                client,
                item_id: id.to_owned(),
                small,
                thumb,
                dest,
            }),
            _ => None,
        };
        if job.is_some_and(|job| self.artwork.send(job).is_ok()) {
            self.posters_fetching.insert(thumb);
        }
        None
    }
}

/// Cover View thumbnails fetched at once.
const MAX_THUMBS_IN_FLIGHT: usize = 4;

/// A Cover View thumbnail's size: the thumbnail atlas holds 128-pixel pictures.
const SMALL_POSTER: (u32, u32) = (128, 192);
/// A Cover View episode still (16:9) at the atlas' width.
const SMALL_STILL: (u32, u32) = (128, 72);

fn error_text(e: &impl std::fmt::Display) -> String {
    redact(&e.to_string())
}

fn save(dest: &Path, bytes: &[u8]) -> bool {
    let tmp = dest.with_extension("part");
    std::fs::write(&tmp, bytes).is_ok() && std::fs::rename(&tmp, dest).is_ok()
}

fn worker_loop(jobs: Receiver<Job>, replies: Sender<Reply>) {
    while let Ok(job) = jobs.recv() {
        let reply = match job {
            Job::JellyfinLoad {
                client,
                item_id,
                options,
                start_ms,
                seq,
            } => {
                let result = client
                    .prepare_cast(&item_id, &options, start_ms)
                    .map_err(|e| error_text(&e));
                Reply::JellyfinLoad {
                    item_id,
                    start_ms,
                    seq,
                    result,
                }
            }
            Job::PlexLoad {
                client,
                item_id,
                shown_id,
                part_id,
                options,
                start_ms,
                seq,
            } => Reply::PlexLoad {
                seq,
                item_id: shown_id,
                start_ms,
                result: client
                    .prepare_video(&item_id, &options, part_id.as_deref())
                    .map_err(|e| error_text(&e)),
            },
            Job::PlexDetails {
                client,
                item_id,
                scope,
            } => Reply::Details(
                VideoService::Plex,
                client
                    .video_details(&item_id)
                    .map(|mut d| {
                        if let Some(machine) = scope {
                            d.item_id = plex::scoped_id(&machine, &d.item_id);
                            let scoped = |id: String| plex::scoped_id(&machine, &id);
                            d.next = d.next.map(scoped);
                            d.previous = d.previous.map(scoped);
                        }
                        d
                    })
                    .map_err(|e| error_text(&e)),
            ),
            Job::Picture { url, thumb, dest } => Reply::Poster {
                thumb,
                ok: plex::account::avatar("curl", &url).is_ok_and(|bytes| save(&dest, &bytes)),
            },
            Job::PlexInfo {
                owner,
                client,
                item_id,
                shown_id,
            } => Reply::Info {
                owner,
                service: VideoService::Plex,
                item_id: shown_id,
                result: client.media_details(&item_id).map_err(|e| error_text(&e)),
            },
            Job::JellyfinInfo {
                owner,
                client,
                item_id,
            } => Reply::Info {
                owner,
                service: VideoService::Jellyfin,
                result: client.media_details(&item_id).map_err(|e| error_text(&e)),
                item_id,
            },
            Job::JellyfinDetails { client, item_id } => Reply::Details(
                VideoService::Jellyfin,
                client.video_details(&item_id).map_err(|e| error_text(&e)),
            ),
            Job::PlexPoster {
                client,
                item_id,
                small,
                thumb,
                dest,
            } => {
                let bytes = if let Some((width, height)) = small {
                    client.fetch_poster_sized(&item_id, width, height)
                } else {
                    client.fetch_poster(&item_id)
                };
                Reply::Poster {
                    thumb,
                    ok: bytes.is_ok_and(|bytes| save(&dest, &bytes)),
                }
            }
            Job::JellyfinPoster {
                client,
                item_id,
                small,
                thumb,
                dest,
            } => {
                let bytes = match small {
                    Some((w, h)) => client.fetch_poster_sized(&item_id, w, h),
                    None => client.fetch_poster(&item_id),
                };
                Reply::Poster {
                    thumb,
                    ok: bytes.is_ok_and(|bytes| save(&dest, &bytes)),
                }
            }
        };
        if replies.send(reply).is_err() {
            break;
        }
    }
}

impl Runtime {
    /// A Plex or Jellyfin video for a Chromecast or AirPlay receiver: Now Playing shows it and
    /// it loads at `start_ms`.
    pub(crate) fn video_cast_start(
        &mut self,
        service: VideoService,
        target_id: &str,
        item_id: &str,
        start_ms: u64,
    ) {
        let Some(receiver) = self.cast.receiver_for(target_id).cloned() else {
            self.ui.flash("Receiver not found — scan again");
            return;
        };
        if !receiver.can_show_video() {
            self.ui.flash("Choose a video receiver");
            return;
        }
        let owner = match service {
            VideoService::Jellyfin => crate::video_cast::CastOwner::Jellyfin,
            VideoService::Plex => crate::video_cast::CastOwner::Plex,
        };
        self.stop_other_casts_for(owner, Some(target_id));
        self.select_video_output(&receiver);
        let v = &self.ui.cast_video;
        if !(v.active && v.service == service && v.target_id == target_id && v.item_id == item_id) {
            let start = self.video_start_for(service, target_id, item_id, start_ms);
            self.ui.cast_video.start(start);
            self.ui.video_began();
        }
        self.video_load(start_ms);
    }

    fn video_start_for(
        &self,
        service: VideoService,
        target_id: &str,
        item_id: &str,
        start_ms: u64,
    ) -> VideoStart {
        let items = match service {
            VideoService::Plex => &self.ui.plex.items,
            VideoService::Jellyfin => &self.ui.jf.items,
        };
        let item = match items.get(item_id) {
            Some(reborn_ui::navidrome_browse::Load::Ready(item)) => Some(item),
            _ => None,
        };
        let target_name = self
            .chromecast_cast_targets()
            .into_iter()
            .chain(self.airplay_cast_targets())
            .find(|t| t.id == target_id)
            .map(|t| t.name)
            .unwrap_or_else(|| self.ui.cast_video.target_name.clone());
        VideoStart {
            service,
            target_id: target_id.to_owned(),
            target_name,
            item_id: item_id.to_owned(),
            title: item.map(|i| i.title.clone()).unwrap_or_default(),
            subtitle: item.map(|i| i.subtitle.clone()).unwrap_or_default(),
            start_ms,
            duration_ms: item.map_or(0, |i| i.duration_ticks / TICKS_PER_MS),
        }
    }

    fn video_load_failed(&mut self, message: &str) {
        if !self.video_cast.has_target() {
            self.video_cast_stopped();
        }
        self.ui.flash(message);
        self.dirty.mark_both();
    }

    /// Load the player's video at `start_ms` with its options (a reload keeps the place).
    fn video_load(&mut self, start_ms: u64) {
        self.watch.select();
        self.video_player.load_seq += 1;
        // Late events from the old film must not cancel this load while the
        // server prepares the URL, even for two films on the same server.
        if let Some(old) = self.video_cast_active_target() {
            self.video_cast_stop(&old, old != self.ui.cast_video.target_id);
        }
        let v = &self.ui.cast_video;
        let (item_id, options) = (v.item_id.clone(), v.options.clone());
        let fetch_details = v.details.is_none();
        match v.service {
            VideoService::Plex => {
                let Some((client, bare_id)) = self.plex.client_for(&item_id) else {
                    self.video_load_failed("Plex server unavailable");
                    return;
                };
                if fetch_details {
                    let scope = plex::split_scoped(&item_id).0.map(str::to_owned);
                    let _ = self.video_player.jobs.send(Job::PlexDetails {
                        client: client.clone(),
                        item_id: bare_id.clone(),
                        scope,
                    });
                }
                let part_id = v
                    .details
                    .as_ref()
                    .map(|d| d.part_id.clone())
                    .filter(|p| !p.is_empty());
                if self
                    .video_player
                    .jobs
                    .send(Job::PlexLoad {
                        client,
                        item_id: bare_id,
                        shown_id: item_id,
                        part_id,
                        options,
                        start_ms,
                        seq: self.video_player.load_seq,
                    })
                    .is_err()
                {
                    self.video_load_failed("Video player unavailable");
                }
            }
            VideoService::Jellyfin => {
                let Some(client) = self.jellyfin.client() else {
                    self.video_load_failed("Jellyfin server unavailable");
                    return;
                };
                if self
                    .video_player
                    .jobs
                    .send(Job::JellyfinLoad {
                        client: client.clone(),
                        item_id: item_id.clone(),
                        options,
                        start_ms,
                        seq: self.video_player.load_seq,
                    })
                    .is_err()
                {
                    self.video_load_failed("Video player unavailable");
                }
                if fetch_details {
                    let _ = self
                        .video_player
                        .jobs
                        .send(Job::JellyfinDetails { client, item_id });
                }
            }
        }
    }

    /// Hand the stream to the receiver.
    fn video_send(
        &mut self,
        item_id: &str,
        start_ms: u64,
        stream: (String, String, String),
        source: VideoSource,
    ) {
        let v = &self.ui.cast_video;
        if !v.active || v.item_id != item_id || v.paused {
            return;
        }
        let (url, content_type, thumb) = stream;
        let target_id = v.target_id.clone();
        let video = VideoLoad {
            url,
            content_type,
            title: v.title.clone(),
            subtitle: v.subtitle.clone(),
            thumb,
            start_ms,
            duration_ms: v.duration_ms,
            source,
        };
        if target_id.starts_with("ap:") {
            self.video_cast_airplay(&target_id, video);
        } else {
            self.video_cast_chromecast(&target_id, video);
            let speed = self.ui.cast_video.speed;
            if speed != 100 {
                self.video_cast_rate_after_load(speed);
            }
        }
        self.dirty.mark_both();
    }

    /// `Effect::Video`: a button or option on the video player.
    pub(crate) fn video_request(&mut self, command: VideoCommand) {
        if !matches!(command, VideoCommand::Stop) && !self.ui.cast_video.active {
            return;
        }
        let target_id = if self.ui.cast_video.target_id.is_empty() {
            self.video_cast_active_target().unwrap_or_default()
        } else {
            self.ui.cast_video.target_id.clone()
        };
        match command {
            VideoCommand::Transport(command)
                if !self.video_cast_is_active(&target_id)
                    && matches!(
                        command,
                        TransportCommand::Pause
                            | TransportCommand::PlayPause
                            | TransportCommand::Play
                    ) =>
            {
                // Invalidate preparing jobs on pause. Resume requests a fresh URL.
                self.video_player.load_seq += 1;
                let paused = match command {
                    TransportCommand::Pause => true,
                    TransportCommand::Play => false,
                    _ => self.ui.cast_video.paused,
                };
                self.ui.cast_video.paused = paused;
                if !paused {
                    self.video_load(self.ui.cast_video.position_ms);
                }
            }
            VideoCommand::Transport(command) => self.video_cast_command(&target_id, &command),
            VideoCommand::SeekMs(ms) => {
                self.ui.cast_video.position_ms = ms;
                let seek = TransportCommand::SeekTicks(ms * TICKS_PER_MS);
                self.video_cast_command(&target_id, &seek);
            }
            VideoCommand::Speed(percent) => {
                // The receiver reports the effective speed in MEDIA_STATUS.
                self.video_cast_rate(percent);
            }
            VideoCommand::ReceiverTrack { audio, id } => {
                self.video_cast_track(audio, id);
            }
            VideoCommand::Audio(id) => {
                self.ui.cast_video.options.audio = Some(id);
                self.video_load(self.ui.cast_video.position_ms);
            }
            VideoCommand::Subtitle(id) => {
                self.ui.cast_video.options.subtitle = id;
                self.video_load(self.ui.cast_video.position_ms);
            }
            VideoCommand::Quality(quality) => {
                self.ui.cast_video.options.quality = quality;
                self.video_load(self.ui.cast_video.position_ms);
            }
            VideoCommand::Episode(next) => self.video_episode(next),
            VideoCommand::Stop => {
                self.video_player.load_seq += 1;
                if !target_id.is_empty() {
                    self.video_cast_command(&target_id, &TransportCommand::Stop);
                }
                self.video_cast_stopped();
            }
        }
        self.dirty.mark_both();
    }

    fn video_episode(&mut self, next: bool) {
        let v = &self.ui.cast_video;
        let id = v.details.as_ref().and_then(|d| {
            if next {
                d.next.clone()
            } else {
                d.previous.clone()
            }
        });
        let Some(id) = id else {
            return;
        };
        let (service, target_id) = (v.service, v.target_id.clone());
        // Report where the old one stopped before the new one takes the reports.
        self.video_cast_report_now();
        let start = self.video_start_for(service, &target_id, &id, 0);
        self.ui.cast_video.start(start);
        self.ui.video_began();
        self.video_load(0);
    }

    /// `Effect::MediaInfo`: fetch an item's details for its Info screen off the UI thread.
    pub(crate) fn media_info_request(&mut self, service: VideoService, item_id: String) {
        let job = match service {
            VideoService::Plex => {
                self.plex
                    .client_for(&item_id)
                    .map(|(client, bare)| Job::PlexInfo {
                        owner: self.ui.plex.poster_scope,
                        client,
                        item_id: bare,
                        shown_id: item_id.clone(),
                    })
            }
            VideoService::Jellyfin => self.jellyfin.client().map(|client| Job::JellyfinInfo {
                owner: self.ui.jf.poster_scope,
                client,
                item_id: item_id.clone(),
            }),
        };
        let sent = job.is_some_and(|job| self.video_player.jobs.send(job).is_ok());
        if !sent {
            let why = "Not signed in to the server.".to_owned();
            self.ui.apply_media_info(service, &item_id, Err(why));
            self.dirty.mark_render();
        }
    }

    /// The receiver finished the video: the next episode plays (Auto Play Next) or the player
    /// closes. `false`: the player is not showing a video (nothing to do).
    pub(crate) fn video_cast_finished(&mut self) -> bool {
        let v = &self.ui.cast_video;
        if !v.active {
            return false;
        }
        if v.auto_next && v.has_episode(true) {
            self.video_episode(true);
            return true;
        }
        false
    }

    /// The cast ended: the player closes and Now Playing returns to the music.
    pub(crate) fn video_cast_stopped(&mut self) {
        if self.ui.cast_video.active && !self.video_cast.has_target() && !self.casting() {
            // The server failed before the new URL reached the receiver.
            // Release the connection held during preparation without stopping another sender.
            if self.ui.cast_video.target_id.starts_with("cc:") {
                self.video_cast.release_chromecast();
            } else if self.ui.cast_video.target_id.starts_with("ap:") {
                self.release_airplay_video();
            }
        }
        self.ui.video_output = None;
        self.ui.cast_video.active = false;
        self.ui.plex.remote.active = false;
        self.ui.jf.remote.active = false;
    }

    fn jellyfin_load_ready(
        &mut self,
        item_id: &str,
        start_ms: u64,
        seq: u64,
        result: Result<jellyfin::CastStream, String>,
    ) {
        let v = &mut self.ui.cast_video;
        if seq != self.video_player.load_seq
            || !v.active
            || v.item_id != item_id
            || v.service != VideoService::Jellyfin
        {
            return;
        }
        match result {
            Ok(stream) => {
                if stream.duration_ms > 0 {
                    v.duration_ms = stream.duration_ms;
                }
                let source = VideoSource::Jellyfin {
                    item_id: item_id.to_owned(),
                    media_source_id: stream.media_source_id,
                    play_session: stream.play_session,
                };
                // Jellyfin's HLS timeline starts at zero. Both receivers seek on load.
                let media = (stream.url, "application/x-mpegURL".into(), stream.thumb);
                self.video_send(item_id, start_ms, media, source);
            }
            Err(error) => {
                if !self.video_cast.has_target() {
                    self.video_cast_stopped();
                }
                self.log.emit(
                    Level::Warn,
                    "cast",
                    "jellyfin_playback_info_failed",
                    "Jellyfin could not prepare the cast stream",
                    None,
                    json!({ "error": error }),
                );
                self.ui.flash(format!("Jellyfin cast failed: {error}"));
                self.dirty.mark_both();
            }
        }
    }

    pub(crate) fn video_player_tick(&mut self) {
        while let Ok(reply) = self.video_player.replies.try_recv() {
            match reply {
                Reply::JellyfinLoad {
                    item_id,
                    start_ms,
                    seq,
                    result,
                } => {
                    self.jellyfin_load_ready(&item_id, start_ms, seq, result);
                }
                Reply::PlexLoad {
                    seq,
                    item_id,
                    start_ms,
                    result,
                } => {
                    let v = &self.ui.cast_video;
                    if seq != self.video_player.load_seq
                        || !v.active
                        || v.item_id != item_id
                        || v.service != VideoService::Plex
                    {
                        continue;
                    }
                    match result {
                        Ok(stream) => {
                            let source = VideoSource::Plex {
                                item_id: item_id.clone(),
                                duration_ms: v.duration_ms,
                                session: stream.session,
                            };
                            self.video_send(&item_id, start_ms, stream.media, source);
                        }
                        Err(error) => {
                            if !self.video_cast.has_target() {
                                self.video_cast_stopped();
                            }
                            self.log.emit(
                                Level::Warn,
                                "cast",
                                "plex_cast_decision_failed",
                                "Plex did not prepare the cast stream",
                                None,
                                json!({"error":error}),
                            );
                            self.ui.flash(format!("Plex cast failed: {error}"));
                            self.dirty.mark_both();
                        }
                    }
                }
                Reply::Details(service, Ok(details)) => {
                    let current = &self.ui.cast_video;
                    if !current.active
                        || current.service != service
                        || current.item_id != details.item_id
                    {
                        continue;
                    }
                    if let Some(VideoSource::Plex {
                        item_id,
                        duration_ms,
                        ..
                    }) = self.video_cast_source_mut()
                    {
                        if details.item_id == *item_id
                            && details.duration_ms > 0
                            && *duration_ms == 0
                        {
                            *duration_ms = details.duration_ms;
                        }
                    }
                    self.ui.cast_video.apply_details(details);
                    self.dirty.mark_both();
                }
                Reply::Details(_, Err(_)) => {}
                Reply::Info {
                    owner,
                    service,
                    item_id,
                    result,
                } => {
                    // A server switch can reuse the same item ID.
                    let current = match service {
                        VideoService::Plex => self.ui.plex.poster_scope,
                        VideoService::Jellyfin => self.ui.jf.poster_scope,
                    };
                    if current != owner {
                        continue;
                    }
                    self.ui.apply_media_info(service, &item_id, result);
                    self.dirty.mark_render();
                }
                Reply::Poster { thumb, ok } => {
                    self.video_player.posters_fetching.remove(&thumb);
                    // Even a failed poster frees a slot for another visible row.
                    // Avoid immediately requesting the missing picture again.
                    if !ok {
                        self.ui.mark_cover_missing(thumb);
                        self.video_player.poster_retry.defer(thumb);
                    }
                    self.dirty.mark_render();
                }
            }
        }
        let playing = matches!(
            self.model.playback,
            PlaybackState::Playing | PlaybackState::Buffering
        ) && self.model.current().is_some();
        if playing && !self.video_player.music_playing {
            self.ui.music_started();
            self.dirty.mark_both();
        }
        self.video_player.music_playing = playing;
    }
}
