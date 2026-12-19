//! Persist only receiver preferences and format tests. Sharing is session-only.
use super::*;
use reborn_platform::airplay_video::{AirPlayVideo, Mode};
use reborn_platform::cast_discovery::PhotoMode;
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
    profiles: HashMap<String, Profile>,
    pub(super) direct: Option<super::url_audio::Direct>,
    pub(super) blocked: HashSet<(String, usize)>,
    pub(super) air_links: bool,
    probe: Option<Probe>,
}
#[derive(Default, Clone, Copy, serde::Serialize, serde::Deserialize)]
struct Profile {
    #[serde(default)]
    cast_photos: CastPhotos,
    #[serde(default)]
    prefer_jpeg: bool,
    #[serde(default)]
    photos: PhotoMode,
    #[serde(default)]
    native_confirmed: bool,
    #[serde(default)]
    queue: Option<bool>,
    mode: AudioMode,
    tested: [Option<bool>; 6],
}

#[derive(Default, Clone, Copy, serde::Serialize, serde::Deserialize)]
enum AudioMode {
    #[default]
    RealTime,
    Automatic,
    Direct,
}

#[derive(Default, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
enum CastPhotos {
    #[default]
    Inherit,
    Relay,
    Jpeg,
    Direct,
}

impl Routes {
    pub(crate) fn cc_label(&self, id: &str) -> &'static str {
        let p = self
            .profiles
            .get(&format!("cc:{id}"))
            .copied()
            .unwrap_or_default();
        match p.cast_photos {
            CastPhotos::Inherit if p.prefer_jpeg => "Auto • JPEG",
            CastPhotos::Inherit => "Use Immich",
            CastPhotos::Relay => "Relay",
            CastPhotos::Jpeg => "JPEG Relay",
            CastPhotos::Direct => "Direct • shares key",
        }
    }
    pub(crate) fn cc_photos(&self, target: &str, direct: bool) -> (bool, bool) {
        let p = self.profiles.get(target).copied().unwrap_or_default();
        match p.cast_photos {
            CastPhotos::Inherit if p.prefer_jpeg => (false, true),
            CastPhotos::Inherit => (direct, false),
            CastPhotos::Relay => (false, false),
            CastPhotos::Jpeg => (false, true),
            CastPhotos::Direct => (true, false),
        }
    }
    pub(crate) fn learn_jpeg(&mut self, target: &str, root: &std::path::Path) {
        let profile = self.profiles.entry(target.to_owned()).or_default();
        if profile.cast_photos == CastPhotos::Inherit && !profile.prefer_jpeg {
            profile.prefer_jpeg = true;
            let _ = self.save(root);
        }
    }

    pub(crate) fn photo_label(&self, id: &str) -> &'static str {
        match self.profiles.get(id).copied().unwrap_or_default().photos {
            PhotoMode::Automatic => "Automatic",
            PhotoMode::Native => "Native Photos",
            PhotoMode::Mirror => "Screen Mirroring",
            PhotoMode::Video => "Video Compatibility",
        }
    }
    pub(crate) fn photo_hints(
        &self,
        id: &str,
        hints: &mut reborn_platform::cast_discovery::VideoHints,
    ) {
        if let Some(profile) = self.profiles.get(id) {
            hints.photo_mode = profile.photos;
            hints.native_confirmed = profile.native_confirmed;
        }
    }
    pub(crate) fn remember_native(&mut self, id: &str, success: bool, root: &std::path::Path) {
        if !id.is_empty() && self.profiles.get(id).is_some_and(|p| p.native_confirmed) != success {
            self.profiles
                .entry(id.to_owned())
                .or_default()
                .native_confirmed = success;
            let _ = self.save(root);
        }
    }

    pub(crate) fn video_preference(&self, id: &str) -> Option<bool> {
        self.profiles.get(id)?.queue
    }

    pub(crate) fn remember_video(&mut self, id: &str, queue: bool, root: &std::path::Path) {
        if !id.is_empty() && self.video_preference(id) != Some(queue) {
            self.profiles.entry(id.to_owned()).or_default().queue = Some(queue);
            let _ = self.save(root);
        }
    }

    pub(crate) fn load(root: &std::path::Path) -> Self {
        let profiles = std::fs::read(root.join("airplay-audio.json"))
            .ok()
            .and_then(|data| serde_json::from_slice(&data).ok())
            .unwrap_or_default();
        Self {
            profiles,
            ..Self::default()
        }
    }

    fn save(&self, root: &std::path::Path) -> std::io::Result<()> {
        let bytes = serde_json::to_vec(&self.profiles).map_err(std::io::Error::other)?;
        reborn_core::atomic_write(&root.join("airplay-audio.json"), &bytes)
    }

    pub(super) fn enabled(&self, id: &str) -> bool {
        self.profiles
            .get(id)
            .is_some_and(|p| !matches!(p.mode, AudioMode::RealTime))
    }

    pub(super) fn allows(&self, id: &str, index: usize) -> bool {
        self.profiles.get(id).is_some_and(|p| match p.mode {
            AudioMode::RealTime => false,
            AudioMode::Automatic => p.tested[index] == Some(true),
            AudioMode::Direct => true,
        }) && !self.blocked.contains(&(id.to_owned(), index))
    }

    pub(super) fn cancel_probe(&mut self) {
        self.probe = None;
    }
}

struct Probe {
    index: usize,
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
        self.cast.routes.air_links = false;
        if let Some(d) = &self.cast.routes.direct {
            d.clear_links();
        }
        if let Some(r) = self.remote.as_mut() {
            r.public_links = false;
            if let Some(server) = &r.server {
                server.clear_links();
            }
        }
    }

    pub(crate) fn reset_cast_routes(&mut self) {
        if self.stop_direct() {
            self.model.playback = PlaybackState::Paused;
            self.dirty.mark_both();
        }
        self.cast.routes = Routes {
            profiles: std::mem::take(&mut self.cast.routes.profiles),
            ..Routes::default()
        };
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
                        let id = probe.id.clone();
                        let index = probe.index;
                        self.cast
                            .routes
                            .profiles
                            .entry(id.clone())
                            .or_default()
                            .tested[index] = Some(success);
                        self.cast.routes.blocked.remove(&(id, index));
                        self.cast.routes.probe = None;
                        self.ui
                            .flash(if self.cast.routes.save(&self.root).is_err() {
                                "Test result not saved"
                            } else if success {
                                "Audio URL passed"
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
            if let Some(d) = &routes.direct {
                details.route = d.route();
            }
            let profile = routes.profiles.get(&id).copied().unwrap_or_default();
            let pending = routes.probe.as_ref().map(|p| p.index);
            if routes.air_links
                || (routes.enabled(&id) && self.model.current().and_then(Song::of).is_some())
            {
                details.links = Some(if routes.air_links {
                    "On • 1h"
                } else if routes.confirm.is_some() {
                    "Allow 1h?"
                } else {
                    "Off"
                });
            }
            if self
                .cast
                .found_airplay(&id)
                .is_some_and(|d| d.can_show_video())
            {
                details.audio_mode = Some(match profile.mode {
                    AudioMode::RealTime => "Real-time",
                    AudioMode::Automatic => "Automatic",
                    AudioMode::Direct => "Direct",
                });
                details.probes = std::array::from_fn(|i| {
                    if pending == Some(i) {
                        "Testing…"
                    } else {
                        match profile.tested[i] {
                            Some(true) => "Passed",
                            Some(false) => "Failed",
                            None => "Untested",
                        }
                    }
                });
            }
        }
        details.video_status = self.video_cast.diagnostic.clone();
        if self.model.book.is_some() && !self.ui.cast_video.active && !self.immich.casting() {
            if let Some(r) = &self.remote {
                if let Some((st, _)) = r
                    .seen
                    .filter(|(st, _)| Some(st.entry) == r.current && st.rate_milli > 0)
                {
                    details.video_status = Some((
                        r.device.id.clone(),
                        format!("{} • {:.2}×", details.route, st.rate_milli as f64 / 1000.0),
                    ));
                }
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
        let enabled = self
            .remote
            .as_ref()
            .map_or(self.cast.routes.air_links, |r| r.public_links);
        if !enabled {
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
        let Some(r) = self.remote.as_mut() else {
            if enabled {
                self.forget_song_links();
            } else if self
                .airplay
                .id()
                .is_some_and(|id| self.cast.routes.enabled(&id))
            {
                self.cast.routes.air_links = true;
            }
            self.ui.flash("Applies on next load");
            return;
        };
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

    pub(crate) fn cc_photo_mode(&mut self, choice: String) {
        let Some((mode, id)) = choice.split_once(':') else {
            return;
        };
        let mode = match mode {
            "inherit" => CastPhotos::Inherit,
            "relay" => CastPhotos::Relay,
            "jpeg" => CastPhotos::Jpeg,
            "direct" => CastPhotos::Direct,
            _ => return,
        };
        let routes = &mut self.cast.routes;
        let profile = routes.profiles.entry(format!("cc:{id}")).or_default();
        profile.cast_photos = mode;
        profile.prefer_jpeg = false;
        let direct = profile.cast_photos == CastPhotos::Direct;
        self.ui.flash(if routes.save(&self.root).is_err() {
            "Mode not saved"
        } else if direct {
            "Direct shares the Immich key with TV"
        } else {
            "Applies to next photo"
        });
        for ep in &mut self.ui.cast_endpoints {
            if ep.id == id {
                ep.cc_photos = Some(routes.cc_label(id));
            }
        }
    }

    pub(crate) fn cast_photo_mode(&mut self, id: String) {
        let routes = &mut self.cast.routes;
        let p = routes.profiles.entry(id.clone()).or_default();
        p.photos = match p.photos {
            PhotoMode::Automatic => PhotoMode::Native,
            PhotoMode::Native => PhotoMode::Mirror,
            PhotoMode::Mirror => PhotoMode::Video,
            PhotoMode::Video => PhotoMode::Automatic,
        };
        self.ui.flash(if routes.save(&self.root).is_err() {
            "Mode not saved"
        } else {
            "Applies to next photo"
        });
        for ep in &mut self.ui.cast_endpoints {
            if ep.id == id {
                ep.photo_mode = Some(routes.photo_label(&id));
            }
        }
    }

    pub(crate) fn cast_audio_mode(&mut self) {
        let Some(id) = self.airplay.id() else { return };
        let routes = &mut self.cast.routes;
        let p = routes.profiles.entry(id.clone()).or_default();
        p.mode = match p.mode {
            AudioMode::RealTime => AudioMode::Automatic,
            AudioMode::Automatic => AudioMode::Direct,
            AudioMode::Direct => AudioMode::RealTime,
        };
        routes.blocked.retain(|(target, _)| target != &id);
        if !routes.enabled(&id) {
            self.forget_song_links();
        }
        self.ui
            .flash(if self.cast.routes.save(&self.root).is_err() {
                "Mode not saved"
            } else {
                "Next load • URL uses TV volume"
            });
    }

    /// Probe a short, silent file only on request. Never replace a running transport.
    pub(crate) fn cast_probe(&mut self, index: usize) {
        if index >= EXTENSIONS.len() || self.cast.routes.probe.is_some() {
            return;
        }
        if !matches!(
            self.model.playback,
            PlaybackState::Stopped | PlaybackState::Paused
        ) || self.airplay.streaming()
            || self.cast.routes.direct.is_some()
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
            index,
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
                let Some(song) = test_clip(index, fetched.clone()) else {
                    return;
                };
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

pub(super) const EXTENSIONS: [&str; 6] = ["wav", "mp3", "m4a", "flac", "m4b", "aac"];

fn test_clip(index: usize, fetched: Arc<AtomicBool>) -> Option<Served> {
    let bytes: &'static [u8] = match index {
        1 => include_bytes!("../../../assets/airplay/silence.mp3"),
        2 | 4 => include_bytes!("../../../assets/airplay/silence.m4a"),
        3 => include_bytes!("../../../assets/airplay/silence.flac"),
        5 => include_bytes!("../../../assets/airplay/silence.aac"),
        0 => return Some(test_wave(fetched)),
        _ => return None,
    };
    Some(Served {
        playable: cast_formats::audiobookshelf(EXTENSIONS[index]).ok()?,
        source: Source::Generated {
            len: bytes.len() as u64,
            open: Arc::new(move |start, count| {
                use std::io::Read;
                fetched.store(true, Ordering::Release);
                Ok(Box::new(
                    std::io::Cursor::new(bytes.get(start as usize..).unwrap_or_default())
                        .take(count),
                ))
            }),
        },
    })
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
    fn test_results_are_per_receiver_and_per_format() {
        let dir = std::env::temp_dir().join(format!("reborn-audio-tests-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut routes = Routes::default();
        let p = routes.profiles.entry("tv".into()).or_default();
        p.mode = AudioMode::Automatic;
        p.tested[1] = Some(true);
        routes.air_links = true;
        routes.profiles.entry("tv".into()).or_default().photos = PhotoMode::Mirror;
        routes.learn_jpeg("cc:tv", &dir);
        routes.save(&dir).unwrap();
        routes.remember_video("tv", true, &dir);
        routes.remember_video("other", false, &dir);
        let mut restored = Routes::load(&dir);
        assert_eq!(restored.cc_photos("cc:tv", true), (false, true));
        assert_eq!(restored.cc_photos("cc:other", false), (false, false));
        assert_eq!(restored.photo_label("tv"), "Screen Mirroring");
        assert_eq!(restored.photo_label("other"), "Automatic");
        assert_eq!(restored.video_preference("tv"), Some(true));
        assert_eq!(restored.video_preference("other"), Some(false));
        assert_eq!(restored.video_preference("new"), None);
        assert!(!restored.air_links);
        assert!(restored.allows("tv", 1));
        assert!(!restored.allows("tv", 4));
        assert!(!restored.allows("other", 1));
        restored.blocked.insert(("tv".into(), 1));
        assert!(!restored.allows("tv", 1));
        let _ = std::fs::remove_file(dir.join("airplay-audio.json"));
        let _ = std::fs::remove_dir(dir);
    }
    #[test]
    fn encoded_probes_match_their_extension_and_serve_partial_reads() {
        for (i, ext) in EXTENSIONS.iter().enumerate().skip(1) {
            let song = test_clip(i, Arc::new(AtomicBool::new(false))).unwrap();
            assert_eq!(song.playable.extension, *ext);
            let Source::Generated { open, len } = song.source else {
                panic!()
            };
            assert!(len > 100);
            let mut buf = Vec::new();
            open(1, 8).unwrap().read_to_end(&mut buf).unwrap();
            assert_eq!(buf.len(), 8);
        }
    }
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
