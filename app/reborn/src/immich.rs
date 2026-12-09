//! Immich background worker, slideshow timer, charging screensaver, and photo casting.

use crate::Runtime;
use reborn_core::platform::ChargingState;
use reborn_core::video_cast::{ImmichAlbum, ImmichAsset, ImmichRead, ImmichRequest};
use reborn_core::Screen;
use reborn_platform::immich::{self, Client, Credentials};
use std::path::Path;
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
    },
}

enum Reply {
    Albums(Result<Vec<ImmichAlbum>, String>),
    Assets(String, Result<Vec<ImmichAsset>, String>),
    PhotoReady {
        target_id: String,
        jpeg: Result<Vec<u8>, String>,
    },
}

pub(crate) struct Immich {
    creds: Option<Credentials>,
    client: Option<Client>,
    jobs: Sender<Job>,
    replies: Receiver<Reply>,
    last_slide: Instant,
    charging_active: bool,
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
        }
    }
}

fn worker_loop(jobs: Receiver<Job>, replies: Sender<Reply>) {
    while let Ok(job) = jobs.recv() {
        let reply = match job {
            Job::Browse { client, read } => match read {
                ImmichRead::Albums => Reply::Albums(client.albums().map_err(|e| e.to_string())),
                ImmichRead::Recent => Reply::Assets(
                    "recent".into(),
                    client.recent_photos(50).map_err(|e| e.to_string()),
                ),
                ImmichRead::Favorites => Reply::Assets(
                    "favorites".into(),
                    client.favorites(50).map_err(|e| e.to_string()),
                ),
                ImmichRead::Album(id) => Reply::Assets(
                    format!("album:{id}"),
                    client.album_assets(&id).map_err(|e| e.to_string()),
                ),
            },
            Job::FetchPhoto {
                client,
                asset_id,
                target_id,
            } => Reply::PhotoReady {
                jpeg: client.fetch_preview(&asset_id).map_err(|e| e.to_string()),
                target_id,
            },
        };
        if replies.send(reply).is_err() {
            break;
        }
    }
}

impl Runtime {
    pub(crate) fn immich_init_ui(&mut self) {
        self.ui.immich.signed_in = self.immich.client.is_some();
    }

    pub(crate) fn immich_import(&mut self, root: &Path) {
        match immich::import_if_present(root) {
            Ok(Some(creds)) => {
                self.immich.client = Client::from_credentials(&creds).ok();
                self.immich.creds = Some(creds);
                self.ui.immich.signed_in = self.immich.client.is_some();
                self.ui.flash("Signed in to Immich");
                self.dirty.mark_both();
            }
            Ok(None) => {}
            Err(e) => {
                self.ui.flash(format!("Immich sign-in failed: {e}"));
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
                self.cast_immich_asset(&asset_id, &target_id);
            }
            ImmichRequest::StartSlideshow { .. } => {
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
                self.ui.immich.slideshow.active = false;
                self.video_cast_command(&reborn_core::video_cast::TransportCommand::Stop);
            }
        }
        Ok(())
    }

    fn cast_current_slide(&mut self) {
        let ss = &self.ui.immich.slideshow;
        if let Some(asset) = ss.assets.get(ss.index).cloned() {
            let target_id = ss.target_id.clone();
            self.cast_immich_asset(&asset.id, &target_id);
        }
    }

    fn cast_immich_asset(&mut self, asset_id: &str, target_id: &str) {
        let Some(client) = self.immich.client.clone() else {
            return;
        };
        if target_id.starts_with("cc:") {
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
        } else if target_id.starts_with("ap:") {
            let _ = self.immich.jobs.send(Job::FetchPhoto {
                client,
                asset_id: asset_id.to_owned(),
                target_id: target_id.to_owned(),
            });
        }
    }

    pub(crate) fn immich_tick(&mut self) {
        while let Ok(reply) = self.immich.replies.try_recv() {
            match reply {
                Reply::Albums(res) => self.ui.immich.apply_albums(res),
                Reply::Assets(key, res) => self.ui.immich.apply_assets(&key, res),
                Reply::PhotoReady { target_id, jpeg } => match jpeg {
                    Ok(bytes) => self.video_cast_photo_airplay(&target_id, bytes),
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
        if self.ui.immich.slideshow.active && !self.ui.immich.slideshow.paused {
            let interval = Duration::from_secs(self.ui.immich.slideshow.interval_secs.max(5));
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
        // Charging screensaver: when plugged in and enabled, keep recent photos loaded.
        let charging = matches!(
            self.model.platform.battery.charging,
            ChargingState::Charging | ChargingState::Full
        );
        if self.ui.immich.charging_screensaver && charging && !self.immich.charging_active {
            self.immich.charging_active = true;
            if let Some(client) = self.immich.client.clone() {
                let _ = self.immich.jobs.send(Job::Browse {
                    client,
                    read: ImmichRead::Recent,
                });
            }
        } else if !charging {
            self.immich.charging_active = false;
        }
    }
}
