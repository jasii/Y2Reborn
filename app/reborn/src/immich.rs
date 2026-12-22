//! Immich background worker, slideshow timer, charging screensaver, and photo casting.

use crate::Runtime;
use reborn_core::platform::ChargingState;
use reborn_core::video_cast::{
    ImmichAlbum, ImmichAsset, ImmichCastMode, ImmichRead, ImmichRequest, ImmichScreensaverOrder,
};
use reborn_core::Screen;
use reborn_platform::immich::{self, Client, Credentials, PhotoHost};
use reborn_platform::subsonic::redact;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

pub(crate) mod photos;
use photos::{Clock, Picture};

enum Job {
    Favorite {
        client: Client,
        asset_id: String,
        value: bool,
    },
    Browse {
        client: Client,
        read: ImmichRead,
    },
    FetchThumb {
        client: Client,
        thumb: u64,
        asset_id: String,
        dest: PathBuf,
    },
    FetchVideo {
        ticket: (u64, u64, u64, Screen),
        client: Client,
        asset_id: String,
        title: String,
        dest: PathBuf,
    },
}

enum Reply {
    Favorite(String, bool, Result<(), String>),
    Albums(Result<Vec<ImmichAlbum>, String>),
    Assets(String, Result<Vec<ImmichAsset>, String>),
    Preload(String, u64, Vec<u8>),
    PhotoReady {
        target_id: String,
        asset_id: String,
        generation: u64,
        picture: Result<Picture, String>,
    },
    ThumbReady {
        thumb: u64,
        ok: bool,
    },
    VideoReady {
        ticket: (u64, u64, u64, Screen),
        asset_id: String,
        title: String,
        path: Result<PathBuf, String>,
    },
}

pub(crate) struct Immich {
    creds: Option<Credentials>,
    client: Option<Client>,
    jobs: Sender<Job>,
    replies: Receiver<Reply>,
    clock: Clock,
    attempt: photos::CastAttempt,
    photos: Sender<Option<photos::Fetch>>,
    output: Option<String>,
    charging_active: bool,
    screensaver_pending_album: Option<String>,
    thumbs_fetching: HashSet<u64>,
    pub(crate) retry_thumb: crate::artwork::CoverRetries,
    thumbs: Sender<Job>,
    full_photo_id: Option<String>,
    photo_host: Option<PhotoHost>,
    /// Bumped for every slide request and on stop, so replies for older slides are dropped.
    slide_gen: u64,
}

impl Immich {
    pub(crate) fn load(root: &Path) -> Self {
        let creds = immich::load_credentials(root);
        let client = creds
            .as_ref()
            .and_then(|c| Client::from_credentials(c).ok());
        let (jobs_tx, jobs_rx) = channel::<Job>();
        let (replies_tx, replies) = channel::<Reply>();
        let (photos, photo_rx) = channel();
        let (thumbs, thumb_jobs) = channel();
        let thumb_replies = replies_tx.clone();
        let thumbs = match std::thread::Builder::new()
            .name("immich-thumbs".into())
            .spawn(move || worker_loop(thumb_jobs, thumb_replies))
        {
            Ok(_) => thumbs,
            Err(_) => jobs_tx.clone(),
        };
        let photo_replies = replies_tx.clone();
        let _ = std::thread::Builder::new()
            .name("immich-cast".into())
            .spawn(move || photos::run(photo_rx, photo_replies));
        let _ = std::thread::Builder::new()
            .name("immich".into())
            .spawn(move || worker_loop(jobs_rx, replies_tx));
        Self {
            creds,
            client,
            jobs: jobs_tx,
            replies,
            clock: Clock::Loading,
            attempt: Default::default(),
            photos,
            output: None,
            charging_active: false,
            screensaver_pending_album: None,
            thumbs_fetching: HashSet::new(),
            retry_thumb: Default::default(),
            thumbs,
            full_photo_id: None,
            photo_host: None,
            slide_gen: 0,
        }
    }
}

fn worker_loop(jobs: Receiver<Job>, replies: Sender<Reply>) {
    while let Ok(job) = jobs.recv() {
        let reply = match job {
            Job::Favorite {
                client,
                asset_id,
                value,
            } => {
                let result = client.favorite(&asset_id, value).map_err(|e| e.to_string());
                Reply::Favorite(asset_id, value, result)
            }
            Job::Browse { client, read } => match read {
                ImmichRead::Albums => {
                    Reply::Albums(client.albums().map_err(|e| redact(&e.to_string())))
                }
                ImmichRead::Recent => Reply::Assets(
                    "recent".into(),
                    client.recent_photos(50).map_err(|e| redact(&e.to_string())),
                ),
                ImmichRead::ListPage { list, page } => Reply::Assets(
                    format!("{list}:{page}"),
                    match list.as_str() {
                        "favorites" => client.favorites_page(50, page),
                        "videos" => client.recent_videos_page(50, page),
                        _ => client.recent_photos_page(50, page),
                    }
                    .map_err(|e| redact(&e.to_string())),
                ),
                ImmichRead::Favorites => Reply::Assets(
                    "favorites".into(),
                    client.favorites(50).map_err(|e| redact(&e.to_string())),
                ),
                ImmichRead::Videos => Reply::Assets(
                    "videos".into(),
                    client.recent_videos(50).map_err(|e| redact(&e.to_string())),
                ),
                ImmichRead::Album(id) => Reply::Assets(
                    format!("album:{id}"),
                    client.album_assets(&id).map_err(|e| redact(&e.to_string())),
                ),
            },
            Job::FetchThumb {
                client,
                thumb,
                asset_id,
                dest,
            } => {
                let ok = client
                    .fetch_thumb(&asset_id)
                    .is_ok_and(|bytes| photos::save(&dest, &bytes).is_ok());
                Reply::ThumbReady { thumb, ok }
            }
            Job::FetchVideo {
                ticket,
                client,
                asset_id,
                title,
                dest,
            } => {
                let path = if dest.is_file() {
                    Ok(dest)
                } else {
                    client
                        .download_video(&asset_id, &dest)
                        .map(|_| dest)
                        .map_err(|e| redact(&e.to_string()))
                };
                Reply::VideoReady {
                    ticket,
                    asset_id,
                    title,
                    path,
                }
            }
        };
        if replies.send(reply).is_err() {
            break;
        }
    }
}

impl Immich {
    pub(crate) fn clear_screensaver_pending(&mut self) {
        self.screensaver_pending_album = None;
    }
}

fn shuffle_assets(assets: &mut [ImmichAsset]) {
    use std::hash::{BuildHasher, RandomState};
    let mut seed = RandomState::new().hash_one(assets.len());
    for i in (1..assets.len()).rev() {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let j = ((seed >> 33) as usize) % (i + 1);
        assets.swap(i, j);
    }
}

/// Grid thumbnails fetched at once.
const MAX_THUMBS_IN_FLIGHT: usize = 4;

/// The file holds a WebP picture (whatever its name says).
fn is_webp(path: &Path) -> bool {
    use std::io::Read as _;
    let mut head = [0u8; 12];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut head))
        .is_ok_and(|()| &head[..4] == b"RIFF" && &head[8..] == b"WEBP")
}

impl Immich {
    pub(crate) fn casting(&self) -> bool {
        self.output.is_some()
    }

    pub(crate) fn owns_photo_texture(&self) -> bool {
        self.full_photo_id.is_some()
    }

    pub(crate) fn rejoin_relay(
        &self,
        peer: std::net::Ipv4Addr,
    ) -> Option<(std::net::SocketAddr, std::net::SocketAddr)> {
        self.photo_host
            .as_ref()?
            .rejoin(peer, reborn_platform::share::own_address()?)
    }

    pub(crate) fn has_photo_host(&self) -> bool {
        self.photo_host.is_some()
    }

    pub(crate) fn thumb(
        &mut self,
        cache: &Path,
        online: bool,
        thumb: u64,
        asset_id: &str,
    ) -> Option<PathBuf> {
        // Immich serves WebP thumbnails; the decoder goes by the name, so the file says so.
        let webp = cache.join(format!("immich_{thumb:016x}.webp"));
        if webp.is_file() {
            return Some(webp);
        }
        let dest = cache.join(format!("immich_{thumb:016x}.jpg"));
        let png = dest.with_extension("png");
        if png.is_file() {
            return Some(png);
        }
        if dest.is_file() {
            if !is_webp(&dest) {
                return Some(dest);
            }
            // Saved as .jpg by an earlier build: give it its real name.
            return std::fs::rename(&dest, &webp).is_ok().then_some(webp);
        }
        // The grid asks while scrolling: keep few in flight so tiles scrolled past are not
        // fetched and the ones on screen are never stuck behind a queue of them.
        if !online
            || self.thumbs_fetching.contains(&thumb)
            || self.retry_thumb.waiting(thumb)
            || self.thumbs_fetching.len() >= MAX_THUMBS_IN_FLIGHT
        {
            return None;
        }
        let client = self.client.clone()?;
        if self
            .thumbs
            .send(Job::FetchThumb {
                client,
                thumb,
                asset_id: asset_id.to_owned(),
                dest,
            })
            .is_ok()
        {
            self.thumbs_fetching.insert(thumb);
        }
        None
    }
}

impl Runtime {
    pub(crate) fn immich_init_ui(&mut self) {
        self.ui.immich.signed_in = self.immich.client.is_some();
    }

    /// Web Setup changed the addresses or headers: read them back, keep everything else.
    pub(crate) fn immich_reload_net(&mut self) {
        let creds = immich::load_credentials(&self.root);
        self.immich.client = creds
            .as_ref()
            .and_then(|c| Client::from_credentials(c).ok());
        self.immich.creds = creds;
        self.ui.immich.signed_in = self.immich.client.is_some();
    }

    pub(crate) fn immich_import(&mut self, root: &Path) {
        match immich::import_if_present(root, &self.root) {
            Ok(Some(creds)) => {
                self.immich_stop_slideshow();
                // Disconnect the old account's reply channel before displaying the new library.
                self.immich = Immich::load(&self.root);
                self.ui.clear_search_history();
                self.invalidate_artwork();
                self.ui.immich = Default::default();
                self.immich.client = Client::from_credentials(&creds).ok();
                self.immich.creds = Some(creds);
                self.ui.immich.signed_in = self.immich.client.is_some();
                self.ui.flash("Signed in to Immich");
                self.dirty.mark_both();
            }
            Ok(None) => {}
            Err(e) => {
                self.ui
                    .flash(format!("Immich sign-in failed: {}", redact(&e.to_string())));
                self.dirty.mark_render();
            }
        }
    }

    pub(crate) fn immich_request(&mut self, req: ImmichRequest) -> Result<(), String> {
        match req {
            ImmichRequest::Forget => {
                self.immich_stop_slideshow();
                immich::delete_credentials(&self.root);
                self.immich = Immich::load(&self.root);
                self.immich.creds = None;
                self.immich.client = None;
                self.ui.clear_search_history();
                self.invalidate_artwork();
                self.ui.immich = Default::default();
                self.dirty.mark_both();
            }
            ImmichRequest::Favorite { asset_id, value } => {
                let client = self
                    .immich
                    .client
                    .clone()
                    .ok_or("Sign in to Immich first")?;
                self.immich
                    .jobs
                    .send(Job::Favorite {
                        client,
                        asset_id,
                        value,
                    })
                    .map_err(|_| "Immich unavailable")?;
            }
            ImmichRequest::Browse(read) => {
                let Some(client) = self.immich.client.clone() else {
                    self.ui.flash("Sign in to Immich first");
                    return Ok(());
                };
                let _ = self.immich.jobs.send(Job::Browse { client, read });
            }
            ImmichRequest::CastPhoto {
                asset_id,
                target_id,
            } => {
                self.ui.immich.slideshow = reborn_ui::immich::SlideshowState {
                    active: true,
                    target_id: target_id.clone(),
                    assets: vec![ImmichAsset {
                        id: asset_id,
                        ..Default::default()
                    }],
                    ..Default::default()
                };
                self.begin_slides(&target_id, false);
            }
            ImmichRequest::CastVideo {
                asset_id,
                title,
                target_id,
            } => {
                if self.begin_immich_output(&target_id, true) {
                    if let Err(why) = self.cast_immich_video(&asset_id, &title, &target_id) {
                        self.immich_failed(why);
                    }
                }
            }
            ImmichRequest::PlayLocalVideo { asset_id, title } => {
                self.immich_stop_slideshow();
                self.pause_audio_if_playing();
                let Some(client) = self.immich.client.clone() else {
                    self.ui.flash("Sign in to Immich first");
                    return Ok(());
                };
                let dest = self
                    .root
                    .join("cache/immich")
                    .join(format!("{asset_id}.mp4"));
                let ticket = (
                    self.watch.select(),
                    self.immich.slide_gen,
                    self.model.generation,
                    self.model.screen,
                );
                let _ = self.immich.jobs.send(Job::FetchVideo {
                    ticket,
                    client,
                    asset_id,
                    title,
                    dest,
                });
            }
            ImmichRequest::StartSlideshow {
                target_id,
                auto_advance,
                ..
            } => {
                self.begin_slides(&target_id, auto_advance);
            }
            ImmichRequest::SlideshowNext => {
                let len = self.ui.immich.slideshow.assets.len();
                if len > 0 {
                    self.ui.immich.slideshow.index = (self.ui.immich.slideshow.index + 1) % len;
                    self.cast_current_slide();
                    self.dirty.mark_both();
                }
            }
            ImmichRequest::SlideshowPrev => {
                let len = self.ui.immich.slideshow.assets.len();
                if len > 0 {
                    self.ui.immich.slideshow.index =
                        (self.ui.immich.slideshow.index + len - 1) % len;
                    self.cast_current_slide();
                    self.dirty.mark_both();
                }
            }
            ImmichRequest::SlideshowTogglePause => {
                if !self.ui.immich.slideshow.paused
                    && crate::playback_watch::slides_own_playback(&self.ui)
                {
                    self.watch.select();
                }
                self.immich.clock.restart();
                self.dirty.mark_both();
            }
            ImmichRequest::SlideshowStop => {
                self.immich_stop_slideshow();
            }
        }
        Ok(())
    }

    fn pause_audio_if_playing(&mut self) {
        if matches!(
            self.model.playback,
            reborn_core::PlaybackState::Playing | reborn_core::PlaybackState::Buffering
        ) {
            self.pause();
        }
    }

    pub(crate) fn immich_stop_slideshow(&mut self) {
        self.immich_detach(true);
    }

    pub(crate) fn immich_detach(&mut self, stop: bool) {
        self.ui.end_immich_viewer(&mut self.model);
        self.reset_immich_output(stop);
    }

    fn reset_immich_output(&mut self, stop: bool) {
        self.clear_local_photo();
        self.immich.slide_gen = self.immich.slide_gen.wrapping_add(1);
        let _ = self.immich.photos.send(None);
        self.immich.clock = Clock::Loading;
        self.ui.immich.loading_photo = false;
        self.immich.photo_host = None;
        self.immich.attempt = Default::default();
        self.ui.immich.video_target = None;
        let Some(id) = self.immich.output.take() else {
            return;
        };
        self.ui.video_output = None;
        if self.video_cast_is_active(&id) {
            self.video_cast_stop(&id, stop);
        }
    }

    fn begin_immich_output(&mut self, id: &str, video: bool) -> bool {
        let Some(receiver) = self.cast.receiver_for(id).cloned() else {
            self.immich_failed("Receiver not found. Scan again.");
            return false;
        };
        if (video && !receiver.can_show_video()) || (!video && !receiver.can_show_photo()) {
            self.immich_failed(if video {
                "Receiver doesn't support video"
            } else {
                "Receiver doesn't support photos"
            });
            return false;
        }
        let changed = self.immich.output.as_deref() != Some(id);
        self.reset_immich_output(changed);
        self.pause_audio_if_playing();
        self.stop_other_casts_for(crate::video_cast::CastOwner::Immich, Some(id));
        self.select_video_output(&receiver);
        self.immich.output = Some(id.to_owned());
        if video {
            self.ui.immich.slideshow.active = false;
            self.ui.immich.video_target = Some(receiver.name.clone());
        } else {
            self.ui.immich.slideshow.target_name = receiver.name.clone();
        }
        true
    }

    fn begin_slides(&mut self, id: &str, auto: bool) {
        let auto = auto && self.ui.immich.slideshow.assets.len() > 1;
        self.ui.immich.slideshow.auto_advance = auto;
        if id.is_empty() {
            self.reset_immich_output(true);
            if auto {
                self.watch.select();
                self.pause_audio_if_playing();
            }
        } else if !self.begin_immich_output(id, false) {
            return;
        }
        self.cast_current_slide();
    }

    fn immich_failed(&mut self, why: impl Into<String>) {
        self.immich_stop_slideshow();
        self.ui.flash(why.into());
        self.dirty.mark_both();
    }

    pub(crate) fn clear_local_photo(&mut self) {
        if self.immich.full_photo_id.take().is_some() {
            self.ui.video = Default::default();
            if let Some(renderer) = self.graphics.as_mut() {
                renderer.forget_video();
            }
        }
    }

    fn cast_current_slide(&mut self) {
        self.immich.slide_gen = self.immich.slide_gen.wrapping_add(1);
        let target = &self.ui.immich.slideshow.target_id;
        let (direct, jpeg) = if target.starts_with("cc:") {
            self.cast.routes.cc_photos(
                target,
                self.model.settings.immich_cast_mode == ImmichCastMode::Direct,
            )
        } else {
            (false, false)
        };
        self.immich.attempt = photos::CastAttempt {
            direct,
            jpeg,
            ..Default::default()
        };
        self.fetch_slide();
    }

    pub(crate) fn retry_cast_slide(&mut self, epoch: u64, message: &str) -> bool {
        let ss = &self.ui.immich.slideshow;
        if !ss.active
            || !ss.target_id.starts_with("cc:")
            || self.immich.output.as_ref() != Some(&ss.target_id)
        {
            return false;
        }
        // A delayed error during a swipe belongs to the outgoing picture.
        if self.immich.attempt.epoch != Some(epoch) {
            return true;
        }
        if !self.immich.attempt.retry(epoch, message) {
            return false;
        }
        self.ui.flash("Retrying photo via Y2");
        self.fetch_slide();
        true
    }

    fn fetch_slide(&mut self) {
        self.immich.clock = Clock::Loading;
        self.ui.immich.loading_photo = true;
        let ss = &self.ui.immich.slideshow;
        if !ss.active {
            return;
        }
        let Some(asset) = ss.assets.get(ss.index) else {
            self.immich_failed("No photos");
            return;
        };
        let Some(client) = self.immich.client.clone() else {
            self.immich_failed("Sign in to Immich first");
            return;
        };
        if ss.target_id.is_empty() {
            if self.immich.full_photo_id.as_deref() == Some(&asset.id) && self.ui.video.width > 0 {
                self.immich.clock = Clock::Visible(Instant::now());
                self.ui.immich.loading_photo = false;
                return;
            }
            // Keep the last local slide visible until the new texture is ready.
            if self.immich.full_photo_id.is_none() {
                self.ui.video = Default::default();
            }
        }
        let next = (ss.auto_advance && ss.assets.len() > 1)
            .then(|| ss.assets[(ss.index + 1) % ss.assets.len()].id.clone());
        let fetch = photos::Fetch {
            cache: self.root.join("cache"),
            client,
            asset: asset.id.clone(),
            target: ss.target_id.clone(),
            generation: self.immich.slide_gen,
            direct: self.immich.attempt.direct,
            jpeg: self.immich.attempt.jpeg,
            preload: ss
                .target_id
                .strip_prefix("ap:")
                .and_then(|id| self.cast.found_airplay(id))
                .is_some_and(|d| d.video_hints().features & 0x2002 == 0x2002),
            next,
        };
        if self.immich.photos.send(Some(fetch)).is_err() {
            self.immich_failed("Photo worker unavailable");
        }
    }

    pub(crate) fn immich_photo_sent(&mut self, epoch: u64) {
        self.immich.clock = Clock::Sent(epoch, Instant::now());
    }

    pub(crate) fn immich_photo_shown(&mut self, epoch: u64) {
        if self.immich.attempt.epoch == Some(epoch)
            && self.immich.attempt.jpeg
            && self.immich.attempt.failure.is_some()
        {
            self.cast
                .routes
                .learn_jpeg(&self.ui.immich.slideshow.target_id, &self.root);
        }
        self.immich.clock.shown(epoch);
        if self.ui.immich.loading_photo && matches!(self.immich.clock, Clock::Visible(_)) {
            self.watch.video.pulse(Instant::now());
            self.ui.immich.loading_photo = false;
            self.dirty.mark_render();
        }
    }

    fn relay(&mut self) -> Result<&PhotoHost, String> {
        if self.immich.photo_host.is_none() {
            self.immich.photo_host = Some(PhotoHost::start()?);
        }
        self.immich
            .photo_host
            .as_ref()
            .ok_or_else(|| "Photo relay unavailable".into())
    }

    fn show_immich_photo(&mut self, id: &str, picture: Picture) -> Result<(), String> {
        if let Picture::Local(w, h, rgba) = picture {
            let renderer = self.graphics.as_mut().ok_or("Display unavailable")?;
            renderer
                .video(&rgba, w, h)
                .map_err(|_| "Cannot display photo")?;
            self.ui.video = reborn_ui::views_videos::VideoPicture {
                width: w,
                height: h,
                subtitle: String::new(),
            };
            let ss = &self.ui.immich.slideshow;
            self.immich.full_photo_id = ss.assets.get(ss.index).map(|a| a.id.clone());
            self.watch.video.pulse(Instant::now());
            self.immich.clock = Clock::Visible(Instant::now());
            self.ui.immich.loading_photo = false;
            return Ok(());
        }
        let receiver = self
            .cast
            .receiver_for(id)
            .ok_or("Receiver unavailable")?
            .address;
        let previous = self.video_cast.epoch;
        match picture {
            Picture::Bytes(bytes, _) if id.starts_with("ap:") => {
                self.video_cast_photo_airplay(id, bytes)
            }
            other => {
                let direct = matches!(other, Picture::Direct(..));
                self.immich.attempt.direct = direct;
                if direct {
                    self.immich.photo_host = None;
                }
                let (url, mime) = match other {
                    Picture::Local(..) => return Err("Expected a cast photo".into()),
                    Picture::Direct(url, mime) => (url, mime),
                    Picture::Bytes(bytes, mime) => (
                        self.relay()?
                            .publish(receiver, bytes, mime)
                            .ok_or("No Wi-Fi address for photo")?,
                        mime,
                    ),
                };
                let ss = &self.ui.immich.slideshow;
                let title = ss
                    .assets
                    .get(ss.index)
                    .map_or_else(|| "Immich Photo".into(), |a| a.title.clone());
                self.video_cast_chromecast(
                    id,
                    immich_load(url, mime, title, crate::video_cast::VideoSource::Photo),
                );
                let attempt = &mut self.immich.attempt;
                attempt.epoch = Some(self.video_cast.epoch);
                let format = mime.strip_prefix("image/").unwrap_or(mime);
                let route = if direct {
                    "Direct"
                } else if attempt.jpeg {
                    "720p relay"
                } else {
                    "Relay"
                };
                let mut detail = format!("{route} • {format}");
                if let Some(reason) = &attempt.failure {
                    detail.push_str(&format!(" • {reason}"));
                }
                self.video_cast.diagnostic =
                    Some((id.trim_start_matches("cc:").to_owned(), detail));
            }
        }
        if self.video_cast.epoch == previous || !self.video_cast_is_active(id) {
            return Err("Could not send photo".into());
        }
        self.immich_photo_sent(self.video_cast.epoch);
        Ok(())
    }

    fn cast_immich_video(&mut self, asset: &str, title: &str, id: &str) -> Result<(), String> {
        let client = self
            .immich
            .client
            .clone()
            .ok_or("Sign in to Immich first")?;
        let receiver = self
            .cast
            .receiver_for(id)
            .ok_or("Receiver unavailable")?
            .address;
        let url = if self.model.settings.immich_cast_mode == ImmichCastMode::Direct {
            self.immich.photo_host = None;
            client.cast_video_url(asset)
        } else {
            self.relay()?
                .publish_video(receiver, client.relay_video_source(asset))
                .ok_or("No Wi-Fi address for video")?
        };
        let load = immich_load(
            url,
            "video/mp4",
            title.to_owned(),
            crate::video_cast::VideoSource::ImmichVideo,
        );
        if id.starts_with("ap:") {
            self.video_cast_airplay(id, load);
        } else {
            self.video_cast_chromecast(id, load);
        }
        if !self.video_cast_is_active(id) {
            return Err("Could not send video".into());
        }
        Ok(())
    }

    pub(crate) fn immich_tick(&mut self) {
        while let Ok(reply) = self.immich.replies.try_recv() {
            match reply {
                Reply::Favorite(id, value, result) => match result {
                    Ok(()) => {
                        self.ui.immich.favorite_updated(&id, value);
                        self.ui.flash(if value {
                            "Added to Favorites"
                        } else {
                            "Removed from Favorites"
                        });
                    }
                    Err(why) => self.ui.flash(format!("Favorite failed · {why}")),
                },
                Reply::Albums(res) => self.ui.immich.apply_albums(res),
                Reply::Assets(key, res) => {
                    if let Some((list, page_str)) = key.split_once(':') {
                        if matches!(list, "recent" | "favorites" | "videos") {
                            if let Ok(page) = page_str.parse::<u32>() {
                                self.ui.immich.apply_list_page(list, page, res);
                                continue;
                            }
                        }
                    }
                    let for_ss = self
                        .immich
                        .screensaver_pending_album
                        .as_deref()
                        .is_some_and(|id| key.strip_prefix("album:") == Some(id));
                    if for_ss {
                        self.immich.screensaver_pending_album = None;
                        if let Ok(list) = &res {
                            self.start_charging_screensaver(list);
                        }
                    }
                    self.ui.immich.apply_assets(&key, res);
                }
                Reply::ThumbReady { thumb, ok } => {
                    self.immich.thumbs_fetching.remove(&thumb);
                    if !ok {
                        self.ui.mark_cover_missing(thumb);
                        self.immich.retry_thumb.defer(thumb);
                    }
                    self.dirty.mark_render();
                    continue;
                }
                Reply::VideoReady {
                    ticket: (selection, seq, generation, screen),
                    asset_id,
                    title,
                    path,
                } => {
                    if selection != self.watch.selection
                        || seq != self.immich.slide_gen
                        || generation != self.model.generation
                        || screen != self.model.screen
                        || self.video_owned()
                    {
                        continue;
                    }
                    match path {
                        Ok(dest) => {
                            let size = std::fs::metadata(&dest).map_or(1, |m| m.len().max(1));
                            let mut hash = 0xcbf2_9ce4_8422_2325u64;
                            for b in asset_id.bytes() {
                                hash ^= u64::from(b);
                                hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
                            }
                            let track = reborn_core::Track {
                                id: -(((hash >> 1) | 2) as i64),
                                source_id: "immich".into(),
                                path: dest,
                                filename: format!("{asset_id}.mp4"),
                                size,
                                title,
                                codec: "h264/aac".into(),
                                online: true,
                                ..Default::default()
                            };
                            self.save_book();
                            if let Err(why) = self.model.replace_queue(vec![track], 0) {
                                self.ui.flash(why);
                            } else {
                                self.model.set_source("Immich", None);
                                self.model.queue_origin = None;
                                if let Err(why) = self.load() {
                                    self.ui.flash(why);
                                } else {
                                    reborn_ui::Ui::go(&mut self.model, Screen::NowPlaying, "");
                                }
                            }
                        }
                        Err(why) => self.ui.flash(why),
                    }
                }
                Reply::Preload(id, generation, jpeg) => {
                    let ss = &self.ui.immich.slideshow;
                    if generation == self.immich.slide_gen
                        && ss.active
                        && ss.auto_advance
                        && ss.target_id == id
                    {
                        self.preload_airplay_photo(&id, jpeg);
                    }
                    continue;
                }
                Reply::PhotoReady {
                    target_id,
                    asset_id,
                    generation,
                    picture,
                } => {
                    let ss = &self.ui.immich.slideshow;
                    if !ss.active
                        || generation != self.immich.slide_gen
                        || ss.target_id != target_id
                        || !ss.assets.get(ss.index).is_some_and(|a| a.id == asset_id)
                    {
                        continue;
                    }
                    if let Err(why) =
                        picture.and_then(|data| self.show_immich_photo(&target_id, data))
                    {
                        self.immich_failed(why);
                    }
                }
            }
            self.dirty.mark_both();
        }
        if self.model.screen == Screen::ImmichTargets {
            let mut targets = self.chromecast_cast_targets();
            targets.extend(self.airplay_screens(true));
            self.ui.immich.apply_targets(Ok(targets));
        }
        if self.immich.clock.expired() && !self.airplay_pin.video_pending() {
            self.immich_failed("Receiver didn't confirm the photo");
        }
        if self.ui.immich.slideshow.active
            && self.ui.immich.slideshow.auto_advance
            && !self.ui.immich.slideshow.paused
        {
            let interval = Duration::from_secs(self.ui.immich.slideshow.interval_secs.max(2));
            if self.immich.clock.due(interval) {
                let len = self.ui.immich.slideshow.assets.len();
                if len > 1 {
                    self.ui.immich.slideshow.index = (self.ui.immich.slideshow.index + 1) % len;
                    self.cast_current_slide();
                    self.dirty.mark_both();
                }
            }
        }
        // Charging screensaver: when plugged in and enabled with an album, load and play it.
        let charging = matches!(
            self.model.platform.battery.charging,
            ChargingState::Charging | ChargingState::Full
        );
        if self.model.settings.immich_charging_screensaver
            && charging
            && !self.immich.charging_active
        {
            if let Some(album) = self.model.settings.immich_screensaver_album.clone() {
                self.immich.charging_active = true;
                self.immich.screensaver_pending_album = Some(album.id.clone());
                if let Some(client) = self.immich.client.clone() {
                    let _ = self.immich.jobs.send(Job::Browse {
                        client,
                        read: ImmichRead::Album(album.id),
                    });
                }
            }
        } else if !charging {
            self.immich.charging_active = false;
            self.immich.screensaver_pending_album = None;
        }
        if let Some(read) = self.ui.immich.next_page(&self.model) {
            if let Some(client) = self.immich.client.clone() {
                let _ = self.immich.jobs.send(Job::Browse { client, read });
            }
        }
    }

    fn start_charging_screensaver(&mut self, list: &[ImmichAsset]) {
        if !self.model.settings.immich_charging_screensaver
            || self.ui.immich.slideshow.active
            || self.immich.casting()
        {
            return;
        }
        let (target_name, target_id) = match &self.ui.immich.target {
            Some(t) => (t.name.clone(), t.id.clone()),
            None => ("This Y2".to_owned(), String::new()),
        };
        let mut photos: Vec<ImmichAsset> = list.iter().filter(|a| !a.is_video).cloned().collect();
        if photos.is_empty() {
            return;
        }
        if self.model.settings.immich_screensaver_order == ImmichScreensaverOrder::Random {
            shuffle_assets(&mut photos);
        }
        let interval_secs = if self.ui.immich.slideshow.interval_secs == 0 {
            10
        } else {
            self.ui.immich.slideshow.interval_secs
        };
        let local = target_id.is_empty();
        self.ui.immich_began();
        let seq = self.ui.immich.slideshow.seq;
        self.ui.immich.slideshow = reborn_ui::immich::SlideshowState {
            active: true,
            paused: false,
            assets: photos,
            index: 0,
            target_name,
            target_id,
            interval_secs,
            auto_advance: true,
            seq,
        };
        let target_id = self.ui.immich.slideshow.target_id.clone();
        if local {
            reborn_ui::Ui::go(&mut self.model, Screen::ImmichViewer, "");
        }
        self.begin_slides(&target_id, true);
    }
}

fn immich_load(
    url: String,
    mime: &str,
    title: String,
    source: crate::video_cast::VideoSource,
) -> crate::video_cast::VideoLoad {
    crate::video_cast::VideoLoad {
        url,
        content_type: mime.into(),
        title,
        subtitle: "Immich".into(),
        thumb: String::new(),
        start_ms: 0,
        duration_ms: 0,
        source,
    }
}

fn prune_full_photo_cache(dir: &Path, max_bytes: u64) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(PathBuf, u64, std::time::SystemTime)> = entries
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name();
            let name = name.to_str()?;
            if !name.starts_with("full_") || name.ends_with(".tmp") {
                return None;
            }
            let meta = e.metadata().ok()?;
            if !meta.is_file() {
                return None;
            }
            let mtime = meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            Some((e.path(), meta.len(), mtime))
        })
        .collect();
    let mut total: u64 = files.iter().map(|(_, len, _)| *len).sum();
    if total <= max_bytes {
        return;
    }
    files.sort_by_key(|(_, _, mtime)| *mtime);
    for (path, len, _) in files {
        if total <= max_bytes {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
        }
    }
}
