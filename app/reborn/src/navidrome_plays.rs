//! Plays reported to the Navidrome server: Now Playing at the start of a song and the play once it
//! counts (half the song or four minutes, as for Last.fm), for streamed songs and for synced files.
//!
//! Plays that count offline wait in `<root>/state/navidrome-scrobbles.json` and are sent when the
//! player is online anyway. Nothing here switches Wi-Fi on. Requests run in short threads.
use crate::Runtime;
use reborn_core::PlaybackState;
use reborn_observability::Level;
use reborn_platform::navidrome_scrobble::{self as plays, Queue, Reporter};
use reborn_platform::subsonic::Client;
use serde_json::json;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A failed send is tried again after this.
const RETRY_AFTER: Duration = Duration::from_secs(60);

pub struct Plays {
    reporter: Reporter,
    queue: Queue,
    /// Plays waiting in the file (kept in memory so a frame never reads it).
    waiting: Arc<AtomicUsize>,
    flushing: Arc<AtomicBool>,
    next_flush: Instant,
}

impl Plays {
    pub fn load(root: &Path) -> Plays {
        let queue = Queue::new(root);
        Plays {
            reporter: Reporter::default(),
            waiting: Arc::new(AtomicUsize::new(queue.len())),
            queue,
            flushing: Arc::new(AtomicBool::new(false)),
            next_flush: Instant::now(),
        }
    }
}

impl Runtime {
    /// Follow the song playing; announce it and queue a play that counted; send what waits.
    pub(crate) fn navidrome_plays_tick(&mut self) {
        let enabled =
            self.navidrome.state.settings.send_plays && self.navidrome.state.credentials.is_some();
        let now_ms = reborn_platform::scrobble::boottime_ms();
        let unix = self.trusted_unix();
        let playing = self.model.playback == PlaybackState::Playing;
        let position = self.model.queue_position;
        let current = self
            .model
            .queue_entry_ids
            .get(position)
            .map(|e| e.0)
            .zip(self.model.queue.get(position));
        let report = self.navidrome.plays.reporter.observe(
            enabled,
            current,
            plays::Seen {
                playing,
                position_ms: self.model.position_ms,
                mono_ms: now_ms,
                unix,
            },
            plays::id_of,
        );
        if let Some(id) = report.now_playing {
            self.navidrome_now_playing(id);
        }
        for play in report.counted {
            match self.navidrome.plays.queue.push(play) {
                Ok(()) => {
                    let n = self.navidrome.plays.queue.len();
                    self.navidrome.plays.waiting.store(n, Ordering::Relaxed);
                    self.navidrome.plays.next_flush = Instant::now();
                }
                Err(e) => self.log.emit(
                    Level::Warn,
                    "navidrome",
                    "play_not_queued",
                    "Play not kept for Navidrome",
                    None,
                    json!({"error": e.to_string()}),
                ),
            }
        }
        if !enabled {
            return;
        }
        self.navidrome_plays_flush();
    }

    fn navidrome_client(&self) -> Option<Client> {
        self.navidrome
            .state
            .credentials
            .as_ref()
            .and_then(|c| Client::from_credentials(c).ok())
    }

    /// Now Playing, only while the player is online anyway; a missed one is not sent late.
    fn navidrome_now_playing(&mut self, id: String) {
        if !self.online() {
            return;
        }
        let Some(client) = self.navidrome_client() else {
            return;
        };
        let _ = std::thread::Builder::new()
            .name("navidrome-now".into())
            .spawn(move || {
                let _ = client.scrobble(&id, None, false);
            });
    }

    /// Send the waiting plays when online; a failure waits a minute.
    fn navidrome_plays_flush(&mut self) {
        let plays = &self.navidrome.plays;
        if plays.waiting.load(Ordering::Relaxed) == 0
            || plays.flushing.load(Ordering::Relaxed)
            || Instant::now() < plays.next_flush
            || !self.online()
        {
            return;
        }
        let Some(client) = self.navidrome_client() else {
            return;
        };
        let queue = plays.queue.clone();
        let waiting = plays.waiting.clone();
        let flushing = plays.flushing.clone();
        flushing.store(true, Ordering::Relaxed);
        let started = std::thread::Builder::new()
            .name("navidrome-plays".into())
            .spawn({
                let flushing = flushing.clone();
                move || {
                    plays::flush(&queue, |id, time_ms| {
                        client.scrobble(id, Some(time_ms), true)
                    });
                    waiting.store(queue.len(), Ordering::Relaxed);
                    flushing.store(false, Ordering::Relaxed);
                }
            })
            .is_ok();
        if !started {
            flushing.store(false, Ordering::Relaxed);
        }
        self.navidrome.plays.next_flush = Instant::now() + RETRY_AFTER;
    }
}
