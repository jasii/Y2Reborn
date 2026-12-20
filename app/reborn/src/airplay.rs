//! The AirPlay output (1 and 2): the player decodes, applies the equalizer, ReplayGain and
//! crossfade, and sends the PCM to a receiver over RAOP (`reborn_platform::raop`).
//!
//! The connection to the receiver lives in a [`Link`], not in the sink: a sink is opened and
//! closed with every pause and stop, while the receiver stays connected for as long as it is the
//! output (a flush and a new stream would make it re-announce itself). The sink thread opens a
//! sink through the link; the runtime sets the receiver's volume through it and asks it whether
//! the receiver is still there.
use crate::*;
use reborn_audio::{AudioSink, Parameters, SinkSpec};
use reborn_core::{CastDevice, PcmFormat};
use reborn_platform::raop::airplay2 as two;
use reborn_platform::raop::{self, Pipe, Stream, Support, Target};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::{MutexGuard, PoisonError};

/// What the player says when a receiver wants a password.
pub(crate) const PASSWORD: &str = "This AirPlay device needs a password";

/// What a sink open says when the receiver wants a code typed first (AirPlay 2 pairing).
pub(crate) const PIN_NEEDED: &str = "AirPlay: needs a code";

/// What a sink open says when the receiver is gone.
const GONE: &str = "AirPlay receiver lost";

/// The previous video or audio session must finish before the next SETUP.
pub(crate) const RELEASE_LIMIT: Duration = Duration::from_secs(6);

/// A receiver's volume starts no higher than this, whatever the player's was: a speaker the
/// wheel never reached before should not start loud.
pub(crate) const START_VOLUME_CAP: u8 = 40;

/// How often the receiver is told where the song is.
const PROGRESS_EVERY: Duration = Duration::from_secs(5);

/// What an AirPlay 2 receiver is reached by, and what to try when AirPlay 2 does not work.
#[derive(Clone)]
pub(crate) struct TwoTarget {
    pub(crate) target: two::Target,
    metadata: Vec<(String, String)>,
    /// The receiver's RAOP service, when it has a usable one.
    pub(crate) fallback: Option<Target>,
}

/// Where a receiver is reached, by the protocol it is cast to with.
#[derive(Clone)]
pub(crate) enum Receiver {
    One(Target, Vec<(String, String)>),
    Two(TwoTarget),
}

impl Receiver {
    fn set_volume(&mut self, percent: u8) {
        match self {
            Receiver::One(target, _) => target.volume = percent,
            Receiver::Two(two) => {
                two.target.volume = percent;
                if let Some(one) = &mut two.fallback {
                    one.volume = percent;
                }
            }
        }
    }
}

/// A receiver the player is connected to, or about to be.
struct Session {
    /// Which `begin` made it: a connection that finishes for an older session is not this one's.
    generation: u64,
    device: CastDevice,
    target: Receiver,
    stream: Option<Arc<Stream>>,
    retries: std::collections::VecDeque<Instant>,
    /// The player's own volume, back when the cast ends.
    local_volume: u8,
    /// The output the music was on before the receiver.
    before: AudioOutput,
}

/// What a finished session leaves for the player to restore.
pub(crate) struct Ended {
    pub(crate) name: String,
    pub(crate) local_volume: u8,
    pub(crate) before: AudioOutput,
}

/// Writes the AirPlay 2 pairings to their file.
struct PairingWriter {
    pairings: Arc<Mutex<two::Store>>,
    notes: Arc<Mutex<Vec<String>>>,
}

impl PairingWriter {
    fn run(self) {
        let written = locked(&self.pairings).save();
        if let Err(error) = written {
            locked(&self.notes).push(format!("could not save the pairing: {error}"));
        }
    }
}

/// The receiver shared by the runtime and the sink thread.
#[derive(Clone)]
pub(crate) struct Link {
    session: Arc<Mutex<Option<Session>>>,
    /// The AirPlay 2 pairings, shared with the code entry that makes them.
    pairings: Arc<Mutex<two::Store>>,
    /// Things worth a log line that happened on the sink thread.
    notes: Arc<Mutex<Vec<String>>>,
    /// The number of the last session begun.
    generations: Arc<AtomicU64>,
    release: Arc<Mutex<Option<std::sync::mpsc::Receiver<()>>>>,
}

impl Default for Link {
    fn default() -> Link {
        Link::with_store(two::Store::at(std::path::PathBuf::new()))
    }
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// At most three restarts in a rolling minute, never a tight restart loop.
fn allow_restart(retries: &mut std::collections::VecDeque<Instant>, now: Instant) -> bool {
    retries.retain(|at| now.saturating_duration_since(*at) < Duration::from_secs(60));
    if retries.len() >= 3
        || retries
            .back()
            .is_some_and(|at| now.saturating_duration_since(*at) < Duration::from_secs(5))
    {
        return false;
    }
    retries.push_back(now);
    true
}

impl Link {
    /// A link that keeps AirPlay 2 pairings under `root`.
    pub(crate) fn at(root: &Path) -> Link {
        Link::with_store(two::Store::load(root))
    }

    fn with_store(store: two::Store) -> Link {
        Link {
            session: Arc::default(),
            pairings: Arc::new(Mutex::new(store)),
            notes: Arc::default(),
            generations: Arc::default(),
            release: Arc::default(),
        }
    }

    /// Keep the pairing made with the receiver `id`: it is known at once and written to the file
    /// on a thread of its own, so the player does not wait for the card. A failed write is said
    /// in the notes.
    pub(crate) fn keep_pairing(&self, id: &str, pairing: two::Pairing) {
        locked(&self.pairings).put(id, pairing);
        let writer = PairingWriter {
            pairings: Arc::clone(&self.pairings),
            notes: Arc::clone(&self.notes),
        };
        let started = std::thread::Builder::new()
            .name("airplay-pairings".into())
            .spawn(move || writer.run());
        if let Err(error) = started {
            locked(&self.notes).push(format!("could not save the pairing: {error}"));
        }
    }

    pub(crate) fn pairing(&self, id: &str) -> Option<two::Pairing> {
        locked(&self.pairings).get(id).cloned()
    }

    /// What the sink thread has to say, once.
    pub(crate) fn take_notes(&self) -> Vec<String> {
        std::mem::take(&mut *locked(&self.notes))
    }

    /// The receiver and its AirPlay 2 address, while an AirPlay 2 receiver is the session.
    pub(crate) fn pairing_target(&self) -> Option<(CastDevice, two::Target)> {
        let session = locked(&self.session);
        let session = session.as_ref()?;
        match &session.target {
            Receiver::Two(two) => Some((session.device.clone(), two.target.clone())),
            Receiver::One(..) => None,
        }
    }

    /// The receiver `device` is the output from now on.
    pub(crate) fn begin(
        &self,
        device: CastDevice,
        target: Receiver,
        local_volume: u8,
        before: AudioOutput,
    ) {
        let generation = self.generations.fetch_add(1, AtomicOrdering::SeqCst) + 1;
        *locked(&self.session) = Some(Session {
            generation,
            device,
            target,
            stream: None,
            retries: Default::default(),
            local_volume,
            before,
        });
    }

    /// The receiver is no longer the output: the session ends there and what to restore is
    /// returned.
    pub(crate) fn end(&self) -> Option<Ended> {
        let session = locked(&self.session).take()?;
        if let Some(stream) = &session.stream {
            if let Some(done) = stream.close_for_handoff() {
                self.after_release(done);
            }
        }
        Some(Ended {
            name: session.device.name,
            local_volume: session.local_volume,
            before: session.before,
        })
    }

    pub(crate) fn release_stream(&self) {
        // Invalidate a real-time connection still opening for the previous track.
        let stream = locked(&self.session).as_mut().and_then(|s| {
            s.generation = self.generations.fetch_add(1, AtomicOrdering::SeqCst) + 1;
            s.stream.take()
        });
        if let Some(done) = stream.and_then(|s| s.close_for_handoff()) {
            self.after_release(done);
        }
    }

    pub(crate) fn after_release(&self, done: std::sync::mpsc::Receiver<()>) {
        *locked(&self.release) = Some(done);
    }

    pub(crate) fn take_release(&self) -> Option<std::sync::mpsc::Receiver<()>> {
        locked(&self.release).take()
    }

    /// The id of the receiver that is the output.
    pub(crate) fn streaming(&self) -> bool {
        locked(&self.session)
            .as_ref()
            .is_some_and(|s| s.stream.is_some())
    }

    pub(crate) fn id(&self) -> Option<String> {
        locked(&self.session)
            .as_ref()
            .map(|session| session.device.id.clone())
    }

    /// The receiver and the volume the player had before it, while a session runs.
    pub(crate) fn device(&self) -> Option<CastDevice> {
        locked(&self.session)
            .as_ref()
            .map(|session| session.device.clone())
    }

    /// The player's own volume, while a session runs.
    pub(crate) fn local_volume(&self) -> Option<u8> {
        locked(&self.session)
            .as_ref()
            .map(|session| session.local_volume)
    }

    /// The wheel: the receiver's volume, 0 to 100 (a receiver not connected yet starts at it).
    pub(crate) fn set_volume(&self, percent: u8) {
        if let Some(session) = locked(&self.session).as_mut() {
            session.target.set_volume(percent);
            if let Some(stream) = &session.stream {
                stream.set_volume(percent);
            }
        }
    }

    /// Why the receiver is gone, once it is.
    pub(crate) fn lost(&self) -> Option<String> {
        let session = locked(&self.session);
        session.as_ref()?.stream.as_ref()?.lost()
    }

    // Keep the selected receiver and volume, but never reuse the failed
    // control connection. Bound repeated losses on an unstable link.
    fn prepare_retry(&self) -> bool {
        let mut guard = locked(&self.session);
        let Some(session) = guard.as_mut() else {
            return false;
        };
        if !session
            .stream
            .as_ref()
            .is_some_and(|stream| stream.retryable_loss())
            || !allow_restart(&mut session.retries, Instant::now())
        {
            return false;
        }
        session.stream = None;
        true
    }

    /// Tell the receiver where the song is.
    fn progress(&self, position_ms: u64, duration_ms: u64) {
        if let Some(stream) = locked(&self.session)
            .as_ref()
            .and_then(|session| session.stream.clone())
        {
            stream.progress(position_ms, duration_ms);
        }
    }

    fn wait_for_release(&self, generation: u64, limit: Duration) -> Result<(), String> {
        let Some(done) = self.take_release() else {
            return Ok(());
        };
        let result = done.recv_timeout(limit);
        if locked(&self.session)
            .as_ref()
            .is_none_or(|s| s.generation != generation)
        {
            return Err(GONE.into());
        }
        if matches!(result, Err(std::sync::mpsc::RecvTimeoutError::Timeout)) {
            // Never replace a newer handoff with an older release barrier.
            locked(&self.release).get_or_insert(done);
            return Err("AirPlay: previous session still closing".into());
        }
        Ok(())
    }

    /// A sink on the receiver, connecting first when there is no connection yet. Runs on the
    /// sink thread: connecting takes a second or two.
    pub(crate) fn open(&self) -> Result<AirPlaySink, String> {
        // A seek may reopen the sink before the UI observes a broken link.
        // Retire it under the same restart budget as the normal recovery path.
        self.prepare_retry();
        let (id, generation, target, existing) = {
            let session = locked(&self.session);
            let session = session.as_ref().ok_or("AirPlay is not the output")?;
            (
                session.device.id.clone(),
                session.generation,
                session.target.clone(),
                session.stream.clone(),
            )
        };
        let stream = match existing {
            Some(stream) if stream.lost().is_none() => stream,
            Some(_) => return Err(GONE.into()),
            None => {
                self.wait_for_release(generation, RELEASE_LIMIT)?;
                let stream = Arc::new(match &target {
                    Receiver::One(one, _) => connect_one(one)?,
                    Receiver::Two(two) => self.connect_two(&id, two)?,
                });
                // The receiver may have been switched while this connected: the stream belongs to
                // the session it was made for (same receiver, same `begin`) or to none.
                match locked(&self.session).as_mut() {
                    Some(session)
                        if session.generation == generation && session.device.id == id =>
                    {
                        stream.configure_metadata(match &session.target {
                            Receiver::One(_, md) => md,
                            Receiver::Two(two) => &two.metadata,
                        });
                        session.stream = Some(stream.clone());
                    }
                    _ => {
                        stream.close();
                        return Err("AirPlay is not the output".into());
                    }
                }
                stream
            }
        };
        Ok(AirPlaySink {
            pipe: stream.pipe(),
            name: locked(&self.session)
                .as_ref()
                .map(|session| session.device.name.clone())
                .unwrap_or_default(),
            latency_ms: stream.latency_ms(),
        })
    }
}

fn connect_one(target: &Target) -> Result<Stream, String> {
    raop::connect(target).map_err(|error| match error {
        raop::Error::Password => PASSWORD.to_owned(),
        other => format!("AirPlay: {}", other.text()),
    })
}

impl Link {
    /// An AirPlay 2 session with the receiver `id`: its kept pairing, else transient pairing;
    /// a receiver that wants a code says so ([`PIN_NEEDED`]); any other failure falls back to
    /// AirPlay 1 when the receiver has it.
    fn connect_two(&self, id: &str, two: &TwoTarget) -> Result<Stream, String> {
        let pairing = self.pairing(id);
        match two::connect(&two.target, pairing.as_ref()) {
            Ok(stream) => Ok(stream),
            Err(two::Error::PinNeeded) => Err(PIN_NEEDED.into()),
            Err(two::Error::Unpaired) => {
                // The receiver forgot us (or never knew us): the kept pairing is no use.
                let _ = locked(&self.pairings).remove(id);
                Err(PIN_NEEDED.into())
            }
            Err(
                error @ (two::Error::Busy
                | two::Error::PairingRefused
                | two::Error::Refused {
                    status: 401 | 403, ..
                }),
            ) => Err(format!("AirPlay: {}", error.text())),
            Err(error) => match &two.fallback {
                Some(one) => {
                    locked(&self.notes).push(format!(
                        "AirPlay 2 failed ({}); using AirPlay 1",
                        error.text()
                    ));
                    connect_one(one).map_err(|fallback| {
                        format!(
                            "AirPlay: {} (legacy fallback failed: {fallback})",
                            error.text()
                        )
                    })
                }
                None => Err(format!("AirPlay: {}", error.text())),
            },
        }
    }
}

/// Whether a failed start was the receiver's: it is left, since it cannot be reached.
pub(crate) fn receiver_error(error: &str) -> bool {
    error == PASSWORD || error == GONE || error.starts_with("AirPlay: ")
}

/// One song's PCM on its way to the receiver.
pub(crate) struct AirPlaySink {
    pipe: Pipe,
    name: String,
    latency_ms: u64,
}

impl AudioSink for AirPlaySink {
    fn parameters(&self) -> Parameters {
        Parameters {
            rate: reborn_audio::WIRED_RATE,
            period: 352,
            buffer: (self.latency_ms * u64::from(reborn_audio::WIRED_RATE) / 1000) as u32,
            format: PcmFormat::S16LE,
            channels: 2,
            device: format!("airplay:{}", self.name),
            ..Parameters::default()
        }
    }

    fn write(&mut self, pcm: &[u8]) -> Result<usize, String> {
        self.pipe.write(pcm)
    }

    fn discard(&mut self) -> Result<(), String> {
        self.pipe.discard();
        Ok(())
    }

    /// What was written and is not heard yet: the pipe's queue and the receiver's buffer.
    fn delay(&self) -> u64 {
        self.pipe.delay()
    }

    fn pause(&mut self, on: bool) -> Result<(), String> {
        self.pipe.pause(on);
        Ok(())
    }

    /// The receiver applies the volume (`Link::set_volume`): the PCM is not scaled by it.
    fn applies_volume(&self) -> bool {
        true
    }
}

/// The sink spec of the receiver `id`.
pub(crate) fn spec(id: &str) -> SinkSpec {
    SinkSpec::airplay(id)
}

/// The target of a scanned receiver, or why it cannot be used.
pub(crate) fn target_of(
    found: &reborn_platform::cast_discovery::CastDevice,
    volume: u8,
) -> Result<Receiver, &'static str> {
    use reborn_platform::cast_discovery::Kind;
    let metadata = found
        .txt
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("md"))
        .cloned()
        .collect();
    if found.kind == Kind::AirPlay2 {
        if Support::of(&found.txt).password {
            return Err(PASSWORD);
        }
        let fallback = found.raop_port.and_then(|port| {
            let support = Support::of(&found.txt);
            (support.clear || support.rsa).then_some(Target {
                address: found.address,
                port,
                support,
                volume,
            })
        });
        return Ok(Receiver::Two(TwoTarget {
            metadata,
            target: two::Target {
                address: found.address,
                port: found.port,
                volume,
            },
            fallback,
        }));
    }
    let support = Support::of(&found.txt);
    if support.password {
        return Err(PASSWORD);
    }
    if !support.clear && !support.rsa {
        return Err("That AirPlay device can't be used");
    }
    Ok(Receiver::One(
        Target {
            address: found.address,
            port: found.port,
            support,
            volume,
        },
        metadata,
    ))
}

impl Runtime {
    /// The receiver is the target: the output moves to it, the volume is the receiver's.
    pub(crate) fn airplay_begin(
        &mut self,
        device: CastDevice,
        target: Receiver,
        loading: bool,
    ) -> Result<(), String> {
        self.leave_url_audio();
        let previous = self.airplay.end();
        let (local_volume, before) = match previous {
            Some(ended) => (ended.local_volume, ended.before),
            None => (self.model.settings.volume, self.model.output.clone()),
        };
        let id = device.id.clone();
        self.airplay
            .begin(device.clone(), target, local_volume, before);
        let volume = local_volume.min(START_VOLUME_CAP);
        self.model.settings.volume = volume;
        self.airplay.set_volume(volume);
        self.model.cast_target = reborn_core::CastTarget::of(device);
        self.switch_output(AudioOutput::AirPlay(id), loading)?;
        self.playback.set_volume(self.sink_volume());
        Ok(())
    }

    /// The music is back on This Player: the volume is the player's again and the output is the
    /// automatic choice it had (headphones that are still there, else the jack). Where music
    /// plays on, it plays on there from where it was.
    pub(crate) fn airplay_leave(&mut self) -> Result<Option<String>, String> {
        self.leave_airplay_output(false)
    }

    pub(crate) fn leave_airplay_output(&mut self, loading: bool) -> Result<Option<String>, String> {
        self.leave_url_audio();
        let Some(ended) = self.airplay.end() else {
            return Ok(None);
        };
        self.model.settings.volume = ended.local_volume;
        self.dirty.mark_persistence();
        if matches!(
            self.model.cast_target,
            reborn_core::CastTarget::AirPlay1(_) | reborn_core::CastTarget::AirPlay2(_)
        ) {
            self.model.cast_target = reborn_core::CastTarget::ThisPlayer;
        }
        if matches!(self.model.output, AudioOutput::AirPlay(_)) {
            let out = match ended.before {
                AudioOutput::Bluetooth(address)
                    if self.bt_state.playback_rate(&address).is_ok() =>
                {
                    AudioOutput::Bluetooth(address)
                }
                _ => AudioOutput::Wired,
            };
            self.switch_output(out, loading)?;
        }
        self.playback.set_volume(self.sink_volume());
        self.dirty.mark_both();
        Ok(Some(ended.name))
    }

    /// Once per tick: a receiver that went ends the cast, and the receiver is told where the
    /// song is. A session whose output is no longer the receiver (the headphones took over, a
    /// start that failed was rolled back) ends too.
    pub(crate) fn airplay_tick(&mut self) {
        self.airplay_pin_poll();
        for note in self.airplay.take_notes() {
            self.log.emit(
                Level::Info,
                "cast",
                "airplay_fallback",
                &note,
                None,
                json!({}),
            );
        }
        let Some(id) = self.airplay.id() else {
            return;
        };
        if !matches!(&self.model.output, AudioOutput::AirPlay(out) if *out == id)
            && self.pending_reconfiguration.is_none()
        {
            self.leave_url_audio();
            if let Some(ended) = self.airplay.end() {
                self.model.settings.volume = ended.local_volume;
                self.model.cast_target = reborn_core::CastTarget::ThisPlayer;
                self.playback.set_volume(self.sink_volume());
                self.dirty.mark_both();
            }
            return;
        }
        if let Some(why) = self.airplay.lost() {
            self.airplay_network_summary();
            if matches!(
                self.model.playback,
                PlaybackState::Playing | PlaybackState::Buffering | PlaybackState::Paused
            ) && !self.casting()
                && !self.video_cast.has_target()
                && matches!(&self.model.output, AudioOutput::AirPlay(out) if *out == id)
                && self.ui.online()
                && self.airplay.prepare_retry()
            {
                self.airplay_progress = None;
                // The settled seek (or an opening sink) already owns the next
                // load. A paused track should only reconnect on explicit Play.
                if self.seek_until.is_some() || self.pending_reconfiguration.is_some() {
                    return;
                }
                if self.model.playback == PlaybackState::Paused {
                    self.release_hold();
                    return;
                }
                self.pause();
                self.release_hold();
                self.cast_network_event("airplay_restart");
                self.ui.flash("Reconnecting to AirPlay…");
                if self.with_model_action(|runtime| runtime.load()).is_ok() {
                    return;
                }
            }
            self.airplay_lost(&why);
            return;
        }
        let playing = self.model.playback == PlaybackState::Playing;
        if !playing && self.model.playback != PlaybackState::Paused {
            return;
        }
        self.publish_airplay_track();
        let Some(track) = self.model.current().filter(|t| !t.is_radio()) else {
            return;
        };
        let entry =
            crate::runtime::art_owner_of(&self.model).map_or(track.id as u64, |(id, _)| id.0);
        let pos = self.model.position_ms;
        let due = self
            .airplay_progress
            .is_none_or(|(at, old, last, was_playing)| {
                old != entry
                    || playing != was_playing
                    || if playing {
                        at.elapsed() >= PROGRESS_EVERY
                    } else {
                        last != pos
                    }
            });
        if due && self.seek_until.is_none() {
            self.airplay.progress(pos, track.duration_ms);
            self.airplay_progress = Some((Instant::now(), entry, pos, playing));
        }
    }

    fn airplay_network_summary(&self) {
        let counts = locked(&self.airplay.session).as_ref().and_then(|session| {
            session
                .stream
                .as_ref()
                .map(|stream| (stream.network_counts(), stream.recovery_details()))
        });
        if let Some(((errors, requested, resent, truncated), (missing, operation, control_ms))) =
            counts
        {
            self.log.emit(
                Level::Warn,
                "cast",
                "airplay_network",
                "AirPlay packet counts at connection loss",
                None,
                json!({"send_errors":errors, "requested":requested, "resent":resent,
                       "truncated":truncated, "missing":missing, "operation":operation,
                       "control_ms":control_ms, "network":self.cast_network_snapshot(),
                       "screen_off":self.model.screen_off}),
            );
        }
    }

    fn publish_airplay_track(&self) {
        let Some(track) = self.model.current() else {
            return;
        };
        let stream = locked(&self.airplay.session)
            .as_ref()
            .and_then(|s| s.stream.clone());
        let Some(stream) = stream else { return };
        let owner = crate::runtime::art_owner_of(&self.model);
        let art = (self.art && crate::runtime::keeps_art(self.art_owner, owner)).then_some((
            self.art_square.as_slice(),
            reborn_graphics::ART_SIZE,
            self.art_revision,
        ));
        let entry = owner.map_or(track.id as u64, |(id, _)| id.0);
        let artist = if track.artist.is_empty() {
            &track.album_artist
        } else {
            &track.artist
        };
        if let Some((book, part)) = self.model.book_part() {
            let title = book
                .chapter_at(part, self.model.position_ms)
                .and_then(|i| book.chapters.get(i))
                .map(|c| c.title.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(&book.title);
            let author = if book.author.is_empty() {
                artist
            } else {
                &book.author
            };
            stream.now_playing_revision(entry, title, author, &book.title, art);
        } else {
            stream.now_playing_revision(entry, &track.title, artist, &track.album, art);
        }
    }

    /// The receiver went: This Player, paused where it was, and a word about it.
    pub(crate) fn airplay_lost(&mut self, why: &str) {
        let name = self.airplay.device().map(|device| device.name);
        self.log.emit(
            Level::Warn,
            "cast",
            "airplay_lost",
            why,
            None,
            json!({"name":name}),
        );
        self.pause();
        self.release_hold();
        if let Err(error) = self.airplay_leave() {
            self.fail("cast", error);
        }
        self.model.playback = PlaybackState::Paused;
        if let Some(name) = name {
            self.ui.flash(format!("Lost connection to {name}"));
        }
        self.dirty.mark_both();
        self.checkpoint();
    }

    /// A start on the receiver failed: the player leaves it and says why.
    pub(crate) fn airplay_start_failed(&mut self, error: &str) {
        let name = self.airplay.device().map(|device| device.name);
        let pairing = self.airplay.pairing_target();
        let on_receiver = matches!(self.model.output, AudioOutput::AirPlay(_));
        self.release_hold();
        if let Err(error) = self.airplay_leave() {
            self.fail("cast", error);
        }
        if on_receiver {
            self.spotify_pause();
            self.model.playback = PlaybackState::Paused;
        }
        if let (PIN_NEEDED, Some((device, target))) = (error, pairing.clone()) {
            self.ui.flash(format!("{} wants a code", device.name));
            self.airplay_pin_start(device, target, "");
            self.dirty.mark_both();
            return;
        }
        self.ui.flash(if error == PASSWORD {
            PASSWORD.to_owned()
        } else if let (Some(words), Some(_)) = (error.strip_prefix("AirPlay: "), &pairing) {
            // AirPlay 2 says what went wrong in words (busy, pairing refused, timing).
            words.to_owned()
        } else {
            format!(
                "Can't reach {}",
                name.unwrap_or_else(|| "the receiver".into())
            )
        });
        self.dirty.mark_both();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reborn_platform::cast_discovery::{CastDevice as Found, Kind};
    use std::net::Ipv4Addr;

    fn found(txt: &[(&str, &str)]) -> Found {
        Found {
            id: "aabbccddeeff".into(),
            name: "Den".into(),
            kind: Kind::AirPlay1,
            address: Ipv4Addr::new(10, 0, 0, 9),
            port: 7000,
            raop_port: None,
            airplay_video: None,
            txt: txt
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
        }
    }

    fn device() -> CastDevice {
        CastDevice {
            id: "aabbccddeeff".into(),
            name: "Den".into(),
            kind: reborn_core::CastKind::AirPlay1,
        }
    }

    fn target(volume: u8) -> Receiver {
        target_of(&found(&[("et", "0,1")]), volume).expect("usable receiver")
    }

    #[test]
    fn a_receiver_with_a_password_is_refused_in_words() {
        assert_eq!(
            target_of(&found(&[("pw", "true")]), 30).err(),
            Some(PASSWORD)
        );
        assert_eq!(
            target_of(&found(&[("sf", "0x80")]), 30).err(),
            Some(PASSWORD)
        );
    }

    #[test]
    fn a_receiver_that_takes_neither_stream_kind_is_refused() {
        assert!(target_of(&found(&[("et", "4")]), 30).is_err());
        assert!(target_of(&found(&[("et", "0,1")]), 30).is_ok());
        assert!(target_of(&found(&[]), 30).is_ok());
    }

    #[test]
    fn the_target_starts_at_the_volume_given() {
        assert!(matches!(target(25), Receiver::One(one,_) if one.volume == 25));
    }

    fn two_found(raop_port: Option<u16>, txt: &[(&str, &str)]) -> Found {
        Found {
            kind: Kind::AirPlay2,
            port: 7000,
            raop_port,
            ..found(txt)
        }
    }

    #[test]
    fn an_airplay_2_receiver_is_reached_on_its_airplay_port_with_raop_as_the_fallback() {
        let Ok(Receiver::Two(two)) = target_of(&two_found(Some(5000), &[]), 30) else {
            panic!("an AirPlay 2 target");
        };
        assert_eq!((two.target.port, two.target.volume), (7000, 30));
        assert_eq!(two.fallback.as_ref().map(|one| one.port), Some(5000));
        let mut receiver = Receiver::Two(two.clone());
        receiver.set_volume(12);
        let Receiver::Two(after) = receiver else {
            panic!("still AirPlay 2");
        };
        assert_eq!(after.target.volume, 12);
        assert_eq!(after.fallback.map(|one| one.volume), Some(12));
        // No RAOP service, or one that takes neither stream kind: nothing to fall back to.
        let Ok(Receiver::Two(none)) = target_of(&two_found(None, &[]), 30) else {
            panic!("an AirPlay 2 target");
        };
        assert!(none.fallback.is_none());
        let Ok(Receiver::Two(odd)) = target_of(&two_found(Some(5000), &[("et", "4")]), 30) else {
            panic!("an AirPlay 2 target");
        };
        assert!(odd.fallback.is_none());
    }

    #[test]
    fn an_airplay_2_receiver_with_a_password_is_refused_in_words() {
        assert_eq!(
            target_of(&two_found(None, &[("pw", "true")]), 30).err(),
            Some(PASSWORD)
        );
    }

    #[test]
    fn a_receiver_that_wants_a_code_ends_the_cast_in_words() {
        assert!(receiver_error(PIN_NEEDED));
        assert!(PIN_NEEDED.starts_with("AirPlay: "));
    }

    #[test]
    fn the_sink_is_44_1_khz_16_bit_stereo() {
        let spec = spec("aabbccddeeff");
        assert_eq!(spec.rate, 44_100);
        assert_eq!(spec.format, PcmFormat::S16LE);
        assert_eq!(spec.channels, 2);
        assert_eq!(spec.output, AudioOutput::AirPlay("aabbccddeeff".into()));
    }

    #[test]
    fn restarts_are_spaced_and_expire_individually() {
        let mut retries = Default::default();
        let start = Instant::now();
        for (second, allowed) in [
            (0, true),
            (1, false),
            (5, true),
            (20, true),
            (59, false),
            (60, true),
            (61, false),
        ] {
            assert_eq!(
                allow_restart(&mut retries, start + Duration::from_secs(second)),
                allowed
            );
        }
    }

    #[test]
    fn without_a_session_nothing_opens_and_nothing_is_lost() {
        let link = Link::default();
        assert!(link.open().is_err());
        assert!(link.lost().is_none());
        assert!(link.id().is_none());
        assert!(link.end().is_none());
    }

    #[test]
    fn a_session_remembers_what_the_player_had() {
        let link = Link::default();
        link.begin(device(), target(20), 70, AudioOutput::Bluetooth("a".into()));
        assert_eq!(link.id().as_deref(), Some("aabbccddeeff"));
        link.set_volume(35);
        let ended = link.end().expect("a session ran");
        assert_eq!(ended.name, "Den");
        assert_eq!(ended.local_volume, 70);
        assert_eq!(ended.before, AudioOutput::Bluetooth("a".into()));
        assert!(link.id().is_none());
    }

    #[test]
    fn a_video_release_must_finish_before_audio_opens_on_the_same_tv() {
        let link = Link::default();
        link.begin(device(), target(20), 70, AudioOutput::Wired);
        let generation = locked(&link.session).as_ref().unwrap().generation;
        let (done, released) = std::sync::mpsc::channel();
        link.after_release(released);
        assert!(link.wait_for_release(generation, Duration::ZERO).is_err());
        done.send(()).unwrap();
        link.wait_for_release(generation, Duration::ZERO).unwrap();
        assert!(link.take_release().is_none());

        let (done, released) = std::sync::mpsc::channel();
        link.after_release(released);
        link.begin(device(), target(20), 70, AudioOutput::Wired);
        done.send(()).unwrap();
        assert_eq!(
            link.wait_for_release(generation, Duration::ZERO)
                .unwrap_err(),
            GONE
        );
    }

    #[test]
    fn only_the_receivers_failures_end_the_cast() {
        assert!(receiver_error(PASSWORD));
        assert!(receiver_error("AirPlay: network error: refused"));
        assert!(receiver_error(GONE));
        assert!(!receiver_error("ALSA -16: busy"));
        assert!(!receiver_error("track source unavailable"));
    }
}
