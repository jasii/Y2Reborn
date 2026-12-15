//! Listening to a downloaded book: what is heard without the server becomes local sessions
//! (`reborn_platform::audiobookshelf_local`), kept in `state/audiobookshelf-local.json` and
//! sent with `POST /api/session/local-all` on the next Wi-Fi connection. The place also goes
//! into the player's record of the item (`abs_play`), so it stays tied to the server's book.
use crate::*;
use reborn_core::audiobookshelf_play as play;
use reborn_platform::audiobookshelf::{Credentials, Error, LocalSessionResult, ProgressUpdate};
use reborn_platform::audiobookshelf_local::{Local, FILE};
use reborn_platform::audiobookshelf_sync as sync;
use std::sync::mpsc::{channel, Receiver};

/// The local record is written to flash at most this often while a book plays.
const WRITE_EVERY: Duration = Duration::from_secs(60);

/// Sessions are offered to the server again no sooner than this after a failure.
const RETRY_AFTER: Duration = Duration::from_secs(60);

const REPORT_EVERY: Duration = Duration::from_secs(15);

struct Sent {
    // A position-only PATCH has no closed sessions to acknowledge.
    ids: Vec<String>,
    result: Result<Vec<LocalSessionResult>, Error>,
    refreshed: Option<(String, Credentials)>,
}

pub(crate) struct AbsLocal {
    local: Local,
    file: PathBuf,
    ticked: Option<Instant>,
    written: Instant,
    unwritten: bool,
    sending: Option<Receiver<Sent>>,
    retry_at: Option<Instant>,
    report_at: Instant,
    /// The file was damaged and set aside; the player says so once.
    damaged: bool,
}

impl AbsLocal {
    pub(crate) fn load(root: &Path) -> AbsLocal {
        let file = root.join(FILE);
        let (local, damaged) = Local::load_checked(&file);
        AbsLocal {
            local,
            file,
            ticked: None,
            written: Instant::now(),
            unwritten: true,
            sending: None,
            retry_at: None,
            report_at: Instant::now() + REPORT_EVERY,
            damaged,
        }
    }

    fn due(&self, now: Instant, playing: bool) -> Option<Report> {
        if !self.local.pending().is_empty() && self.retry_at.is_none_or(|at| now >= at) {
            return Some(Report::Closed);
        }
        if !playing || now < self.report_at {
            return None;
        }
        let session = self.local.active()?;
        let mut point = ProgressUpdate::at(session.current, session.duration);
        // Playback hasn't ended. Leave completion and listening time to local-all.
        point.is_finished = None;
        Some(Report::Position(session.item.clone(), point))
    }
}

#[derive(Debug, PartialEq)]
enum Report {
    Closed,
    Position(String, ProgressUpdate),
}

fn clock_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(0))
}

impl Runtime {
    /// The server's item of the downloaded book that is loaded.
    pub(crate) fn abs_local_item(&self) -> Option<String> {
        let book = self.model.book.as_ref()?;
        if play::item_of_key(&book.key).is_some() {
            return None;
        }
        sync::item_of_file(book.parts.first()?)
    }

    fn abs_local_write(&mut self, now: bool) {
        let local = &mut self.abs_local;
        if !local.unwritten || !(now || local.written.elapsed() >= WRITE_EVERY) {
            return;
        }
        local.written = Instant::now();
        if let Err(e) = local.local.save(&local.file) {
            self.log.emit(
                Level::Warn,
                "audiobookshelf",
                "local_not_saved",
                &e.to_string(),
                None,
                json!({}),
            );
        } else {
            local.unwritten = false;
        }
    }

    /// Once per tick: what is heard of a downloaded book, and the sessions waiting to go.
    pub(crate) fn abs_local_tick(&mut self) {
        if std::mem::take(&mut self.abs_local.damaged) {
            self.ui
                .flash("Offline listening record was damaged; kept as .bad");
        }
        self.abs_local_listen();
        self.abs_local_send();
        let dropped = self.abs_local.local.take_dropped();
        if dropped > 0 {
            self.ui.flash(format!(
                "{dropped} oldest offline listening sessions dropped"
            ));
        }
    }

    fn abs_local_listen(&mut self) {
        let now = Instant::now();
        let seen = self.abs_local.ticked.replace(now);
        let dt = seen.map_or(0., |at| {
            now.saturating_duration_since(at).as_secs_f64().min(5.)
        });
        let playing = self.model.playback == PlaybackState::Playing;
        let item = self.abs_local_item();
        if self.abs_local.local.open_item() != item.as_deref() && self.abs_local.local.close() {
            self.abs_local.unwritten = true;
            self.abs_local_write(true);
        }
        if !playing {
            // A pause makes the session uploadable even if the user never switches books.
            // Buffering is a gap inside playback, not a new listening session.
            if self.model.playback != PlaybackState::Buffering && self.abs_local.local.close() {
                self.abs_local.unwritten = true;
                self.abs_local_write(true);
                self.abs_write(true);
            }
            self.abs_local_write(false);
            return;
        }
        let Some(item) = item else {
            return;
        };
        let Some((listening, part)) = self.model.book_part() else {
            return;
        };
        let at = play::book_ms(&listening.part_ms, part, self.model.position_ms) as f64 / 1000.;
        let duration = listening.part_ms.iter().sum::<u64>() as f64 / 1000.;
        let (title, author) = (listening.title.clone(), listening.author.clone());
        let stamp = clock_ms();
        let local = &mut self.abs_local;
        if local.local.open_item().is_none() {
            local.report_at = now + REPORT_EVERY;
            let id = reborn_platform::audiobookshelf_local::session_id()
                .unwrap_or_else(|_| format!("local-{stamp}-{item}"));
            local
                .local
                .begin(id, &item, (&title, &author, duration), at, stamp);
        }
        if local.local.heard(dt, at, stamp) {
            local.unwritten = true;
        }
        self.abs_remember(&item, at, false);
        self.abs_write(false);
        self.abs_local_write(false);
    }

    /// The last part of a downloaded book ended.
    pub(crate) fn abs_local_ended(&mut self) {
        let Some(item) = self.abs_local_item() else {
            return;
        };
        let duration = self
            .model
            .book
            .as_ref()
            .map_or(0., |b| b.part_ms.iter().sum::<u64>() as f64 / 1000.);
        self.abs_local.local.finish_open();
        self.abs_local.local.close();
        self.abs_local.unwritten = true;
        self.abs_remember(&item, duration, true);
        self.abs_write(true);
        self.abs_local_write(true);
    }

    fn abs_local_send(&mut self) {
        if let Some(inbox) = &self.abs_local.sending {
            let reply = match inbox.try_recv() {
                Ok(reply) => reply,
                Err(std::sync::mpsc::TryRecvError::Empty) => return,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.abs_local.sending = None;
                    self.abs_local.retry_at = Some(Instant::now() + RETRY_AFTER);
                    return;
                }
            };
            self.abs_local.sending = None;
            self.abs_keep_refresh(reply.refreshed);
            if reply.ids.is_empty() {
                // On failure the next interval sends the latest position.
                // Do not delay a pause or finish waiting behind this report.
                return;
            }
            let mut complete = false;
            if let Ok(results) = reply.result {
                let local = &mut self.abs_local;
                let count = local.local.pending().len();
                complete = local.local.acknowledge(&reply.ids, &results);
                if local.local.pending().len() < count {
                    local.unwritten = true;
                    self.abs_local_write(true);
                }
            }
            self.abs_local.retry_at = (!complete).then(|| Instant::now() + RETRY_AFTER);
            return;
        }
        let now = Instant::now();
        if !self.abs_online() {
            return;
        }
        let Some(report) = self
            .abs_local
            .due(now, self.model.playback == PlaybackState::Playing)
        else {
            return;
        };
        let state = &self.audiobookshelf.state;
        let (Some(credentials), Some(device)) = (
            state.credentials.clone(),
            state.device(env!("CARGO_PKG_VERSION")),
        ) else {
            return;
        };
        let waiting = match &report {
            Report::Closed => self.abs_local.local.pending(),
            Report::Position(..) => {
                self.abs_local.report_at = now + REPORT_EVERY;
                &[][..]
            }
        };
        let ids: Vec<String> = waiting.iter().map(|s| s.id.clone()).collect();
        let sessions: Vec<_> = waiting.iter().map(|s| s.to_session(&device)).collect();
        let (outbox, inbox) = channel();
        let spawned = std::thread::Builder::new()
            .name("audiobookshelf-local".into())
            .spawn(move || {
                let mut refreshed = None;
                let result =
                    reborn_platform::audiobookshelf::Client::from_credentials(&credentials)
                        .and_then(|client| {
                            let result = if let Report::Position(item, point) = report {
                                let (book, episode) =
                                    reborn_core::audiobookshelf_episode::split_item(&item);
                                client
                                    .update_progress(book, episode, &point)
                                    .map(|()| Vec::new())
                            } else {
                                client.sync_local_sessions(&sessions, &device)
                            };
                            refreshed = client.refreshed_since(credentials);
                            result
                        });
                let _ = outbox.send(Sent {
                    ids,
                    result,
                    refreshed,
                });
            });
        if spawned.is_ok() {
            self.abs_local.sending = Some(inbox);
        } else {
            self.abs_local.retry_at = Some(Instant::now() + RETRY_AFTER);
        }
    }

    /// Signing out: the sessions of the old account go.
    pub(crate) fn abs_local_forget(&mut self) {
        self.abs_local.local = Local::default();
        self.abs_local.sending = None;
        self.abs_local.retry_at = None;
        let _ = std::fs::remove_file(&self.abs_local.file);
        self.abs_local.unwritten = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_download_reports_the_latest_place_without_splitting_listening_time() {
        let mut state = AbsLocal::load(&std::env::temp_dir().join("abs-checkpoint-test"));
        let due = state.report_at;
        state
            .local
            .begin("session".into(), "book", ("Title", "Author", 300.), 60., 0);
        state.local.heard(15., 75., 15_000);
        assert_eq!(state.due(due - Duration::from_millis(1), true), None);
        assert_eq!(state.due(due, false), None);
        let Some(Report::Position(item, point)) = state.due(due, true) else {
            panic!("expected a position after 15 seconds");
        };
        assert_eq!(item, "book");
        assert_eq!(
            serde_json::to_value(point).unwrap(),
            json!({"currentTime":75.0,"duration":300.0,"progress":0.25})
        );
        // A Wi-Fi gap: report the newest place, not each missed interval.
        state.local.heard(45., 120., 60_000);
        let later = due + Duration::from_secs(45);
        let Some(Report::Position(_, point)) = state.due(later, true) else {
            panic!("missing progress on reconnect");
        };
        assert_eq!(point.current_time, Some(120.));
        assert!(state.local.pending().is_empty());
        state.local.close();
        assert_eq!(state.due(later, false), Some(Report::Closed));
        assert_eq!(state.local.pending().len(), 1);
        assert_eq!(state.local.pending()[0].listened, 60.);
    }

    #[test]
    fn a_new_player_has_nothing_to_send() {
        let dir = std::env::temp_dir().join("abs-local-none");
        let local = AbsLocal::load(&dir);
        assert!(local.local.pending().is_empty());
        assert!(local.sending.is_none());
    }
}
