//! Listening to an Audiobookshelf book: opening its play session, queuing its files as the
//! parts of a book, and keeping the server's place current.
//!
//! The files play through the stream path of Navidrome (`audiobookshelf_stream`); the player
//! treats them as the parts of any book, so chapters, speed, the sleep timer and the rewind on
//! resume work as they do for a book on the card. The server hears from the player every 15
//! seconds while the book plays, when it pauses and when the chapter changes. Where the listener
//! is stays on the player too (`state/audiobookshelf-progress.json`), so a book resumes from the
//! newer of the two places, and what could not be sent waits for the network.
use crate::audiobookshelf::{NO_WORKER, OFFLINE};
use crate::navidrome::{network_for, start_needs, Start};
use crate::*;
use reborn_core::audiobookshelf_play::{self as play};
use reborn_core::{books::Listening, BookStart};
use reborn_platform::audiobookshelf::{Credentials, Error};
use reborn_platform::audiobookshelf_account as account;
use reborn_platform::audiobookshelf_progress::{Progress, FILE};
use reborn_platform::audiobookshelf_stream::{self, File, Setup};
use reborn_platform::navidrome_stream::{self, Network, Prefetch};
use session::{Closing, Session};
use worker::{Answer, Call, Job, Kind, Reply, Started, Worker};

mod session;
mod worker;

/// The place on the player is written to flash at most this often while a book plays (a pause,
/// a new book and the end of one write at once).
const WRITE_EVERY: Duration = Duration::from_secs(60);

/// A lost session is opened again no sooner than this after a failure.
const REOPEN_AFTER: Duration = Duration::from_secs(30);

/// The settings that decide how a file plays: a change tells the player again.
#[derive(Clone, PartialEq)]
struct Configured {
    credentials: Option<Credentials>,
    cache_mb: u32,
    directory: PathBuf,
}

pub(crate) struct AbsPlay {
    worker: Worker,
    latest: u64,
    /// The book being opened, by the call that opens it.
    starting: Option<(u64, u64, u64)>,
    buffering: Option<(u64, &'static str, Instant)>,
    /// A session being opened again for the item.
    reopening: Option<(u64, String)>,
    reopen_not_before: Option<Instant>,
    session: Option<Session>,
    /// Seconds listened in a session the server lost, told with the next one.
    carry: Option<(String, f64)>,
    pub(crate) progress: Progress,
    progress_file: PathBuf,
    unwritten: bool,
    written: Instant,
    ticked: Option<Instant>,
    was_playing: bool,
    configured: Option<Configured>,
    prefetch: Option<Prefetch>,
    prefetch_for: Option<(String, Network)>,
    prefetch_check: crate::navidrome::PrefetchCheck,
}

impl AbsPlay {
    fn take_listened(&mut self, item: &str) -> f64 {
        self.carry
            .take()
            .filter(|(id, _)| id == item)
            .map_or(0., |(_, seconds)| seconds)
    }

    pub(crate) fn load(root: &Path) -> AbsPlay {
        let progress_file = root.join(FILE);
        AbsPlay {
            worker: Worker::start(),
            latest: 0,
            starting: None,
            buffering: None,
            reopening: None,
            reopen_not_before: None,
            session: None,
            carry: None,
            progress: Progress::load(&progress_file),
            progress_file,
            unwritten: false,
            written: Instant::now(),
            ticked: None,
            was_playing: false,
            configured: None,
            prefetch: None,
            prefetch_for: None,
            prefetch_check: Default::default(),
        }
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(0))
}

/// What a failed call says to the listener.
fn said(error: &Error) -> String {
    match error {
        Error::NotFound => "This book is not on the server".to_owned(),
        other => other.to_string(),
    }
}

/// The file to fetch ahead: the one after the file playing, unless that one is still arriving
/// (two downloads would share the Wi-Fi) or is in the cache already.
fn prefetch_wanted(setup: &Setup, current: Option<&Track>, upcoming: &[Track]) -> Option<File> {
    if current
        .and_then(File::of)
        .is_some_and(|f| !setup.is_cached(&f))
    {
        return None;
    }
    upcoming
        .first()
        .and_then(File::of)
        .filter(|file| !setup.is_cached(file))
}

impl Runtime {
    // ------------------------------------------------------------- starting

    /// Play a book of the server: where it was left, from the beginning or at a chapter. The
    /// book that is playing already only moves.
    pub(crate) fn abs_play_request(&mut self, item: &str, start: BookStart) -> Result<(), String> {
        let key = play::book_key(item);
        let same_stream = self.model.book.as_ref().is_some_and(|b| b.key == key);
        // A download can finish while the server stream is still buffering.
        // A second Continue must be able to pick up the local copy.
        if let Some(local) = self.abs_local_key(item) {
            let start = if same_stream && start == BookStart::Resume {
                self.model.book_part().map_or(start, |(book, part)| {
                    let ms = play::book_ms(&book.part_ms, part, self.model.position_ms);
                    BookStart::At(u32::try_from(ms / 1000).unwrap_or(u32::MAX))
                })
            } else {
                start
            };
            return self.abs_start_local(item, &local, start);
        }
        if self.audiobookshelf.downloads.whole(item).is_some() {
            return self.abs_start_manifest(item, start);
        }
        if same_stream
            && !matches!(
                self.model.playback,
                PlaybackState::Error | PlaybackState::Stopped
            )
        {
            return self.abs_jump(start);
        }
        let state = &self.audiobookshelf.state;
        let credentials = state
            .credentials
            .clone()
            .ok_or("Sign in to Audiobookshelf first")?;
        let device = state
            .device(env!("CARGO_PKG_VERSION"))
            .ok_or("Audiobookshelf isn't ready yet")?;
        if !self.abs_online() {
            return Err(OFFLINE.into());
        }
        // Opening another session on the same device makes ABS discard the old one.
        // Queue its final position first, on the same ordered worker.
        self.abs_end_session(false);
        let local = self.abs_play.progress.stamped(item);
        let play = &mut self.abs_play;
        play.latest += 1;
        let job = Job {
            sequence: play.latest,
            credentials,
            call: Call::Start {
                item: item.to_owned(),
                start,
                local,
                device,
                now_ms: now_ms(),
            },
        };
        if !play.worker.send(job) {
            return Err(NO_WORKER.into());
        }
        play.starting = Some((play.latest, self.model.generation, self.watch.select()));
        self.ui.flash("Opening the book");
        self.dirty.mark_render();
        Ok(())
    }

    /// A start in the book that is loaded: continuing keeps the place, the others move to it.
    pub(crate) fn abs_jump(&mut self, start: BookStart) -> Result<(), String> {
        let Some(listening) = self.model.book.as_ref() else {
            return Ok(());
        };
        let target = match start {
            BookStart::Resume => {
                return if self.model.playback == PlaybackState::Paused {
                    self.toggle()
                } else {
                    Ok(())
                };
            }
            BookStart::Beginning => (0, 0),
            BookStart::At(seconds) => play::locate(&listening.part_ms, u64::from(seconds) * 1000),
            BookStart::Chapter(n) => listening
                .chapters
                .get(n)
                .map_or((0, 0), |c| (c.part, c.start_ms)),
        };
        let path = listening
            .parts
            .get(target.0)
            .ok_or("This book is not available")?
            .clone();
        let index = self
            .model
            .queue
            .iter()
            .position(|t| t.path == path)
            .ok_or("This book is not available")?;
        self.model.queue_position = index;
        self.model.position_ms = target.1;
        self.model.invalidate();
        self.paused_at = None;
        self.load()
    }

    /// The server opened the book: its files become the queue and it plays.
    fn abs_started(&mut self, started: Started) -> Result<(), String> {
        let Started {
            session,
            item,
            title,
            author,
            parts,
            chapters,
            duration,
            at_ms,
        } = started;
        let tracks: Vec<Track> = parts.iter().map(Track::audiobookshelf).collect();
        let part_ms = play::part_lengths(&parts);
        let titles: Vec<String> = parts.iter().map(|p| p.title.clone()).collect();
        let spans = play::chapter_spans(&part_ms, &titles, &chapters);
        let (part, position) = play::locate(&part_ms, at_ms);
        let speed = self.abs_play.progress.get(&item).map_or(1.0, |p| p.speed);
        let listening = Listening {
            key: play::book_key(&item),
            title: title.clone(),
            author,
            parts: tracks.iter().map(|t| t.path.clone()).collect(),
            part_ms,
            chapters: spans,
            speed,
        };
        // The book that was playing is left: its place is kept and its session ends.
        self.save_book();
        self.abs_end_session(false);
        self.model.replace_queue(tracks, part)?;
        self.model.set_source(title, None);
        self.model.position_ms = position;
        self.model.book = Some(listening);
        self.paused_at = None;
        let now = Instant::now();
        let seconds = at_ms as f64 / 1000.;
        let carried = self.abs_play.take_listened(&item);
        let mut open = Session::new(session, item.clone(), duration, carried, now);
        open.at = seconds;
        self.abs_play.session = Some(open);
        self.abs_play.reopening = None;
        self.abs_remember(&item, seconds, false);
        self.abs_write(true);
        self.load()
    }

    // --------------------------------------------------------------- ending

    /// Tell the server the session is over, with what was not told yet. `finished` marks the
    /// book finished there too.
    pub(crate) fn abs_end_session(&mut self, finished: bool) {
        let Some(session) = self.abs_play.session.take() else {
            return;
        };
        let mut last = session.closing();
        if finished {
            last.point.current_time = session.duration;
        }
        let item = session.item.clone();
        self.abs_remember(&item, last.point.current_time, finished);
        self.abs_write(true);
        self.abs_send_close(Some(session.id), Some(last), finished.then_some(item));
    }

    fn abs_send_close(
        &mut self,
        session: Option<String>,
        last: Option<Closing>,
        done: Option<String>,
    ) {
        let Some(credentials) = self.audiobookshelf.state.credentials.clone() else {
            return;
        };
        let play = &mut self.abs_play;
        play.latest += 1;
        let job = Job {
            sequence: play.latest,
            credentials,
            call: Call::Close {
                session,
                last,
                finished: done,
            },
        };
        let _ = play.worker.send(job);
    }

    /// The last part of a book ended: the server hears it is finished.
    pub(crate) fn abs_book_ended(&mut self, key: &str) {
        let Some(item) = play::item_of_key(key).map(str::to_owned) else {
            // A downloaded book: what was heard goes to the server later.
            if let Some(item) = self.abs_local_item() {
                self.abs_local_ended();
                self.abs_keep_next(&item);
                self.abs_continue_ended(&item, key);
            }
            return;
        };
        self.abs_keep_next(&item);
        self.abs_continue_ended(&item, key);
        if self.abs_play.session.is_some() {
            self.abs_end_session(true);
            return;
        }
        let duration = self
            .model
            .book
            .as_ref()
            .map_or(0., |b| b.part_ms.iter().sum::<u64>() as f64 / 1000.);
        self.abs_remember(&item, duration, true);
        self.abs_write(true);
        self.abs_send_close(None, None, Some(item));
    }

    /// End the session while signed in. Retain offline places for this listener.
    pub(crate) fn abs_signing_out(&mut self) {
        self.abs_end_session(false);
        let play = &mut self.abs_play;
        play.starting = None;
        play.reopening = None;
        play.carry = None;
        self.abs_write(true);
    }

    // ------------------------------------------------------- local progress

    /// Note where the listener is (written to flash by `abs_write`).
    pub(crate) fn abs_remember(&mut self, item: &str, seconds: f64, finished: bool) {
        if self
            .abs_play
            .progress
            .record(item, seconds, now_ms(), finished)
        {
            self.abs_play.unwritten = true;
        }
    }

    /// Write the places when something changed: at once when `now`, else at most once a minute.
    pub(crate) fn abs_write(&mut self, now: bool) {
        let play = &mut self.abs_play;
        if !play.unwritten || !(now || play.written.elapsed() >= WRITE_EVERY) {
            return;
        }
        play.unwritten = false;
        play.written = Instant::now();
        if let Err(e) = play.progress.save(&play.progress_file) {
            self.log.emit(
                Level::Warn,
                "audiobookshelf",
                "progress_not_saved",
                &e.to_string(),
                None,
                json!({}),
            );
        }
        self.abs_update_listening();
    }

    // ----------------------------------------------------------------- tick

    /// Once per tick: answers from the worker, the setup the player streams with, the next file
    /// fetched ahead and the reports that keep the server's place current.
    pub(crate) fn abs_play_tick(&mut self) {
        self.abs_replies();
        self.abs_configure();
        self.abs_opening_tick();
        self.abs_prefetch();
        self.abs_session_tick();
        self.abs_write(false);
    }

    /// Report the stage that actually blocks startup. Retire a stalled load
    /// before retrying, so late audio or errors cannot replace a newer book.
    fn abs_opening_tick(&mut self) {
        let generation = self.model.generation;
        let stage = (self.model.playback == PlaybackState::Buffering && !self.casting())
            .then(|| self.playback.book_opening(generation))
            .flatten();
        let Some(label) = stage else {
            self.abs_play.buffering = None;
            if self.model.playback != PlaybackState::Error {
                self.ui.abs.opening = None;
            }
            return;
        };
        let (previous, step, since) =
            self.abs_play
                .buffering
                .get_or_insert((generation, label, Instant::now()));
        if *previous != generation || *step != label {
            *previous = generation;
            *step = label;
            *since = Instant::now();
        }
        if self.ui.abs.opening != Some(label) {
            self.ui.abs.opening = Some(label);
            self.dirty.mark_render();
        }
        if since.elapsed() >= Duration::from_secs(45) {
            self.record_hold("Audiobookshelf", "stalled", false);
            let message = format!("{label} timed out");
            self.model.apply(Event::PlaybackError {
                generation,
                message: message.clone(),
            });
            self.model.invalidate();
            self.playback.stop(self.model.generation);
            self.fail("audiobookshelf", message);
        }
    }

    fn abs_replies(&mut self) {
        let replies: Vec<Reply> = self.abs_play.worker.replies.try_iter().collect();
        for mut reply in replies {
            self.abs_keep_refresh(reply.refreshed.take());
            match reply.kind {
                Kind::Start => self.abs_start_reply(reply),
                Kind::Reopen => self.abs_reopen_reply(reply),
                Kind::Sync => self.abs_sync_reply(reply),
                Kind::Close => {}
            }
        }
    }

    pub(crate) fn cancel_book_start(&mut self) {
        self.abs_play.starting = None;
    }

    fn abs_start_reply(&mut self, reply: Reply) {
        let current = self.abs_play.starting
            == Some((reply.sequence, self.model.generation, self.watch.selection));
        if self
            .abs_play
            .starting
            .is_some_and(|(id, ..)| id == reply.sequence)
        {
            self.abs_play.starting = None;
        }
        match reply.result {
            Ok(Answer::Started(started)) if current => {
                // The action that requested this session ended before the reply.
                // Register a new action so the main loop polls the sink open
                // and hands the book to the decoder.
                let session = started.session.clone();
                if let Err(e) = self.with_model_action(|rt| rt.abs_started(*started)) {
                    if self
                        .abs_play
                        .session
                        .as_ref()
                        .is_some_and(|s| s.id == session)
                    {
                        self.abs_end_session(false);
                    } else {
                        self.abs_send_close(Some(session), None, None);
                    }
                    self.ui.flash(e);
                }
            }
            // A book that was asked for and then replaced by another: its session is not wanted.
            Ok(Answer::Started(started)) => self.abs_send_close(Some(started.session), None, None),
            Err(error) if current => self.ui.flash(said(&error)),
            _ => {}
        }
        self.dirty.mark_both();
    }

    fn abs_reopen_reply(&mut self, reply: Reply) {
        let Some((sequence, item)) = self.abs_play.reopening.take() else {
            if let Ok(Answer::Reopened { session, .. }) = reply.result {
                self.abs_send_close(Some(session), None, None);
            }
            return;
        };
        if sequence != reply.sequence {
            self.abs_play.reopening = Some((sequence, item));
            return;
        }
        match reply.result {
            Ok(Answer::Reopened { session, duration }) => {
                let wanted = self.abs_play.starting.is_none()
                    && self.abs_play.session.is_none()
                    && self
                        .model
                        .book
                        .as_ref()
                        .is_some_and(|b| b.key == play::book_key(&item));
                if wanted {
                    let carried = self.abs_play.take_listened(&item);
                    let now = Instant::now();
                    self.abs_play.session =
                        Some(Session::new(session, item, duration, carried, now));
                    self.cast_refresh_book_session();
                } else {
                    self.abs_send_close(Some(session), None, None);
                }
            }
            _ => self.abs_play.reopen_not_before = Some(Instant::now() + REOPEN_AFTER),
        }
    }

    fn abs_sync_reply(&mut self, reply: Reply) {
        let playing = self.model.playback == PlaybackState::Playing;
        let Some(session) = self.abs_play.session.as_mut() else {
            return;
        };
        if reply.session.as_deref() != Some(session.id.as_str()) {
            return;
        }
        match reply.result {
            Ok(_) => session.acked(),
            // The server forgot the session: what was not told goes into the next.
            Err(Error::NotFound) => {
                let lost = session.closing().after_sync(false).time_listened;
                self.abs_play.carry = Some((session.item.clone(), lost));
                self.abs_play.session = None;
            }
            Err(error) => {
                session.failed(playing);
                if error == Error::SignInAgain {
                    self.ui.flash(said(&error));
                    self.dirty.mark_render();
                }
            }
        }
    }

    /// A session for the book that plays, when the server has none (after a restart, or after it
    /// forgot it). Only once the listener plays, so a finished book that stopped stays closed.
    fn abs_reopen(&mut self, item: &str, playing: bool, now: Instant) {
        let play = &self.abs_play;
        let waiting = play.reopening.is_some()
            || play.starting.is_some()
            || play.reopen_not_before.is_some_and(|at| now < at);
        if !playing
            || waiting
            || !self.ui.online()
            || self.audiobookshelf.availability.reason.is_some()
        {
            return;
        }
        let state = &self.audiobookshelf.state;
        let (Some(credentials), Some(device)) = (
            state.credentials.clone(),
            state.device(env!("CARGO_PKG_VERSION")),
        ) else {
            return;
        };
        let play = &mut self.abs_play;
        play.latest += 1;
        let job = Job {
            sequence: play.latest,
            credentials,
            call: Call::Reopen {
                item: item.to_owned(),
                device,
            },
        };
        if play.worker.send(job) {
            play.reopening = Some((play.latest, item.to_owned()));
        }
    }

    /// What the listener did since the last tick, and the report that is due for it.
    fn abs_session_tick(&mut self) {
        let now = Instant::now();
        let seen = self.abs_play.ticked.replace(now);
        let dt = seen.map_or(0., |at| {
            now.saturating_duration_since(at).as_secs_f64().min(5.)
        });
        let playing = self.model.playback == PlaybackState::Playing;
        let paused = std::mem::replace(&mut self.abs_play.was_playing, playing) && !playing;
        let item = self
            .model
            .book
            .as_ref()
            .and_then(|b| play::item_of_key(&b.key))
            .map(str::to_owned);
        let other = self
            .abs_play
            .session
            .as_ref()
            .is_some_and(|s| item.as_deref() != Some(s.item.as_str()));
        if other {
            self.abs_end_session(false);
        }
        let Some(item) = item else {
            return;
        };
        if self.abs_play.session.is_none() {
            self.abs_reopen(&item, playing, now);
            return;
        }
        let Some((listening, part)) = self.model.book_part() else {
            return;
        };
        let position = self.model.position_ms;
        let at = play::book_ms(&listening.part_ms, part, position) as f64 / 1000.;
        let chapter = listening.chapter_at(part, position);
        let speed = listening.speed;
        let Some(session) = self.abs_play.session.as_mut() else {
            return;
        };
        if playing {
            session.listened += dt;
        }
        session.at = at;
        let moved = session.chapter.is_some() && session.chapter != chapter;
        session.chapter = chapter;
        let edge = paused || moved;
        if edge && session.inflight.is_some() {
            // The one on its way is older than this place: another follows.
            session.owed = true;
        }
        if !session.due(now, playing, edge) {
            return;
        }
        self.abs_remember(&item, at, false);
        if self.abs_play.progress.set_speed(&item, speed) {
            self.abs_play.unwritten = true;
        }
        self.abs_write(paused);
        self.abs_report(now, playing);
    }

    /// Send the report that is due, or keep it for when the network is back.
    fn abs_report(&mut self, now: Instant, playing: bool) {
        let online = network_for(&self.ui.wifi.status, self.wifi_idle_off) == Network::Online;
        let credentials = self.audiobookshelf.state.credentials.clone();
        let Some(session) = self.abs_play.session.as_mut() else {
            return;
        };
        let Some(credentials) = credentials.filter(|_| online) else {
            session.defer(now);
            return;
        };
        let id = session.id.clone();
        let point = session.point(now);
        let play = &mut self.abs_play;
        play.latest += 1;
        let job = Job {
            sequence: play.latest,
            credentials,
            call: Call::Sync { session: id, point },
        };
        if !play.worker.send(job) {
            if let Some(session) = play.session.as_mut() {
                session.failed(playing);
            }
        }
    }

    // -------------------------------------------------------- the stream

    /// Only hand off tracks belonging to the active book and account.
    pub(crate) fn abs_receiver_track(
        &self,
        track: &Track,
        client: &reborn_platform::audiobookshelf::Client,
    ) -> Option<String> {
        let session = self.abs_play.session.as_ref()?;
        let credentials = self.audiobookshelf.state.credentials.as_ref()?;
        let configured = self.abs_play.configured.as_ref()?.credentials.as_ref()?;
        if track.audiobookshelf_item()? != session.item
            || credentials.user_id != client.user_id()
            || credentials.endpoints() != configured.endpoints()
        {
            return None;
        }
        client.receiver_track(&session.id, track.track)
    }

    /// Tell the player about the account and the cache when either changed.
    fn abs_configure(&mut self) {
        let state = &self.audiobookshelf.state;
        let now = Configured {
            credentials: state.credentials.clone(),
            cache_mb: state.settings.cache_mb,
            directory: self
                .audiobookshelf
                .storage
                .media(&self.model.settings.music_directory)
                .join(account::CACHE_DIR),
        };
        if self.abs_play.configured.as_ref() == Some(&now) {
            // Range requests from the decoder or cast proxy may have refreshed this client.
            // Keep the live client so active reads and prefetch share the new tokens.
            if let Some(previous) = now.credentials {
                if let Some(refresh) = audiobookshelf_stream::setup()
                    .and_then(|setup| setup.client.refreshed_since(previous))
                {
                    self.abs_keep_refresh(Some(refresh));
                    if let Some(configured) = &mut self.abs_play.configured {
                        configured
                            .credentials
                            .clone_from(&self.audiobookshelf.state.credentials);
                    }
                }
            }
            return;
        }
        let first = self.abs_play.configured.is_none();
        let setup = now
            .credentials
            .as_ref()
            .and_then(|c| reborn_platform::audiobookshelf::Client::from_credentials(c).ok())
            .map(|client| Setup {
                client,
                cache_dir: now.directory.clone(),
                browse_dir: self
                    .root
                    .join("cache")
                    .join(crate::audiobookshelf_browse::COVER_DIR),
                cap_bytes: u64::from(now.cache_mb) * 1_000_000,
            });
        if first {
            // What an earlier run left half-written.
            navidrome_stream::sweep(&now.directory);
        }
        let sized = setup.clone();
        audiobookshelf_stream::configure(setup);
        if let Some(setup) = sized {
            setup.trim();
        }
        self.abs_play.prefetch = None;
        self.abs_play.prefetch_for = None;
        self.abs_play.prefetch_check = Default::default();
        self.abs_play.configured = Some(now);
    }

    /// The file after the one playing is fetched into the cache while it is not there yet; a
    /// change of the queue drops the fetch (which ends it) and starts the new one.
    fn abs_prefetch(&mut self) {
        let net = network_for(&self.ui.wifi.status, self.wifi_idle_off);
        let Some(next) = self
            .next_to_prefetch()
            .filter(|track| net == Network::Online && track.is_audiobookshelf())
        else {
            self.abs_play.prefetch = None;
            self.abs_play.prefetch_for = None;
            self.abs_play.prefetch_check = Default::default();
            return;
        };
        let current = self.model.current();
        if !self.abs_play.prefetch_check.due(
            current.map_or(0, |t| t.id),
            next.id,
            net,
            Instant::now(),
        ) {
            return;
        }
        let Some(setup) = audiobookshelf_stream::setup() else {
            return;
        };
        let want = prefetch_wanted(&setup, current, std::slice::from_ref(next));
        let key = want.as_ref().map(|file| (file.address.clone(), net));
        if key == self.abs_play.prefetch_for {
            return;
        }
        self.abs_play.prefetch_for = key;
        self.abs_play.prefetch = want.and_then(|file| setup.prefetch(&file));
    }

    /// Whether the file playing or a report on its way needs Wi-Fi. Only counts while playing
    /// (see `runtime/idle.rs`): after a stop, pending reports wait for the next connection.
    pub(crate) fn abs_needs_wifi(&self) -> bool {
        if self
            .abs_play
            .session
            .as_ref()
            .is_some_and(|s| s.inflight.is_some())
        {
            return true;
        }
        let Some(file) = self.model.current().and_then(File::of) else {
            return false;
        };
        audiobookshelf_stream::setup().is_some_and(|setup| !setup.is_cached(&file))
    }

    /// Before a file of a book loads: signed in, and Wi-Fi when the file is not cached.
    pub(crate) fn abs_ready(&mut self, track: &Track) -> Result<(), String> {
        let setup =
            audiobookshelf_stream::setup().ok_or("Sign in to Audiobookshelf to play this book")?;
        let file = File::of(track).ok_or("track source unavailable")?;
        match start_needs(
            setup.is_cached(&file),
            &self.ui.wifi.status,
            self.wifi_idle_off,
        )? {
            Start::Ready => {}
            Start::WifiBack => {
                // Dark playback of a stream: the radio comes back and the start waits for it.
                self.wifi_idle_restore();
                navidrome_stream::set_network(Network::Recovering);
                self.navidrome.network = Some(Network::Recovering);
            }
        }
        Ok(())
    }

    /// A seek the file cannot do yet: said, and the book plays on.
    pub(crate) fn abs_seek_refused(&mut self) -> bool {
        let refused = self
            .model
            .current()
            .and_then(File::of)
            .zip(audiobookshelf_stream::setup())
            .is_some_and(|(file, setup)| {
                setup.seek_policy(&file) == navidrome_stream::Seek::Refuse
            });
        if refused {
            self.ui.flash(navidrome_stream::SEEK_REFUSED);
            self.dirty.mark_render();
        }
        refused
    }
}
