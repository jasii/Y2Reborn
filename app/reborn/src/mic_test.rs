//! Explicit five-second, RAM-only test for the experimental Y2 capture link.
use crate::Runtime;
use reborn_core::{PlaybackState, Screen};
use reborn_ui::diagnostics::Mic;
use std::sync::Arc;
use std::{
    io::{Read, Write},
    process::Child,
    sync::mpsc::{channel, Receiver, Sender, TryRecvError},
    time::{Duration, Instant},
};

pub(super) fn initial_state() -> Mic {
    if reborn_platform::microphone::input(false).is_some() {
        Mic::Ready
    } else {
        Mic::Unavailable
    }
}

#[derive(Default)]
pub(super) struct Test {
    capture: Option<Recording>,
    speech: Option<Speech>,
    clip: Option<Clip>,
    listening: Option<crate::playback::Listening>,
}

struct Clip {
    playback: [Arc<[i16]>; 2],
    speech: Arc<[u8]>,
}

// Convert the fixed 48 kHz stereo input to the Y2's 44.1 kHz output.
// Remove each channel's DC offset. A shared, bounded gain preserves
// differences between channels. Fade the edges to suppress start/stop pops.
fn record(mut pipe: impl Read) -> std::io::Result<Clip> {
    let mut audio = vec![0u8; 48000 * 5 * 4];
    pipe.read_exact(&mut audio)?;
    let frames = audio.as_chunks::<4>().0;
    let sample = |i: usize, ch: usize| {
        i32::from(i16::from_le_bytes([
            frames[i][2 * ch],
            frames[i][2 * ch + 1],
        ]))
    };
    let mean: [i32; 2] = std::array::from_fn(|ch| {
        ((0..frames.len())
            .map(|i| i64::from(sample(i, ch)))
            .sum::<i64>()
            / frames.len() as i64) as i32
    });
    let peak = (2400..frames.len())
        .map(|i| {
            (sample(i, 0) - mean[0])
                .abs()
                .max((sample(i, 1) - mean[1]).abs())
        })
        .max()
        .unwrap_or(0);
    let gain = (16000.0 / peak.max(1) as f32).min(16.0);
    let n = reborn_audio::WIRED_RATE as usize * 5;
    // Both channels sounded clear on hardware. Use left to avoid phase
    // cancellation. Filter at the native rate before decimating by three.
    let mono = (0..frames.len())
        .map(|i| (sample(i, 0) - mean[0]) as f32 * gain)
        .collect::<Vec<_>>();
    let speech = speech_pcm(&mono);
    let playback = std::array::from_fn(|ch| {
        (0..n)
            .map(|out| {
                let i = out * 160 / 147;
                let frac = (out * 160 % 147) as f32 / 147.0;
                let a = sample(i, ch) - mean[ch];
                let b = sample((i + 1).min(frames.len() - 1), ch) - mean[ch];
                let fade = out.min(n - 1 - out).min(441) as f32 / 441.0;
                (((b - a) as f32 * frac + a as f32) * gain * fade).clamp(-16000.0, 16000.0) as i16
            })
            .collect::<Vec<_>>()
            .into()
    });
    Ok(Clip { playback, speech })
}

pub(super) fn speech_pcm(mono: &[f32]) -> Arc<[u8]> {
    // Symmetric, windowed low-pass filter. Zero-pad only at clip edges.
    const FIR: [f32; 15] = [
        -0.001, -0.006, -0.015, -0.017, 0.019, 0.113, 0.249, 0.316, 0.249, 0.113, 0.019, -0.017,
        -0.015, -0.006, -0.001,
    ];
    (0..mono.len())
        .step_by(3)
        .flat_map(|i| {
            let filtered: f32 = FIR
                .iter()
                .enumerate()
                .map(|(k, weight)| {
                    weight
                        * mono
                            .get((i + k).wrapping_sub(7))
                            .copied()
                            .unwrap_or_default()
                })
                .sum();
            (filtered as i16).to_le_bytes()
        })
        .collect::<Vec<_>>()
        .into()
}

type Response = Result<(u32, String), &'static str>;
struct Speech {
    child: Child,
    started: Instant,
    input: Option<Sender<Arc<[u8]>>>,
    output: Receiver<Response>,
}

impl Drop for Speech {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn transcript(
    output: &str,
    mode: &str,
    catalog: &crate::mic_catalog::Catalog,
) -> Option<(u32, String)> {
    let mut lines = output.lines();
    let fields = lines
        .next()?
        .split_whitespace()
        .map(str::parse::<u32>)
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    let [peak, load, duration, first, warm, full] = fields.as_slice() else {
        return None;
    };
    if *duration == 0 {
        return Some((*peak, "No speech detected".into()));
    }
    let raw = lines.next()?.trim();
    let again = lines.next()?.trim();
    let original = lines.next()?.trim();
    let mut text = if raw.is_empty() {
        "No words recognized".into()
    } else {
        raw.to_owned()
    };
    if let Some(name) = catalog.best(raw) {
        text.push_str(&format!("\nCatalog match\n{name}"));
    } else {
        text.push_str("\nNo close match");
    }
    let threads = if mode == "2" { 2 } else { 4 };
    text.push_str(&format!(
        "\n{threads} threads • {duration} ms audio\nLoad {load} ms\nFirst {first} ms"
    ));
    if mode != "quick" {
        text.push_str(&format!("\nRepeat {warm} ms\nFull 5 s • {full} ms"));
        if again != raw {
            text.push_str(&format!("\nRepeat heard\n{again}"));
        }
        if original != raw {
            text.push_str(&format!("\nFull clip heard\n{original}"));
        }
        if again == raw && original == raw {
            text.push_str("\nAll three agree");
        }
    }
    Some((*peak, text))
}

impl Speech {
    fn start(rt: &Runtime, mode: &'static str) -> Option<Self> {
        let started = Instant::now();
        let child = reborn_platform::microphone::recognizer(mode).ok()?;
        let (tx, output) = channel();
        let (send, receive) = channel::<Arc<[u8]>>();
        let mut job = Self {
            child,
            started,
            input: Some(send),
            output,
        };
        let mut input = job.child.stdin.take()?;
        let reader = job.child.stdout.take()?;
        let mut catalog = crate::mic_catalog::Catalog::snapshot(rt);
        std::thread::Builder::new()
            .name("mic-speech".into())
            .spawn(move || {
                let Ok(samples) = receive.recv() else { return };
                if input.write_all(&samples).is_err() {
                    return;
                }
                drop(input);
                catalog.load();
                let mut result = String::new();
                if reader.take(4096).read_to_string(&mut result).is_ok() {
                    let _ = tx.send(transcript(&result, mode, &catalog).ok_or("Invalid result"));
                }
            })
            .ok()?;
        Some(job)
    }

    fn poll(&mut self, samples: &Arc<[u8]>) -> Option<Response> {
        if let Some(send) = self.input.take() {
            if send.send(samples.clone()).is_err() {
                return Some(Err("Speech pipe failed"));
            }
        }
        if self.started.elapsed() > Duration::from_secs(120) {
            return Some(Err("Recognition timed out"));
        }
        match self.child.try_wait() {
            Ok(None) => return None,
            Ok(Some(status)) if status.success() => (),
            _ => return Some(Err("Recognizer failed")),
        }
        match self.output.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err("Speech pipe failed")),
        }
    }
}

struct Recording {
    child: Child,
    started: Instant,
    updates: Receiver<Mic>,
    clip: Receiver<Clip>,
}

impl Drop for Recording {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Recording {
    fn start(mode: Mic) -> Option<Self> {
        let digital = mode == Mic::Digital;
        let (audio, clip) = channel();
        let mut child = reborn_platform::microphone::capture(digital)?;
        let (tx, updates) = channel();
        let pipe = child.stdout.take()?;
        let recording = Self {
            child,
            started: Instant::now(),
            updates,
            clip,
        };
        std::thread::Builder::new()
            .name("mic-level".into())
            .spawn(move || {
                if matches!(mode, Mic::Record | Mic::Quick) {
                    if let Ok(samples) = record(pipe) {
                        if audio.send(samples).is_ok() {
                            let _ = tx.send(Mic::Recorded);
                        }
                    }
                    return;
                }
                let result = if digital {
                    check_digital(pipe, reborn_platform::microphone::route_check)
                } else {
                    measure(pipe, &tx, reborn_platform::microphone::route_check)
                };
                if let Ok(level) = result {
                    let _ = tx.send(level);
                }
            })
            .ok()?;
        Some(recording)
    }

    fn poll(&self) -> Option<Mic> {
        if self.started.elapsed() > Duration::from_secs(8) {
            return Some(Mic::Failed("Microphone timed out"));
        }
        match self.updates.try_recv() {
            Ok(update) => Some(update),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Mic::Failed("Capture failed • stop FM")),
        }
    }
}

impl Test {
    fn listen(&mut self, rt: &mut Runtime, right: bool) -> Option<Mic> {
        let speaker = rt.speaker_route();
        if !matches!(rt.model.output, reborn_core::AudioOutput::Wired)
            || !matches!(rt.model.cast_target, reborn_core::CastTarget::ThisPlayer)
            || !(speaker || rt.headphones == Some(true))
        {
            rt.ui.flash("Use speaker or wired headphones");
            return Some(Mic::Recorded);
        }
        if let Some(player) = &self.listening {
            if player.speaker != speaker {
                return Some(Mic::Recorded);
            }
            match player.poll() {
                Ok(()) => return Some(Mic::Recorded),
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => {
                    rt.ui.flash("Playback interrupted");
                    return Some(Mic::Recorded);
                }
            }
        }
        let Some(clip) = &self.clip else {
            return Some(Mic::Ready);
        };
        if rt.model.settings.volume == 0 {
            rt.ui.flash("Turn up the volume");
            return Some(Mic::Recorded);
        }
        rt.release_hold();
        rt.playback.set_volume(rt.model.settings.volume);
        self.listening = rt.click_spec(speaker).and_then(|spec| {
            rt.playback
                .preview(spec, clip.playback[usize::from(right)].clone())
        });
        if self.listening.is_none() {
            rt.ui.flash("Audio output unavailable");
            return Some(Mic::Recorded);
        }
        None
    }

    fn transcribe(&mut self, rt: &mut Runtime) -> Option<Mic> {
        let Some(clip) = &self.clip else {
            return Some(Mic::Ready);
        };
        if self.speech.is_none() {
            let mode = match rt.ui.mic {
                Mic::Benchmark(4) => "4",
                Mic::Benchmark(_) => "2",
                _ => "quick",
            };
            self.speech = Speech::start(rt, mode);
        }
        let (millis, result) = match self.speech.as_mut() {
            Some(job) => (
                job.started.elapsed().as_millis() as u64,
                job.poll(&clip.speech)?,
            ),
            None => (0, Err("Recognizer missing")),
        };
        let (peak_kib, text) = result.unwrap_or_else(|err| (0, err.into()));
        rt.ui.mic_text = text;
        Some(Mic::Transcript { millis, peak_kib })
    }

    pub(super) fn tick(&mut self, rt: &mut Runtime) {
        let state = rt.ui.mic;
        // A multi-pass decode can outlast the idle timeout. Explicit sleep,
        // Back and shutdown still cancel it immediately.
        if state.running() && !rt.model.screen_off {
            rt.last_activity = Instant::now();
        }
        if !matches!(state, Mic::Listen(_)) {
            self.listening = None;
        }
        if !matches!(state, Mic::Quick | Mic::Transcribe | Mic::Benchmark(_)) {
            self.speech = None;
        }
        if !matches!(state, Mic::Transcript { .. }) {
            rt.ui.mic_text.clear();
        }
        if !state.running() && !state.has_clip() {
            self.capture = None;
            self.clip = None;
            return;
        }
        let m = &rt.model;
        let next = if m.screen != Screen::DiagnosticSection
            || m.navigation.filter != "mic"
            || m.screen_off
            || m.platform.shutting_down.is_some()
        {
            Mic::Ready
        } else if matches!(
            m.playback,
            PlaybackState::Playing | PlaybackState::Buffering
        ) {
            Mic::Failed("Pause playback first")
        } else if matches!(state, Mic::Transcribe | Mic::Benchmark(_)) {
            let Some(next) = self.transcribe(rt) else {
                return;
            };
            next
        } else if matches!(state, Mic::Recorded | Mic::Transcript { .. }) {
            return;
        } else if let Mic::Listen(right) = state {
            let Some(next) = self.listen(rt, right) else {
                return;
            };
            next
        } else if let Some(recording) = &self.capture {
            let Some(next) = recording.poll() else { return };
            if next == Mic::Recorded {
                self.clip = recording.clip.try_recv().ok();
                if state == Mic::Quick {
                    self.capture = None;
                    if let Some(job) = &mut self.speech {
                        job.started = Instant::now();
                    }
                    rt.ui.mic = Mic::Transcribe;
                    rt.dirty.mark_render();
                    return;
                }
            }
            next
        } else if matches!(state, Mic::Start | Mic::Digital | Mic::Record | Mic::Quick) {
            self.clip = None;
            let digital = state == Mic::Digital;
            if reborn_platform::microphone::input(digital).is_none() {
                Mic::Failed(if digital {
                    "Digital device missing"
                } else {
                    "Mic device missing"
                })
            } else {
                self.capture = Recording::start(state);
                if self.capture.is_some() {
                    if state == Mic::Quick {
                        self.speech = Speech::start(rt, "quick");
                    }
                    return;
                }
                Mic::Failed("Cannot open microphone")
            }
        } else {
            Mic::Ready
        };
        if !next.running() {
            self.capture = None;
            self.listening = None;
        }
        self.speech = None;
        if !next.has_clip() {
            rt.ui.mic_text.clear();
            self.clip = None;
        }
        rt.ui.mic = next;
        rt.dirty.mark_render();
    }
}

#[derive(Default, Copy, Clone)]
struct Level {
    min: i16,
    max: i16,
    sum: i64,
    power: i64,
    count: u32,
    clipped: bool,
}

impl Level {
    fn add(&mut self, sample: i16) {
        if self.count == 0 {
            self.min = sample;
            self.max = sample;
        } else {
            self.min = self.min.min(sample);
            self.max = self.max.max(sample);
        }
        let v = i64::from(sample);
        self.sum += v;
        self.power += v * v;
        self.count += 1;
        self.clipped |= v.abs() >= 32767;
    }

    fn rms(self) -> u32 {
        let n = f64::from(self.count);
        (self.power as f64 / n - (self.sum as f64 / n).powi(2))
            .sqrt()
            .round() as u32
    }
}

// Independent control through the same DMA path. Do not count this as speech.
fn check_digital(mut pipe: impl Read, check: impl Fn() -> Option<i32>) -> std::io::Result<Mic> {
    let mut block = [0u8; 4800 * 4];
    let mut levels = [Level::default(); 2];
    let mut route = None;
    for i in 0..20 {
        pipe.read_exact(&mut block)?;
        if i == 8 {
            route = check();
        }
        if i < 4 {
            continue;
        }
        for frame in block.as_chunks::<4>().0 {
            levels[0].add(i16::from_le_bytes([frame[0], frame[1]]));
            levels[1].add(i16::from_le_bytes([frame[2], frame[3]]));
        }
    }
    Ok(Mic::DigitalResult {
        route,
        rms: levels.map(Level::rms),
    })
}

fn measure(
    mut pipe: impl Read,
    updates: &Sender<Mic>,
    check: impl Fn() -> Option<i32>,
) -> std::io::Result<Mic> {
    // Count 100 ms blocks. Ignore startup noise and the transition to speech.
    let mut block = [0u8; 4800 * 4];
    let mut quiet = [Level::default(); 2];
    let mut speech = quiet;
    let mut route = None;
    for i in 0..50 {
        pipe.read_exact(&mut block)?;
        if i == 0 {
            let _ = updates.send(Mic::Quiet);
        }
        if i == 10 {
            route = check();
        }
        if i == 19 {
            let _ = updates.send(Mic::Speak);
        }
        let levels = match i {
            4..=18 => &mut quiet,
            22..=49 => &mut speech,
            _ => continue,
        };
        for frame in block.as_chunks::<4>().0 {
            levels[0].add(i16::from_le_bytes([frame[0], frame[1]]));
            levels[1].add(i16::from_le_bytes([frame[2], frame[3]]));
        }
    }
    Ok(Mic::Result {
        range: std::array::from_fn(|i| {
            (
                quiet[i].min.min(speech[i].min),
                quiet[i].max.max(speech[i].max),
            )
        }),
        route,
        quiet: quiet.map(Level::rms),
        speech: speech.map(Level::rms),
        clipped: [
            quiet[0].clipped || speech[0].clipped,
            quiet[1].clipped || speech[1].clipped,
        ],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_retains_duration_and_channels_without_dc_or_overflow() {
        let mut input = vec![0u8; 48000 * 5 * 4];
        for (i, frame) in input.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            frame[..2]
                .copy_from_slice(&(if i % 96 < 48 { 1000i16 } else { -1000i16 }).to_le_bytes());
            frame[2..].copy_from_slice(&451i16.to_le_bytes());
        }
        let clip = record(input.as_slice()).unwrap();
        let [left, right] = clip.playback;
        assert_eq!(clip.speech.len(), 16000 * 5 * 2);
        assert!(clip.speech.iter().any(|&v| v != 0));
        assert_eq!(left.len(), 44100 * 5);
        assert!(right.iter().all(|v| *v == 0));
        assert_eq!(left.iter().copied().max(), Some(16000));
        assert_eq!(left[0], 0);
        assert_eq!(left[left.len() - 1], 0);
        assert!(record(&input[1..]).is_err());
    }

    #[test]
    fn parse_measurements_and_speech() {
        let catalog = crate::mic_catalog::Catalog::default();
        let raw = "12345 200 1520 900 850 2000\nPlay music\nPlay music\nPlay more music\n";
        let (peak, text) = transcript(raw, "4", &catalog).unwrap();
        assert_eq!(peak, 12345);
        assert!(text.contains("Repeat 850 ms"));
        assert!(text.contains("Full clip heard\nPlay more music"));
        assert!(transcript("12 200 0 0 0 0\n\n\n\n", "quick", &catalog)
            .unwrap()
            .1
            .contains("No speech"));
        assert!(transcript("bad\nhello", "quick", &catalog).is_none());
    }

    #[test]
    fn digital_control_ignores_startup_and_separates_channels() {
        let mut audio = vec![255; 48000 * 4 * 2];
        for pair in audio[4800 * 4 * 4..].as_chunks_mut::<8>().0 {
            pair.copy_from_slice(&[0, 1, 0, 0, 0, 255, 0, 0]);
        }
        assert_eq!(
            check_digital(audio.as_slice(), || Some(0)).unwrap(),
            Mic::DigitalResult {
                route: Some(0),
                rms: [256, 0]
            }
        );
        assert!(check_digital(&audio[4..], || None).is_err());
    }

    #[test]
    fn zero_rms_distinguishes_silence_from_a_stuck_sample() {
        let audio = [0, 0, 42, 0].repeat(48000 * 5);
        let (tx, _) = channel();
        assert_eq!(
            measure(audio.as_slice(), &tx, || Some(0x700)).unwrap(),
            Mic::Result {
                quiet: [0; 2],
                speech: [0; 2],
                clipped: [false; 2],
                range: [(0, 0), (42, 42)],
                route: Some(0x700)
            }
        );
    }

    #[test]
    fn speech_removes_dc_and_detects_clipping_and_short_reads() {
        let mut audio = vec![0u8; 48000 * 4 * 2];
        for _ in 0..72000 {
            for v in [1200i16, 32767, -800, -32767] {
                audio.extend(v.to_le_bytes());
            }
        }
        let (tx, rx) = channel();
        let result = measure(audio.as_slice(), &tx, || Some(0)).unwrap();
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [Mic::Quiet, Mic::Speak]);
        assert_eq!(
            result,
            Mic::Result {
                range: [(-800, 1200), (-32767, 32767)],
                route: Some(0),
                quiet: [0, 0],
                speech: [1000, 32767],
                clipped: [false, true]
            }
        );
        assert!(measure(&audio[..audio.len() - 4], &tx, || None).is_err());
    }
}
