//! Bound playback holds using output writes and receiver observations.
//! Neither a network heartbeat nor an extrapolated position proves progress.
use crate::*;
use reborn_core::video_cast::{RemoteState, TransportCommand};

pub(crate) const CONFIRM: Duration = Duration::from_secs(15);
const RECOVERY: Duration = Duration::from_secs(180);
const STALL: Duration = Duration::from_secs(120);
const START: Duration = Duration::from_secs(90);

#[derive(Default)]
pub(crate) struct Progress {
    since: Option<Instant>,
    position: Option<u64>,
    rewind: Option<(u64, u8)>,
    phase: Option<bool>,
    observed: Option<Instant>,
    recovery: Option<Instant>,
    // First and latest clockless reports, and the maximum unverified hold.
    unverified: Option<(Instant, Instant, Duration)>,
}

impl Progress {
    pub(crate) fn clockless(&mut self, now: Instant, radio: bool) {
        // Direct live stations can legitimately have no clock for an entire broadcast.
        let limit = Duration::from_secs(if radio { 3600 } else { 300 });
        if self.unverified.is_none() {
            self.recovery = None;
        }
        self.unverified.get_or_insert((now, now, limit)).1 = now;
    }

    fn unverified_limit(&self, now: Instant) -> Option<Duration> {
        self.unverified
            .filter(|(_, last, _)| now.saturating_duration_since(*last) < STALL)
            .map(|(_, _, limit)| limit)
    }

    pub(crate) fn pulse(&mut self, now: Instant) {
        self.unverified = None;
        self.since = Some(now);
        self.recovery = Some(now);
        self.observed = Some(now);
    }

    pub(crate) fn position(&mut self, value: u64, now: Instant) {
        // Keep the high-water mark through jitter and alternating stale
        // responses. Rebase after three rising samples below it (a seek).
        if let Some(high) = self.position {
            if value.saturating_add(2000) < high {
                let count = match self.rewind {
                    Some((last, count)) if value > last => count + 1,
                    Some((last, _)) if value == last => return,
                    _ => 1,
                };
                if count < 3 {
                    self.rewind = Some((value, count));
                    return;
                }
            } else if value <= high {
                self.rewind = None;
                return;
            }
        }
        self.rewind = None;
        self.position = Some(value);
        self.pulse(now);
    }

    fn audio_expired(&mut self, active: bool, buffering: bool, now: Instant) -> bool {
        if !active {
            *self = Self::default();
            return false;
        }
        if self.phase != Some(buffering) {
            // A healthy clockless broadcast may have been running for hours.
            // Start recovery at the interruption, preserving the absolute cap
            // on unverified playback and the budget for repeated dropouts.
            if buffering
                && self.unverified.is_some()
                && self.phase == Some(false)
                && self
                    .since
                    .is_some_and(|at| now.saturating_duration_since(at) >= START)
            {
                self.recovery = Some(now);
            }
            self.phase = Some(buffering);
            self.since = Some(now);
        }
        if self.unverified.is_some() && self.expired(true, now, STALL) {
            return true;
        }
        if !buffering && self.unverified.is_some() {
            return false;
        }
        now.saturating_duration_since(*self.recovery.get_or_insert(now)) >= RECOVERY
            || self.expired(true, now, if buffering { START } else { STALL })
    }

    fn expired(&mut self, active: bool, now: Instant, limit: Duration) -> bool {
        if !active {
            *self = Self::default();
            return false;
        }
        if limit == STALL {
            if let Some((first, last, max)) = self.unverified {
                return now.saturating_duration_since(last) >= STALL
                    || now.saturating_duration_since(first) >= max;
            }
        }
        now.saturating_duration_since(*self.since.get_or_insert(now)) >= limit
    }
}

#[derive(Default)]
pub(crate) struct Watch {
    pub(crate) read_history: bool,
    pub(crate) audio: Progress,
    pub(crate) video: Progress,
    audio_generation: u64,
    // A paused queue can retain its generation across a change of owner.
    pub(crate) selection: u64,
    pub(crate) video_revision: u64,
    video_epoch: u64,
    last_log: Option<(&'static str, &'static str, bool)>,
    pause_target: Option<(String, Instant)>,
    pause_revision: u64,
    log_since: Option<Instant>,
    last_sample: Option<Instant>,
    pub(crate) spotify_state: &'static str,
}

impl Watch {
    pub(crate) fn select(&mut self) -> u64 {
        self.selection = self.selection.wrapping_add(1);
        self.selection
    }
    pub(crate) fn revise(&mut self) {
        self.video_revision = self.video_revision.wrapping_add(1);
    }

    pub(crate) fn command(&mut self, target: &str, command: &TransportCommand, paused: bool) {
        if matches!(command, TransportCommand::Play)
            || (paused && matches!(command, TransportCommand::PlayPause))
        {
            self.select();
        }
        self.revise();
        if matches!(command, TransportCommand::Pause)
            || (!paused && matches!(command, TransportCommand::PlayPause))
        {
            self.pause_revision = self.video_revision;
            self.pause_target = Some((target.into(), Instant::now()));
        } else if matches!(
            command,
            TransportCommand::PlayPause | TransportCommand::Play | TransportCommand::Stop
        ) {
            self.pause_target = None;
        }
    }

    pub(crate) fn accept(&mut self, target: &str, paused: bool) -> bool {
        let Some((id, at)) = &self.pause_target else {
            return true;
        };
        if id != target {
            return true;
        }
        if paused || at.elapsed() >= CONFIRM {
            self.pause_target = None;
            return true;
        }
        false
    }

    pub(crate) fn finish_pause(&mut self, target: &str, revision: u64) {
        if self.pause_revision == revision
            && self
                .pause_target
                .as_ref()
                .is_some_and(|(id, _)| id == target)
        {
            self.pause_target = None;
        }
    }

    pub(crate) fn new_video(&mut self) {
        self.revise();
        self.pause_target = None;
        self.video = Progress::default();
    }
}

pub(crate) fn slides_own_playback(ui: &Ui) -> bool {
    let slides = &ui.immich.slideshow;
    slides.active && (slides.auto_advance || !slides.target_id.is_empty())
}

pub(crate) fn native(remote: &RemoteState) -> bool {
    let id = &remote.target_id;
    remote.active && !id.is_empty() && !id.starts_with("cc:") && !id.starts_with("ap:")
}

pub(crate) fn poll_due(
    remote: &RemoteState,
    foreground: bool,
    elapsed: Duration,
    interval: Duration,
) -> bool {
    native(remote)
        && elapsed
            >= if foreground {
                interval
            } else {
                Duration::from_secs(30)
            }
}

impl Runtime {
    pub(crate) fn video_owned(&self) -> bool {
        self.ui.cast_video.active
            || self.ui.plex.remote.active
            || self.ui.jf.remote.active
            || slides_own_playback(&self.ui)
            || self.ui.immich.video_target.is_some()
            || self.video_cast.has_target()
    }

    fn audio_service(&self) -> &'static str {
        match self.model.current() {
            Some(t) if t.is_spotify() => "Spotify",
            Some(t) if t.is_navidrome() => "Navidrome",
            Some(t) if t.is_audiobookshelf() => "Audiobookshelf",
            Some(t) if t.is_radio() && self.radio_current.as_ref().is_some_and(|s| s.subwave) => {
                "Subwave"
            }
            Some(t) if t.is_radio() => "Radio",
            Some(t) if t.book => "Audiobooks",
            Some(t) if t.is_video() => "Video",
            _ => "Music",
        }
    }

    pub(crate) fn record_hold(&mut self, service: &'static str, state: &'static str, cast: bool) {
        self.record_media_hold(service, state, cast, false);
    }

    fn record_media_hold(
        &mut self,
        service: &'static str,
        state: &'static str,
        cast: bool,
        video: bool,
    ) {
        let key = (service, state, cast);
        let now = Instant::now();
        let same = self.watch.last_log == Some(key);
        if same
            && (state == "idle"
                || self
                    .watch
                    .last_sample
                    .is_some_and(|at| at.elapsed() < Duration::from_secs(60)))
        {
            return;
        }
        let previous = self.watch.last_log;
        let elapsed = self.watch.log_since.map_or(0, |at| at.elapsed().as_secs());
        if !same {
            self.watch.log_since = Some(now);
        }
        self.watch.last_sample = Some(now);
        self.watch.last_log = Some(key);
        let duration = if same || matches!(state, "stalled" | "detached") {
            elapsed
        } else {
            0
        };
        let progress = if video {
            &self.watch.video
        } else {
            &self.watch.audio
        };
        if state != "idle" {
            self.ui.playback_hold = Some(timed_description(service, state, cast, duration));
            if self.model.screen == Screen::Battery {
                self.dirty.mark_render();
            }
        }
        let (output, position) = if video {
            let slide = &self.ui.immich.slideshow;
            if slide.active {
                (receiver_output(&slide.target_id), None)
            } else if let Some(remote) = [&self.ui.plex.remote, &self.ui.jf.remote]
                .into_iter()
                .find(|r| native(r))
            {
                ("companion", Some(remote.position_ticks / 10_000))
            } else {
                (
                    self.video_cast_active_target()
                        .as_deref()
                        .map_or("receiver", receiver_output),
                    Some(self.video_cast.position_ms),
                )
            }
        } else {
            let route = if self.remote.is_some() {
                "Chromecast"
            } else if cast {
                "AirPlay"
            } else if matches!(self.model.output, AudioOutput::Bluetooth(_)) {
                "Bluetooth"
            } else {
                "local"
            };
            (route, Some(self.model.position_ms))
        };
        self.log.emit(
            Level::Info,
            "power",
            "playback_hold",
            "Playback sleep blocker changed",
            None,
            json!({
                "service":service, "state":state, "casting":cast,
                "duration_s":duration, "previous":previous, "previous_duration_s":elapsed,
                "spotifyd":self.watch.spotify_state, "position_ms":position,
                "unverified_s":progress.unverified.map(|(at,_,_)|at.elapsed().as_secs()),
                "last_progress_s":progress.observed.map(|at|at.elapsed().as_secs()),
                "screen_off":self.model.screen_off, "output":output
            }),
        );
    }

    pub(crate) fn timeout_log(&self, reason: &str, seconds: u64) {
        self.log.emit(
            Level::Warn,
            "power",
            "playback_timeout",
            "Playback recovery expired",
            None,
            json!({"reason":reason,"limit_s":seconds}),
        );
    }
    pub(crate) fn expire_audio(&mut self) {
        let cast = self.casting() || matches!(self.model.output, AudioOutput::AirPlay(_));
        self.record_hold(self.audio_service(), "stalled", cast);
        self.pause();
        self.release_hold();
        if cast {
            self.set_cast_target(reborn_core::CastTarget::ThisPlayer);
        }
        self.watch.audio = Progress::default();
    }

    pub(crate) fn check_playback_progress(&mut self) {
        let now = Instant::now();
        if self.watch.audio_generation != self.model.generation {
            self.watch.audio_generation = self.model.generation;
            self.watch.audio = Progress::default();
        }
        let buffering = self.model.playback == PlaybackState::Buffering;
        let audio = buffering || self.model.playback == PlaybackState::Playing;
        let cast = self.casting() || matches!(self.model.output, AudioOutput::AirPlay(_));
        if self.watch.audio.audio_expired(audio, buffering, now) {
            if let Some(limit) = self
                .watch
                .audio
                .unverified_limit(now)
                .filter(|_| !buffering)
            {
                self.timeout_log("unverified radio", limit.as_secs());
                if self.remote.is_some() && self.model.current().is_some_and(Track::is_radio) {
                    self.record_hold(self.audio_service(), "detached", true);
                    self.release_direct_radio();
                    self.watch.audio = Progress::default();
                    self.ui.flash("Radio controls disconnected");
                    return;
                }
            } else if self
                .watch
                .audio
                .recovery
                .is_some_and(|at| at.elapsed() >= RECOVERY)
            {
                self.timeout_log("audio recovery", RECOVERY.as_secs())
            } else if buffering {
                self.timeout_log("buffering", START.as_secs())
            } else {
                self.timeout_log("audio progress", STALL.as_secs())
            }
            self.expire_audio();
            self.ui.flash("Playback stalled. Press Play to retry");
            return;
        }

        let slide = &self.ui.immich.slideshow;
        let slides = slide.active && slide.auto_advance && slide.assets.len() > 1 && !slide.paused;
        let plex = &self.ui.plex.remote;
        let jf = &self.ui.jf.remote;
        let service = if plex.active {
            "Plex"
        } else if jf.active {
            "Jellyfin"
        } else if slide.active || self.ui.immich.video_target.is_some() {
            "Immich"
        } else {
            self.video_cast.service_name()
        };
        let video = (self.ui.cast_video.active && !self.ui.cast_video.paused)
            || (plex.active && !plex.paused)
            || (jf.active && !jf.paused)
            || slides
            || self.video_cast.playing_video()
            || (self.ui.immich.video_target.is_some() && !self.video_cast.has_target());
        if !slides && self.watch.video_epoch != self.video_cast.epoch {
            self.watch.video_epoch = self.video_cast.epoch;
            self.watch.video = Progress::default();
        }
        let remote_output = !slides || !slide.target_id.is_empty();
        let limit = if slides {
            STALL.saturating_add(Duration::from_secs(slide.interval_secs))
        } else {
            STALL
        };
        if self
            .watch
            .video
            .expired(video && !self.airplay_pin.video_pending(), now, limit)
        {
            self.timeout_log(
                if slides {
                    "slideshow"
                } else {
                    "receiver progress"
                },
                self.watch
                    .video
                    .unverified_limit(now)
                    .unwrap_or(limit)
                    .as_secs(),
            );
            self.record_media_hold(service, "stalled", remote_output, true);
            // A native companion may have taken over locally. Detach its stale
            // controls without sending Stop to an independently playing TV.
            if native(&self.ui.plex.remote) {
                self.ui.plex.remote = Default::default();
            }
            if native(&self.ui.jf.remote) {
                self.ui.jf.remote = Default::default();
            }
            if self.ui.immich.slideshow.active || self.ui.immich.video_target.is_some() {
                self.immich_detach(true);
            }
            self.stop_other_casts_for(crate::video_cast::CastOwner::Music, None);
            self.ui.video_output = None;
            self.watch.new_video();
            self.ui.flash("Cast stalled. Select the receiver again");
            self.dirty.mark_both();
            self.checkpoint();
        } else if video {
            self.record_media_hold(
                service,
                if slides { "slideshow" } else { "casting" },
                remote_output,
                true,
            );
        } else if audio {
            self.record_hold(
                self.audio_service(),
                if buffering { "buffering" } else { "playing" },
                cast,
            );
        } else if self
            .watch
            .last_log
            .is_some_and(|(_, state, _)| state != "idle")
        {
            self.record_hold("None", "idle", false);
        }
    }
}

fn receiver_output(id: &str) -> &'static str {
    if id.is_empty() {
        "local"
    } else if id.starts_with("ap:") {
        "AirPlay"
    } else if id.starts_with("cc:") {
        "Chromecast"
    } else {
        "companion"
    }
}

fn timed_description(service: &str, state: &str, cast: bool, seconds: u64) -> String {
    let label = description(service, state, cast);
    if seconds >= 60 {
        format!("{label} · {}m", seconds / 60)
    } else {
        label
    }
}

fn description(service: &str, state: &str, cast: bool) -> String {
    let mode = if cast && state != "casting" {
        "cast "
    } else {
        ""
    };
    format!("{service} · {mode}{state}")
}

// Reuse the existing rotated log. Read a bounded tail once, on demand.
// Never attribute a different boot's last activity to this one.
pub(crate) fn previous_hold(dir: &std::path::Path, boot: &str) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    ["reborn-current.jsonl", "reborn-previous-1.jsonl"]
        .into_iter()
        .find_map(|name| {
            let mut file = std::fs::File::open(dir.join(name)).ok()?;
            let limit = 256 * 1024;
            let start = file.metadata().ok()?.len().saturating_sub(limit);
            file.seek(SeekFrom::Start(start)).ok()?;
            let mut tail = Vec::new();
            file.take(limit).read_to_end(&mut tail).ok()?;
            logged_hold(&tail, boot)
        })
}

#[derive(serde::Deserialize)]
struct HoldEntry {
    event: String,
    boot_id: String,
    fields: HoldFields,
}

#[derive(serde::Deserialize)]
struct HoldFields {
    service: String,
    state: String,
    casting: bool,
    #[serde(default)]
    duration_s: u64,
}

fn logged_hold(bytes: &[u8], boot: &str) -> Option<String> {
    bytes.rsplit(|b| *b == b'\n').find_map(|line| {
        if !std::str::from_utf8(line).ok()?.contains("playback_hold") {
            return None;
        }
        let entry: HoldEntry = serde_json::from_slice(line).ok()?;
        let fields = entry.fields;
        if entry.event != "playback_hold" || entry.boot_id != boot || fields.state == "idle" {
            return None;
        }
        Some(timed_description(
            &fields.service,
            &fields.state,
            fields.casting,
            fields.duration_s,
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overnight_audio_and_receiver_progress_survive_but_heartbeats_do_not() {
        let mut live = Progress::default();
        let mut book = Progress::default();
        let mut stuck = Progress::default();
        let start = Instant::now();
        for minute in 0..900 {
            let now = start + Duration::from_secs(minute * 60);
            live.pulse(now);
            book.position(minute * 60000, now);
            stuck.position(5200, now);
            assert!(!live.expired(true, now, STALL));
            assert!(!book.expired(true, now, STALL));
            assert_eq!(stuck.expired(true, now, STALL), minute >= 2);
        }
    }

    #[test]
    fn no_first_frame_expires_and_a_new_start_gets_its_own_budget() {
        let mut timer = Progress::default();
        let start = Instant::now();
        assert!(!timer.expired(true, start, START));
        assert!(timer.expired(true, start + START, START));
        assert!(!timer.expired(false, start + START, START));
        assert!(!timer.expired(true, start + STALL, START));
    }

    #[test]
    fn pause_ignores_running_replies_until_confirmed_or_superseded() {
        let mut watch = Watch::default();
        watch.command("cc:tv", &TransportCommand::Pause, false);
        assert!(!watch.accept("cc:tv", false));
        assert!(watch.accept("cc:tv", true));
        assert!(watch.accept("cc:tv", false));
        watch.command("ap:tv", &TransportCommand::PlayPause, false);
        assert!(!watch.accept("ap:tv", false));
        watch.command("ap:tv", &TransportCommand::Play, true);
        assert!(watch.accept("ap:tv", false));
        watch.command("client", &TransportCommand::Pause, false);
        watch.new_video();
        assert!(watch.accept("client", false));
    }

    #[test]
    fn buffering_gets_a_fresh_budget_without_unlimited_restarts() {
        let mut p = Progress::default();
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        assert!(!p.audio_expired(true, false, start));
        assert!(!p.audio_expired(true, true, at(95)));
        assert!(!p.audio_expired(true, false, at(160)));
        assert!(p.audio_expired(true, true, at(180)));
        assert!(!p.audio_expired(false, false, at(181)));
        for i in 0..600 {
            let now = at(182 + i * 60);
            p.position(i * 60000, now);
            assert!(!p.audio_expired(true, false, now));
        }
    }

    #[test]
    fn replacement_and_unrelated_replies_cannot_acknowledge_pause() {
        let mut w = Watch::default();
        let book = w.select();
        w.select();
        w.new_video();
        assert_ne!(book, w.selection);
        w.command("tv", &TransportCommand::Pause, false);
        let previous = w.video_revision;
        w.new_video();
        w.command("tv", &TransportCommand::Pause, false);
        w.finish_pause("tv", previous);
        assert!(!w.accept("tv", false));
        w.command("tv", &TransportCommand::SeekTicks(2000), true);
        w.finish_pause("tv", w.video_revision);
        assert!(!w.accept("tv", false));
        assert!(w.accept("tv", true));
    }

    #[test]
    fn clockless_status_has_a_budget_and_real_progress_renews_it() {
        let mut w = Watch::default();
        let start = Instant::now();
        for i in 0..=60 {
            let now = start + Duration::from_secs(i * 60);
            w.audio.clockless(now, true);
            w.video.clockless(now, false);
            assert_eq!(w.audio.audio_expired(true, false, now), i == 60);
            assert_eq!(w.video.expired(true, now, STALL), i >= 5);
        }
        let now = start + Duration::from_secs(3601);
        w.audio.position(4000, now);
        assert!(!w.audio.audio_expired(true, false, now));
        w.video.clockless(now, false);
        assert!(w.video.expired(true, now + STALL, STALL));
        assert!(!w.video.expired(false, now + STALL, STALL));
    }

    #[test]
    fn backwards_oscillation_expires_but_a_real_rewind_recovers() {
        let start = Instant::now();
        let mut p = Progress::default();
        for i in 0..900 {
            let now = start + Duration::from_secs(i * 30);
            p.position(if i % 2 == 0 { 10000 } else { 6000 }, now);
            assert_eq!(p.expired(true, now, STALL), i >= 4);
        }
        let mut p = Progress::default();
        p.position(600_000, start);
        for i in 1..20 {
            let now = start + Duration::from_secs(i * 30);
            p.position(i * 10000, now);
            assert!(!p.expired(true, now, STALL));
        }
    }

    #[test]
    fn clockless_radio_gets_time_to_rebuffer_after_a_long_broadcast() {
        let mut p = Progress::default();
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        assert!(!p.audio_expired(true, true, start));
        for i in 1..=300 {
            p.clockless(at(i), true);
            assert!(!p.audio_expired(true, false, at(i)));
        }
        assert!(!p.audio_expired(true, true, at(301)));
        assert!(!p.audio_expired(true, true, at(390)));
        assert!(p.audio_expired(true, true, at(391)));
    }

    #[test]
    fn resume_supersedes_pending_book_but_pause_does_not() {
        let mut w = Watch::default();
        let book = w.select();
        w.command("tv", &TransportCommand::Pause, false);
        assert_eq!(book, w.selection);
        w.command("tv", &TransportCommand::Play, true);
        assert_ne!(book, w.selection);
        let next = w.select();
        w.command("tv", &TransportCommand::PlayPause, true);
        assert_ne!(next, w.selection);
    }

    #[test]
    fn jitter_does_not_mask_a_stall() {
        let mut p = Progress::default();
        let start = Instant::now();
        p.position(5000, start);
        p.position(4999, start + Duration::from_secs(60));
        p.position(5000, start + STALL);
        assert!(p.expired(true, start + STALL, STALL));
    }

    #[test]
    fn refused_or_unconfirmed_pause_reconciles_with_remote() {
        let mut w = Watch::default();
        w.command("tv", &TransportCommand::Pause, false);
        w.finish_pause("other", w.video_revision);
        assert!(!w.accept("tv", false));
        w.finish_pause("tv", w.video_revision);
        assert!(w.accept("tv", false));
        w.pause_target = Some(("tv".into(), Instant::now() - CONFIRM));
        assert!(w.accept("tv", false));
    }

    #[test]
    fn only_native_companions_need_background_polls() {
        let mut remote = RemoteState {
            active: true,
            target_id: "client".into(),
            ..Default::default()
        };
        let normal = Duration::from_secs(3);
        assert!(poll_due(&remote, true, normal, normal));
        assert!(!poll_due(&remote, false, normal, normal));
        assert!(poll_due(&remote, false, Duration::from_secs(30), normal));
        for id in ["", "cc:tv", "ap:tv"] {
            remote.target_id = id.into();
            assert!(!poll_due(&remote, false, STALL, normal));
        }
    }

    #[test]
    fn previous_reason_survives_idle_and_another_boot() {
        let log = concat!(
            r#"{"event":"playback_hold","boot_id":"old","#,
            r#""fields":{"service":"Plex","state":"stalled","casting":true}}"#,
            "\n",
            r#"{"event":"playback_hold","boot_id":"old","fields":{"state":"idle"}}"#,
            "\n",
            r#"{"event":"playback_hold","boot_id":"new","#,
            r#""fields":{"service":"Music","state":"playing","casting":false,"duration_s":180}}"#
        )
        .as_bytes();
        assert_eq!(
            logged_hold(log, "new").as_deref(),
            Some("Music · playing · 3m")
        );
        assert_eq!(
            logged_hold(log, "old").as_deref(),
            Some("Plex · cast stalled")
        );
        assert_eq!(logged_hold(log, "absent"), None);
    }
}
