//! Read 20 ms at a time. Keep context before the first word, and stop
//! collecting input after a sustained pause. No audio is written to disk.
use std::io::Read;
use std::process::Child;
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

const BLOCK: usize = 960;
const LIMIT: usize = 250;
type Audio = Result<Vec<u8>, &'static str>;

pub(super) struct Capture {
    child: Child,
    start: Instant,
    finish: Sender<()>,
    output: Receiver<Audio>,
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Capture {
    pub(super) fn start() -> Option<Self> {
        let (finish, end) = channel();
        let (tx, output) = channel();
        let mut job = Self {
            child: reborn_platform::microphone::capture(false)?,
            start: Instant::now(),
            finish,
            output,
        };
        let reader = job.child.stdout.take()?;
        std::thread::Builder::new()
            .name("voice-input".into())
            .spawn(move || {
                let _ = tx.send(collect(reader, end));
            })
            .ok()?;
        Some(job)
    }

    pub(super) fn progress(&self) -> u8 {
        (self.start.elapsed().as_millis() / 50).min(100) as u8
    }

    pub(super) fn poll(&self, finish: bool) -> Option<Audio> {
        if self.start.elapsed() > Duration::from_secs(8) {
            return Some(Err("Microphone timed out"));
        }
        if finish {
            let _ = self.finish.send(());
        }
        match self.output.try_recv() {
            Ok(value) => Some(value),
            Err(TryRecvError::Empty) => None,
            Err(_) => Some(Err("Microphone unavailable")),
        }
    }
}

#[derive(Default)]
struct Detector {
    floor: f32,
    run: usize,
    first: Option<usize>,
    last: usize,
}

impl Detector {
    fn observe(&mut self, frame: usize, level: f32) -> bool {
        // Ignore the analog path settling. A low starting floor allows a
        // word spoken immediately to count even without an initial pause.
        if frame < 3 {
            return false;
        }
        let threshold = (self.floor * 2.8).max(12.);
        if level >= threshold {
            self.run += 1;
            if self.run >= 3 {
                self.first.get_or_insert(frame - 2);
                self.last = frame;
            }
        } else {
            self.run = 0;
            self.floor = self.floor * 0.85 + level * 0.15;
        }
        self.first.is_some() && frame - self.last >= 35 && self.run == 0
    }
}

fn collect(mut pipe: impl Read, finish: Receiver<()>) -> Audio {
    let mut audio = Vec::with_capacity(BLOCK * LIMIT);
    let mut bytes = [0u8; BLOCK * 4];
    let mut levels = Vec::with_capacity(LIMIT);
    let mut detector = Detector {
        floor: 5.,
        ..Default::default()
    };
    for frame in 0..LIMIT {
        pipe.read_exact(&mut bytes)
            .map_err(|_| "Check microphone or stop FM")?;
        let block = bytes.as_chunks::<4>().0;
        let samples = || {
            block
                .iter()
                .map(|b| i16::from_le_bytes([b[0], b[1]]) as f32)
        };
        let mean = samples().sum::<f32>() / BLOCK as f32;
        let level = samples().map(|x| (x - mean).abs()).sum::<f32>() / BLOCK as f32;
        levels.push(level);
        audio.extend(samples());
        if detector.observe(frame, level) || finish.try_recv().is_ok() {
            break;
        }
    }
    let first = detector.first.ok_or("No speech detected")?;
    // A steady fan may sit above the quiet-room trigger. Estimate the
    // background again using the whole utterance before accepting it.
    let mut sorted = levels[3..].to_vec();
    sorted.sort_unstable_by(f32::total_cmp);
    let floor = sorted[sorted.len() / 10];
    let high = sorted[sorted.len() * 95 / 100];
    if sorted.len() >= 20 && high < floor * 1.6 {
        return Err("No clear speech");
    }
    let start = first.saturating_sub(12).max(3) * BLOCK;
    let end = ((detector.last + 13) * BLOCK).min(audio.len());
    let clip = &mut audio[start..end];
    let mean = clip.iter().sum::<f32>() / clip.len() as f32;
    let peak = clip.iter().map(|x| (x - mean).abs()).fold(1f32, f32::max);
    let gain = (16000. / peak).min(16.);
    for sample in clip.iter_mut() {
        *sample = (*sample - mean) * gain;
    }
    // Keep the same bounded frame protocol as the diagnostic. Silence
    // padding is stripped before inference and never sent to the model.
    let mut pcm = speech_pcm(clip);
    pcm.resize(160000, 0);
    Ok(pcm)
}

/// Convert 48 kHz mono samples to 16 kHz signed little-endian speech frames.
pub(super) fn speech_pcm(mono: &[f32]) -> Vec<u8> {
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
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_constant_offset_and_stops_after_a_phrase() {
        let (_tx, rx) = channel();
        let input = vec![23u8; BLOCK * 4 * LIMIT];
        assert_eq!(collect(input.as_slice(), rx), Err("No speech detected"));
        let mut noise = vec![0u8; BLOCK * 4 * LIMIT];
        for frame in noise.as_chunks_mut::<8>().0.iter_mut() {
            frame[0] = 60;
        }
        assert_eq!(
            collect(noise.as_slice(), channel().1),
            Err("No clear speech")
        );
        let mut input = vec![0u8; BLOCK * 4 * 80];
        for (i, b) in input
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .enumerate()
            .skip(BLOCK * 8)
            .take(BLOCK * 30)
        {
            b[0] = if i % 100 < 50 { 100 } else { 0 };
        }
        let pcm = collect(input.as_slice(), channel().1).unwrap();
        assert_eq!(pcm.len(), 160000);
        assert!(pcm[..24000].iter().any(|&b| b != 0));
        assert!(pcm[40000..].iter().all(|&b| b == 0));
    }
}
