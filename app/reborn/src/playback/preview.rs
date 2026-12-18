//! Local microphone review uses the idle wired sink, never the media queue.
use super::*;

pub(crate) struct Listening {
    cancel: Arc<AtomicBool>,
    done: Receiver<()>,
    pub(crate) speaker: bool,
}
impl Drop for Listening {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}
impl Listening {
    pub(crate) fn poll(&self) -> Result<(), TryRecvError> {
        self.done.try_recv()
    }
}

pub(super) struct Preview {
    samples: Arc<[i16]>,
    at: usize,
    cancel: Arc<AtomicBool>,
    done: SyncSender<()>,
    pcm: Vec<u8>,
}

impl Playback {
    pub(crate) fn preview(&self, spec: SinkSpec, samples: Arc<[i16]>) -> Option<Listening> {
        if spec.output != AudioOutput::Wired
            || spec.rate != reborn_audio::WIRED_RATE
            || spec.channels != 2
        {
            return None;
        }
        let speaker = spec.speaker;
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, done) = sync_channel(1);
        let preview = Preview {
            samples,
            at: 0,
            cancel: cancel.clone(),
            done: tx,
            pcm: Vec::with_capacity(8192),
        };
        self.sink
            .try_send(SinkCommand::Preview(spec, preview))
            .ok()?;
        Some(Listening {
            cancel,
            done,
            speaker,
        })
    }
}

impl Preview {
    pub(super) fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }
    // One bounded write per pass so transport changes and Stop remain responsive.
    pub(super) fn feed(&mut self, sink: &mut dyn AudioSink, format: PcmFormat, gain: f64) -> bool {
        if self.cancelled() {
            let _ = sink.discard();
            return false;
        }
        let delay = sink.delay();
        if self.at == self.samples.len() {
            if delay > 0 {
                return true;
            }
            let _ = self.done.try_send(());
            return false;
        }
        if delay >= 2048 {
            return true;
        }
        let scale = gain
            * match format {
                PcmFormat::S16LE => 1.0,
                PcmFormat::S24LE => 256.0,
                PcmFormat::S32LE => 65536.0,
            };
        self.pcm.clear();
        for &sample in self.samples[self.at..].iter().take(1024) {
            let value = f64::from(sample) * scale;
            for _ in 0..2 {
                crate::volume::encode(value, format, &mut self.pcm);
            }
        }
        match sink.write(&self.pcm) {
            Ok(n) => {
                self.at += n;
                true
            }
            Err(_) => false,
        }
    }
}
