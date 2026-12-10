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

enum Job {
    Browse {
        client: Client,
        read: ImmichRead,
    },
    FetchPhoto {
        client: Client,
        asset_id: String,
        target_id: String,
        /// Slideshow generation the fetch belongs to; `None` for a one-off photo.
        generation: Option<u64>,
    },
    FetchThumb {
        client: Client,
        thumb: u64,
        asset_id: String,
        dest: PathBuf,
    },
    FetchLocalPhoto {
        client: Client,
        asset_id: String,
        dest: PathBuf,
    },
    FetchVideo {
        client: Client,
        asset_id: String,
        title: String,
        dest: PathBuf,
    },
}

enum Reply {
    Albums(Result<Vec<ImmichAlbum>, String>),
    Assets(String, Result<Vec<ImmichAsset>, String>),
    PhotoReady {
        target_id: String,
        asset_id: String,
        generation: Option<u64>,
        jpeg: Result<Vec<u8>, String>,
    },
    ThumbReady {
        thumb: u64,
        ok: bool,
    },
    LocalPhotoReady {
        asset_id: String,
        decoded: Result<(u32, u32, Vec<u8>), String>,
    },
    VideoReady {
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
    last_slide: Instant,
    charging_active: bool,
    screensaver_pending_album: Option<String>,
    thumbs_fetching: HashSet<u64>,
    full_photo_id: Option<String>,
    full_photo_fetching: Option<String>,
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
        let _ = std::thread::Builder::new()
            .name("immich".into())
            .spawn(move || worker_loop(jobs_rx, replies_tx));
        Self {
            creds,
            client,
            jobs: jobs_tx,
            replies,
            last_slide: Instant::now(),
            charging_active: false,
            screensaver_pending_album: None,
            thumbs_fetching: HashSet::new(),
            full_photo_id: None,
            full_photo_fetching: None,
            photo_host: None,
            slide_gen: 0,
        }
    }
}

fn worker_loop(jobs: Receiver<Job>, replies: Sender<Reply>) {
    while let Ok(job) = jobs.recv() {
        let reply = match job {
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
            Job::FetchPhoto {
                client,
                asset_id,
                target_id,
                generation,
            } => Reply::PhotoReady {
                jpeg: client
                    .fetch_preview(&asset_id)
                    .map_err(|e| redact(&e.to_string())),
                target_id,
                asset_id,
                generation,
            },
            Job::FetchThumb {
                client,
                thumb,
                asset_id,
                dest,
            } => {
                let ok = client.fetch_thumb(&asset_id).is_ok_and(|bytes| {
                    let dest = if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
                        dest.with_extension("webp")
                    } else {
                        dest
                    };
                    if let Some(parent) = dest.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    let tmp = dest.with_extension("tmp");
                    std::fs::write(&tmp, &bytes).is_ok() && std::fs::rename(&tmp, &dest).is_ok()
                });
                Reply::ThumbReady { thumb, ok }
            }
            Job::FetchLocalPhoto {
                client,
                asset_id,
                dest,
            } => {
                let webp = dest.with_extension("webp");
                let path = if webp.is_file() {
                    Ok(webp)
                } else if dest.is_file() {
                    Ok(dest)
                } else {
                    client
                        .fetch_preview(&asset_id)
                        .map_err(|e| redact(&e.to_string()))
                        .and_then(|bytes| {
                            let actual = if bytes.starts_with(b"RIFF")
                                && bytes.get(8..12) == Some(b"WEBP")
                            {
                                webp
                            } else {
                                dest
                            };
                            if let Some(parent) = actual.parent() {
                                let _ = std::fs::create_dir_all(parent);
                            }
                            let tmp = actual.with_extension("tmp");
                            std::fs::write(&tmp, &bytes)
                                .and_then(|()| std::fs::rename(&tmp, &actual))
                                .map(|()| {
                                    if let Some(dir) = actual.parent() {
                                        prune_full_photo_cache(dir, 32 * 1024 * 1024);
                                    }
                                    actual
                                })
                                .map_err(|e| e.to_string())
                        })
                };
                let decoded = path.and_then(|p| reborn_media::decode_photo(&p, 480, 360));
                Reply::LocalPhotoReady { asset_id, decoded }
            }
            Job::FetchVideo {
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
    use std::io::Read as _;
    let mut seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0x9E37_79B9_7F4A_7C15, |d| d.as_nanos() as u64);
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        let mut buf = [0u8; 8];
        if f.read_exact(&mut buf).is_ok() {
            seed = u64::from_le_bytes(buf);
        }
    }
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
            || self.thumbs_fetching.len() >= MAX_THUMBS_IN_FLIGHT
        {
            return None;
        }
        let client = self.client.clone()?;
        self.thumbs_fetching.insert(thumb);
        let _ = self.jobs.send(Job::FetchThumb {
            client,
            thumb,
            asset_id: asset_id.to_owned(),
            dest,
        });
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
                immich::delete_credentials(&self.root);
                self.immich.creds = None;
                self.immich.client = None;
                self.ui.immich.signed_in = false;
                self.dirty.mark_both();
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
                if !target_id.is_empty() {
                    self.pause_audio_if_playing();
                    self.stop_other_casts_for(
                        crate::video_cast::CastOwner::Immich,
                        Some(&target_id),
                    );
                }
                self.cast_immich_asset(&asset_id, &target_id, None);
            }
            ImmichRequest::CastVideo {
                asset_id,
                title,
                target_id,
            } => {
                self.pause_audio_if_playing();
                if !target_id.is_empty() {
                    self.stop_other_casts_for(
                        crate::video_cast::CastOwner::Immich,
                        Some(&target_id),
                    );
                }
                self.cast_immich_video(&asset_id, &title, &target_id);
            }
            ImmichRequest::PlayLocalVideo { asset_id, title } => {
                self.pause_audio_if_playing();
                let Some(client) = self.immich.client.clone() else {
                    self.ui.flash("Sign in to Immich first");
                    return Ok(());
                };
                let dest = self
                    .root
                    .join("cache/immich")
                    .join(format!("{asset_id}.mp4"));
                let _ = self.immich.jobs.send(Job::FetchVideo {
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
                if auto_advance || !target_id.is_empty() {
                    self.pause_audio_if_playing();
                }
                if !target_id.is_empty() {
                    self.stop_other_casts_for(
                        crate::video_cast::CastOwner::Immich,
                        Some(&target_id),
                    );
                }
                self.immich.last_slide = Instant::now();
                self.cast_current_slide();
            }
            ImmichRequest::SlideshowNext => {
                let len = self.ui.immich.slideshow.assets.len();
                if len > 0 {
                    self.ui.immich.slideshow.index = (self.ui.immich.slideshow.index + 1) % len;
                    self.immich.last_slide = Instant::now();
                    self.cast_current_slide();
                    self.dirty.mark_both();
                }
            }
            ImmichRequest::SlideshowPrev => {
                let len = self.ui.immich.slideshow.assets.len();
                if len > 0 {
                    self.ui.immich.slideshow.index =
                        (self.ui.immich.slideshow.index + len - 1) % len;
                    self.immich.last_slide = Instant::now();
                    self.cast_current_slide();
                    self.dirty.mark_both();
                }
            }
            ImmichRequest::SlideshowTogglePause => {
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
        self.ui.immich.slideshow.active = false;
        self.immich.slide_gen += 1;
        self.immich.photo_host = None;
        self.immich.full_photo_id = None;
        self.immich.full_photo_fetching = None;
        if !self
            .model
            .current()
            .is_some_and(reborn_core::Track::is_video)
        {
            self.ui.video = Default::default();
        }
        let target_id = self.ui.immich.slideshow.target_id.clone();
        if !target_id.is_empty() && self.video_cast_is_active(&target_id) {
            self.video_cast_command(&target_id, &reborn_core::video_cast::TransportCommand::Stop);
        }
    }

    fn load_local_full_photo(&mut self, asset_id: &str) {
        if self.immich.full_photo_id.as_deref() == Some(asset_id) && self.ui.video.width > 0 {
            return;
        }
        self.immich.full_photo_id = None;
        if !self
            .model
            .current()
            .is_some_and(reborn_core::Track::is_video)
        {
            self.ui.video = Default::default();
        }
        if self.immich.full_photo_fetching.as_deref() == Some(asset_id) {
            return;
        }
        let Some(client) = self.immich.client.clone() else {
            return;
        };
        self.immich.full_photo_fetching = Some(asset_id.to_owned());
        let dest = self
            .root
            .join("cache/immich")
            .join(format!("full_{asset_id}.jpg"));
        let _ = self.immich.jobs.send(Job::FetchLocalPhoto {
            client,
            asset_id: asset_id.to_owned(),
            dest,
        });
    }

    fn cast_current_slide(&mut self) {
        self.immich.slide_gen += 1;
        let generation = self.immich.slide_gen;
        let ss = &self.ui.immich.slideshow;
        if let Some(asset) = ss.assets.get(ss.index).cloned() {
            let target_id = ss.target_id.clone();
            if target_id.is_empty() {
                self.load_local_full_photo(&asset.id);
            } else {
                self.cast_immich_asset(&asset.id, &target_id, Some(generation));
            }
        }
    }

    /// Whether a fetched photo is still the slide the slideshow wants on screen.
    fn slide_wanted(&self, target_id: &str, asset_id: &str, generation: Option<u64>) -> bool {
        let Some(generation) = generation else {
            return true;
        };
        let ss = &self.ui.immich.slideshow;
        ss.active
            && generation == self.immich.slide_gen
            && ss.target_id == target_id
            && ss.assets.get(ss.index).is_some_and(|a| a.id == asset_id)
    }

    fn cast_immich_asset(&mut self, asset_id: &str, target_id: &str, generation: Option<u64>) {
        if target_id.is_empty() {
            return;
        }
        let Some(client) = self.immich.client.clone() else {
            return;
        };
        if target_id.starts_with("cc:")
            && self.model.settings.immich_cast_mode == ImmichCastMode::Direct
        {
            let url = client.cast_url(asset_id);
            let title = self
                .ui
                .immich
                .slideshow
                .assets
                .get(self.ui.immich.slideshow.index)
                .map_or_else(|| "Immich Photo".into(), |a| a.title.clone());
            self.video_cast_chromecast(
                target_id,
                crate::video_cast::VideoLoad {
                    url,
                    content_type: "image/jpeg".into(),
                    title,
                    subtitle: "Immich".into(),
                    thumb: String::new(),
                    start_ms: 0,
                    duration_ms: 0,
                    source: crate::video_cast::VideoSource::Photo,
                },
            );
            return;
        }
        if target_id.starts_with("cc:") || target_id.starts_with("ap:") {
            let _ = self.immich.jobs.send(Job::FetchPhoto {
                client,
                asset_id: asset_id.to_owned(),
                target_id: target_id.to_owned(),
                generation,
            });
        }
    }

    fn cast_immich_video(&mut self, asset_id: &str, title: &str, target_id: &str) {
        let Some(client) = self.immich.client.clone() else {
            return;
        };
        if !target_id.starts_with("cc:") {
            self.ui.flash("Video casting requires a Chromecast");
            return;
        }
        self.immich.slide_gen += 1;
        let url = if self.model.settings.immich_cast_mode == ImmichCastMode::Direct {
            client.cast_video_url(asset_id)
        } else {
            if self.immich.photo_host.is_none() {
                match PhotoHost::start() {
                    Ok(host) => self.immich.photo_host = Some(host),
                    Err(why) => {
                        self.ui.flash(why);
                        return;
                    }
                }
            }
            let Some(url) = self
                .immich
                .photo_host
                .as_ref()
                .and_then(|host| host.publish_video(client.relay_video_source(asset_id)))
            else {
                self.ui.flash("No Wi-Fi IP for Chromecast video");
                return;
            };
            url
        };
        self.video_cast_chromecast(
            target_id,
            crate::video_cast::VideoLoad {
                url,
                content_type: "video/mp4".into(),
                title: title.to_owned(),
                subtitle: "Immich".into(),
                thumb: String::new(),
                start_ms: 0,
                duration_ms: 0,
                source: crate::video_cast::VideoSource::ImmichVideo,
            },
        );
    }

    pub(crate) fn immich_tick(&mut self) {
        while let Ok(reply) = self.immich.replies.try_recv() {
            match reply {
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
                    if ok {
                        self.dirty.mark_render();
                    }
                    continue;
                }
                Reply::LocalPhotoReady { asset_id, decoded } => {
                    if self.immich.full_photo_fetching.as_deref() == Some(asset_id.as_str()) {
                        self.immich.full_photo_fetching = None;
                    }
                    let ss = &self.ui.immich.slideshow;
                    let wanted = ss.active
                        && ss.target_id.is_empty()
                        && ss.assets.get(ss.index).is_some_and(|a| a.id == asset_id);
                    if wanted {
                        if let Ok((w, h, rgba)) = decoded {
                            if let Some(renderer) = self.graphics.as_mut() {
                                if renderer.video(&rgba, w, h).is_ok() {
                                    self.ui.video = reborn_ui::views_videos::VideoPicture {
                                        width: w,
                                        height: h,
                                        subtitle: String::new(),
                                    };
                                    self.immich.full_photo_id = Some(asset_id);
                                    self.dirty.mark_render();
                                }
                            }
                        }
                    }
                    continue;
                }
                Reply::VideoReady {
                    asset_id,
                    title,
                    path,
                } => match path {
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
                },
                Reply::PhotoReady {
                    target_id,
                    asset_id,
                    generation,
                    jpeg,
                } => match jpeg {
                    _ if !self.slide_wanted(&target_id, &asset_id, generation) => {}
                    Ok(bytes) if target_id.starts_with("ap:") => {
                        self.video_cast_photo_airplay(&target_id, bytes)
                    }
                    Ok(bytes) if target_id.starts_with("cc:") => {
                        if self.immich.photo_host.is_none() {
                            match PhotoHost::start() {
                                Ok(host) => self.immich.photo_host = Some(host),
                                Err(why) => {
                                    self.ui.flash(why);
                                    continue;
                                }
                            }
                        }
                        let Some(url) = self
                            .immich
                            .photo_host
                            .as_ref()
                            .and_then(|host| host.publish(bytes))
                        else {
                            self.ui.flash("No Wi-Fi IP for Chromecast photo");
                            continue;
                        };
                        let title = self
                            .ui
                            .immich
                            .slideshow
                            .assets
                            .get(self.ui.immich.slideshow.index)
                            .map_or_else(|| "Immich Photo".into(), |a| a.title.clone());
                        self.video_cast_chromecast(
                            &target_id,
                            crate::video_cast::VideoLoad {
                                url,
                                content_type: "image/jpeg".into(),
                                title,
                                subtitle: "Immich".into(),
                                thumb: String::new(),
                                start_ms: 0,
                                duration_ms: 0,
                                source: crate::video_cast::VideoSource::Photo,
                            },
                        );
                    }
                    Ok(_) => {}
                    Err(why) => self.ui.flash(why),
                },
            }
            self.dirty.mark_both();
        }
        if self.model.screen == Screen::ImmichTargets {
            let mut targets = self.chromecast_cast_targets();
            targets.extend(self.airplay_cast_targets());
            self.ui.immich.apply_targets(Ok(targets));
        }
        if self.ui.immich.slideshow.active
            && self.ui.immich.slideshow.auto_advance
            && !self.ui.immich.slideshow.paused
        {
            let interval = Duration::from_secs(self.ui.immich.slideshow.interval_secs.max(2));
            if self.immich.last_slide.elapsed() >= interval {
                let len = self.ui.immich.slideshow.assets.len();
                if len > 1 {
                    self.ui.immich.slideshow.index = (self.ui.immich.slideshow.index + 1) % len;
                    self.immich.last_slide = Instant::now();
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
        if !self.model.settings.immich_charging_screensaver || self.ui.immich.slideshow.active {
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
        self.pause_audio_if_playing();
        if !local {
            self.stop_other_casts_for(crate::video_cast::CastOwner::Immich, Some(&target_id));
        }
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
        self.immich.last_slide = Instant::now();
        if local {
            reborn_ui::Ui::go(&mut self.model, Screen::ImmichViewer, "");
        }
        self.cast_current_slide();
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
