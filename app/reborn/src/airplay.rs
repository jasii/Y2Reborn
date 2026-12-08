//! The AirPlay 1 output: the player decodes, applies the equalizer, ReplayGain and crossfade,
//! and sends the PCM to a receiver over RAOP (`reborn_platform::raop`).
//!
//! The connection to the receiver lives in a [`Link`], not in the sink: a sink is opened and
//! closed with every pause and stop, while the receiver stays connected for as long as it is the
//! output (a flush and a new stream would make it re-announce itself). The sink thread opens a
//! sink through the link; the runtime sets the receiver's volume through it and asks it whether
//! the receiver is still there.
use crate::*;
use reborn_audio::{AudioSink, Parameters, SinkSpec};
use reborn_core::{CastDevice, PcmFormat};
use reborn_platform::raop::{self, Pipe, Stream, Support, Target};
use std::sync::{MutexGuard, PoisonError};

/// What the player says when a receiver wants a password.
pub(crate) const PASSWORD: &str = "This AirPlay device needs a password";

/// What a sink open says when the receiver is gone.
const GONE: &str = "AirPlay receiver lost";

/// A receiver's volume starts no higher than this, whatever the player's was: a speaker the
/// wheel never reached before should not start loud.
pub(crate) const START_VOLUME_CAP: u8 = 40;

/// How often the receiver is told where the song is.
const PROGRESS_EVERY: Duration = Duration::from_secs(5);

/// A receiver the player is connected to, or about to be.
struct Session {
    device: CastDevice,
    target: Target,
    stream: Option<Arc<Stream>>,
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

/// The receiver shared by the runtime and the sink thread.
#[derive(Clone, Default)]
pub(crate) struct Link {
    session: Arc<Mutex<Option<Session>>>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Link {
    /// The receiver `device` is the output from now on.
    pub(crate) fn begin(
        &self,
        device: CastDevice,
        target: Target,
        local_volume: u8,
        before: AudioOutput,
    ) {
        *locked(&self.session) = Some(Session {
            device,
            target,
            stream: None,
            local_volume,
            before,
        });
    }

    /// The receiver is no longer the output: the session ends there and what to restore is
    /// returned.
    pub(crate) fn end(&self) -> Option<Ended> {
        let session = locked(&self.session).take()?;
        if let Some(stream) = &session.stream {
            stream.close();
        }
        Some(Ended {
            name: session.device.name,
            local_volume: session.local_volume,
            before: session.before,
        })
    }

    /// The id of the receiver that is the output.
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

    /// The wheel: the receiver's volume, 0 to 100 (a receiver not connected yet starts at it).
    pub(crate) fn set_volume(&self, percent: u8) {
        if let Some(session) = locked(&self.session).as_mut() {
            session.target.volume = percent;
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

    /// Tell the receiver where the song is.
    fn progress(&self, position_ms: u64, duration_ms: u64) {
        if let Some(stream) = locked(&self.session)
            .as_ref()
            .and_then(|session| session.stream.clone())
        {
            stream.progress(position_ms, duration_ms);
        }
    }

    /// A sink on the receiver, connecting first when there is no connection yet. Runs on the
    /// sink thread: connecting takes a second or two.
    pub(crate) fn open(&self) -> Result<AirPlaySink, String> {
        let (target, existing) = {
            let session = locked(&self.session);
            let session = session.as_ref().ok_or("AirPlay is not the output")?;
            (session.target.clone(), session.stream.clone())
        };
        let stream = match existing {
            Some(stream) if stream.lost().is_none() => stream,
            Some(_) => return Err(GONE.into()),
            None => {
                let stream = Arc::new(raop::connect(&target).map_err(|error| match error {
                    raop::Error::Password => PASSWORD.to_owned(),
                    other => format!("AirPlay: {}", other.text()),
                })?);
                match locked(&self.session).as_mut() {
                    Some(session) => session.stream = Some(stream.clone()),
                    None => {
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
) -> Result<Target, &'static str> {
    let support = Support::of(&found.txt);
    if support.password {
        return Err(PASSWORD);
    }
    if !support.clear && !support.rsa {
        return Err("That AirPlay device can't be used");
    }
    Ok(Target {
        address: found.address,
        port: found.port,
        support,
        volume,
    })
}

impl Runtime {
    /// The receiver is the target: the output moves to it, the volume is the receiver's.
    pub(crate) fn airplay_begin(
        &mut self,
        device: CastDevice,
        target: Target,
    ) -> Result<(), String> {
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
        self.model.cast_target = reborn_core::CastTarget::AirPlay1(device);
        self.switch(AudioOutput::AirPlay(id))?;
        self.playback.set_volume(self.sink_volume());
        Ok(())
    }

    /// The music is back on This Player: the volume is the player's again and the output is the
    /// automatic choice it had (headphones that are still there, else the jack). Where music
    /// plays on, it plays on there from where it was.
    pub(crate) fn airplay_leave(&mut self) -> Result<Option<String>, String> {
        let Some(ended) = self.airplay.end() else {
            return Ok(None);
        };
        self.model.settings.volume = ended.local_volume;
        self.dirty.mark_persistence();
        if matches!(self.model.cast_target, reborn_core::CastTarget::AirPlay1(_)) {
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
            self.switch(out)?;
        }
        self.playback.set_volume(self.sink_volume());
        self.dirty.mark_both();
        Ok(Some(ended.name))
    }

    /// Once per tick: a receiver that went ends the cast, and the receiver is told where the
    /// song is. A session whose output is no longer the receiver (the headphones took over, a
    /// start that failed was rolled back) ends too.
    pub(crate) fn airplay_tick(&mut self) {
        let Some(id) = self.airplay.id() else {
            return;
        };
        if !matches!(&self.model.output, AudioOutput::AirPlay(out) if *out == id)
            && self.pending_reconfiguration.is_none()
        {
            if let Some(ended) = self.airplay.end() {
                self.model.settings.volume = ended.local_volume;
                self.model.cast_target = reborn_core::CastTarget::ThisPlayer;
                self.playback.set_volume(self.sink_volume());
                self.dirty.mark_both();
            }
            return;
        }
        if let Some(why) = self.airplay.lost() {
            self.airplay_lost(&why);
            return;
        }
        let playing = self.model.playback == PlaybackState::Playing;
        let due = self
            .airplay_progress
            .is_none_or(|at| at.elapsed() >= PROGRESS_EVERY);
        if playing && due {
            if let Some(track) = self.model.current().filter(|t| !t.is_radio()) {
                self.airplay
                    .progress(self.model.position_ms, track.duration_ms);
            }
            self.airplay_progress = Some(Instant::now());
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
        let on_receiver = matches!(self.model.output, AudioOutput::AirPlay(_));
        self.release_hold();
        if let Err(error) = self.airplay_leave() {
            self.fail("cast", error);
        }
        if on_receiver {
            self.model.playback = PlaybackState::Paused;
        }
        self.ui.flash(if error == PASSWORD {
            PASSWORD.to_owned()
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

    fn target(volume: u8) -> Target {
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
        assert_eq!(target(25).volume, 25);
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
    fn only_the_receivers_failures_end_the_cast() {
        assert!(receiver_error(PASSWORD));
        assert!(receiver_error("AirPlay: network error: refused"));
        assert!(receiver_error(GONE));
        assert!(!receiver_error("ALSA -16: busy"));
        assert!(!receiver_error("track source unavailable"));
    }
}
