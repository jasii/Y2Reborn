//! Routing preferences live only for the selected Wi-Fi network. Public
//! sharing additionally requires confirmation on each Chromecast session.
use super::*;
use reborn_platform::airplay_video::{AirPlayVideo, Mode};
use reborn_platform::cast_http::Source;
use reborn_ui::CastDetails;
use std::collections::{HashMap, HashSet};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc,
};

#[derive(Default)]
pub(crate) struct Routes {
    pub(super) book_relay: HashSet<String>,
    pub(super) link_failed: HashSet<String>,
    pub(super) confirm: Option<Instant>,
    tested: HashMap<String, bool>,
    probe: Option<Probe>,
}
struct Probe {
    id: String,
    cancel: Arc<AtomicBool>,
    result: mpsc::Receiver<bool>,
}
impl Drop for Probe {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

impl Remote {
    fn route(&self, radio: bool) -> &'static str {
        let Some(entry) = self.current.filter(|_| self.loaded) else {
            return "Idle";
        };
        if self.books.current {
            return "Direct book";
        }
        if let Some(server) = &self.server {
            if server.link_result(entry) == Some(true) {
                return "Song redirect";
            }
            if server.is_stream(entry) {
                return "Y2 relay";
            }
        }
        if radio {
            "Direct radio"
        } else {
            "Y2 file / PCM"
        }
    }
}
impl Runtime {
    pub(crate) fn forget_song_links(&mut self) {
        self.cast.routes.confirm = None;
        if let Some(r) = self.remote.as_mut() {
            r.public_links = false;
            if let Some(server) = &r.server {
                server.clear_links();
            }
        }
    }

    pub(crate) fn reset_cast_routes(&mut self) {
        self.cast.routes = Routes::default();
        self.forget_song_links();
        if let Some(r) = self.remote.as_mut() {
            r.books.relay = false;
        }
    }

    pub(crate) fn cast_route_tick(&mut self) {
        let visible = self.model.screen == Screen::Cast && !self.model.screen_off;
        if !visible {
            self.cast.routes.confirm = None;
        }
        if let Some(probe) = &self.cast.routes.probe {
            if !visible
                || !matches!(
                    self.model.playback,
                    PlaybackState::Stopped | PlaybackState::Paused
                )
                || self.ui.cast_video.active
                || self.immich.casting()
                || self.airplay.id().as_ref() != Some(&probe.id)
            {
                self.cast.routes.probe = None;
            } else {
                match probe.result.try_recv() {
                    Err(mpsc::TryRecvError::Empty) => {}
                    result => {
                        let success = result.unwrap_or(false);
                        self.cast.routes.tested.insert(probe.id.clone(), success);
                        self.cast.routes.probe = None;
                        self.ui.flash(if success {
                            "TV fetched test WAV"
                        } else {
                            "Use real-time AirPlay"
                        });
                    }
                }
            }
        }
        if !visible {
            return;
        }
        let routes = &mut self.cast.routes;
        if routes
            .confirm
            .is_some_and(|t| t.elapsed() >= Duration::from_secs(10))
        {
            routes.confirm = None;
        }
        let mut details = CastDetails::default();
        if self.ui.cast_video.active {
            details.route = "Video URL";
        } else if self.immich.casting() {
            details.route = "Photo";
        } else if let Some(r) = &self.remote {
            details.route = r.route(self.model.current().is_some_and(Track::is_radio));
            if r.public_links
                && r.current.and_then(|e| r.server.as_ref()?.link_result(e)) == Some(false)
            {
                details.route = "Relay • link failed";
            }
            if r.public_links || self.model.current().and_then(Song::of).is_some() {
                details.links = Some(if r.public_links {
                    "On • 1h"
                } else if routes.confirm.is_some() {
                    "Allow 1h?"
                } else if routes.link_failed.contains(&r.device.id) {
                    "Retry?"
                } else {
                    "Off"
                });
            }
            details.retry_direct = r.books.relay && self.model.book.is_some();
        } else if let Some(id) = self.airplay.id() {
            details.route = if self.airplay.streaming() {
                "Real-time audio"
            } else {
                "AirPlay ready"
            };
            let result = routes.tested.get(&id).copied();
            let pending = routes.probe.is_some();
            if self
                .cast
                .found_airplay(&id)
                .is_some_and(|d| d.can_show_video())
            {
                details.probe = Some(if pending {
                    "Testing…"
                } else {
                    match result {
                        Some(true) => "WAV passed",
                        Some(false) => "Failed",
                        None => "TV only",
                    }
                });
            }
        }
        if self.ui.cast_details != details {
            self.ui.cast_details = details;
            self.dirty.mark_render();
        }
    }

    fn reload_route(&mut self) {
        let play = matches!(
            self.model.playback,
            PlaybackState::Playing | PlaybackState::Buffering
        );
        if let Err(error) = self.cast_load(play) {
            self.fail("cast", error);
        }
    }

    pub(crate) fn cast_direct_book(&mut self) {
        let Some(r) = self.remote.as_mut() else {
            return;
        };
        if !r.books.relay || self.model.book.is_none() {
            return;
        }
        self.cast.routes.book_relay.remove(&r.device.id);
        r.books.relay = false;
        self.reload_route();
    }

    pub(crate) fn cast_links(&mut self) {
        let Some(r) = self.remote.as_mut() else {
            return;
        };
        if !r.public_links {
            if self.model.current().and_then(Song::of).is_none() {
                return;
            }
            if !self
                .cast
                .routes
                .confirm
                .take()
                .is_some_and(|t| t.elapsed() < Duration::from_secs(10))
            {
                self.cast.routes.confirm = Some(Instant::now());
                self.ui.flash("Anyone with link can listen. Select again.");
                return;
            }
        }
        r.public_links = !r.public_links;
        self.cast.routes.link_failed.remove(&r.device.id);
        if !r.public_links {
            if let Some(server) = &r.server {
                server.clear_links();
            }
        }
        if r.loaded {
            self.reload_route();
        }
    }

    /// Probe a short, silent file only on request. Never replace a running transport.
    pub(crate) fn cast_probe(&mut self) {
        if self.cast.routes.probe.is_some() {
            return;
        }
        if !matches!(
            self.model.playback,
            PlaybackState::Stopped | PlaybackState::Paused
        ) || self.airplay.streaming()
            || self.ui.cast_video.active
            || self.immich.casting()
        {
            self.ui.flash("Stop playback before testing");
            return;
        }
        let Some(id) = self.airplay.id() else { return };
        let Some(device) = self.cast.found_airplay(&id).filter(|d| d.can_show_video()) else {
            return;
        };
        let (address, port) = device.video_endpoint();
        let hints = device.video_hints();
        let mode = if device.paired_video() {
            Mode::AirPlay2
        } else {
            Mode::AirPlay1
        };
        let pairing = self.airplay.pairing(&id);
        if mode == Mode::AirPlay2 && pairing.is_none() {
            self.ui.flash("Pair with TV first");
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let (send, result) = mpsc::channel();
        self.cast.routes.probe = Some(Probe {
            id,
            cancel: cancel.clone(),
            result,
        });
        let prior = self.airplay.take_release();
        let (done, wait) = mpsc::channel();
        self.airplay.after_release(wait);
        let _ = std::thread::Builder::new()
            .name("airplay-test".into())
            .spawn(move || {
                let _done = done;
                if let Some(prior) = prior {
                    let _ = prior.recv_timeout(Duration::from_secs(5));
                }
                let Some(host) = reborn_platform::share::own_address() else {
                    return;
                };
                let Ok(server) = Server::start(host) else {
                    return;
                };
                let fetched = Arc::new(AtomicBool::new(false));
                let song = test_wave(fetched.clone());
                let url = server.url(1, &song.playable);
                server.add(1, song);
                let Ok(mut tv) = AirPlayVideo::try_connect(mode, address, port, pairing.as_ref())
                else {
                    return;
                };
                if cancel.load(Ordering::Acquire)
                    || tv.play_discovered(&url, 0, 6000, &hints).is_err()
                {
                    return;
                }
                let start = Instant::now();
                let mut first = None;
                let mut passed = false;
                while start.elapsed() < Duration::from_secs(5) && !cancel.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(400));
                    let Ok(info) = tv.playback_info() else { break };
                    if info.ended || info.stopped {
                        break;
                    }
                    if fetched.load(Ordering::Acquire)
                        && info.active
                        && info.has_position
                        && !info.paused
                        && info.position_ms <= 6000
                    {
                        let initial = *first.get_or_insert(info.position_ms);
                        if info.position_ms > initial + 150 {
                            passed = true;
                            break;
                        }
                    }
                }
                if fetched.load(Ordering::Acquire) {
                    let _ = tv.stop();
                }
                let _ = send.send(passed);
            });
    }
}

fn test_wave(fetched: Arc<AtomicBool>) -> Served {
    let size = 44100u32 * 2 * 6;
    let mut header = b"RIFF".to_vec();
    header.extend((size + 36).to_le_bytes());
    header.extend(b"WAVEfmt ");
    header.extend(16u32.to_le_bytes());
    header.extend([1, 0, 1, 0]);
    header.extend(44100u32.to_le_bytes());
    header.extend(88200u32.to_le_bytes());
    header.extend([2, 0, 16, 0]);
    header.extend(b"data");
    header.extend(size.to_le_bytes());
    Served {
        playable: cast_formats::Playable {
            content_type: "audio/wav",
            extension: "wav",
        },
        source: Source::Generated {
            len: u64::from(size) + 44,
            open: Arc::new(move |start, count| {
                use std::io::Read;
                fetched.store(true, Ordering::Release);
                let prefix = header.get(start as usize..).unwrap_or_default().to_vec();
                Ok(Box::new(
                    std::io::Cursor::new(prefix)
                        .chain(std::io::repeat(0))
                        .take(count),
                ))
            }),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tv_test_supports_ranges_without_preparing_a_full_file() {
        use std::io::Read;
        let fetched = Arc::new(AtomicBool::new(false));
        let Source::Generated { len, open } = test_wave(fetched.clone()).source else {
            panic!()
        };
        assert!(!fetched.load(Ordering::Acquire));
        let mut bytes = Vec::new();
        open(36, 12).unwrap().read_to_end(&mut bytes).unwrap();
        assert_eq!(&bytes[..4], b"data");
        assert_eq!(
            u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as u64,
            len - 44
        );
        assert_eq!(&bytes[8..], &[0; 4]);
        assert!(fetched.load(Ordering::Acquire));
    }
}
