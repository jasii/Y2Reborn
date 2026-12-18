//! The running stream: PCM in, paced RTP out, with what the receiver asks of the sender.
//!
//! The player writes PCM through a [`Pipe`] as fast as the pipe takes it. The pacer thread cuts
//! it into frames of 352, wraps each as a verbatim ALAC packet and sends it at the speed of
//! the music (at most [`LEAD`] ahead of the clock), with a sync packet every second. The
//! receiver plays a packet `latency` after the sync packets say it was due, so what is heard
//! now is the stream's clock less the latency: [`Pipe::delay`] is what was written but not yet
//! heard, which is what the player takes off its position.
//!
//! Every packet sent is kept as it went (a receiver asks for the ones it missed) and as its PCM
//! (a pause flushes the receiver, and the music it had buffered but not played is sent again
//! when the music resumes, so a pause costs no music). Threads: the pacer; the RTSP thread (the
//! commands, the keepalive, the loss checks); the control socket's (resend requests); the timing
//! socket's (timing requests).

use super::airplay2::{crypto as ap2_crypto, ptp::Master};
use super::{alac, crypto::StreamKey, metadata, rtp, rtsp, FRAMES, SAMPLE_RATE};
use std::collections::VecDeque;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{channel, sync_channel, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

/// A thread name and what it runs.
type Job = (&'static str, Box<dyn FnOnce() + Send>);

/// How far ahead of the clock packets are sent.
pub(super) const LEAD: Duration = Duration::from_millis(500);

/// How much PCM a pipe holds before a write waits (about a third of a second).
const QUEUE_FRAMES: usize = 15_000;

/// Sync packets go this often.
const SYNC_EVERY: Duration = Duration::from_secs(1);

/// A part of a frame left over this long is completed with silence, so the end of a song is
/// not held back.
const PAD_AFTER: Duration = Duration::from_millis(150);

/// An idle connection is asked something this often.
const KEEPALIVE: Duration = Duration::from_secs(15);

/// An AirPlay 2 receiver is sent a feedback request this often.
const FEEDBACK: Duration = Duration::from_secs(2);

/// A receiver that stops asking for the time this long is gone.
const TIMING_SILENCE: Duration = Duration::from_secs(10);

/// A flush waits this long for its answer, no longer: the caller is the player's audio thread.
/// The flush names the first packet to keep, so one that is answered later still leaves the
/// packets sent after it alone.
const FLUSH_WAIT: Duration = Duration::from_millis(100);

/// A pause keeps this much behind what is heard for resend requests.
const RETAIN_FRAMES: u64 = SAMPLE_RATE as u64 / 2;

/// At most this many packets go out in one go (catching up after a late start).
const BURST: usize = 64;

/// A resend request is served up to this many packets.
const RESEND_LIMIT: u16 = 128;

/// The most that stays in the history at once.
const HISTORY_LIMIT: usize = 700;

/// What the RTSP thread does.
pub(super) enum Command {
    Volume(u8),
    Progress(String),
    Metadata,
    /// Flush up to the packet `seq` / `timestamp`; `done` is told when the receiver answered.
    Flush {
        seq: u16,
        timestamp: u32,
        done: Option<SyncSender<()>>,
    },
    Close,
}

/// The sockets of the stream.
pub(super) struct Wire {
    pub audio: UdpSocket,
    pub control: UdpSocket,
    /// Already answering requests when SETUP advertises the timing port.
    pub timing: Option<Arc<Mutex<Timing>>>,
    pub audio_to: SocketAddr,
    pub control_to: SocketAddr,
}

/// A packet sent, as it went and as the music it held.
struct Sent {
    seq: u16,
    index: u64,
    pcm: Vec<u8>,
    packet: Vec<u8>,
}

/// A run of packets on one clock: the stream's clock reads `timestamp` at `since`.
#[derive(Clone, Copy)]
struct Segment {
    since: Instant,
    timestamp: u64,
    /// The frame (counted from the first written) and timestamp the run began with.
    first_index: u64,
    first_timestamp: u64,
}

/// What a poll of the pacer has to send.
enum Out {
    Audio(Vec<u8>),
    Control(Vec<u8>),
}

struct Poll {
    out: Vec<Out>,
    wait: Duration,
    error: Option<String>,
}

/// How the audio payload is protected.
pub(super) enum Cipher {
    Clear,
    /// AirPlay 1: AES-128-CBC from a key wrapped under the receivers' RSA key.
    Aes(StreamKey),
    /// AirPlay 2: ChaCha20-Poly1305 per packet under the key given in the stream's SETUP.
    Chacha([u8; 32]),
}

/// Where the receiver gets the stream's time.
pub(super) enum Clock {
    /// Our timing port answers the receiver's requests; sync packets carry NTP time.
    Ntp,
    /// We are the PTP master; sync packets carry its time and clock identity.
    Ptp(Master),
}

/// The stream's constants.
pub(super) struct Setup {
    pub latency: u32,
    pub cipher: Cipher,
    pub clock: Clock,
    pub ssrc: u32,
}

impl Setup {
    fn ap2(&self) -> bool {
        matches!(self.cipher, Cipher::Chacha(_))
    }
}

/// The state the pacer and the pipe share.
struct Core {
    pcm: VecDeque<u8>,
    /// Frames written, ever (since the last discard).
    accepted: u64,
    /// The index of the first frame in `pcm`: everything before it was cut into packets.
    sent_index: u64,
    /// Frames certainly heard before the current segment.
    heard: u64,
    next_seq: u16,
    next_timestamp: u64,
    /// The next packet starts a stream (marker bit; a new segment).
    fresh: bool,
    segment: Option<Segment>,
    last_sync: Option<Instant>,
    sync_first: bool,
    last_write: Instant,
    gain: Option<f32>,
    protect_mute: bool,
    paused: bool,
    /// Something was sent since the receiver was last flushed.
    dirty: bool,
    history: VecDeque<Sent>,
    /// Packets sealed so far: the nonce of the next AirPlay 2 packet.
    sealed: u64,
}

fn frames_in(elapsed: Duration) -> u64 {
    (elapsed.as_micros() * u128::from(SAMPLE_RATE) / 1_000_000) as u64
}

fn duration_of(frames: u64) -> Duration {
    Duration::from_micros(frames * 1_000_000 / u64::from(SAMPLE_RATE))
}

impl Core {
    fn new(seq: u16, timestamp: u32) -> Core {
        Core {
            pcm: VecDeque::new(),
            accepted: 0,
            sent_index: 0,
            heard: 0,
            next_seq: seq,
            next_timestamp: u64::from(timestamp),
            fresh: true,
            segment: None,
            last_sync: None,
            sync_first: true,
            last_write: Instant::now(),
            gain: None,
            protect_mute: false,
            paused: false,
            dirty: false,
            history: VecDeque::new(),
            sealed: 0,
        }
    }

    /// The timestamp the stream's clock reads at `now`.
    fn clock(segment: &Segment, now: Instant) -> u64 {
        segment.timestamp + frames_in(now.saturating_duration_since(segment.since))
    }

    /// Frames heard at `now`.
    fn heard_at(&self, now: Instant, latency: u32) -> u64 {
        let Some(segment) = &self.segment else {
            return self.heard;
        };
        let playing = Core::clock(segment, now).saturating_sub(u64::from(latency));
        let by_clock = segment.first_index + playing.saturating_sub(segment.first_timestamp);
        by_clock.max(self.heard).min(self.sent_index)
    }

    /// Frames written and not yet heard.
    fn delay(&self, now: Instant, latency: u32) -> u64 {
        self.accepted.saturating_sub(self.heard_at(now, latency))
    }

    fn queued_frames(&self) -> usize {
        self.pcm.len() / 4
    }

    /// The segment ends; what was heard in it is kept.
    fn close_segment(&mut self, now: Instant, latency: u32) {
        self.heard = self.heard_at(now, latency);
        self.segment = None;
    }

    fn begin_segment(&mut self, now: Instant) {
        self.segment = Some(Segment {
            since: now,
            timestamp: self.next_timestamp,
            first_index: self.sent_index,
            first_timestamp: self.next_timestamp,
        });
        self.last_sync = None;
        self.sync_first = true;
        self.fresh = true;
    }

    /// The packets due at `now`, and how long until the pacer has to look again.
    fn poll(&mut self, now: Instant, setup: &Setup) -> Poll {
        let mut poll = Poll {
            out: Vec::new(),
            wait: Duration::from_millis(100),
            error: None,
        };
        if self.paused {
            // Resume wakes the pacer. Keepalives and retransmits run independently.
            poll.wait = Duration::from_secs(1);
            return poll;
        }
        let waiting = self.queued_frames();
        if waiting > 0
            && waiting < FRAMES
            && now.saturating_duration_since(self.last_write) >= PAD_AFTER
        {
            let missing = (FRAMES - waiting) * 4;
            self.pcm.extend(std::iter::repeat_n(0u8, missing));
            self.accepted += (FRAMES - waiting) as u64;
        }
        let behind_by =
            |segment: &Segment, next: u64| Core::clock(segment, now).saturating_sub(next);
        let too_late = u64::from(setup.latency).saturating_sub(SAMPLE_RATE as u64 * 2 / 5);
        if self.queued_frames() >= FRAMES {
            match self.segment {
                None => self.begin_segment(now),
                Some(segment) if behind_by(&segment, self.next_timestamp) > too_late => {
                    self.close_segment(now, setup.latency);
                    self.begin_segment(now);
                }
                Some(_) => {}
            }
        }
        let Some(segment) = self.segment else {
            if self.queued_frames() > 0 {
                poll.wait = Duration::from_millis(20);
            }
            return poll;
        };
        let lead = frames_in(LEAD).min(u64::from(setup.latency));
        let due_until = Core::clock(&segment, now) + lead;
        if self
            .last_sync
            .is_none_or(|at| now.duration_since(at) >= SYNC_EVERY)
        {
            let at = Core::clock(&segment, now) as u32;
            let packet = match &setup.clock {
                Clock::Ntp => {
                    rtp::sync(self.sync_first, at, setup.latency, rtp::Ntp::now()).to_vec()
                }
                Clock::Ptp(master) => rtp::sync_ptp(
                    self.sync_first,
                    at,
                    setup.latency,
                    Master::now_ns(),
                    master.clock_id(),
                )
                .to_vec(),
            };
            poll.out.push(Out::Control(packet));
            self.last_sync = Some(now);
            self.sync_first = false;
        }
        let mut sent = 0;
        while self.pcm.len() >= alac::PCM_BYTES && self.next_timestamp <= due_until && sent < BURST
        {
            match self.cut(setup) {
                Ok(packet) => poll.out.push(Out::Audio(packet)),
                Err(error) => {
                    poll.error = Some(error);
                    return poll;
                }
            }
            sent += 1;
        }
        self.trim(now, setup.latency);
        poll.wait = self.wait_for_next(now, &segment, lead);
        poll
    }

    /// How long until the next packet or sync is due.
    fn wait_for_next(&self, now: Instant, segment: &Segment, lead: u64) -> Duration {
        let mut wait = Duration::from_millis(20);
        if self.pcm.len() >= alac::PCM_BYTES {
            let due = self.next_timestamp.saturating_sub(lead);
            let clock = Core::clock(segment, now);
            wait = wait.min(duration_of(due.saturating_sub(clock)));
        }
        if let Some(at) = self.last_sync {
            wait = wait.min((at + SYNC_EVERY).saturating_duration_since(now));
        }
        wait.max(Duration::from_millis(1))
    }

    /// The next frame of PCM as a packet, kept in the history.
    fn cut(&mut self, setup: &Setup) -> Result<Vec<u8>, String> {
        let pcm: Vec<u8> = self.pcm.drain(..alac::PCM_BYTES).collect();
        let mut frame = [0; alac::FRAME_BYTES];
        // Keep the original PCM in history so a flush never applies gain twice.
        if let Some(gain) = self.gain {
            let mut scaled = [0; alac::PCM_BYTES];
            for (raw, out) in pcm
                .as_chunks::<2>()
                .0
                .iter()
                .zip(scaled.as_chunks_mut::<2>().0)
            {
                let sample = i16::from_le_bytes([raw[0], raw[1]]);
                out.copy_from_slice(&((f32::from(sample) * gain) as i16).to_le_bytes());
            }
            alac::pack(&scaled, &mut frame);
        } else {
            alac::pack(&pcm, &mut frame);
        }
        let head = |payload: &[u8]| {
            rtp::audio(
                self.fresh,
                self.next_seq,
                self.next_timestamp as u32,
                setup.ssrc,
                payload,
            )
        };
        let packet = match &setup.cipher {
            Cipher::Clear => head(&frame),
            Cipher::Aes(key) => head(&key.seal(&frame)?),
            Cipher::Chacha(key) => {
                let mut packet = head(&[]);
                let tail = ap2_crypto::seal_audio(key, self.sealed, &packet, &frame)?;
                packet.extend_from_slice(&tail);
                self.sealed += 1;
                packet
            }
        };
        self.history.push_back(Sent {
            seq: self.next_seq,
            index: self.sent_index,
            pcm,
            packet: packet.clone(),
        });
        self.next_seq = self.next_seq.wrapping_add(1);
        self.next_timestamp += FRAMES as u64;
        self.sent_index += FRAMES as u64;
        self.fresh = false;
        self.dirty = true;
        Ok(packet)
    }

    /// Forget what is too old to be asked for again.
    fn trim(&mut self, now: Instant, latency: u32) {
        let heard = self.heard_at(now, latency);
        while let Some(front) = self.history.front() {
            let old = front.index + FRAMES as u64 + RETAIN_FRAMES < heard;
            if !old && self.history.len() <= HISTORY_LIMIT {
                break;
            }
            self.history.pop_front();
        }
    }

    /// The pause: what the receiver had buffered and not played goes back into the queue.
    /// Returns where the receiver is flushed to.
    fn pause(&mut self, now: Instant, latency: u32) -> (u16, u32) {
        self.close_segment(now, latency);
        let heard = self.heard;
        let mut again: Vec<u8> = Vec::new();
        for sent in self
            .history
            .iter()
            .filter(|s| s.index + FRAMES as u64 > heard)
        {
            let skip = heard.saturating_sub(sent.index) as usize * 4;
            again.extend_from_slice(&sent.pcm[skip.min(sent.pcm.len())..]);
        }
        self.history.retain(|s| s.index + FRAMES as u64 <= heard);
        again.extend(self.pcm.drain(..));
        self.pcm = again.into();
        self.sent_index = heard;
        self.fresh = true;
        self.paused = true;
        self.dirty = false;
        (self.next_seq, self.next_timestamp as u32)
    }

    /// Everything is dropped: nothing plays on. Whether the receiver needs a flush.
    fn discard(&mut self) -> Option<(u16, u32)> {
        self.pcm.clear();
        self.history.clear();
        self.accepted = 0;
        self.sent_index = 0;
        self.heard = 0;
        self.segment = None;
        self.fresh = true;
        self.paused = false;
        let flush = self
            .dirty
            .then_some((self.next_seq, self.next_timestamp as u32));
        self.dirty = false;
        flush
    }
}

/// What the receiver last asked the sender for on the timing port.
pub(super) struct Timing {
    started: Instant,
    last: Option<Instant>,
}

/// The shared part of a stream.
pub(super) struct Inner {
    core: Mutex<Core>,
    wake: Condvar,
    space: Condvar,
    commands: Mutex<Sender<Command>>,
    capabilities: metadata::Capabilities,
    metadata: Mutex<super::metadata::Latest>,
    wire: Wire,
    setup: Setup,
    lost: Mutex<Option<String>>,
    retryable: AtomicBool,
    send_errors: AtomicU32,
    requested: AtomicU32,
    resent: AtomicU32,
    truncated: AtomicU32,
    missing: AtomicU32,
    control_ms: AtomicU32,
    operation: Mutex<&'static str>,
    stopped: AtomicBool,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Inner {
    fn core(&self) -> MutexGuard<'_, Core> {
        locked(&self.core)
    }

    fn stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    fn command(&self, command: Command) {
        let _ = locked(&self.commands).send(command);
    }

    /// The receiver is gone (or the stream broke): no more audio, and the reason for the player.
    fn lose(&self, why: String) {
        {
            let mut lost = locked(&self.lost);
            if lost.is_none() {
                *lost = Some(why);
            }
        }
        self.stopped.store(true, Ordering::Release);
        self.wake.notify_all();
        self.space.notify_all();
    }

    /// Flush the receiver and wait for its answer (not long).
    fn flush(&self, at: (u16, u32)) {
        if self.stopped() {
            return;
        }
        let (done, answered) = sync_channel(1);
        self.command(Command::Flush {
            seq: at.0,
            timestamp: at.1,
            done: Some(done),
        });
        let _ = answered.recv_timeout(FLUSH_WAIT);
    }

    fn send(&self, out: &Out) {
        let result = match out {
            Out::Audio(packet) => self.wire.audio.send_to(packet, self.wire.audio_to),
            Out::Control(packet) => self.wire.control.send_to(packet, self.wire.control_to),
        };
        if result.is_err() {
            self.send_errors.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// An open stream to a receiver.
pub struct Stream {
    pub(super) inner: Arc<Inner>,
    released: Mutex<Option<Receiver<()>>>,
}

/// The sender's end of the PCM: what a player's sink writes to.
pub struct Pipe {
    inner: Arc<Inner>,
}

/// The volume the receiver is told for a level of 0 to 100: -30 dB to 0 dB, and -144 (mute) for 0.
pub fn volume_db(percent: u8) -> f32 {
    match percent {
        0 => -144.0,
        level => -30.0 + 30.0 * f32::from(level.min(100)) / 100.0,
    }
}

fn local_gain(percent: u8) -> f32 {
    if percent == 0 {
        0.0
    } else {
        10f32.powf(volume_db(percent) / 20.0)
    }
}

impl Stream {
    pub(super) fn start(
        mut wire: Wire,
        setup: Setup,
        seq: u16,
        timestamp: u32,
        client: rtsp::Client,
        uri: String,
        commands: (Sender<Command>, Receiver<Command>),
    ) -> Result<Stream, String> {
        let (sender, queue) = commands;
        let timing = wire.timing.take();
        let inner = Arc::new(Inner {
            core: Mutex::new(Core::new(seq, timestamp)),
            wake: Condvar::new(),
            space: Condvar::new(),
            commands: Mutex::new(sender),
            capabilities: Default::default(),
            metadata: Mutex::default(),
            wire,
            setup,
            lost: Mutex::new(None),
            retryable: AtomicBool::new(false),
            send_errors: AtomicU32::new(0),
            requested: AtomicU32::new(0),
            resent: AtomicU32::new(0),
            truncated: AtomicU32::new(0),
            missing: AtomicU32::new(0),
            control_ms: AtomicU32::new(0),
            operation: Mutex::new("connect"),
            stopped: AtomicBool::new(false),
        });
        let mut jobs: Vec<Job> = Vec::new();
        let pacer = inner.clone();
        jobs.push(("raop-pace", Box::new(move || pace(&pacer))));
        let rtsp = inner.clone();
        let (done, released) = channel();
        jobs.push((
            "raop-rtsp",
            Box::new(move || {
                conduct(&rtsp, client, &uri, &queue, timing.as_deref());
                let _ = done.send(());
            }),
        ));
        let control = inner.clone();
        jobs.push(("raop-control", Box::new(move || answer_resends(&control))));
        let mut started = Vec::new();
        for (name, run) in jobs {
            match thread::Builder::new().name(name.to_owned()).spawn(run) {
                Ok(handle) => started.push(handle),
                Err(error) => {
                    // The threads that did start are ended and waited for, not left running
                    // on a stream nobody holds.
                    inner.stopped.store(true, Ordering::Release);
                    inner.command(Command::Close);
                    inner.wake.notify_all();
                    inner.space.notify_all();
                    for handle in started {
                        let _ = handle.join();
                    }
                    return Err(format!("could not start a thread: {error}"));
                }
            }
        }
        Ok(Stream {
            inner,
            released: Mutex::new(Some(released)),
        })
    }

    /// A worker switching protocols can wait for TEARDOWN off the UI thread.
    pub fn close_for_handoff(&self) -> Option<Receiver<()>> {
        self.close();
        locked(&self.released).take()
    }

    /// The end the player's sink writes to.
    pub fn pipe(&self) -> Pipe {
        Pipe {
            inner: self.inner.clone(),
        }
    }

    /// Why the stream is gone, once it is.
    pub fn lost(&self) -> Option<String> {
        locked(&self.inner.lost).clone()
    }

    /// Network, address and timing timeouts can be transient. A deliberate close is final.
    pub fn retryable_loss(&self) -> bool {
        self.inner.retryable.load(Ordering::Acquire)
    }

    /// UDP send errors and packet counts for the session's diagnostic log.
    pub fn network_counts(&self) -> (u32, u32, u32, u32) {
        let inner = &self.inner;
        (
            inner.send_errors.load(Ordering::Relaxed),
            inner.requested.load(Ordering::Relaxed),
            inner.resent.load(Ordering::Relaxed),
            inner.truncated.load(Ordering::Relaxed),
        )
    }

    /// Missing history entries and the most recent timed control exchange.
    pub fn recovery_details(&self) -> (u32, &'static str, u32) {
        let inner = &self.inner;
        (
            inner.missing.load(Ordering::Relaxed),
            *locked(&inner.operation),
            inner.control_ms.load(Ordering::Relaxed),
        )
    }

    /// The receiver's buffer, in milliseconds.
    pub fn latency_ms(&self) -> u64 {
        u64::from(self.inner.setup.latency) * 1000 / u64::from(SAMPLE_RATE)
    }

    pub(super) fn configure_volume(&self, status: u16, percent: u8) {
        let mut core = self.inner.core();
        match status {
            405 | 451 | 501 => core.gain = Some(local_gain(percent)),
            500 => {
                core.protect_mute = true;
                core.gain = (percent == 0).then_some(0.0);
            }
            _ => {}
        }
    }

    /// The receiver's volume, 0 to 100 as the player's.
    pub fn set_volume(&self, percent: u8) {
        let mut core = self.inner.core();
        if core.protect_mute {
            core.gain = (percent == 0).then_some(0.0);
        } else if core.gain.is_some() {
            core.gain = Some(local_gain(percent));
            return;
        }
        drop(core);
        self.inner.command(Command::Volume(percent));
    }

    /// Apply the receiver's DNS-SD metadata list before publishing this stream.
    pub fn configure_metadata(&self, txt: &[(String, String)]) {
        self.inner.capabilities.configure(txt);
    }

    /// Publish only changed tags and the matching square RGBA cover.
    pub fn now_playing(
        &self,
        entry: u64,
        title: &str,
        artist: &str,
        album: &str,
        art: Option<(&[u8], usize)>,
    ) {
        let caps = &self.inner.capabilities;
        if !caps.supports(metadata::TEXT | metadata::IMAGE) {
            return;
        }
        let art = art.filter(|_| caps.supports(metadata::IMAGE));
        if locked(&self.inner.metadata).update(entry, title, artist, album, art) {
            self.inner.command(Command::Metadata);
        }
    }

    /// The UI already knows when the decoded pixels change. Avoid rescanning them every tick.
    pub fn now_playing_revision(
        &self,
        entry: u64,
        title: &str,
        artist: &str,
        album: &str,
        art: Option<(&[u8], usize, u64)>,
    ) {
        let caps = &self.inner.capabilities;
        if !caps.supports(metadata::TEXT | metadata::IMAGE) {
            return;
        }
        let art = art.filter(|_| caps.supports(metadata::IMAGE));
        if locked(&self.inner.metadata).publish(entry, title, artist, album, art) {
            self.inner.command(Command::Metadata);
        }
    }

    /// Tell the receiver where the song is (for the display on a receiver that shows it).
    pub fn progress(&self, position_ms: u64, duration_ms: u64) {
        if !self.inner.capabilities.supports(metadata::PROGRESS) {
            return;
        }
        let now = {
            let core = self.inner.core();
            core.next_timestamp
        };
        let frames = |ms: u64| ms * u64::from(SAMPLE_RATE) / 1000;
        let start = now.wrapping_sub(frames(position_ms)) as u32;
        let end = start.wrapping_add(frames(duration_ms) as u32);
        self.inner
            .command(Command::Progress(progress_text(start, now as u32, end)));
    }

    /// End the session: the receiver is told, the threads end.
    pub fn close(&self) {
        if self.inner.stopped.swap(true, Ordering::AcqRel) {
            return;
        }
        self.inner.command(Command::Close);
        self.inner.wake.notify_all();
        self.inner.space.notify_all();
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.close();
    }
}

/// The body of a progress parameter.
pub fn progress_text(start: u32, current: u32, end: u32) -> String {
    format!("progress: {start}/{current}/{end}\r\n")
}

impl Pipe {
    /// Take PCM (signed 16-bit little-endian stereo at 44.1 kHz); the frames taken. Waits a
    /// little for room, so a caller that writes in a loop runs at the speed of the music.
    pub fn write(&self, pcm: &[u8]) -> Result<usize, String> {
        let inner = &self.inner;
        let mut core = inner.core();
        let deadline = Instant::now() + Duration::from_millis(20);
        loop {
            if inner.stopped() {
                drop(core);
                // Nothing goes anywhere: the player learns why by the stream's `lost`.
                thread::sleep(Duration::from_millis(20));
                return Ok(0);
            }
            let now = Instant::now();
            if core.queued_frames() < QUEUE_FRAMES || now >= deadline {
                break;
            }
            core = inner
                .space
                .wait_timeout(core, deadline - now)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        let room = QUEUE_FRAMES.saturating_sub(core.queued_frames());
        let frames = (pcm.len() / 4).min(room);
        // Once a full packet is queued the pacer already has its next deadline.
        // Refilling behind that packet would only wake it to go back to sleep.
        let wake = frames != 0 && !core.paused && core.queued_frames() < FRAMES;
        if frames == 0 {
            return Ok(0);
        }
        core.pcm.extend(&pcm[..frames * 4]);
        core.accepted += frames as u64;
        core.last_write = Instant::now();
        drop(core);
        if wake {
            inner.wake.notify_all();
        }
        Ok(frames)
    }

    /// Frames written and not yet heard.
    pub fn delay(&self) -> u64 {
        self.inner
            .core()
            .delay(Instant::now(), self.inner.setup.latency)
    }

    /// Everything not heard yet is dropped, here and at the receiver.
    pub fn discard(&self) {
        let flush = self.inner.core().discard();
        if let Some(at) = flush {
            self.inner.flush(at);
        }
        self.inner.space.notify_all();
    }

    /// Pause: the receiver is flushed and nothing more is sent; resuming sends again what it had
    /// buffered but not played.
    pub fn pause(&self, on: bool) {
        if on {
            let at = {
                let mut core = self.inner.core();
                if core.paused {
                    return;
                }
                core.pause(Instant::now(), self.inner.setup.latency)
            };
            self.inner.flush(at);
        } else {
            self.inner.core().paused = false;
            self.inner.wake.notify_all();
        }
    }
}

impl Drop for Pipe {
    fn drop(&mut self) {
        self.discard();
    }
}

/// The pacer thread.
fn pace(inner: &Inner) {
    let mut core = inner.core();
    loop {
        if inner.stopped() {
            return;
        }
        let poll = core.poll(Instant::now(), &inner.setup);
        if !poll.out.is_empty() {
            // The packets are copied out of the lock: a send that stalls must not hold up the
            // player's writes. Poll again before waiting, so no wake-up is missed meanwhile.
            drop(core);
            for out in &poll.out {
                inner.send(out);
            }
            inner.space.notify_all();
            if let Some(error) = poll.error {
                inner.lose(error);
                return;
            }
            core = inner.core();
            continue;
        }
        if let Some(error) = poll.error {
            drop(core);
            inner.lose(error);
            return;
        }
        core = inner
            .wake
            .wait_timeout(core, poll.wait)
            .unwrap_or_else(PoisonError::into_inner)
            .0;
    }
}

/// The RTSP thread: commands to the receiver, the keepalive and the check on its timing
/// requests; the session ends with a TEARDOWN.
fn conduct(
    inner: &Inner,
    mut client: rtsp::Client,
    uri: &str,
    queue: &Receiver<Command>,
    timing: Option<&Mutex<Timing>>,
) {
    let mut asked = Instant::now();
    loop {
        let command = match queue.recv_timeout(Duration::from_millis(500)) {
            Ok(command) => Some(command),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => Some(Command::Close),
        };
        if inner.stopped() && !matches!(command, Some(Command::Close)) {
            if locked(&inner.lost).is_some() {
                client.shutdown();
                return;
            }
            if command.is_none() {
                continue;
            }
        }
        let keepalive = if inner.setup.ap2() {
            FEEDBACK
        } else {
            KEEPALIVE
        };
        // Only a request resets the wait: a quiet turn of the loop must not.
        let idle = command.is_none() && asked.elapsed() < keepalive;
        let started = Instant::now();
        let operation = match &command {
            Some(Command::Close) => "close",
            Some(Command::Volume(_)) => "volume",
            Some(Command::Progress(_)) => "progress",
            Some(Command::Metadata) => "metadata",
            Some(Command::Flush { .. }) => "flush",
            None => "keepalive",
        };
        let result = match command {
            Some(Command::Close) => {
                let _ = client.call(rtsp::Request {
                    method: "TEARDOWN",
                    uri,
                    headers: Vec::new(),
                    body: None,
                });
                client.shutdown();
                return;
            }
            Some(Command::Volume(percent)) => {
                let text = format!("volume: {:.6}\r\n", volume_db(percent));
                parameter(&mut client, uri, "text/parameters", text.into_bytes())
            }
            Some(Command::Metadata) => {
                let Some(tags) = locked(&inner.metadata).take() else {
                    continue;
                };
                let (seq, time) = {
                    let core = inner.core();
                    (core.next_seq, core.next_timestamp as u32)
                };
                tags.send(&mut client, uri, seq, time, &inner.capabilities)
            }
            Some(Command::Progress(text)) => client
                .call(rtsp::Request {
                    method: "SET_PARAMETER",
                    uri,
                    headers: Vec::new(),
                    body: Some(("text/parameters", text.into_bytes())),
                })
                .map(|reply| {
                    inner
                        .capabilities
                        .response(metadata::PROGRESS, reply.status)
                }),
            Some(Command::Flush {
                seq,
                timestamp,
                done,
            }) => {
                let result = client
                    .call(rtsp::Request {
                        method: "FLUSH",
                        uri,
                        headers: vec![("RTP-Info", format!("seq={seq};rtptime={timestamp}"))],
                        body: None,
                    })
                    .and_then(|reply| {
                        if (200..300).contains(&reply.status) {
                            return Ok(());
                        }
                        // Continuing this stream can play pre-seek samples. A fresh stream
                        // is safe under the same bounded restart budget as a lost socket.
                        inner.retryable.store(true, Ordering::Release);
                        Err(std::io::Error::other(format!(
                            "FLUSH refused ({})",
                            reply.status
                        )))
                    });
                if let Some(done) = done {
                    let _ = done.send(());
                }
                result
            }
            None if asked.elapsed() >= keepalive => {
                let (method, uri) = if inner.setup.ap2() {
                    ("POST", "/feedback")
                } else {
                    ("OPTIONS", "*")
                };
                client
                    .call(rtsp::Request {
                        method,
                        uri,
                        headers: Vec::new(),
                        body: None,
                    })
                    .map(|_| ())
            }
            None => Ok(()),
        };
        if !idle {
            *locked(&inner.operation) = operation;
            inner.control_ms.store(
                started.elapsed().as_millis().min(u128::from(u32::MAX)) as u32,
                Ordering::Relaxed,
            );
            asked = Instant::now();
        }
        if let Err(error) = result {
            use std::io::ErrorKind::*;
            if matches!(
                error.kind(),
                TimedOut
                    | WouldBlock
                    | NetworkUnreachable
                    | ConnectionReset
                    | HostUnreachable
                    | NetworkDown
                    | AddrNotAvailable
            ) {
                inner.retryable.store(true, Ordering::Release);
            }
            inner.lose(format!("the receiver stopped answering: {error}"));
            client.shutdown();
            return;
        }
        if !client.alive() {
            inner.lose("the receiver closed the connection".into());
            client.shutdown();
            return;
        }
        if timing.is_some_and(|state| timing_gone(&locked(state), Instant::now())) {
            inner.control_ms.store(0, Ordering::Relaxed);
            *locked(&inner.operation) = "timing";
            inner.retryable.store(true, Ordering::Release);
            inner.lose("the receiver stopped asking for the time".into());
            client.shutdown();
            return;
        }
    }
}

fn parameter(
    client: &mut rtsp::Client,
    uri: &str,
    kind: &str,
    body: Vec<u8>,
) -> std::io::Result<()> {
    client
        .call(rtsp::Request {
            method: "SET_PARAMETER",
            uri,
            headers: Vec::new(),
            body: Some((kind, body)),
        })
        .map(|_| ())
}

/// A receiver that asked for the time and stopped for `TIMING_SILENCE` is gone; one that never
/// asked gets twice that.
fn timing_gone(timing: &Timing, now: Instant) -> bool {
    match timing.last {
        Some(last) => now.saturating_duration_since(last) > TIMING_SILENCE,
        None => now.saturating_duration_since(timing.started) > TIMING_SILENCE * 2,
    }
}

// The common case is contiguous even across u16 wrap. A pause can leave holes,
// so fall back to one bounded scan if the sequence span no longer fits.
fn resend_packets(history: &VecDeque<Sent>, request: rtp::Resend, seq: [u8; 2]) -> Vec<Vec<u8>> {
    let count = request.count.min(RESEND_LIMIT);
    let Some(first) = history.front() else {
        return Vec::new();
    };
    if history
        .back()
        .is_some_and(|last| usize::from(last.seq.wrapping_sub(first.seq)) + 1 == history.len())
    {
        return (0..count)
            .filter_map(|offset| {
                let wanted = request.first.wrapping_add(offset);
                let sent = history.get(usize::from(wanted.wrapping_sub(first.seq)))?;
                (sent.seq == wanted).then(|| rtp::resent(seq, &sent.packet))
            })
            .collect();
    }
    history
        .iter()
        .filter(|sent| sent.seq.wrapping_sub(request.first) < count)
        .map(|sent| rtp::resent(seq, &sent.packet))
        .collect()
}

/// The control socket's thread: resend requests are answered from the history.
fn answer_resends(inner: &Inner) {
    let socket = &inner.wire.control;
    let _ = socket.set_read_timeout(Some(Duration::from_millis(200)));
    let mut buffer = [0u8; 64];
    while !inner.stopped() {
        let Ok((length, from)) = socket.recv_from(&mut buffer) else {
            continue;
        };
        let Some(request) = rtp::parse_resend(&buffer[..length]) else {
            continue;
        };
        if from.ip() != inner.wire.control_to.ip() {
            continue;
        }
        inner
            .requested
            .fetch_add(u32::from(request.count), Ordering::Relaxed);
        inner.truncated.fetch_add(
            u32::from(request.count.saturating_sub(RESEND_LIMIT)),
            Ordering::Relaxed,
        );
        let answers = resend_packets(&inner.core().history, request, [buffer[2], buffer[3]]);
        let missing = usize::from(request.count.min(RESEND_LIMIT)).saturating_sub(answers.len());
        inner.missing.fetch_add(missing as u32, Ordering::Relaxed);
        for (index, answer) in answers.iter().enumerate() {
            if index > 0 && index % 16 == 0 {
                thread::sleep(Duration::from_millis(1));
            }
            if socket.send_to(answer, from).is_ok() {
                inner.resent.fetch_add(1, Ordering::Relaxed);
            } else {
                inner.send_errors.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

/// A receiver may wait for a clock reply before it answers SETUP or RECORD.
/// The RTSP worker owns the only strong reference after setup succeeds.
pub(super) fn start_timing(socket: UdpSocket) -> std::io::Result<Arc<Mutex<Timing>>> {
    use std::io::ErrorKind;
    socket.set_read_timeout(Some(Duration::from_millis(200)))?;
    let timing = Arc::new(Mutex::new(Timing {
        started: Instant::now(),
        last: None,
    }));
    let owner = Arc::downgrade(&timing);
    thread::Builder::new()
        .name("raop-timing".into())
        .spawn(move || {
            let mut buffer = [0u8; 64];
            while owner.strong_count() != 0 {
                let (length, from) = match socket.recv_from(&mut buffer) {
                    Ok(packet) => packet,
                    Err(e)
                        if matches!(
                            e.kind(),
                            ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                        ) =>
                    {
                        continue
                    }
                    Err(_) => break,
                };
                let received = rtp::Ntp::now();
                let Some(state) = owner.upgrade() else { break };
                if let Some(reply) = rtp::timing_reply(&buffer[..length], received, rtp::Ntp::now())
                {
                    locked(&state).last = Some(Instant::now());
                    let _ = socket.send_to(&reply, from);
                }
            }
        })?;
    Ok(timing)
}

/// Channels for the commands of a new stream.
pub(super) fn command_channel() -> (Sender<Command>, Receiver<Command>) {
    channel()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> Setup {
        Setup {
            latency: 88_200,
            cipher: Cipher::Clear,
            clock: Clock::Ntp,
            ssrc: 7,
        }
    }

    fn pcm_of(frames: usize, seed: u8) -> Vec<u8> {
        (0..frames * 4)
            .map(|i| (i as u8).wrapping_add(seed))
            .collect()
    }

    fn core_with(frames: usize) -> Core {
        let mut core = Core::new(100, 1_000);
        core.pcm.extend(pcm_of(frames, 0));
        core.accepted = frames as u64;
        core
    }

    /// Poll as the pacer does, every 50 ms from `start`, until `until` after it.
    fn run(core: &mut Core, start: Instant, until: Duration) -> Instant {
        let mut at = Duration::ZERO;
        while at < until {
            at += Duration::from_millis(50);
            core.poll(start + at, &setup());
        }
        start + until
    }

    fn audio_packets(poll: &Poll) -> Vec<&Vec<u8>> {
        poll.out
            .iter()
            .filter_map(|out| match out {
                Out::Audio(packet) => Some(packet),
                Out::Control(_) => None,
            })
            .collect()
    }

    #[test]
    fn volume_runs_from_minus_thirty_to_zero_and_mutes_at_nothing() {
        assert_eq!(local_gain(0), 0.);
        assert_eq!(local_gain(100), 1.);
        assert!((local_gain(50) - 0.17783).abs() < 0.001);
        assert_eq!(volume_db(0), -144.0);
        assert_eq!(volume_db(100), 0.0);
        assert_eq!(volume_db(50), -15.0);
        assert_eq!(volume_db(1), -29.7);
        assert_eq!(volume_db(200), 0.0);
    }

    #[test]
    fn the_first_poll_starts_the_stream_with_a_sync_and_marked_packets() {
        let mut core = core_with(FRAMES * 100);
        let now = Instant::now();
        let poll = core.poll(now, &setup());
        let Some(Out::Control(sync)) = poll.out.first() else {
            panic!("the first thing sent is the sync packet");
        };
        assert_eq!(sync[0], 0x90);
        // The clock reads the first timestamp, so the one playing is a latency before it.
        assert_eq!(&sync[4..8], &1_000u32.wrapping_sub(88_200).to_be_bytes());
        let packets = audio_packets(&poll);
        // 500 ms ahead of the clock is 22050 frames: 63 whole packets and the one at the edge.
        assert_eq!(packets.len(), 22_050 / FRAMES + 1);
        assert_eq!(packets[0][1], 0xe0);
        assert_eq!(packets[1][1], 0x60);
        assert_eq!(u16::from_be_bytes([packets[1][2], packets[1][3]]), 101);
        assert_eq!(
            u32::from_be_bytes([packets[1][4], packets[1][5], packets[1][6], packets[1][7]]),
            1_000 + FRAMES as u32
        );
        assert_eq!(core.history.len(), packets.len());
    }

    #[test]
    fn an_airplay_2_stream_seals_each_packet_under_its_key_with_a_fresh_nonce() {
        let key = [3u8; 32];
        let setup = Setup {
            cipher: Cipher::Chacha(key),
            ..setup()
        };
        let mut core = core_with(FRAMES * 4);
        let poll = core.poll(Instant::now(), &setup);
        let packets = audio_packets(&poll);
        assert_eq!(packets.len(), 4);
        let pcm = pcm_of(FRAMES * 4, 0);
        for (n, packet) in packets.iter().enumerate() {
            let frame = ap2_crypto::open_audio(&key, packet).expect("the packet opens");
            assert_eq!(alac::decode(&frame).unwrap(), pcm[n * 1408..(n + 1) * 1408]);
            assert_eq!(&packet[packet.len() - 8..], &(n as u64).to_le_bytes());
        }
        // What the history keeps is what went out, so a resend repeats the same bytes.
        assert_eq!(&core.history[2].packet, packets[2]);
    }

    #[test]
    fn sync_goes_every_second_and_packets_follow_the_clock() {
        let mut core = core_with(FRAMES * 400);
        let start = Instant::now();
        core.poll(start, &setup());
        let sent = core.history.len();
        let quiet = core.poll(start + Duration::from_millis(500), &setup());
        assert!(quiet.out.iter().all(|o| matches!(o, Out::Audio(_))));
        assert!(!audio_packets(&quiet).is_empty());
        let later = core.poll(start + Duration::from_millis(1_100), &setup());
        let syncs = later
            .out
            .iter()
            .filter(|o| matches!(o, Out::Control(_)))
            .count();
        assert_eq!(syncs, 1);
        if let Some(Out::Control(sync)) = later.out.first() {
            assert_eq!(sync[0], 0x80);
        }
        assert!(core.history.len() > sent);
    }

    #[test]
    fn what_is_heard_trails_the_clock_by_the_latency() {
        let mut core = core_with(FRAMES * 400);
        let start = Instant::now();
        let latency = 88_200;
        core.poll(start, &setup());
        assert_eq!(core.delay(start, latency), core.accepted);
        let three_seconds = run(&mut core, start, Duration::from_secs(3));
        // One second of music has been heard by then: 3 s of clock less 2 s of latency.
        let heard = core.heard_at(three_seconds, latency);
        assert_eq!(heard, 44_100);
    }

    #[test]
    fn a_part_of_a_frame_is_completed_with_silence_after_a_moment() {
        let mut core = core_with(100);
        let now = Instant::now();
        let early = core.poll(now, &setup());
        assert!(audio_packets(&early).is_empty());
        let late = core.poll(now + Duration::from_millis(200), &setup());
        assert_eq!(audio_packets(&late).len(), 1);
        assert_eq!(core.accepted, FRAMES as u64);
    }

    #[test]
    fn a_pause_hands_back_what_was_not_heard_and_resuming_sends_it_again() {
        let mut core = core_with(FRAMES * 100);
        let start = Instant::now();
        core.poll(start, &setup());
        let all = pcm_of(FRAMES * 100, 0);
        // 2.5 s in, 0.5 s has been heard (clock 2.5 s less the 2 s latency).
        let at = run(&mut core, start, Duration::from_millis(2_500));
        let heard = core.heard_at(at, 88_200);
        assert_eq!(heard, 22_050);
        let flush = core.pause(at, 88_200);
        assert_eq!(flush.0, core.next_seq);
        assert_eq!(core.sent_index, heard);
        // The queue starts at the first frame not heard.
        let queued: Vec<u8> = core.pcm.iter().copied().collect();
        assert_eq!(queued[..], all[heard as usize * 4..]);
        assert!(core.paused);
        assert!(core.poll(at, &setup()).out.is_empty());
        // Resumed, the music starts a new run at the next timestamp with a marked packet.
        core.paused = false;
        let resumed = core.poll(at + Duration::from_secs(5), &setup());
        let packets = audio_packets(&resumed);
        assert_eq!(packets[0][1], 0xe0);
        let first =
            u32::from_be_bytes([packets[0][4], packets[0][5], packets[0][6], packets[0][7]]);
        assert_eq!(first, flush.1);
        let frame = alac::verbatim(&all[heard as usize * 4..][..alac::PCM_BYTES]);
        assert_eq!(frame.as_deref(), Some(&packets[0][12..]));
    }

    #[test]
    fn a_discard_forgets_everything_and_asks_for_a_flush_only_after_sending() {
        let mut core = core_with(FRAMES * 4);
        assert_eq!(core.discard(), None);
        let mut core = core_with(FRAMES * 4);
        core.poll(Instant::now(), &setup());
        assert!(core.discard().is_some());
        assert_eq!(
            (core.accepted, core.queued_frames(), core.history.len()),
            (0, 0, 0)
        );
        assert_eq!(core.discard(), None);
    }

    #[test]
    fn a_stream_that_fell_far_behind_starts_a_new_run_instead_of_bursting() {
        let mut core = core_with(FRAMES * 10);
        let start = Instant::now();
        core.poll(start, &setup());
        core.pcm.extend(pcm_of(FRAMES * 10, 1));
        core.accepted += (FRAMES * 10) as u64;
        let much_later = core.poll(start + Duration::from_secs(10), &setup());
        let packets = audio_packets(&much_later);
        assert_eq!(packets[0][1], 0xe0);
        assert_eq!(
            much_later
                .out
                .iter()
                .filter(|o| matches!(o, Out::Control(_)))
                .count(),
            1
        );
    }

    #[test]
    fn resends_cross_sequence_wrap_and_skip_flushed_packets() {
        let mut core = core_with(FRAMES * 200);
        core.next_seq = u16::MAX - 1;
        run(&mut core, Instant::now(), Duration::from_millis(1100));
        let across = rtp::Resend {
            first: u16::MAX - 2,
            count: 5,
        };
        let answers = resend_packets(&core.history, across, [4, 5]);
        assert_eq!(answers.len(), 4);
        assert_eq!(&answers[2][4..], core.history[2].packet.as_slice());
        core.history.remove(1);
        let request = rtp::Resend {
            first: u16::MAX - 1,
            count: 4,
        };
        let answers = resend_packets(&core.history, request, [4, 5]);
        assert_eq!(answers.len(), 3);
        assert_eq!(&answers[1][4..], core.history[1].packet.as_slice());
        assert_eq!(core.history[1].seq, 0);
        let large = rtp::Resend {
            count: u16::MAX,
            ..request
        };
        assert_eq!(
            resend_packets(&core.history, large, [0, 1]).len(),
            usize::from(RESEND_LIMIT) - 1
        );
    }

    #[test]
    fn old_packets_are_forgotten_but_recent_ones_can_be_asked_for() {
        let mut core = core_with(FRAMES * 400);
        let start = Instant::now();
        core.poll(start, &setup());
        let first = core.history.front().map(|s| s.seq);
        run(&mut core, start, Duration::from_secs(6));
        assert_ne!(core.history.front().map(|s| s.seq), first);
        assert!(core.history.len() < HISTORY_LIMIT);
    }

    #[test]
    fn a_receiver_that_stops_asking_for_the_time_is_gone() {
        let now = Instant::now();
        let ago = |s| now.checked_sub(Duration::from_secs(s)).unwrap_or(now);
        let timing = |started: u64, last: Option<u64>| Timing {
            started: ago(started),
            last: last.map(ago),
        };
        assert!(!timing_gone(&timing(100, Some(9)), now));
        assert!(timing_gone(&timing(100, Some(11)), now));
        assert!(!timing_gone(&timing(15, None), now));
        assert!(timing_gone(&timing(25, None), now));
    }

    #[test]
    fn the_progress_parameter_names_the_start_the_position_and_the_end() {
        assert_eq!(progress_text(1, 2, 3), "progress: 1/2/3\r\n");
    }
}
