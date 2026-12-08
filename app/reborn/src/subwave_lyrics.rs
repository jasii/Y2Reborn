//! The SubWave screen's Lyrics row: whether the station offers lyrics (and takes requests), and
//! the lyrics of the song on air, shown on the lyrics page with the station's own clock.
//!
//! The calls run on a worker thread; every question carries a sequence number and an answer to
//! an older one is dropped. The lyrics page needs no audio position: the listener hears the
//! station's stream, so the position is the time since the song went on air (the feed's
//! `startedAt`, or when the player first saw the song if the feed has none) plus the station's
//! `offsetMs` for the song.
//!
//! * `403` hides the Lyrics row. `409` (the song is no longer among the plays a listener can
//!   be hearing) asks again for the song the station names (or, if it names none, the feed's). `503` asks again after the
//!   station's `Retry-After`. A wrong password or no connection is said on the page.
//! * `pending` (the station is still looking the song up) asks again in a few seconds.
use crate::*;
use reborn_core::lyrics::{Line, Lyrics};
use reborn_platform::subwave::api::{self, Client, Error, StationState};
use reborn_platform::subwave::Saved;
use reborn_ui::lyrics::{Prepared, State};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

/// The station's switches are asked again this often while the SubWave screens are open.
const STATE_EVERY: Duration = Duration::from_secs(60);
/// A question unanswered for this long is asked again (curl's own limit is shorter).
const GIVE_UP: Duration = Duration::from_secs(30);
/// The station is still looking the song up: ask again after this.
const PENDING_AFTER: Duration = Duration::from_secs(5);
/// ... at most this many times.
const PENDING_TRIES: u8 = 6;
/// The song is not on air any more: wait for the feed to name the next one.
const GONE_AFTER: Duration = Duration::from_secs(5);
/// ... at most this many times.
const GONE_TRIES: u8 = 6;
/// No connection: try again after this.
const NETWORK_AFTER: Duration = Duration::from_secs(20);
/// A `Retry-After` is kept between these.
const RETRY_MIN: u64 = 1;
const RETRY_MAX: u64 = 60;
/// A song is not longer than this: a start further back is a wrong clock.
const SONG_MAX_MS: u64 = 3 * 60 * 60 * 1000;
/// A start this far ahead of the player's clock is taken as now (the clocks differ a little).
const SKEW_MS: u64 = 2_000;

// ----------------------------------------------------------------------- the clock

/// The song on air as the feed named it, and when it started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SongClock {
    /// Changes with the song.
    pub(crate) serial: u64,
    /// What the station knows the song by (lyrics are asked by it).
    pub(crate) id: Option<String>,
    title: String,
    artist: String,
    /// When the feed says it went on air, in milliseconds since 1970.
    started_ms: Option<u64>,
    /// When the player first saw it.
    seen: Instant,
}

impl SongClock {
    /// The clock for the song the feed names now: the one before's when it is the same song.
    pub(crate) fn observe(
        before: Option<SongClock>,
        serial: u64,
        song: (&str, &str, Option<&str>),
        started_ms: Option<u64>,
        now: Instant,
    ) -> SongClock {
        let (title, artist, id) = song;
        match before {
            Some(mut clock)
                if clock.title == title && clock.artist == artist && clock.id.as_deref() == id =>
            {
                clock.started_ms = clock.started_ms.or(started_ms);
                clock
            }
            _ => SongClock {
                serial,
                id: id.map(str::to_owned),
                title: title.to_owned(),
                artist: artist.to_owned(),
                started_ms,
                seen: now,
            },
        }
    }

    /// How far into the song the listener is, with the station's correction `offset_ms`.
    /// `now_ms` is the player's clock in milliseconds since 1970.
    pub(crate) fn position_ms(&self, offset_ms: i64, now: Instant, now_ms: u64) -> u64 {
        let seen =
            u64::try_from(now.saturating_duration_since(self.seen).as_millis()).unwrap_or(u64::MAX);
        let elapsed = match self.started_ms {
            // A start the clocks put a little ahead is the start; one far off is a wrong clock.
            Some(start) if start <= now_ms.saturating_add(SKEW_MS) => {
                let elapsed = now_ms.saturating_sub(start);
                if elapsed <= SONG_MAX_MS {
                    elapsed
                } else {
                    seen
                }
            }
            _ => seen,
        };
        let shifted = i128::from(elapsed) + i128::from(offset_ms);
        u64::try_from(shifted.max(0)).unwrap_or(u64::MAX)
    }
}

/// The player's clock in milliseconds since 1970 (0 if it is set before 1970).
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

// -------------------------------------------------------------------- the lyrics

/// The station's lines as the lyrics page lays them out: timed lines in time order (a line
/// without a time takes the time before it), untimed ones all at 0. `None`: nothing to show.
pub(crate) fn document(lyrics: &api::Lyrics) -> Option<Lyrics> {
    let synced = lyrics.synced && lyrics.lines.iter().any(|line| line.start_ms.is_some());
    let mut lines = Vec::new();
    let mut at = 0u64;
    for line in lyrics.lines.iter().take(reborn_core::lyrics::MAX_ENTRIES) {
        let text = line.text.trim();
        if text.is_empty() {
            continue;
        }
        if synced {
            if let Some(start) = line.start_ms {
                at = u64::try_from(start.max(0)).unwrap_or(0);
            }
        }
        let text: String = text
            .chars()
            .filter(|c| !c.is_control())
            .take(reborn_core::lyrics::MAX_LINE_BYTES / 4)
            .collect();
        lines.push(Line {
            at_ms: if synced { at } else { 0 },
            text: text.into(),
        });
    }
    if lines.is_empty() {
        return None;
    }
    if synced {
        // Lookup is by time: keep the file's order for lines at the same time.
        lines.sort_by_key(|line| line.at_ms);
    }
    Some(Lyrics { lines, synced })
}

// ------------------------------------------------------------------------ the worker

/// What to ask the station.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Call {
    Switches,
    Lyrics(Option<String>),
}

struct Request {
    sequence: u64,
    station: Saved,
    call: Call,
}

/// What the station answered.
enum Answer {
    Switches(StationState),
    Lyrics {
        shown: State,
        offset_ms: i64,
        pending: bool,
    },
}

/// The worker's answer to the request with the same `sequence`.
pub(crate) struct Reply {
    sequence: u64,
    call: Call,
    result: Result<Answer, Error>,
}

struct Worker {
    requests: Receiver<Request>,
    replies: Sender<Reply>,
}

impl Worker {
    fn run(self) {
        while let Ok(request) = self.requests.recv() {
            let client = Client::new(&request.station);
            let result = match &request.call {
                Call::Switches => client.state().map(Answer::Switches),
                Call::Lyrics(id) => client.lyrics(id.as_deref()).map(|lyrics| Answer::Lyrics {
                    // The layout is built here, never while drawing.
                    shown: match document(&lyrics) {
                        Some(document) => State::Ready(Arc::new(Prepared::new(document))),
                        None => State::Missing,
                    },
                    offset_ms: lyrics.offset_ms,
                    pending: lyrics.pending,
                }),
            };
            let reply = Reply {
                sequence: request.sequence,
                call: request.call,
                result,
            };
            if self.replies.send(reply).is_err() {
                return;
            }
        }
    }
}

/// What an answer changes.
struct Outcome {
    /// Lyrics: what the page shows now.
    shown: Option<State>,
    offset_ms: Option<i64>,
    /// Ask for the lyrics again after this long.
    retry: Option<Retry>,
    /// The song the station says is on air, when it answered `409` with one.
    on_air: Option<String>,
    /// The station has lyrics off.
    off: bool,
    /// The switches the station published.
    switches: Option<(bool, bool)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Retry {
    /// The station answered "later".
    Later(Duration),
    /// Still being looked up.
    Pending,
    /// The song is not on air: ask again (for the song the station named, if it did).
    Gone,
    /// No connection.
    Network,
}

fn outcome(result: Result<Answer, Error>) -> Outcome {
    let mut out = Outcome {
        shown: None,
        offset_ms: None,
        retry: None,
        on_air: None,
        off: false,
        switches: None,
    };
    match result {
        Ok(Answer::Switches(state)) => {
            out.switches = Some((state.lyrics.enabled, state.requests_open()));
        }
        Ok(Answer::Lyrics {
            shown,
            offset_ms,
            pending,
        }) => {
            // A lookup still running may improve a poor answer (none, or untimed).
            let poor = match &shown {
                State::Ready(prepared) => !prepared.document.synced,
                _ => true,
            };
            if pending && poor {
                out.retry = Some(Retry::Pending);
            }
            out.shown = Some(shown);
            out.offset_ms = Some(offset_ms);
        }
        Err(Error::Off) => {
            out.off = true;
            out.shown = Some(State::Missing);
        }
        Err(Error::Gone { song_id }) => {
            out.retry = Some(Retry::Gone);
            out.on_air = song_id;
        }
        Err(Error::RetryAfter { secs, .. }) => {
            let secs = secs.clamp(RETRY_MIN, RETRY_MAX);
            out.retry = Some(Retry::Later(Duration::from_secs(secs)));
        }
        Err(Error::Unauthorized) => {
            out.shown = Some(State::Failed("Wrong station password.".into()));
        }
        Err(Error::Network(_)) => {
            out.shown = Some(State::Failed("Couldn't reach the station".into()));
            out.retry = Some(Retry::Network);
        }
        Err(error @ (Error::Closed { .. } | Error::Rejected { .. })) => {
            out.shown = Some(State::Failed(error.to_string()));
        }
    }
    out
}

// --------------------------------------------------------------------- the control

/// The lyrics and switches questions and answers.
pub(crate) struct Lyricist {
    requests: Option<Sender<Request>>,
    replies: Receiver<Reply>,
    sequence: u64,
    in_flight: Option<Call>,
    asked: Option<Instant>,
    switches_at: Option<Instant>,
    /// The song (its clock's serial) the lyrics page holds, or is loading.
    song: Option<u64>,
    /// The song the lyrics question in flight is for.
    asked_for: Option<u64>,
    /// The station's timing correction for that song.
    offset_ms: i64,
    retry_at: Option<Instant>,
    pending_tries: u8,
    gone_tries: u8,
    /// The song the station named when it said the feed's was over: lyrics are asked for it.
    station_song: Option<String>,
}

impl Lyricist {
    pub(crate) fn new() -> Lyricist {
        let (requests, queue) = channel::<Request>();
        let (replies_tx, replies) = channel();
        let worker = Worker {
            requests: queue,
            replies: replies_tx,
        };
        let requests = std::thread::Builder::new()
            .name("subwave-lyrics".into())
            .spawn(move || worker.run())
            .ok()
            .map(|_| requests);
        Lyricist {
            requests,
            replies,
            sequence: 0,
            in_flight: None,
            asked: None,
            switches_at: None,
            song: None,
            asked_for: None,
            offset_ms: 0,
            retry_at: None,
            pending_tries: 0,
            gone_tries: 0,
            station_song: None,
        }
    }

    /// Forget everything: another station starts, or this one stops.
    pub(crate) fn reset(&mut self) {
        self.sequence += 1;
        self.in_flight = None;
        self.asked = None;
        self.switches_at = None;
        self.forget_song();
    }

    fn forget_song(&mut self) {
        self.song = None;
        self.offset_ms = 0;
        self.retry_at = None;
        self.pending_tries = 0;
        self.gone_tries = 0;
        self.station_song = None;
    }

    /// Can another question go out? One at a time; one lost for long enough is given up.
    fn free(&self, now: Instant) -> bool {
        match (&self.in_flight, self.asked) {
            (None, _) => true,
            (Some(_), Some(at)) => now.saturating_duration_since(at) >= GIVE_UP,
            (Some(_), None) => true,
        }
    }

    /// Hand the question to the worker; `false` when there is no worker to take it.
    fn send(&mut self, station: &Saved, call: Call, now: Instant) -> bool {
        self.sequence += 1;
        self.asked = Some(now);
        self.in_flight = Some(call.clone());
        let request = Request {
            sequence: self.sequence,
            station: station.clone(),
            call,
        };
        let sent = self
            .requests
            .as_ref()
            .is_some_and(|requests| requests.send(request).is_ok());
        if !sent {
            self.requests = None;
            self.in_flight = None;
        }
        sent
    }
}

impl Runtime {
    /// Forget the station's lyrics and switches: another station starts, or this one stops.
    pub(crate) fn subwave_station_reset(&mut self) {
        self.subwave.lyricist.reset();
        let station = &mut self.ui.station_lyrics;
        station.view.publish(None, State::Missing);
        station.position_ms = 0;
        let (lyrics, request) = (self.ui.subwave.lyrics, self.ui.subwave.request);
        self.ui.subwave.lyrics = false;
        self.ui.subwave.request = false;
        if lyrics || request {
            self.dirty.mark_render();
        }
    }

    /// Keep the switches, and while the lyrics page is open the lyrics, current.
    pub(crate) fn subwave_station_tick(&mut self) {
        let on_screen = matches!(
            self.model.screen,
            Screen::SubWave | Screen::SubWaveLyrics | Screen::SubWaveRequest
        );
        let Some(saved) = self
            .subwave
            .following
            .clone()
            .filter(|_| on_screen && !self.model.screen_off)
        else {
            return;
        };
        if self.ui.subwave.name != self.subwave.requester() {
            self.ui.subwave.name = self.subwave.requester().to_owned();
            self.dirty.mark_render();
        }
        self.collect_station();
        let now = Instant::now();
        let online = self.ui.wifi.status != WifiStatus::Disconnected;
        if !online || !self.subwave.lyricist.free(now) {
            return;
        }
        let due = self
            .subwave
            .lyricist
            .switches_at
            .is_none_or(|at| now.saturating_duration_since(at) >= STATE_EVERY);
        if due {
            self.subwave.lyricist.switches_at = Some(now);
            let _ = self.subwave.lyricist.send(&saved, Call::Switches, now);
            return;
        }
        if self.model.screen == Screen::SubWaveLyrics {
            self.follow_lyrics(&saved, now);
        }
    }

    /// The lyrics page: the song's lyrics asked for, and its position kept.
    fn follow_lyrics(&mut self, saved: &Saved, now: Instant) {
        let Some(clock) = self.subwave.song.clone() else {
            return;
        };
        let lyricist = &mut self.subwave.lyricist;
        if lyricist.song != Some(clock.serial) {
            lyricist.forget_song();
            lyricist.song = Some(clock.serial);
            self.ui.station_lyrics.serial = clock.serial;
            self.ui.station_lyrics.position_ms = 0;
            self.ui.station_lyrics.view.publish(None, State::Loading);
            self.dirty.mark_render();
        }
        let waiting = matches!(self.ui.station_lyrics.view.state, State::Loading)
            || lyricist.retry_at.is_some();
        let retry_due = lyricist.retry_at.is_none_or(|at| now >= at);
        if waiting && retry_due && lyricist.free(now) {
            lyricist.retry_at = None;
            lyricist.asked_for = Some(clock.serial);
            let id = lyricist.station_song.clone().or_else(|| clock.id.clone());
            if !lyricist.send(saved, Call::Lyrics(id), now) {
                let failed = State::Failed("Couldn't ask the station".into());
                self.ui.station_lyrics.view.publish(None, failed);
                self.dirty.mark_render();
            }
        }
    }

    /// The page's position, every tick while it is open and has lyrics to follow.
    pub(crate) fn subwave_lyrics_position(&mut self) {
        if self.model.screen != Screen::SubWaveLyrics {
            return;
        }
        let Some(clock) = self.subwave.song.as_ref() else {
            return;
        };
        let offset = self.subwave.lyricist.offset_ms;
        let station = &mut self.ui.station_lyrics;
        let before = station.active();
        station.position_ms = clock.position_ms(offset, Instant::now(), now_ms());
        if station.active() != before {
            self.dirty.mark_render();
        }
        // Lyrics read along with the station keep the screen on, as local lyrics do.
        if self.model.playback == PlaybackState::Playing
            && matches!(station.view.state, State::Ready(_))
        {
            self.last_activity = Instant::now();
        }
    }

    /// Take the worker's answers; one to an older question is dropped.
    fn collect_station(&mut self) {
        while let Ok(reply) = self.subwave.lyricist.replies.try_recv() {
            let lyricist = &mut self.subwave.lyricist;
            if reply.sequence != lyricist.sequence {
                continue;
            }
            lyricist.in_flight = None;
            let lyrics_call = matches!(reply.call, Call::Lyrics(_));
            let out = outcome(reply.result);
            if let Some((lyrics, request)) = out.switches {
                self.ui.subwave.lyrics = lyrics;
                self.ui.subwave.request = request;
            }
            if out.off {
                self.ui.subwave.lyrics = false;
            }
            if !lyrics_call {
                self.dirty.mark_render();
                continue;
            }
            let now = Instant::now();
            let lyricist = &mut self.subwave.lyricist;
            if lyricist.asked_for != lyricist.song {
                // The song changed while the station was looked up: this is the one before's.
                continue;
            }
            if let Some(offset) = out.offset_ms {
                lyricist.offset_ms = offset;
            }
            let mut shown = out.shown;
            match out.retry {
                Some(Retry::Later(wait)) => lyricist.retry_at = Some(now + wait),
                Some(Retry::Network) => lyricist.retry_at = Some(now + NETWORK_AFTER),
                Some(Retry::Pending) if lyricist.pending_tries < PENDING_TRIES => {
                    lyricist.pending_tries += 1;
                    lyricist.retry_at = Some(now + PENDING_AFTER);
                }
                Some(Retry::Gone) if lyricist.gone_tries < GONE_TRIES => {
                    // The station named the song on air, or the feed names it soon.
                    if out.on_air.is_some() {
                        lyricist.station_song = out.on_air;
                    }
                    lyricist.gone_tries += 1;
                    lyricist.retry_at = Some(now + GONE_AFTER);
                }
                Some(Retry::Gone) => shown = Some(State::Missing),
                Some(Retry::Pending) | None => {}
            }
            if let Some(state) = shown {
                self.ui.station_lyrics.view.publish(None, state);
            }
            self.dirty.mark_render();
        }
    }
}

#[cfg(test)]
mod tests;
