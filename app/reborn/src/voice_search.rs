//! Short-lived local speech helper. The keyboard owns review and submission.
//! No network requests, files or transcript logging in this path.
use crate::{mic_catalog::Catalog, voice_capture::Capture, Runtime};
use reborn_core::PlaybackState;
use reborn_platform::microphone;
use reborn_ui::{
    keyboard::{Purpose, Voice},
    SearchFilter,
};
use std::{
    io::{BufRead, BufReader, Write},
    process::Child,
    sync::mpsc::{channel, Receiver, Sender, TryRecvError},
    time::{Duration, Instant},
};

struct Engine {
    child: Child,
    send: Sender<(Vec<u8>, Catalog)>,
    result: Receiver<Voice>,
    used: Instant,
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn review(text: &str, catalog: &Catalog) -> Voice {
    let raw = text.trim().trim_end_matches(['.', '!', '?']).trim();
    if raw.is_empty() {
        return Voice::Error("No words recognized");
    }
    let suggestion = catalog
        .best(raw)
        .filter(|value| !value.eq_ignore_ascii_case(raw) && value.chars().count() <= 40)
        .map(str::to_owned);
    Voice::Review {
        raw: raw.chars().take(40).collect(),
        suggestion,
        original: false,
        choice: Default::default(),
    }
}

impl Engine {
    fn start() -> Option<Self> {
        let child = microphone::recognizer("serve").ok()?;
        let (send, rx) = channel::<(Vec<u8>, Catalog)>();
        let (tx, result) = channel();
        let mut engine = Self {
            child,
            send,
            result,
            used: Instant::now(),
        };
        let mut input = engine.child.stdin.take()?;
        let mut reader = BufReader::new(engine.child.stdout.take()?);
        std::thread::Builder::new()
            .name("search-speech".into())
            .spawn(move || {
                while let Ok((pcm, mut catalog)) = rx.recv() {
                    if input.write_all(&pcm).is_err() {
                        break;
                    }
                    drop(pcm);
                    catalog.load();
                    let mut line = String::new();
                    if !matches!(reader.read_line(&mut line), Ok(1..)) {
                        break;
                    }
                    if tx.send(review(&line, &catalog)).is_err() {
                        break;
                    }
                }
            })
            .ok()?;
        Some(engine)
    }
}

#[derive(PartialEq)]
struct Target {
    scope: Option<SearchFilter>,
    accounts: [u64; 4],
}

impl Target {
    fn current(rt: &Runtime) -> Option<Self> {
        let k = rt.ui.keyboard.as_ref()?;
        let scope = match k.purpose {
            Purpose::LibrarySearch => Some(rt.ui.search_filter.clone()),
            Purpose::NavidromeSearch => Some(SearchFilter::Navidrome),
            Purpose::AudiobookshelfSearch => Some(SearchFilter::Audiobookshelf),
            // Radio uses raw speech only.
            Purpose::RadioSearch | Purpose::SpotifySearch => None,
            _ => return None,
        };
        Some(Self {
            scope,
            accounts: [
                rt.navidrome.storage.identity,
                rt.audiobookshelf.storage.identity,
                rt.ui.plex.poster_scope,
                rt.ui.jf.poster_scope,
            ],
        })
    }
}

pub(super) struct Search {
    enabled: bool,
    mic_ready: bool,
    target: Option<Target>,
    engine: Option<Engine>,
    capture: Option<Capture>,
    paused: Option<u64>,
    pending: bool,
    memory_check: Option<Instant>,
    low: bool,
}

impl Search {
    pub(super) fn new() -> Self {
        Self {
            enabled: microphone::speech_available(),
            mic_ready: false,
            target: None,
            engine: None,
            capture: None,
            paused: None,
            pending: false,
            memory_check: None,
            low: false,
        }
    }

    fn release(&mut self, rt: &mut Runtime) {
        self.capture = None;
        if self.paused.take() == Some(rt.model.generation)
            && rt.model.platform.shutting_down.is_none()
            && !rt.casting()
        {
            if rt.model.current().is_some_and(|track| track.is_spotify())
                && rt.model.playback == PlaybackState::Paused
            {
                if let Err(error) = rt.toggle() {
                    rt.ui.flash(error);
                }
            } else {
                rt.resume_in_place();
            }
        }
    }

    fn stop(&mut self, rt: &mut Runtime) {
        self.release(rt);
        if self.pending {
            self.engine = None;
        }
        self.pending = false;
    }

    fn check_memory(&mut self) {
        if self
            .memory_check
            .is_none_or(|at| at.elapsed() >= Duration::from_secs(1))
        {
            self.memory_check = Some(Instant::now());
            if let Some(kib) = microphone::available_kib() {
                // Leave room for the measured 129 MiB model plus UI/audio.
                self.low = kib
                    < if self.engine.is_some() {
                        64 * 1024
                    } else {
                        208 * 1024
                    };
            }
        }
    }

    pub(super) fn tick(&mut self, rt: &mut Runtime) {
        rt.ui.check_search_scope();
        if !self.enabled {
            return;
        }
        let unavailable = rt.model.screen_off
            || rt.model.platform.shutting_down.is_some()
            || rt.ui.mic.running()
            || rt.ui.pairing.is_some()
            || rt.model.navigation.modal.is_some();
        let target = Target::current(rt);
        if !unavailable && target.is_some() && !self.mic_ready {
            if self.target.is_some() {
                return;
            }
            self.mic_ready = microphone::input(false).is_some();
            if !self.mic_ready {
                self.target = target;
                return;
            }
        }
        let reserve = self.engine.is_some() || (target.is_some() && !unavailable);
        if let Some(worker) = &mut rt.thumbs {
            worker.voice(reserve);
        }
        if self.engine.is_some() || target.is_some() {
            self.check_memory();
        }
        if unavailable || self.low {
            self.stop(rt);
            self.engine = None;
            self.target = None;
            if unavailable {
                self.mic_ready = false;
            }
            if let Some(k) = rt.ui.keyboard.as_mut() {
                if k.voice.active() {
                    k.voice = Voice::Idle;
                    rt.dirty.mark_render();
                    if self.low {
                        rt.ui.flash("Low memory • use keyboard");
                    }
                }
            }
            return;
        }
        if !self.pending
            && self.capture.is_none()
            && self
                .engine
                .as_ref()
                .is_some_and(|e| e.used.elapsed() >= Duration::from_secs(30))
        {
            self.engine = None;
            self.memory_check = None;
        }
        if target.is_none() {
            self.mic_ready = false;
        }
        if self.target != target {
            self.stop(rt);
            self.target = target;
            if self.target.is_some() {
                if let Some(k) = rt.ui.keyboard.as_mut() {
                    // Discard any review from the old account or scope.
                    if k.voice.active() {
                        k.voice = Voice::Idle;
                    }
                    k.enable_voice();
                    rt.dirty.mark_render();
                }
                if self.engine.is_none() {
                    self.engine = Engine::start();
                }
            }
        }
        let Some(k) = rt.ui.keyboard.as_mut().filter(|k| k.search_input()) else {
            return;
        };
        if k.voice == Voice::Off {
            k.enable_voice();
            rt.dirty.mark_render();
        }
        let state = k.voice.clone();
        if !state.recording() && state != Voice::Working {
            if self.capture.is_some() || self.pending {
                self.stop(rt);
            }
            return;
        }
        rt.last_activity = Instant::now();
        let next = match self.advance(rt, &state) {
            Ok(next) => next,
            Err(reason) => {
                self.stop(rt);
                Voice::Error(reason)
            }
        };
        if next != state {
            if let Some(k) = rt.ui.keyboard.as_mut() {
                k.voice = next;
            }
            rt.dirty.mark_render();
        }
    }

    fn advance(&mut self, rt: &mut Runtime, state: &Voice) -> Result<Voice, &'static str> {
        if *state == Voice::Start {
            self.stop(rt);
            if self
                .engine
                .as_mut()
                .is_some_and(|e| !matches!(e.child.try_wait(), Ok(None)))
            {
                self.engine = None;
            }
            if self.engine.is_none() {
                self.engine = Engine::start();
            }
            if self.engine.is_none() {
                return Err("Speech model unavailable");
            }
            if !rt.casting() {
                match rt.model.playback {
                    PlaybackState::Buffering => return Err("Wait for playback to start"),
                    PlaybackState::Playing => {
                        if rt.model.current().is_none_or(|t| t.is_radio())
                            || rt.ui.video_output.is_some()
                        {
                            return Err("Pause video or radio first");
                        }
                        rt.pause();
                        self.paused = Some(rt.model.generation);
                    }
                    _ => (),
                }
            }
            self.capture = Some(Capture::start().ok_or("Microphone unavailable")?);
            return Ok(Voice::Listening(0));
        }
        let engine = self.engine.as_mut().ok_or("Recognizer stopped")?;
        if *state == Voice::Working {
            if engine.used.elapsed() > Duration::from_secs(45) {
                return Err("Recognition timed out");
            }
            return match engine.result.try_recv() {
                Ok(answer) => {
                    engine.used = Instant::now();
                    self.pending = false;
                    Ok(answer)
                }
                Err(TryRecvError::Empty) => Ok(Voice::Working),
                Err(_) => Err("Recognition failed"),
            };
        }
        let capture = self.capture.as_ref().ok_or("Recording stopped")?;
        let Some(result) = capture.poll(*state == Voice::Finish) else {
            return Ok(if *state == Voice::Finish {
                Voice::Finish
            } else {
                Voice::Listening(capture.progress())
            });
        };
        let pcm = result?;
        self.release(rt);
        let target = self.target.as_ref().ok_or("Search closed")?;
        let catalog = target
            .scope
            .as_ref()
            .map(|scope| Catalog::scoped(rt, scope))
            .unwrap_or_default();
        let engine = self.engine.as_mut().ok_or("Recognizer stopped")?;
        engine.used = Instant::now();
        engine
            .send
            .send((pcm, catalog))
            .map_err(|_| "Recognition failed")?;
        self.pending = true;
        Ok(Voice::Working)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn raw_text_keeps_internal_punctuation_and_silence_is_not_a_query() {
        let catalog = Catalog::default();
        assert_eq!(
            review("  Mr. Brightside.\n", &catalog),
            Voice::Review {
                raw: "Mr. Brightside".into(),
                suggestion: None,
                original: false,
                choice: Default::default(),
            }
        );
        assert!(matches!(review("\n", &catalog), Voice::Error(_)));
    }
}
