//! Opening and keeping the sink: the retries of a busy device and the sink kept across a switch.
use super::*;

pub(crate) type SinkFactory =
    Box<dyn Fn(&SinkSpec, Observer, u64) -> Result<Box<dyn AudioSink>, String> + Send>;

/// How long a start waits for its sink. A wired open whose crystal misses its
/// start cycles the codec's rails in the kernel (≈1.9 s), and the sink opens a
/// second time: 2 s gave up during the second open even when it played (#52).
pub(crate) const OPEN_DEADLINE: Duration = Duration::from_secs(5);

/// How long a Bluetooth start waits for its sink. Opening it asks the headphones to start
/// the stream, and BlueZ waits 6 s for their answer (`REQ_TIMEOUT` in its avdtp.c) before it
/// reports the failure. Giving up before BlueZ does showed an error for headphones that were
/// only slow to answer, while their start was still in progress; now the real answer arrives
/// first, whichever it is.
pub(crate) const BLUETOOTH_OPEN_DEADLINE: Duration = Duration::from_secs(8);

/// The deadline of a start in `spec`'s output.
pub(crate) fn open_deadline(spec: &SinkSpec) -> Duration {
    match spec.output {
        // Video teardown runs on a different worker. Give audio its full
        // connection budget even when it waited for the previous owner.
        AudioOutput::AirPlay(_) => crate::airplay::RELEASE_LIMIT + OPEN_DEADLINE,
        AudioOutput::Bluetooth(_) => BLUETOOTH_OPEN_DEADLINE,
        AudioOutput::Wired => OPEN_DEADLINE,
    }
}

/// What one slow open can take (the crystal case above): no retry starts so
/// late that it cannot finish inside `OPEN_DEADLINE`.
pub(crate) const SLOW_OPEN: Duration = Duration::from_secs(2);

/// A busy output is tried again for this long from the first open (F24: the
/// headphone open refused with ALSA -16 for 1–3 s after a wake).
pub(crate) const BUSY_OPEN_FOR: Duration = Duration::from_secs(2);

/// How long a kept sink stays open after its stream ended or was stopped
/// for the next one: the next track or station starts in it well within this.
pub(crate) const KEEP_SINK_FOR: Duration = Duration::from_secs(2);

/// The fade-in a kept sink starts the next stream with, so that the new
/// stream does not start with a click where the old one was cut.
pub(crate) const SWITCH_FADE_MS: u32 = 10;

/// A sink between two streams, its queued audio dropped (wired) or playing on
/// (Bluetooth). Reopening the headphone output for every track power-cycles
/// the codec's amplifier and charge pump, on the rail of its crystal: a
/// marginal crystal stopped after enough of them (#52). The stock firmware
/// keeps its output open too. Reopening a Bluetooth output closes BlueALSA's
/// PCM, which releases the transport (AVDTP Suspend); the next open asks the
/// headphones to Start again. Some answer in up to 6 s, BlueZ's limit, and a
/// missed Start ends the link (F61: quick radio station changes). An open PCM
/// keeps the transport.
pub(crate) struct KeptSink {
    pub(crate) sink: Box<dyn AudioSink>,
    pub(crate) spec: SinkSpec,
    /// `reborn_audio::wired_epoch` when it opened.
    pub(crate) wired: u64,
    pub(crate) since: Instant,
    /// When it closes unless a stream takes it.
    pub(crate) until: Instant,
}

/// Keep a sink for the next stream. A wired sink's queued audio is dropped at
/// once (nothing of the old track plays on); a sink that cannot drop its audio
/// closes. A Bluetooth sink keeps its queued audio, under a tenth of a second,
/// and the next stream follows it without a break: dropping it stops the
/// packets to the headphones while BlueALSA flushes its encoder and the next
/// track's first samples arrive (55–62 ms per skip, measured 2026-11-04), and
/// the headphones play that time out of their buffer and never get it back,
/// since the stream stays started and the sender keeps real time (AirPods
/// Pro: crackle after two skips, silence after three). A Bluetooth pause
/// still closes its sink (F43): it stops, it does not switch.
pub(crate) fn keep_sink(
    sink: Option<Box<dyn AudioSink>>,
    opened: Option<(SinkSpec, u64)>,
    log: &Observer,
    id: u64,
) -> Option<KeptSink> {
    let (mut sink, (spec, wired)) = (sink?, opened?);
    if keeps_queued_audio(&spec) {
        let since = Instant::now();
        return Some(KeptSink {
            sink,
            spec,
            wired,
            since,
            until: since + KEEP_SINK_FOR,
        });
    }
    if let Err(e) = sink.discard() {
        log.emit(
            Level::Warn,
            "audio",
            "sink_keep_failed",
            &e,
            Some(id),
            json!({"recovery":"close"}),
        );
        return None;
    }
    let since = Instant::now();
    Some(KeptSink {
        sink,
        spec,
        wired,
        since,
        until: since + KEEP_SINK_FOR,
    })
}

/// A kept sink whose queued audio plays on into the next stream (Bluetooth).
pub(crate) fn keeps_queued_audio(spec: &SinkSpec) -> bool {
    matches!(spec.output, AudioOutput::Bluetooth(_))
}

/// The kept sink as the next stream's, `true` for reused. A Bluetooth sink
/// kept with its audio may have run empty meanwhile (the end of a song): it
/// is prepared again here, not by an underrun on the first write.
pub(crate) fn reuse_kept(
    mut sink: Box<dyn AudioSink>,
    spec: &SinkSpec,
) -> Result<(Box<dyn AudioSink>, bool), String> {
    if keeps_queued_audio(spec) {
        sink.pause(false)?;
    }
    Ok((sink, true))
}

/// Why a kept sink cannot play the next stream; None: it can, being exactly
/// the sink that stream wants (for Bluetooth the same transport generation and
/// codec), and for the wired output with the level and DAC filter it opened
/// with (the amplifier takes a new choice only when it powers up).
pub(crate) fn sink_change(
    kept: &SinkSpec,
    kept_wired: u64,
    wanted: &SinkSpec,
    wired: u64,
) -> Option<&'static str> {
    if kept.output != wanted.output {
        Some("output")
    } else if kept.rate != wanted.rate {
        Some("rate")
    } else if kept.format != wanted.format {
        Some("format")
    } else if kept != wanted {
        Some("spec")
    } else if matches!(kept.output, AudioOutput::Wired) && kept_wired != wired {
        Some("wired_settings")
    } else {
        None
    }
}

/// An output that is busy, not broken: ALSA -16 (EBUSY, also the activity
/// lease the sleep helper holds until the radios are back) or -11 (EAGAIN).
pub(crate) fn open_busy(error: &str) -> bool {
    error.starts_with("ALSA -16:") || error.starts_with("ALSA -11:")
}

/// The pause before busy retry `attempt` (from 1): 100 ms, growing to 250.
pub(crate) fn busy_open_delay(attempt: u32) -> Duration {
    Duration::from_millis((50 + 50 * u64::from(attempt)).min(250))
}

/// Open, and open again after a refusal. A codec whose crystal did not start
/// in time (#48) refuses one open; a second open a moment later plays. A busy
/// output is tried every 100–250 ms until `BUSY_OPEN_FOR` has passed. No retry
/// starts after `OPEN_DEADLINE` minus `SLOW_OPEN`. `refused` hears of each
/// refusal that is tried again, with the attempt number and the pause.
pub(crate) fn open_with_retries<T>(
    mut open: impl FnMut() -> Result<T, String>,
    mut refused: impl FnMut(&str, u32, Duration),
    mut pause: impl FnMut(Duration),
    elapsed: impl Fn() -> Duration,
) -> Result<T, String> {
    let mut attempt = 0u32;
    let mut other_retried = false;
    loop {
        let error = match open() {
            Ok(sink) => return Ok(sink),
            Err(error) => error,
        };
        let busy = open_busy(&error);
        let delay = if busy {
            busy_open_delay(attempt + 1)
        } else {
            Duration::from_millis(250)
        };
        let resume = elapsed() + delay;
        let again = resume + SLOW_OPEN <= OPEN_DEADLINE
            && if busy {
                resume <= BUSY_OPEN_FOR
            } else {
                !std::mem::replace(&mut other_retried, true)
            };
        if !again {
            return Err(error);
        }
        attempt += 1;
        refused(&error, attempt, delay);
        pause(delay);
    }
}
