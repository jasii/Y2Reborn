//! One conversation with a receiver: connect, launch the Default Media Receiver, load songs,
//! follow the playback, and say when the receiver is gone.
//!
//! The session is a state machine with no thread of its own: [`Session::step`] reads one
//! message (or times out), keeps the heartbeat, and returns what the player should hear.
use super::connection::Connection;
use super::messages::{self as msg, MediaStatus};
use super::proto::{CastMessage, Payload};
use super::{Event, Item, Load, Loss, PlayerState, Status};
use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::time::{Duration, Instant};

/// A launch that has not produced the app after this long failed.
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(12);
/// A LOAD the receiver has not answered with a status after this long failed.
const LOAD_TIMEOUT: Duration = Duration::from_secs(20);
/// A song that finished with another one queued must have started the next by now.
const ADVANCE_TIMEOUT: Duration = Duration::from_secs(8);

/// The heartbeat and the polling, shortened by the tests.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// A PING goes out this often (the Cast convention is 5 seconds).
    pub ping_every: Duration,
    /// This many pings in a row with nothing heard in between drop the receiver.
    pub missed_limit: u32,
    pub launch_timeout: Duration,
    pub advance_timeout: Duration,
    pub load_timeout: Duration,
}

impl Default for Timing {
    fn default() -> Timing {
        Timing {
            ping_every: Duration::from_secs(5),
            missed_limit: 3,
            launch_timeout: LAUNCH_TIMEOUT,
            advance_timeout: ADVANCE_TIMEOUT,
            load_timeout: LOAD_TIMEOUT,
        }
    }
}

/// The app instance the songs play in.
#[derive(Debug, Clone)]
struct App {
    transport: String,
    session: String,
}

/// Where the receiver's playback was last seen, to read the position between statuses.
#[derive(Debug, Clone, Copy)]
struct Seen {
    state: PlayerState,
    position_ms: u64,
    at: Instant,
}

impl Seen {
    fn now(&self, at: Instant) -> u64 {
        match self.state {
            PlayerState::Playing => {
                let elapsed = at.saturating_duration_since(self.at).as_millis() as u64;
                self.position_ms.saturating_add(elapsed)
            }
            PlayerState::Buffering | PlayerState::Paused | PlayerState::Idle => self.position_ms,
        }
    }
}

pub struct Session {
    conn: Connection,
    timing: Timing,
    request: u64,
    last_ping: Instant,
    heard: bool,
    missed: u32,
    /// The app is running and connected to.
    app: Option<App>,
    /// A LAUNCH is out since this moment.
    launching: Option<Instant>,
    load_waiting: Option<Load>,
    media_session: Option<i64>,
    /// What the receiver plays, the current song first.
    queue: VecDeque<Item>,
    item_entries: HashMap<i64, u64>,
    current_item: Option<i64>,
    /// A LOAD is out and its first status has not come: statuses of the old media may.
    load_in_flight: bool,
    load_request: u64,
    /// When the LOAD in flight went out.
    load_sent: Option<Instant>,
    /// The song after the current one, held until there is a media session to insert it into.
    pending_next: Option<Item>,
    seen: Option<Seen>,
    idle_since: Option<Instant>,
    /// The end of the queue was told; polls that find the receiver idle say nothing more.
    ended: bool,
    want_playing: Option<bool>,
    want_seek: Option<u64>,
}

impl Session {
    /// Connect to the receiver and ask for its status.
    pub fn open(address: SocketAddr, timing: Timing) -> Result<Session, Loss> {
        let conn = Connection::open(address).map_err(|e| Loss::Refused(e.text()))?;
        let mut session = Session {
            conn,
            timing,
            request: 0,
            last_ping: Instant::now(),
            heard: true,
            missed: 0,
            app: None,
            launching: None,
            load_waiting: None,
            media_session: None,
            queue: VecDeque::new(),
            item_entries: HashMap::new(),
            current_item: None,
            load_in_flight: false,
            load_request: 0,
            load_sent: None,
            pending_next: None,
            seen: None,
            idle_since: None,
            ended: false,
            want_playing: None,
            want_seek: None,
        };
        session.send(msg::NS_CONNECTION, msg::RECEIVER, msg::connect())?;
        let request = session.next_request();
        session.send(msg::NS_RECEIVER, msg::RECEIVER, msg::get_status(request))?;
        Ok(session)
    }

    fn next_request(&mut self) -> u64 {
        self.request += 1;
        self.request
    }

    fn send(&mut self, namespace: &str, to: &str, payload: String) -> Result<(), Loss> {
        let message = CastMessage::text(msg::SENDER, to, namespace, payload);
        Ok(self.conn.send(&message)?)
    }

    fn send_app(&mut self, namespace: &str, payload: String) -> Result<(), Loss> {
        let Some(app) = &self.app else {
            return Ok(());
        };
        let to = app.transport.clone();
        self.send(namespace, &to, payload)
    }

    /// The position the receiver is at now, from the last status.
    pub fn position_ms(&self) -> u64 {
        self.seen.map_or(0, |seen| seen.now(Instant::now()))
    }

    // ------------------------------------------------------------ commands

    /// Play `load.current` (and preload `load.next`), launching the app first if needed.
    pub fn load(&mut self, load: Load) -> Result<(), Loss> {
        self.queue.clear();
        self.pending_next = None;
        self.queue.push_back(load.current.clone());
        self.queue.extend(load.next.clone());
        self.item_entries.clear();
        self.current_item = None;
        self.want_playing = None;
        self.want_seek = None;
        self.idle_since = None;
        self.ended = false;
        self.seen = Some(Seen {
            state: if load.autoplay {
                PlayerState::Buffering
            } else {
                PlayerState::Paused
            },
            position_ms: load.start_ms,
            at: Instant::now(),
        });
        if self.app.is_some() {
            return self.send_load(&load);
        }
        self.load_waiting = Some(load);
        if self.launching.is_none() {
            let request = self.next_request();
            let launch = msg::launch(request, msg::DEFAULT_MEDIA_RECEIVER);
            self.send(msg::NS_RECEIVER, msg::RECEIVER, launch)?;
            self.launching = Some(Instant::now());
        }
        Ok(())
    }

    fn send_load(&mut self, load: &Load) -> Result<(), Loss> {
        let Some(app) = self.app.clone() else {
            return Ok(());
        };
        let request = self.next_request();
        let payload = if load.current.media.live {
            msg::load(request, &app.session, &load.current.media, 0, load.autoplay)
        } else {
            let mut items = vec![msg::queue_item(
                &load.current.media,
                load.start_ms,
                load.autoplay,
            )];
            items.extend(load.next.iter().map(|n| msg::queue_item(&n.media, 0, true)));
            msg::queue_load(request, &app.session, items)
        };
        self.load_request = request;
        self.load_in_flight = true;
        self.load_sent = Some(Instant::now());
        self.send_app(msg::NS_MEDIA, payload)
    }

    /// Set the song after the current one. The receiver's queue only grows at its end, so a
    /// change to a next song it already holds starts the queue again where it is.
    pub fn set_next(&mut self, next: Option<Item>) -> Result<(), Loss> {
        self.pending_next = None;
        let held = self.queue.get(1).map(|item| (item.entry, &item.media.url));
        let wanted = next.as_ref().map(|item| (item.entry, &item.media.url));
        if held == wanted || self.queue.is_empty() || self.queue.front().is_some_and(is_live) {
            return Ok(());
        }
        if held.is_none() {
            let Some(next) = next else {
                return Ok(());
            };
            let Some(media_session) = self.media_session else {
                // No media session yet to insert into: it goes in when the first status comes.
                self.pending_next = Some(next);
                return Ok(());
            };
            let request = self.next_request();
            let item = msg::queue_insert(request, media_session, vec![item_json(&next)]);
            self.queue.push_back(next);
            return self.send_app(msg::NS_MEDIA, item);
        }
        let Some(current) = self.queue.front().cloned() else {
            return Ok(());
        };
        let playing = self
            .seen
            .is_none_or(|seen| seen.state != PlayerState::Paused);
        self.load(Load {
            current,
            next,
            start_ms: self.position_ms(),
            autoplay: playing,
        })
    }

    pub fn play(&mut self) -> Result<(), Loss> {
        self.transport("PLAY", true)
    }

    pub fn pause(&mut self) -> Result<(), Loss> {
        self.transport("PAUSE", false)
    }

    fn transport(&mut self, kind: &str, playing: bool) -> Result<(), Loss> {
        self.want_playing = Some(playing);
        let Some(media_session) = self.media_session else {
            return Ok(());
        };
        let request = self.next_request();
        self.want_playing = None;
        let payload = msg::transport(kind, request, media_session);
        self.send_app(msg::NS_MEDIA, payload)
    }

    pub fn seek(&mut self, to_ms: u64) -> Result<(), Loss> {
        self.want_seek = Some(to_ms);
        let Some(media_session) = self.media_session else {
            return Ok(());
        };
        let request = self.next_request();
        self.want_seek = None;
        if let Some(seen) = &mut self.seen {
            *seen = Seen {
                position_ms: to_ms,
                at: Instant::now(),
                ..*seen
            };
        }
        self.send_app(msg::NS_MEDIA, msg::seek(request, media_session, to_ms))
    }

    pub fn set_volume(&mut self, level: f64) -> Result<(), Loss> {
        let request = self.next_request();
        self.send(
            msg::NS_RECEIVER,
            msg::RECEIVER,
            msg::set_volume(request, level),
        )
    }

    /// Leave the receiver: stop its app when `stop_app`, then close the connection.
    pub fn close(&mut self, stop_app: bool) {
        if stop_app {
            if let Some(app) = self.app.clone() {
                let request = self.next_request();
                let stop = msg::stop_app(request, &app.session);
                let _ = self.send(msg::NS_RECEIVER, msg::RECEIVER, stop);
            }
        }
        if let Some(app) = self.app.take() {
            let _ = self.send(msg::NS_CONNECTION, &app.transport, msg::close());
        }
        let _ = self.send(msg::NS_CONNECTION, msg::RECEIVER, msg::close());
        self.conn.close();
    }

    // -------------------------------------------------------------- reading

    /// Read at most one message (waiting up to `wait`), keep the heartbeat, and say what
    /// the player should hear of it.
    pub fn step(&mut self, wait: Duration) -> Result<Vec<Event>, Loss> {
        let mut events = Vec::new();
        if let Some(message) = self.conn.receive(wait)? {
            self.heard = true;
            self.handle(message, &mut events)?;
        }
        self.timers(Instant::now(), &mut events)?;
        Ok(events)
    }

    fn timers(&mut self, now: Instant, events: &mut Vec<Event>) -> Result<(), Loss> {
        if now.saturating_duration_since(self.last_ping) >= self.timing.ping_every {
            self.missed = if self.heard { 0 } else { self.missed + 1 };
            if self.missed >= self.timing.missed_limit {
                return Err(Loss::Unreachable);
            }
            self.heard = false;
            self.last_ping = now;
            self.send(msg::NS_HEARTBEAT, msg::RECEIVER, msg::ping())?;
            // The same beat asks how the receiver and its media are doing, which also finds
            // a closed app or a volume changed by someone else.
            let request = self.next_request();
            self.send(msg::NS_RECEIVER, msg::RECEIVER, msg::get_status(request))?;
            if self.media_session.is_some() {
                let request = self.next_request();
                self.send_app(msg::NS_MEDIA, msg::get_status(request))?;
            }
        }
        if self
            .launching
            .is_some_and(|since| now.saturating_duration_since(since) >= self.timing.launch_timeout)
        {
            self.launching = None;
            return Err(Loss::Refused("The receiver didn't start its player".into()));
        }
        if self.load_in_flight
            && self.load_sent.is_some_and(|since| {
                now.saturating_duration_since(since) >= self.timing.load_timeout
            })
        {
            self.load_in_flight = false;
            self.load_sent = None;
            if let Some(item) = self.queue.front() {
                events.push(Event::Failed {
                    entry: item.entry,
                    message: "The receiver didn't load the song".into(),
                });
            }
        }
        if self.idle_since.is_some_and(|since| {
            now.saturating_duration_since(since) >= self.timing.advance_timeout
        }) {
            self.idle_since = None;
            self.end(events);
        }
        Ok(())
    }

    fn handle(&mut self, message: CastMessage, events: &mut Vec<Event>) -> Result<(), Loss> {
        let Payload::Text(text) = message.payload else {
            return Ok(());
        };
        let header = msg::header(&text);
        match message.namespace.as_str() {
            msg::NS_HEARTBEAT if header.kind == "PING" => {
                self.send(msg::NS_HEARTBEAT, &message.source, msg::pong())
            }
            msg::NS_CONNECTION if header.kind == "CLOSE" => {
                if message.source == msg::RECEIVER {
                    Err(Loss::Disconnected(
                        "The receiver closed the connection".into(),
                    ))
                } else if self
                    .app
                    .as_ref()
                    .is_some_and(|a| a.transport == message.source)
                {
                    Err(Loss::AppClosed)
                } else {
                    Ok(())
                }
            }
            msg::NS_RECEIVER => self.receiver_message(&header.kind, &text, events),
            msg::NS_MEDIA => self.media_message(&header, &text, events),
            _ => Ok(()),
        }
    }

    fn receiver_message(
        &mut self,
        kind: &str,
        text: &str,
        events: &mut Vec<Event>,
    ) -> Result<(), Loss> {
        match kind {
            "RECEIVER_STATUS" => {
                let status = msg::receiver_status(text);
                let adjustable = |v: &msg::VolumeStatus| v.control_type.as_deref() != Some("fixed");
                if let Some(level) = status.volume.filter(adjustable).and_then(|v| v.level) {
                    events.push(Event::Volume(level as f32));
                }
                let ours = status
                    .applications
                    .iter()
                    .find(|a| a.app_id == msg::DEFAULT_MEDIA_RECEIVER);
                match (&self.app, ours) {
                    (None, Some(found)) if self.launching.is_some() => {
                        self.app = Some(App {
                            transport: found.transport_id.clone(),
                            session: found.session_id.clone(),
                        });
                        self.launching = None;
                        let to = found.transport_id.clone();
                        self.send(msg::NS_CONNECTION, &to, msg::connect())?;
                        if let Some(load) = self.load_waiting.take() {
                            self.send_load(&load)?;
                        }
                        Ok(())
                    }
                    (Some(app), Some(found)) if app.session == found.session_id => Ok(()),
                    (Some(_), _) => Err(Loss::AppClosed),
                    (None, _) => Ok(()),
                }
            }
            "LAUNCH_ERROR" | "INVALID_REQUEST" if self.launching.is_some() => Err(Loss::Refused(
                "The receiver refused to start its player".into(),
            )),
            _ => Ok(()),
        }
    }

    fn media_message(
        &mut self,
        header: &msg::Header,
        text: &str,
        events: &mut Vec<Event>,
    ) -> Result<(), Loss> {
        match header.kind.as_str() {
            "MEDIA_STATUS" => {
                for status in msg::media_statuses(text) {
                    self.media_status(status, events)?;
                }
                Ok(())
            }
            "LOAD_FAILED" | "LOAD_CANCELLED" | "INVALID_REQUEST"
                if header.request_id == self.load_request && self.load_in_flight =>
            {
                self.load_in_flight = false;
                if let Some(item) = self.queue.front() {
                    let mut why = header.kind.clone();
                    if let Some(reason) = &header.reason {
                        why = format!("{why}: {reason}");
                    }
                    if let Some(code) = header.detailed_error_code {
                        why = format!("{why} (code {code})");
                    }
                    events.push(Event::Failed {
                        entry: item.entry,
                        message: why,
                    });
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn media_status(&mut self, status: MediaStatus, events: &mut Vec<Event>) -> Result<(), Loss> {
        let state = match status.player_state.as_str() {
            "PLAYING" => PlayerState::Playing,
            "PAUSED" => PlayerState::Paused,
            "BUFFERING" => PlayerState::Buffering,
            _ => PlayerState::Idle,
        };
        let reason = status.idle_reason.as_deref().unwrap_or("");
        if state == PlayerState::Idle {
            return self.idle(reason, events);
        }
        // While a LOAD is out, a status of the media before it is not its answer: it changes
        // nothing (it must not move the queue on or end the wait).
        if self.load_in_flight && !self.answers_load(&status) {
            return Ok(());
        }
        self.load_in_flight = false;
        self.load_sent = None;
        self.idle_since = None;
        self.ended = false;
        self.media_session = Some(status.media_session_id);
        let Some(entry) = self.entry_of(&status, events) else {
            return Ok(());
        };
        let position_ms = status
            .current_time
            .map_or(0, |seconds| (seconds.max(0.0) * 1000.0) as u64);
        let live = self.queue.front().is_some_and(is_live);
        let position_ms = if live { 0 } else { position_ms };
        self.seen = Some(Seen {
            state,
            position_ms,
            at: Instant::now(),
        });
        events.push(Event::Status(Status {
            entry,
            state,
            position_ms,
        }));
        self.flush_wants()?;
        match self.pending_next.take() {
            Some(next) => self.set_next(Some(next)),
            None => Ok(()),
        }
    }

    /// Whether a status is about the song the LOAD in flight asked for: it names that song. A
    /// status that names another one, or none, is the media before the LOAD.
    fn answers_load(&self, status: &MediaStatus) -> bool {
        let named = status
            .media
            .as_ref()
            .map(|media| media.content_id.as_str())
            .filter(|content| !content.is_empty());
        named.is_some_and(|content| {
            self.queue
                .front()
                .is_some_and(|item| item.media.url == content)
        })
    }

    /// Which queue entry a status is about, moving the queue on when the receiver did.
    fn entry_of(&mut self, status: &MediaStatus, events: &mut Vec<Event>) -> Option<u64> {
        let content = status.media.as_ref().map(|m| m.content_id.as_str());
        let item = status.current_item_id;
        let known = item.and_then(|id| self.item_entries.get(&id).copied());
        let front = self.queue.front()?.entry;
        let position = |entry: u64| self.queue.iter().position(|i| i.entry == entry);
        let by_content = content
            .filter(|c| !c.is_empty())
            .and_then(|c| self.queue.iter().position(|i| i.media.url == c));
        let mut index = match (known.and_then(position), by_content) {
            (Some(index), _) => index,
            (None, Some(index)) => index,
            (None, None) => 0,
        };
        // The same song twice in a row: a new item id is the next one.
        let repeated = index == 0 && known.is_none() && item.is_some();
        let changed = self.current_item.is_some() && item != self.current_item;
        if repeated && changed && self.queue.len() > 1 {
            index = 1;
        }
        let entry = self.queue.get(index).map_or(front, |i| i.entry);
        if let Some(id) = item {
            self.item_entries.insert(id, entry);
            self.current_item = Some(id);
        }
        if index > 0 {
            self.queue.drain(..index);
            events.push(Event::Advanced { entry });
        }
        Some(entry)
    }

    fn idle(&mut self, reason: &str, events: &mut Vec<Event>) -> Result<(), Loss> {
        match reason {
            "FINISHED" => {
                if self.load_in_flight {
                    return Ok(());
                }
                if self.queue.len() > 1 {
                    // The receiver goes on to the song it preloaded; its status follows.
                    self.idle_since.get_or_insert_with(Instant::now);
                } else {
                    self.end(events);
                }
                Ok(())
            }
            "ERROR" => {
                if let Some(item) = self.queue.front() {
                    events.push(Event::Failed {
                        entry: item.entry,
                        message: "The receiver couldn't play this song".into(),
                    });
                }
                Ok(())
            }
            "INTERRUPTED" if !self.load_in_flight => Err(Loss::TakenOver),
            _ => Ok(()),
        }
    }

    fn end(&mut self, events: &mut Vec<Event>) {
        if let (false, Some(item)) = (self.ended, self.queue.front()) {
            events.push(Event::Ended { entry: item.entry });
            self.ended = true;
        }
    }

    /// Commands that came before the media session existed.
    fn flush_wants(&mut self) -> Result<(), Loss> {
        if let Some(playing) = self.want_playing.take() {
            let kind = if playing { "PLAY" } else { "PAUSE" };
            self.transport(kind, playing)?;
        }
        if let Some(ms) = self.want_seek.take() {
            self.seek(ms)?;
        }
        Ok(())
    }
}

fn is_live(item: &Item) -> bool {
    item.media.live
}

fn item_json(item: &Item) -> serde_json::Value {
    msg::queue_item(&item.media, 0, true)
}
