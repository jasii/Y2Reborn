//! One conversation with a receiver: connect, launch the Default Media Receiver, load songs,
//! follow the playback, and say when the receiver is gone.
//!
//! The session is a state machine with no thread of its own: [`Session::step`] reads one
//! message (or times out), keeps the heartbeat, and returns what the player should hear.
mod controls;
mod recovery;
mod seeking;
use super::connection::Connection;
use super::messages::{self as msg, MediaStatus};
use super::proto::{CastMessage, Payload};
use super::{Event, Item, Load, Loss, PlayerState, Seek, Status};
use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::time::{Duration, Instant};

/// A launch that has not produced the app after this long failed.
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(12);
/// A LOAD the receiver has not answered with a status after this long failed.
const LOAD_TIMEOUT: Duration = Duration::from_secs(20);
/// A song that finished with another one queued must have started the next by now.
const ADVANCE_TIMEOUT: Duration = Duration::from_secs(8);
/// A load waits this long for the receiver's first status before launching blind.
const STATUS_WAIT: Duration = Duration::from_secs(2);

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

/// A LAUNCH that is out.
#[derive(Debug, Clone, Copy)]
struct Launch {
    since: Instant,
    /// The `requestId` of the LAUNCH: only an error that names it ends the launch.
    request: u64,
}

#[derive(Debug, Clone)]
enum EditStep {
    List(String),
    Remove,
    Insert(Box<Item>),
}

/// Keep confirmed and requested queue state separate until the receiver replies.
#[derive(Debug, Clone)]
struct QueueEdit {
    /// Only this request may commit the edit.
    request: u64,
    sent: Instant,
    step: EditStep,
    current: u64,
    replacement: Option<Item>,
}

/// Where the receiver's playback was last seen, to read the position between statuses.
#[derive(Debug, Clone, Copy)]
struct Seen {
    rate_milli: u32,
    state: PlayerState,
    position_ms: u64,
    at: Instant,
}

impl Seen {
    fn now(&self, at: Instant) -> u64 {
        match self.state {
            PlayerState::Playing => {
                let elapsed = at.saturating_duration_since(self.at).as_millis() as u64;
                self.position_ms
                    .saturating_add(elapsed.saturating_mul(u64::from(self.rate_milli)) / 1000)
            }
            PlayerState::Buffering | PlayerState::Paused | PlayerState::Idle => self.position_ms,
        }
    }
}

pub struct Session {
    pub(super) receiver_id: String,
    address: SocketAddr,
    conn: Connection,
    timing: Timing,
    request: u64,
    last_ping: Instant,
    heard: bool,
    missed: u32,
    /// The app is running and connected to.
    app: Option<App>,
    /// A LAUNCH is out.
    launching: Option<Launch>,
    /// When the connection opened, until the receiver's first status says which apps run:
    /// a LAUNCH before then restarts a Default Media Receiver that is already running and
    /// closes the session just joined.
    status_pending: Option<Instant>,
    load_waiting: Option<Load>,
    media_session: Option<i64>,
    /// A replaced LOAD may report INTERRUPTED after its successor starts.
    retired: VecDeque<i64>,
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
    /// How a seek reaches each queue entry; entries not listed use the receiver's own seek.
    seek_modes: HashMap<u64, Seek>,
    /// The entry whose stream was loaded from `base_ms` on (an offset load): the receiver's
    /// position is counted from there.
    offset: Option<(u64, u64)>,
    queue_edit: Option<QueueEdit>,
    idle_since: Option<Instant>,
    /// The end of the queue was told; polls that find the receiver idle say nothing more.
    ended: bool,
    want_playing: Option<(bool, Option<u64>)>,
    transport_request: u64,
    pending_transport: Option<(bool, Option<u64>, Instant)>,
    want_seek: Option<u64>,
    pending_seek: Option<seeking::PendingSeek>,
    seek_reload: Option<u64>,
    controls: controls::Controls,
    commands: Option<u64>,
    autoplay: bool,
    empty_count: u8,
    restore_rate: Option<f64>,
    desired_rate: Option<f64>,
}

impl Session {
    /// Connect to the receiver and ask for its status.
    pub fn open(address: SocketAddr, timing: Timing) -> Result<Session, Loss> {
        Self::connect(address, timing, None)
    }

    fn connect(
        address: SocketAddr,
        timing: Timing,
        deadline: Option<Instant>,
    ) -> Result<Session, Loss> {
        let conn = Connection::open(address, deadline).map_err(|e| Loss::Refused(e.text()))?;
        let mut session = Session {
            receiver_id: String::new(),
            address,
            conn,
            timing,
            request: 0,
            last_ping: Instant::now(),
            heard: true,
            missed: 0,
            app: None,
            launching: None,
            status_pending: Some(Instant::now()),
            load_waiting: None,
            media_session: None,
            retired: VecDeque::new(),
            queue: VecDeque::new(),
            item_entries: HashMap::new(),
            current_item: None,
            load_in_flight: false,
            load_request: 0,
            load_sent: None,
            pending_next: None,
            seen: None,
            seek_modes: HashMap::new(),
            offset: None,
            queue_edit: None,
            idle_since: None,
            ended: false,
            want_playing: None,
            transport_request: 0,
            pending_transport: None,
            want_seek: None,
            pending_seek: None,
            seek_reload: None,
            controls: Default::default(),
            commands: None,
            autoplay: true,
            empty_count: 0,
            restore_rate: None,
            desired_rate: None,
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

    /// Keep the app, TLS connection, heartbeat and request sequence on the same TV.
    pub(super) fn handoff(&mut self, address: SocketAddr, id: &str) -> bool {
        if id.is_empty() || self.receiver_id != id || self.address != address {
            return false;
        }
        self.clear_media();
        self.seek_modes.clear();
        true
    }

    fn clear_media(&mut self) {
        if let Some(id) = self.media_session.take() {
            self.retired.push_back(id);
            if self.retired.len() > 8 {
                self.retired.pop_front();
            }
        }
        self.controls = Default::default();
        self.commands = None;
        self.restore_rate = None;
        self.desired_rate = None;
        self.empty_count = 0;
        self.queue.clear();
        self.pending_next = None;
        self.queue_edit = None;
        self.offset = None;
        self.item_entries.clear();
        self.current_item = None;
        self.want_playing = None;
        self.transport_request = 0;
        self.pending_transport = None;
        self.want_seek = None;
        self.pending_seek = None;
        self.seek_reload = None;
        self.idle_since = None;
        self.ended = false;
        self.load_sent = None;
        self.load_waiting = None;
        self.load_in_flight = false;
        self.seen = None;
    }

    pub fn load(&mut self, load: Load) -> Result<(), Loss> {
        self.clear_media();
        self.autoplay = load.autoplay;
        self.queue.push_back(load.current.clone());
        self.queue.extend(load.next.clone());
        self.seek_modes
            .retain(|entry, _| self.queue.iter().any(|item| item.entry == *entry));
        self.seen = Some(Seen {
            rate_milli: 1000,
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
        if self.status_pending.is_none() {
            self.launch()?;
        }
        Ok(())
    }

    /// Start the Default Media Receiver for the load that waits, unless a launch is out.
    fn launch(&mut self) -> Result<(), Loss> {
        if self.launching.is_some() || self.load_waiting.is_none() {
            return Ok(());
        }
        let request = self.next_request();
        let launch = msg::launch(request, msg::DEFAULT_MEDIA_RECEIVER);
        self.send(msg::NS_RECEIVER, msg::RECEIVER, launch)?;
        self.launching = Some(Launch {
            since: Instant::now(),
            request,
        });
        Ok(())
    }

    fn send_load(&mut self, load: &Load) -> Result<(), Loss> {
        let Some(app) = self.app.clone() else {
            return Ok(());
        };
        let request = self.next_request();
        let payload =
            if load.current.media.live || load.current.media.content_type.starts_with("image/") {
                msg::load(request, &app.session, &load.current.media, 0, load.autoplay)
            } else if self.single_video() {
                // A resume point is a position in the full movie, not a queue item's start boundary.
                msg::load(
                    request,
                    &app.session,
                    &load.current.media,
                    load.start_ms,
                    load.autoplay,
                )
            } else {
                let (media, start_ms, base_ms) = self.start_of(&load.current, load.start_ms);
                self.offset = (base_ms > 0).then_some((load.current.entry, base_ms));
                let mut items = vec![msg::queue_item(&media, 0, load.autoplay)];
                items.extend(load.next.iter().map(|n| msg::queue_item(&n.media, 0, true)));
                msg::queue_load(request, &app.session, items, start_ms)
            };
        self.load_request = request;
        self.load_in_flight = true;
        self.load_sent = Some(Instant::now());
        self.send_app(msg::NS_MEDIA, payload)
    }

    /// The media to load for `current` to start `start_ms` in: the media, the start the receiver
    /// is told, and the position that start stands for in the song. A source that seeks by
    /// offset gets its address with the offset (whole seconds) and starts at 0 itself; a source
    /// that cannot seek starts at the beginning.
    fn start_of(&self, current: &Item, start_ms: u64) -> (msg::Media, u64, u64) {
        let mode = self.seek_modes.get(&current.entry).copied();
        match mode.unwrap_or_default() {
            Seek::Offset if start_ms >= 1000 => {
                let seconds = start_ms / 1000;
                let media = msg::Media {
                    url: msg::offset_url(&current.media.url, seconds),
                    ..current.media.clone()
                };
                (media, 0, seconds * 1000)
            }
            Seek::Unavailable => (current.media.clone(), 0, 0),
            _ => (current.media.clone(), start_ms, 0),
        }
    }

    /// How a seek reaches the song of queue entry `entry`.
    pub fn set_seek_mode(&mut self, entry: u64, mode: Seek) {
        self.seek_modes.insert(entry, mode);
    }

    /// Set the song after the current one. The receiver's queue grows at its end and can drop an
    /// item by its id, so a next song that goes away is removed from it (and a replaced one is
    /// removed and inserted) without touching the song that plays. Only when the receiver's
    /// queue cannot be edited (no media session yet, a LOAD in flight, ids that don't add up)
    /// does the queue start again where it is.
    pub fn set_next(&mut self, next: Option<Item>) -> Result<(), Loss> {
        if let Some(edit) = &mut self.queue_edit {
            edit.replacement = next;
            return Ok(());
        }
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
            self.queue_edit = Some(QueueEdit {
                request,
                sent: Instant::now(),
                step: EditStep::Insert(Box::new(next.clone())),
                current: self.queue[0].entry,
                replacement: Some(next),
            });
            return self.send_app(msg::NS_MEDIA, item);
        }
        let editable = self
            .media_session
            .filter(|_| self.app.is_some() && !self.load_in_flight);
        let Some(media_session) = editable else {
            return self.reload_current(next);
        };
        let remove_url = held.map(|(_, url)| url.clone()).unwrap_or_default();
        let request = self.next_request();
        self.queue_edit = Some(QueueEdit {
            request,
            sent: Instant::now(),
            step: EditStep::List(remove_url),
            current: self.queue[0].entry,
            replacement: next,
        });
        self.send_app(
            msg::NS_MEDIA,
            msg::queue_get_item_ids(request, media_session),
        )
    }

    /// Start the receiver's queue again with the current song where it is and `next` after it.
    fn reload_current(&mut self, next: Option<Item>) -> Result<(), Loss> {
        let Some(current) = self.queue.front().cloned() else {
            return Ok(());
        };
        let playing = self.autoplay;
        let rate = self.desired_rate;
        self.load(Load {
            current,
            next,
            start_ms: self.replacement_position(),
            autoplay: playing,
        })?;
        self.restore_rate = rate;
        Ok(())
    }

    /// The receiver listed its queue: take the next song out by its id and put the replacement
    /// in.
    fn item_ids_reply(&mut self, request_id: u64, text: &str) -> Result<(), Loss> {
        let Some(edit) = self
            .queue_edit
            .take_if(|edit| edit.request == request_id && matches!(edit.step, EditStep::List(_)))
        else {
            return Ok(());
        };
        let still_held = self.queue.get(1).is_some_and(|item| {
            matches!(&edit.step,EditStep::List(url) if item.media.url == *url)
                && self.queue[0].entry == edit.current
        });
        if !still_held {
            // The queue moved on while the receiver answered: decide again from where it is.
            return self.set_next(edit.replacement);
        }
        let ids = msg::item_ids(text);
        let after_current = self
            .current_item
            .and_then(|current| ids.iter().position(|id| *id == current))
            .and_then(|at| ids.get(at + 1).copied());
        let (Some(id), Some(media_session)) = (after_current, self.media_session) else {
            return self.reload_current(edit.replacement);
        };
        let request = self.next_request();
        self.queue_edit = Some(QueueEdit {
            request,
            sent: Instant::now(),
            step: EditStep::Remove,
            ..edit
        });
        self.send_app(
            msg::NS_MEDIA,
            msg::queue_remove(request, media_session, &[id]),
        )
    }

    fn reconcile_edit(&mut self) -> Result<(), Loss> {
        if let Some(edit) = self.queue_edit.take() {
            if self.queue.front().is_some_and(|i| i.entry == edit.current) && !self.ended {
                return self.reload_current(edit.replacement);
            }
        }
        Ok(())
    }

    fn confirm_edit(&mut self, request: u64) -> Result<(), Loss> {
        let Some(edit) = self
            .queue_edit
            .take_if(|e| e.request == request && !matches!(e.step, EditStep::List(_)))
        else {
            return Ok(());
        };
        if self.queue.front().is_none_or(|i| i.entry != edit.current) {
            return Ok(());
        }
        match edit.step {
            EditStep::Insert(item) => self.queue.push_back(*item),
            EditStep::Remove => {
                self.queue.remove(1);
            }
            EditStep::List(_) => return Ok(()),
        }
        self.set_next(edit.replacement)
    }

    /// Best effort. A receiver rejecting metadata edits must never restart playback.
    pub fn chapter(&mut self, entry: u64, title: String) -> Result<(), Loss> {
        let (Some(session), Some(id)) = (self.media_session, self.current_item) else {
            return Ok(());
        };
        let Some(item) = self
            .queue
            .front_mut()
            .filter(|i| i.entry == entry && i.media.title != title)
        else {
            return Ok(());
        };
        item.media.title = title;
        let mut media = item.media.clone();
        if let Some((_, offset)) = self.offset.filter(|(e, _)| *e == entry) {
            media.url = msg::offset_url(&media.url, offset / 1000);
        }
        let message = serde_json::json!({
            "type": "QUEUE_UPDATE",
            "requestId": self.next_request(),
            "mediaSessionId": session,
            "items": [{"itemId": id, "media": media.json()}]
        });
        self.send_app(msg::NS_MEDIA, message.to_string())
    }

    pub fn play(&mut self) -> Result<(), Loss> {
        self.transport(true, None)
    }

    pub fn pause(&mut self) -> Result<(), Loss> {
        self.transport(false, None)
    }

    pub fn transport(&mut self, playing: bool, revision: Option<u64>) -> Result<(), Loss> {
        if let Some(seek) = &mut self.pending_seek {
            seek.autoplay = playing;
        }
        self.autoplay = playing;
        self.want_playing = Some((playing, revision));
        let Some(media_session) = self.media_session else {
            return Ok(());
        };
        let request = self.next_request();
        self.want_playing = None;
        self.transport_request = request;
        self.pending_transport = Some((playing, revision, Instant::now()));
        let kind = if playing { "PLAY" } else { "PAUSE" };
        let payload = msg::transport(kind, request, media_session);
        self.send_app(msg::NS_MEDIA, payload)
    }

    /// SET_PLAYBACK_RATE of the media session; nothing before one exists.
    pub fn set_rate(&mut self, rate: f64) -> Result<(), Loss> {
        if self.commands.is_some_and(|m| m & controls::RATE == 0)
            || self
                .queue
                .front()
                .is_some_and(|i| i.media.content_type.starts_with("image/"))
        {
            self.controls.rate_denied = true;
            return Ok(());
        }
        self.desired_rate = Some(rate);
        if self.media_session.is_none() {
            self.restore_rate = Some(rate);
        }
        let Some(media_session) = self.media_session else {
            return Ok(());
        };
        let request = self.next_request();
        self.controls.rate_request = Some((request, rate));
        self.send_app(
            msg::NS_MEDIA,
            msg::set_playback_rate(request, media_session, rate),
        )
    }

    pub fn seek(&mut self, to_ms: u64) -> Result<(), Loss> {
        let front = self.queue.front();
        if front.is_some_and(|i| i.media.content_type.starts_with("image/")) {
            return Ok(());
        }
        let mode = front
            .filter(|item| !is_live(item))
            .and_then(|item| self.seek_modes.get(&item.entry))
            .copied()
            .unwrap_or_default();
        let mode = if front.is_some_and(is_live)
            || (mode == Seek::Receiver && self.commands.is_some_and(|mask| mask & 2 == 0))
        {
            Seek::Unavailable
        } else {
            mode
        };
        match mode {
            Seek::Receiver => {}
            // Nothing moves: the position stays the receiver's, and a status of it is asked
            // for so a position shown ahead of it is put right.
            Seek::Unavailable => {
                self.want_seek = None;
                if self.media_session.is_none() {
                    return Ok(());
                }
                let request = self.next_request();
                return self.send_app(msg::NS_MEDIA, msg::get_status(request));
            }
            Seek::Offset if self.media_session.is_some() => {
                self.want_seek = None;
                let Some(current) = self.queue.front().cloned() else {
                    return Ok(());
                };
                let playing = self.autoplay;
                return self.reload_seek(current, to_ms, playing);
            }
            Seek::Offset => {}
        }
        let to_ms = self.limit_video_seek(to_ms);
        self.want_seek = Some(to_ms);
        if self.pending_seek.is_some() {
            return Ok(());
        }
        let Some(media_session) = self.media_session else {
            return Ok(());
        };
        let request = self.next_request();
        self.want_seek = None;
        self.track_pending_seek(request, to_ms);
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
        self.step_with_wake(wait, None)
    }

    pub(super) fn worker_step(
        &mut self,
        wake: Option<&std::os::unix::net::UnixStream>,
    ) -> Result<Vec<Event>, Loss> {
        // In steady playback only the next heartbeat has a deadline. Keep
        // short timer checks during setup, seeks and queue transitions.
        let wait = if wake.is_some()
            && self.media_session.is_some()
            && self.status_pending.is_none()
            && self.launching.is_none()
            && !self.load_in_flight
            && self.pending_seek.is_none()
            && self.queue_edit.is_none()
            && self.idle_since.is_none()
        {
            self.timing
                .ping_every
                .saturating_sub(self.last_ping.elapsed())
        } else {
            super::LISTEN
        };
        self.step_with_wake(wait, wake)
    }

    fn step_with_wake(
        &mut self,
        wait: Duration,
        wake: Option<&std::os::unix::net::UnixStream>,
    ) -> Result<Vec<Event>, Loss> {
        let mut events = Vec::new();
        if let Some(message) = self.conn.receive_with_wake(wait, wake)? {
            self.heard = true;
            self.handle(message, &mut events)?;
        }
        self.timers(Instant::now(), &mut events)?;
        Ok(events)
    }

    fn timers(&mut self, now: Instant, events: &mut Vec<Event>) -> Result<(), Loss> {
        if std::mem::take(&mut self.controls.rate_denied) {
            events.push(Event::ControlRefused("Speed unavailable on TV"));
        }
        self.expire_pending_seek(now)?;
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
            // A LOAD reply may be lost even while heartbeats keep arriving.
            if self.media_session.is_some() || self.load_in_flight {
                let request = self.next_request();
                self.send_app(msg::NS_MEDIA, msg::get_status(request))?;
            }
        }
        if self
            .status_pending
            .is_some_and(|since| now.saturating_duration_since(since) >= STATUS_WAIT)
        {
            self.status_pending = None;
            self.launch()?;
        }
        if self.launching.is_some_and(|launch| {
            now.saturating_duration_since(launch.since) >= self.timing.launch_timeout
        }) {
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
            self.media_failed(events, "The receiver didn't load the media".into());
        }
        if self.queue_edit.as_ref().is_some_and(|edit| {
            now.saturating_duration_since(edit.sent) >= self.timing.load_timeout
        }) {
            // A queue command timed out. Reconcile the latest requested next item.
            self.reconcile_edit()?;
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
            msg::NS_RECEIVER => self.receiver_message(&header, &text, events),
            msg::NS_MEDIA
                if self
                    .app
                    .as_ref()
                    .is_some_and(|app| app.transport == message.source) =>
            {
                self.media_message(&header, &text, events)
            }
            _ => Ok(()),
        }
    }

    fn receiver_message(
        &mut self,
        header: &msg::Header,
        text: &str,
        events: &mut Vec<Event>,
    ) -> Result<(), Loss> {
        match header.kind.as_str() {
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
                let first = self.status_pending.take().is_some();
                match (&self.app, ours) {
                    // Our launch answered, or the Default Media Receiver was already running
                    // (a launch of ours raced with it, or someone started it): join it.
                    (None, Some(found)) => {
                        self.app = Some(App {
                            transport: found.transport_id.clone(),
                            session: found.session_id.clone(),
                        });
                        self.launching = None;
                        let to = found.transport_id.clone();
                        self.send(msg::NS_CONNECTION, &to, msg::connect())?;
                        if let Some(load) = self.load_waiting.take() {
                            self.send_load(&load)?;
                        } else {
                            let request = self.next_request();
                            self.send_app(msg::NS_MEDIA, msg::get_status(request))?;
                        }
                        Ok(())
                    }
                    (Some(app), Some(found)) if app.session == found.session_id => Ok(()),
                    (Some(_), _) => Err(Loss::AppClosed),
                    // Nothing to join: a load that waited for this status launches now.
                    (None, None) if first => self.launch(),
                    (None, _) => Ok(()),
                }
            }
            "LAUNCH_ERROR" | "INVALID_REQUEST"
                if self
                    .launching
                    .is_some_and(|launch| launch.request == header.request_id) =>
            {
                Err(Loss::Refused(
                    "The receiver refused to start its player".into(),
                ))
            }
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
                let statuses = msg::media_statuses(text);
                if statuses.is_empty() {
                    if self.media_session.is_some()
                        && !self.load_in_flight
                        && self.pending_seek.is_none()
                        && (header.request_id == 0 || header.request_id >= self.load_request)
                        && serde_json::from_str::<serde_json::Value>(text)
                            .ok()
                            .and_then(|v| v.get("status")?.as_array().map(Vec::is_empty))
                            == Some(true)
                    {
                        self.empty_count += 1;
                        if self.empty_count >= 2 {
                            self.stopped(events);
                        }
                    }
                    return Ok(());
                }
                self.empty_count = 0;
                if let Some(active) = self.media_session {
                    if statuses.iter().any(|s| s.media_session_id == active) {
                        for status in statuses
                            .into_iter()
                            .filter(|s| s.media_session_id == active)
                        {
                            self.media_status(status, header.request_id, events)?;
                        }
                        return Ok(());
                    }
                }
                if self.load_in_flight && statuses.len() > 1 {
                    if let Some(status) = statuses.into_iter().find(|s| {
                        self.answers_load(s, 0) && !self.retired.contains(&s.media_session_id)
                    }) {
                        self.media_status(status, header.request_id, events)?;
                    }
                    return Ok(());
                }
                for status in statuses {
                    self.media_status(status, header.request_id, events)?;
                }
                Ok(())
            }
            "INVALID_REQUEST" | "INVALID_PLAYER_STATE" | "LOAD_FAILED" | "ERROR"
                if self
                    .pending_seek
                    .is_some_and(|seek| seek.request == header.request_id) =>
            {
                self.retry_pending_seek()
            }
            "INVALID_REQUEST" | "INVALID_PLAYER_STATE" | "ERROR" | "LOAD_FAILED"
                if self
                    .queue_edit
                    .as_ref()
                    .is_some_and(|e| e.request == header.request_id) =>
            {
                self.reconcile_edit()
            }
            "INVALID_REQUEST" | "INVALID_PLAYER_STATE" | "ERROR"
                if header.request_id == self.transport_request
                    && self.pending_transport.is_some() =>
            {
                self.finish_transport(false, events);
                Ok(())
            }
            "INVALID_REQUEST" | "INVALID_PLAYER_STATE" | "ERROR"
                if self.controls.reject(header.request_id, events) =>
            {
                Ok(())
            }
            "ITEM_IDS" => self.item_ids_reply(header.request_id, text),
            "LOAD_FAILED" | "LOAD_CANCELLED" | "INVALID_REQUEST" | "ERROR"
                if header.request_id == self.load_request && self.load_in_flight =>
            {
                self.load_in_flight = false;
                let mut why = header.kind.clone();
                if let Some(reason) = header.reason.as_deref().filter(|s| {
                    s.len() <= 64
                        && s.bytes()
                            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
                }) {
                    why = format!("{why}: {reason}");
                }
                if let Some(code) = header.detailed_error_code {
                    why = format!("{why} (code {code})");
                }
                self.media_failed(events, why);
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn finish_transport(&mut self, accepted: bool, events: &mut Vec<Event>) {
        if let Some((playing, Some(revision), _)) = self.pending_transport.take() {
            events.push(Event::Transport {
                revision,
                playing,
                accepted,
            });
        }
    }

    fn media_status(
        &mut self,
        status: MediaStatus,
        request_id: u64,
        events: &mut Vec<Event>,
    ) -> Result<(), Loss> {
        // An unsolicited status can precede our LOAD or trail a queue advance.
        // Apply these checks before IDLE can end playback or signal a takeover.
        if self.queue.is_empty()
            || (request_id != 0 && request_id < self.load_request.max(self.transport_request))
        {
            return Ok(());
        }
        if let Some(active) = self.media_session {
            if active != status.media_session_id {
                if self.retired.contains(&status.media_session_id) || status.player_state == "IDLE"
                {
                    return Ok(());
                }
                return Err(Loss::TakenOver);
            }
            if status
                .current_item_id
                .and_then(|id| self.item_entries.get(&id))
                .is_some_and(|entry| !self.queue.iter().any(|item| item.entry == *entry))
            {
                return Ok(());
            }
        } else if !self.load_in_flight {
            return Ok(());
        }
        if self
            .pending_seek
            .is_some_and(|seek| request_id != 0 && request_id < seek.request)
        {
            return Ok(());
        }
        if status
            .extended_status
            .as_ref()
            .is_some_and(|s| s.player_state == "LOADING")
        {
            return Ok(());
        }
        let state = match status.player_state.as_str() {
            "PLAYING" => PlayerState::Playing,
            "PAUSED" => PlayerState::Paused,
            "BUFFERING" => PlayerState::Buffering,
            "IDLE" => PlayerState::Idle,
            _ => return Ok(()),
        };
        if state != PlayerState::Idle
            && self.media_session == Some(status.media_session_id)
            && status
                .current_item_id
                .is_none_or(|id| Some(id) == self.current_item)
            && status.media.as_ref().is_none_or(|m| {
                m.content_id.is_empty()
                    || self
                        .queue
                        .front()
                        .is_some_and(|i| i.media.url == msg::base_url(&m.content_id))
            })
        {
            self.confirm_edit(request_id)?;
        }
        // A queue advance can omit media. Ask for its identity before attributing progress.
        if self.current_item.is_some()
            && status.current_item_id.is_some_and(|id| {
                Some(id) != self.current_item && !self.item_entries.contains_key(&id)
            })
            && status
                .media
                .as_ref()
                .is_none_or(|m| m.content_id.is_empty())
        {
            if request_id == 0 {
                let request = self.next_request();
                self.send_app(msg::NS_MEDIA, msg::get_status(request))?;
            }
            return Ok(());
        }
        let reason = status.idle_reason.as_deref().unwrap_or("");
        if self.media_session.is_some()
            && status.media.as_ref().is_some_and(|m| {
                !m.content_id.is_empty()
                    && !self
                        .queue
                        .iter()
                        .any(|i| i.media.url == msg::base_url(&m.content_id))
            })
        {
            return Err(Loss::TakenOver);
        }
        if state == PlayerState::Idle {
            if reason.is_empty() {
                return Ok(());
            }
            if self.pending_seek.is_some() && reason == "ERROR" {
                return self.retry_pending_seek();
            }
            self.pending_seek = None;
            return self.idle(&status, request_id, reason, events);
        }
        // While a LOAD is out, a status of the media before it is not its answer: it changes
        // nothing (it must not move the queue on or end the wait).
        if self.load_in_flight && !self.answers_load(&status, request_id) {
            return Ok(());
        }
        self.load_in_flight = false;
        self.load_sent = None;
        self.idle_since = None;
        self.ended = false;
        self.retired.retain(|id| *id != status.media_session_id);
        self.media_session = Some(status.media_session_id);
        let previous = self.queue.front().map(|i| i.entry);
        let Some(entry) = self.entry_of(&status, events) else {
            return Ok(());
        };
        let changed = previous != Some(entry);
        if changed {
            self.controls = Default::default();
            self.commands = None;
            self.pending_seek = None;
            self.want_seek = None;
            self.restore_rate = self.desired_rate;
        }
        self.controls.observe(&status, request_id, events);
        if let Some(mask) = status.supported_media_commands {
            self.commands = Some(mask);
        }
        if self.awaiting_pending_seek(&status, state) {
            return Ok(());
        }
        if state != PlayerState::Buffering {
            self.seek_reload = None;
        }
        let base_ms = self
            .offset
            .filter(|(offset_entry, _)| *offset_entry == entry)
            .map_or(0, |(_, base)| base);
        let rate_milli = status
            .playback_rate
            .filter(|v| v.is_finite() && *v >= 0.0)
            .map(|r| (r.min(16.0) * 1000.0) as u32)
            .unwrap_or_else(|| {
                self.seen
                    .filter(|_| !changed)
                    .map_or(1000, |s| s.rate_milli)
            });
        if let Some((playing, _, sent)) = self.pending_transport {
            if request_id == self.transport_request
                && state != PlayerState::Buffering
                && playing == (state == PlayerState::Playing)
            {
                self.finish_transport(true, events);
            } else if sent.elapsed() >= Duration::from_secs(15) {
                self.pending_transport = None;
            }
        }
        if state != PlayerState::Buffering
            && self.want_playing.is_none()
            && self.pending_transport.is_none()
        {
            self.autoplay = state == PlayerState::Playing;
        }
        let position_ms = match status.current_time {
            Some(seconds) => base_ms.saturating_add((seconds.max(0.0) * 1000.0) as u64),
            None if !changed => self.position_ms(),
            None => 0,
        };
        let live = self.queue.front().is_some_and(is_live);
        let position_ms = if live { 0 } else { position_ms };
        self.seen = Some(Seen {
            rate_milli,
            state,
            position_ms,
            at: Instant::now(),
        });
        events.push(Event::Status(Status {
            reported_ms: status
                .current_time
                .map(|s| base_ms.saturating_add((s.max(0.0) * 1000.0) as u64)),
            rate_milli,
            entry,
            state,
            position_ms,
        }));
        if state != PlayerState::Buffering {
            if let Some(rate) = self.restore_rate.take() {
                self.set_rate(rate)?;
            }
        }
        self.flush_wants()?;
        match self.pending_next.take() {
            Some(next) => self.set_next(Some(next)),
            None => Ok(()),
        }
    }

    /// Whether a status is the answer to the LOAD in flight: it carries the LOAD's `requestId`,
    /// or it names the song the LOAD asked for. A status that names another one, or none, is
    /// the media before the LOAD.
    fn answers_load(&self, status: &MediaStatus, request_id: u64) -> bool {
        if request_id != 0 && request_id == self.load_request {
            return status.media.as_ref().is_none_or(|m| {
                m.content_id.is_empty()
                    || self
                        .queue
                        .front()
                        .is_some_and(|i| i.media.url == msg::base_url(&m.content_id))
            });
        }
        // A reload or offset seek can use the same content ID twice.
        if self.retired.contains(&status.media_session_id) {
            return false;
        }
        let named = status
            .media
            .as_ref()
            .map(|media| msg::base_url(&media.content_id))
            .filter(|content| !content.is_empty());
        named.is_some_and(|content| {
            self.queue
                .front()
                .is_some_and(|item| item.media.url == content)
        })
    }

    /// Which queue entry a status is about, moving the queue on when the receiver did.
    fn entry_of(&mut self, status: &MediaStatus, events: &mut Vec<Event>) -> Option<u64> {
        let content = status.media.as_ref().map(|m| msg::base_url(&m.content_id));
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
        if repeated
            && changed
            && self.queue.len() > 1
            && self.queue[0].media.url == self.queue[1].media.url
        {
            index = 1;
        }
        let entry = self.queue.get(index).map_or(front, |i| i.entry);
        if let Some(id) = item {
            self.item_entries.insert(id, entry);
            self.current_item = Some(id);
        }
        if index > 0 {
            self.pending_seek = None;
            self.want_seek = None;
            self.seek_reload = None;
            self.queue.drain(..index);
            events.push(Event::Advanced { entry });
        }
        Some(entry)
    }

    fn idle(
        &mut self,
        status: &MediaStatus,
        request_id: u64,
        reason: &str,
        events: &mut Vec<Event>,
    ) -> Result<(), Loss> {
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
                if self.load_in_flight {
                    // An error of the old media says nothing of the song being loaded.
                    if !self.answers_load(status, request_id) {
                        return Ok(());
                    }
                    self.load_in_flight = false;
                    self.load_sent = None;
                }
                self.media_failed(events, "The receiver couldn't play this".into());
                Ok(())
            }
            "CANCELLED" if !self.load_in_flight => {
                self.stopped(events);
                Ok(())
            }
            "INTERRUPTED" if !self.load_in_flight => Err(Loss::TakenOver),
            _ => Ok(()),
        }
    }

    fn stopped(&mut self, events: &mut Vec<Event>) {
        if let Some(item) = self.queue.front().filter(|_| !self.ended) {
            events.push(Event::Stopped { entry: item.entry });
        }
        self.clear_media();
    }

    fn end(&mut self, events: &mut Vec<Event>) {
        if let (false, Some(item)) = (self.ended, self.queue.front()) {
            events.push(Event::Ended { entry: item.entry });
            self.ended = true;
        }
    }

    /// Commands that came before the media session existed.
    fn flush_wants(&mut self) -> Result<(), Loss> {
        if let Some((playing, revision)) = self.want_playing.take() {
            self.transport(playing, revision)?;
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
