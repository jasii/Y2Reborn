//! Experimental receiver-pulled AirPlay audio. Each load owns its worker,
//! server and reply channel. Never reuse replies across track changes.
use super::*;
use reborn_platform::airplay_video::{AirPlayVideo, Mode, PlaybackInfo};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};

enum Control {
    Rate(bool),
    Seek(u64),
}
enum Update {
    Opening,
    Position(u64, bool),
    Finished,
    Stopped,
    Failed,
}

pub(super) struct Direct {
    server: Server,
    pub(super) book: bool,
    id: String,
    index: usize,
    commands: Sender<Control>,
    replies: Receiver<(u64, Update)>,
    serial: u64,
}

impl Direct {
    pub(super) fn route(&self) -> &'static str {
        if self.book {
            "Direct book"
        } else if self.server.link_result(1) == Some(true) {
            "Song redirect"
        } else if self.server.is_stream(1) {
            "Y2 relay"
        } else {
            "Y2 file"
        }
    }
    pub(super) fn clear_links(&self) {
        self.server.clear_links();
    }
    pub(super) fn rate(&mut self, playing: bool) {
        self.serial += 1;
        let _ = self.commands.send(Control::Rate(playing));
    }
    pub(super) fn seek(&mut self, position: u64) {
        self.serial += 1;
        let _ = self.commands.send(Control::Seek(position));
    }
}

impl Runtime {
    pub(crate) fn leave_url_audio(&mut self) {
        self.stop_direct();
        self.cast.routes.air_links = false;
        self.cast.routes.confirm = None;
    }

    pub(crate) fn stop_direct(&mut self) -> bool {
        self.cast.routes.cancel_probe();
        if let Some(d) = self.cast.routes.direct.take() {
            d.clear_links();
            return true;
        }
        false
    }

    fn url_source(&self, track: &Track, server: &Server) -> Option<(String, &'static str, bool)> {
        use reborn_platform::audiobookshelf_stream as abs;
        if let Some(song) = Song::of(track) {
            let mut media = Media::default();
            navidrome_media(
                &navidrome_stream::setup()?,
                server,
                track,
                &song,
                1,
                &mut media,
                self.cast.routes.air_links,
            );
            let ext = match media.content_type.as_str() {
                "audio/mpeg" => "mp3",
                "audio/mp4" => "m4a",
                "audio/aac" => "aac",
                "audio/flac" => "flac",
                "audio/wav" => "wav",
                _ => return None,
            };
            return Some((media.url, ext, false));
        }
        let served = if let Some(file) = abs::File::of(track) {
            let setup = abs::setup()?;
            let playable = cast_formats::audiobookshelf(&file.ext).ok()?;
            if let Some(cached) = Served::cached(setup.cache_path(&file), &file.address, playable) {
                cached
            } else if let Some(url) = self.abs_receiver_track(track, &setup.client) {
                return Some((url, playable.extension, true));
            } else {
                Served::abs_stream(setup.client, file.address, playable)
            }
        } else {
            let playable = cast_formats::local(&track.codec, &track.path).ok()?;
            if !track.path.is_file() {
                return None;
            }
            Served::file(track.path.clone(), playable)
        };
        let format = served.playable;
        server.add(1, served);
        Some((server.url(1, &format), format.extension, false))
    }

    pub(crate) fn start_direct(&mut self) -> bool {
        let Some(d) = self.prepare_direct() else {
            return false;
        };
        self.cast.routes.direct = Some(d);
        self.model.playback = PlaybackState::Buffering;
        self.model.reopening = false;
        self.paused_at = None;
        self.playback_hints.clear();
        self.dirty.mark_both();
        true
    }

    fn prepare_direct(&mut self) -> Option<Direct> {
        let AudioOutput::AirPlay(id) = self.model.output.clone() else {
            return None;
        };
        if !self.cast.routes.enabled(&id)
            || self.airplay.id().as_ref() != Some(&id)
            || self.model.book.as_ref().is_some_and(|b| b.speed != 1.0)
        {
            return None;
        }
        let device = self
            .cast
            .found_airplay(&id)
            .filter(|d| d.can_show_video())?;
        let (address, port) = device.video_endpoint();
        let hints = device.video_hints();
        let pairing = self.airplay.pairing(&id);
        let mode = if device.paired_video() {
            pairing.as_ref()?;
            Mode::AirPlay2
        } else {
            Mode::AirPlay1
        };
        let track = self.model.current()?;
        let duration = track.duration_ms;
        if track.is_live() || duration == 0 {
            return None;
        }
        let position = self.model.position_ms;
        let server = Server::start(reborn_platform::share::own_address()?).ok()?;
        let (url, ext, book) = self.url_source(track, &server)?;
        let index = routes::EXTENSIONS.iter().position(|e| *e == ext)?;
        if !self.cast.routes.allows(&id, index) {
            return None;
        }
        self.stop_local_sound();
        self.airplay.release_stream();
        let prior = self.airplay.take_release();
        let (done, wait) = mpsc::channel();
        let (commands, rx) = mpsc::channel();
        let (tx, replies) = mpsc::channel();
        std::thread::Builder::new()
            .name("airplay-url".into())
            .spawn(move || {
                let _done = done;
                if let Some(prior) = prior {
                    let _ = prior.recv_timeout(Duration::from_secs(5));
                }
                let Ok(mut tv) = AirPlayVideo::try_connect(mode, address, port, pairing.as_ref())
                else {
                    return;
                };
                if tx.send((0, Update::Opening)).is_err() {
                    return;
                }
                if tv
                    .play_discovered(&url, position, duration, &hints)
                    .is_err()
                {
                    return;
                }
                let mut monitor = Monitor::new(position, duration);
                let result = monitor.run(&mut tv, rx, &tx);
                if !matches!(result, Update::Stopped | Update::Finished) {
                    let _ = tv.stop();
                }
                let _ = tx.send((monitor.serial, result));
            })
            .ok()?;
        self.airplay.after_release(wait);
        Some(Direct {
            server,
            book,
            id,
            index,
            commands,
            replies,
            serial: 0,
        })
    }

    pub(super) fn resume_realtime(&mut self) {
        self.stop_direct();
        if self.model.playback != PlaybackState::Paused {
            self.ui.flash("Using real-time AirPlay");
            if let Err(error) = self.with_model_action(|rt| rt.load_realtime()) {
                self.fail("AirPlay", error);
            }
        }
    }

    pub(super) fn direct_tick(&mut self) {
        if self.seek_until.is_some() {
            return;
        }
        let Some(d) = &self.cast.routes.direct else {
            return;
        };
        let event = match d.replies.try_recv() {
            Ok((serial, event)) if serial == d.serial => event,
            Ok(_) | Err(mpsc::TryRecvError::Empty) => return,
            Err(_) => Update::Failed,
        };
        match event {
            Update::Opening => {}
            Update::Position(ms, paused) => {
                if !paused {
                    self.watch.audio.position(ms, Instant::now());
                }
                self.model.position_ms = ms;
                self.model.playback = if paused {
                    PlaybackState::Paused
                } else {
                    PlaybackState::Playing
                };
                self.cast_chapter();
                self.dirty.mark_both();
            }
            Update::Finished => {
                self.stop_direct();
                let generation = self.model.generation;
                self.model
                    .apply(reborn_core::Event::TrackEnded { generation });
                self.dirty.mark_both();
                if let Err(error) = self.finish_track() {
                    self.fail("AirPlay", error);
                }
            }
            Update::Stopped => {
                self.stop_direct();
                self.model.playback = PlaybackState::Paused;
                self.dirty.mark_both();
                self.checkpoint();
            }
            Update::Failed => {
                self.cast.routes.blocked.insert((d.id.clone(), d.index));
                self.resume_realtime();
            }
        }
    }
}

struct Monitor {
    duration: u64,
    last: u64,
    serial: u64,
    playing: bool,
    target: Option<u64>,
    confirmed: bool,
    missed: u8,
    progress: Instant,
}

impl Monitor {
    fn new(position: u64, duration: u64) -> Self {
        Self {
            duration,
            last: position,
            serial: 0,
            playing: true,
            target: Some(position),
            confirmed: false,
            missed: 0,
            progress: Instant::now(),
        }
    }

    fn observe(&mut self, info: PlaybackInfo) -> Option<Update> {
        if info.failed {
            return Some(Update::Failed);
        }
        if info.ended || info.stopped || info.empty {
            if self.confirmed && self.target.is_none() {
                return Some(
                    if self.playing && self.last.saturating_add(2500) >= self.duration {
                        Update::Finished
                    } else {
                        Update::Stopped
                    },
                );
            }
            return None;
        }
        if !info.active || !info.has_position {
            return None;
        }
        let ms = info.position_ms;
        if ms > self.duration.saturating_add(2000)
            || self.target.is_some_and(|p| p.abs_diff(ms) > 3000)
        {
            return None;
        }
        if self.target.is_some() && info.paused == self.playing {
            return None;
        }
        let first_sample = self.target.take().is_some();
        if !first_sample && self.confirmed && ms == self.last && self.playing != info.paused {
            return None;
        }
        if !first_sample && ms > self.last && !info.paused {
            self.confirmed = true;
            self.progress = Instant::now();
        }
        self.last = ms;
        if !self.confirmed {
            return None;
        }
        if self.playing == info.paused {
            self.progress = Instant::now();
        }
        self.playing = !info.paused;
        Some(Update::Position(ms, info.paused))
    }

    // Paused sessions have no advancing clock to act as a watchdog. Bound
    // consecutive transport failures even while the receiver is paused.
    fn lost_contact(&mut self, answered: bool) -> bool {
        self.missed = if answered {
            0
        } else {
            self.missed.saturating_add(1)
        };
        self.missed >= 4
    }

    fn run(
        &mut self,
        tv: &mut AirPlayVideo,
        rx: Receiver<Control>,
        tx: &Sender<(u64, Update)>,
    ) -> Update {
        let mut corrected = false;
        loop {
            let delay = if self.target.is_some() || !self.confirmed {
                350
            } else if self.playing {
                1000
            } else {
                2000
            };
            match rx.recv_timeout(Duration::from_millis(delay)) {
                Err(RecvTimeoutError::Disconnected) => return Update::Failed,
                Ok(cmd) => {
                    self.serial += 1;
                    self.progress = Instant::now();
                    let result = match cmd {
                        Control::Rate(play) => {
                            self.playing = play;
                            self.target = Some(self.last);
                            tv.set_rate(play)
                        }
                        Control::Seek(ms) => {
                            self.target = Some(ms);
                            self.last = ms;
                            tv.scrub(ms).and_then(|_| tv.set_rate(self.playing))
                        }
                    };
                    if result.is_err() {
                        return Update::Failed;
                    }
                    continue;
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
            let status = tv.playback_info();
            if self.lost_contact(status.is_ok()) {
                return Update::Failed;
            }
            if let Ok(info) = status {
                // Some TVs accept /play but ignore the initial fraction.
                if self.serial == 0
                    && self.target.is_some_and(|ms| ms > 3000)
                    && info.active
                    && info.has_position
                    && info.position_ms < 2000
                    && !corrected
                {
                    corrected = true;
                    if tv.scrub(self.last).is_err() {
                        return Update::Failed;
                    }
                    continue;
                }
                if let Some(update) = self.observe(info) {
                    if !matches!(update, Update::Position(..)) {
                        return update;
                    }
                    if tx.send((self.serial, update)).is_err() {
                        return Update::Failed;
                    }
                }
            }
            if (self.playing || self.target.is_some() || !self.confirmed)
                && self.progress.elapsed() > Duration::from_secs(10)
            {
                return Update::Failed;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(position_ms: u64) -> PlaybackInfo {
        PlaybackInfo {
            active: true,
            has_position: true,
            position_ms,
            ..Default::default()
        }
    }

    #[test]
    fn resume_requires_advancing_audio_near_the_requested_chapter() {
        let mut monitor = Monitor::new(180_000, 300_000);
        assert!(monitor.observe(sample(250)).is_none());
        assert!(monitor.observe(sample(180_100)).is_none());
        assert!(monitor.observe(sample(180_100)).is_none());
        assert!(matches!(
            monitor.observe(sample(180_400)),
            Some(Update::Position(180_400, false))
        ));
        monitor.target = Some(220_000);
        monitor.playing = false;
        assert!(monitor.observe(sample(180_800)).is_none());
        assert!(monitor.observe(sample(220_000)).is_none());
        assert!(matches!(
            monitor.observe(PlaybackInfo {
                paused: true,
                ..sample(220_000)
            }),
            Some(Update::Position(220_000, true))
        ));
    }

    #[test]
    fn paused_audio_does_not_repeat_ui_updates_or_poll_a_dead_receiver_forever() {
        let mut m = Monitor::new(0, 60000);
        m.observe(sample(0));
        m.observe(sample(500));
        let paused = PlaybackInfo {
            paused: true,
            ..sample(500)
        };
        assert!(matches!(
            m.observe(paused.clone()),
            Some(Update::Position(500, true))
        ));
        assert!(m.observe(paused).is_none());
        assert!(!m.lost_contact(false));
        assert!(!m.lost_contact(true));
        for _ in 0..3 {
            assert!(!m.lost_contact(false));
        }
        assert!(m.lost_contact(false));
        assert!(matches!(
            m.observe(PlaybackInfo {
                failed: true,
                stopped: true,
                ..Default::default()
            }),
            Some(Update::Failed)
        ));
    }

    #[test]
    fn early_stop_does_not_advance_queue() {
        let mut monitor = Monitor::new(0, 60_000);
        let stopped = PlaybackInfo {
            stopped: true,
            ..Default::default()
        };
        assert!(monitor.observe(stopped.clone()).is_none());
        monitor.observe(sample(100));
        monitor.observe(sample(500));
        assert!(matches!(
            monitor.observe(stopped.clone()),
            Some(Update::Stopped)
        ));
        monitor.observe(sample(59_100));
        assert!(matches!(monitor.observe(stopped), Some(Update::Finished)));
    }
}
