//! A Chromecast as a remote control: the CASTV2 protocol over TLS to port 8009.
//!
//! The receiver fetches and decodes the songs itself (the Default Media Receiver, app
//! `CC1AD845`); the player only tells it what to play and follows what it does. Reborn's
//! queue stays the master: the receiver is given the current song and the next one (its
//! queue preloads the next, so songs follow each other without a gap), and when the
//! receiver moves on, [`Event::Advanced`] tells the player to move on too.
//!
//! * [`proto`]: the length-prefixed protobuf `CastMessage`, written by hand.
//! * TLS with a signed Cast device challenge before any media control.
//! * [`messages`]: the JSON of the connection, heartbeat, receiver and media namespaces.
//! * [`session`]: the conversation as a state machine.
//! * [`Worker`]: a thread that owns one session and talks to the player by channels.
//!
//! `examples/cast_status.rs` connects and prints the receiver's status, nothing more.
use std::collections::VecDeque;
use std::net::SocketAddr;
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

mod auth;
pub mod connection;
pub mod messages;
pub mod proto;
pub mod session;

#[cfg(test)]
mod fake_receiver_tests;
#[cfg(test)]
mod session_tests;

pub use connection::Error;
pub use messages::Media;
pub use session::{Session, Timing};

/// How long the worker waits for the receiver between looks at its requests.
const LISTEN: Duration = Duration::from_millis(100);

/// A song with the identity the player knows it by (its queue entry).
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub entry: u64,
    pub media: Media,
}

/// What to play: the current song from `start_ms`, and the one after it.
#[derive(Debug, Clone, PartialEq)]
pub struct Load {
    pub current: Item,
    pub next: Option<Item>,
    pub start_ms: u64,
    /// False to have the song ready and paused.
    pub autoplay: bool,
}

/// How a seek reaches a song.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Seek {
    /// The receiver seeks itself (a source with byte ranges, such as a file of the player).
    #[default]
    Receiver,
    /// The source has no ranges but starts part of the way in when asked (a transcoded
    /// Navidrome stream): a seek loads the song again from there.
    Offset,
    /// The source cannot seek: a seek changes nothing and the position stays the receiver's.
    Unavailable,
}

/// What the player asks of the worker.
#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    Chapter {
        epoch: u64,
        entry: u64,
        title: String,
    },
    /// Connect to a receiver; answers carry `epoch`. A session already open is closed.
    Open {
        epoch: u64,
        address: SocketAddr,
        receiver_id: String,
    },
    Load {
        epoch: u64,
        load: Box<Load>,
    },
    /// The song after the current one changed.
    Next {
        epoch: u64,
        next: Option<Item>,
    },
    /// Change only URLs served by the player's old listener after a verified reconnect.
    Rebind {
        epoch: u64,
        entry: u64,
        old: SocketAddr,
        new: SocketAddr,
    },
    /// How a seek reaches the song of queue entry `entry` (the default is [`Seek::Receiver`]).
    SeekMode {
        entry: u64,
        mode: Seek,
    },
    Play,
    Pause,
    Transport {
        epoch: u64,
        revision: u64,
        playing: bool,
    },
    Seek(u64),
    /// Relative to the receiver clock or the most recent pending seek.
    SkipSeconds(i32),
    /// 0.0 to 1.0.
    Volume(f32),
    /// Playback speed (1.0 normal). Best effort: a receiver may ignore it.
    Rate(f32),
    Track {
        epoch: u64,
        audio: bool,
        id: Option<i64>,
    },
    /// Release only this owner after a terminal media event.
    Release {
        epoch: u64,
    },
    /// Leave the receiver; `stop_app` also ends its player, so its screen goes back to rest.
    Close {
        stop_app: bool,
    },
}

/// What the receiver's player is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayerState {
    Buffering,
    Playing,
    Paused,
    Idle,
}

/// The receiver's view of the current song.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Status {
    /// Raw receiver clock, absent when the UI position was estimated.
    pub reported_ms: Option<u64>,
    pub entry: u64,
    pub state: PlayerState,
    pub rate_milli: u32,
    pub position_ms: u64,
}

/// Why a receiver is not usable any more.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Loss {
    /// It stopped answering the heartbeat.
    Unreachable,
    /// The connection broke or was closed.
    Disconnected(String),
    /// Its player was closed (from a remote, another phone).
    AppClosed,
    /// Someone else started something on it.
    TakenOver,
    /// It could not be reached or would not start its player.
    Refused(String),
}

impl From<Error> for Loss {
    fn from(error: Error) -> Loss {
        if let Error::Protocol("Cast message too large") = error {
            return Loss::Refused(error.text());
        }
        Loss::Disconnected(error.text())
    }
}

/// What the receiver says.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Status(Status),
    Tracks(Vec<reborn_core::video_player::ReceiverTrack>),
    SpeedSupported(bool),
    ControlRefused(&'static str),
    /// Only a matching request can confirm or reject this transport change.
    Transport {
        revision: u64,
        playing: bool,
        accepted: bool,
    },
    /// A receiver stop is distinct from a completed item.
    Stopped {
        entry: u64,
    },
    /// The receiver went on to the queue entry `entry` by itself; its status follows.
    Advanced {
        entry: u64,
    },
    /// The receiver finished its last song.
    Ended {
        entry: u64,
    },
    /// Reloading after an audio seek failed. Keep the requested position for Play.
    SeekFailed {
        entry: u64,
        position_ms: u64,
    },
    /// The receiver cannot play this song.
    Failed {
        entry: u64,
        message: String,
    },
    /// The receiver's volume, 0.0 to 1.0.
    Volume(f32),
    VerifiedPeer(std::net::Ipv4Addr),
    Reconnecting,
    Lost(Loss),
}

/// An event with the session it belongs to.
#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    pub epoch: u64,
    pub event: Event,
}

/// Requests stay in the channel. A nonblocking socket only wakes the
/// worker if it is waiting for the TV. A full socket is already readable.
#[derive(Clone)]
pub struct Commands {
    tx: Sender<Request>,
    wake: Option<Arc<UnixStream>>,
}

impl Commands {
    pub fn send(&self, request: Request) -> std::io::Result<()> {
        use std::io::Write;
        self.tx
            .send(request)
            .map_err(|_| std::io::ErrorKind::BrokenPipe)?;
        if let Some(socket) = &self.wake {
            let _ = socket.as_ref().write_all(&[1]);
        }
        Ok(())
    }
}

pub struct Requests {
    rx: Receiver<Request>,
    wake: Option<UnixStream>,
}

pub fn request_channel() -> (Commands, Requests) {
    let (tx, rx) = std::sync::mpsc::channel();
    // Fall back to the original short listen interval under descriptor pressure.
    let pair = UnixStream::pair()
        .ok()
        .filter(|(a, b)| a.set_nonblocking(true).is_ok() && b.set_nonblocking(true).is_ok());
    let (write, read) = pair.unzip();
    (
        Commands {
            tx,
            wake: write.map(Arc::new),
        },
        Requests { rx, wake: read },
    )
}

/// Owns one session at a time on its own thread. Spawn with `move || worker.run()`.
pub struct Worker {
    pub requests: Requests,
    pub replies: Sender<Reply>,
    pub timing: Timing,
}

impl Worker {
    pub fn run(self) {
        let mut open: Option<(u64, Session)> = None;
        let mut deferred = VecDeque::new();
        loop {
            let request = if let Some(request) = deferred.pop_front() {
                Some(request)
            } else if open.is_some() {
                match self.requests.rx.try_recv() {
                    Ok(request) => Some(request),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => break,
                }
            } else {
                match self.requests.rx.recv() {
                    Ok(request) => Some(request),
                    Err(_) => break,
                }
            };
            if let Some(request) = request {
                if !self.handle(&mut open, request, &mut deferred) {
                    break;
                }
                continue;
            }
            let Some((epoch, session)) = &mut open else {
                continue;
            };
            let epoch = *epoch;
            match session.worker_step(self.requests.wake.as_ref()) {
                Ok(events) => {
                    if events
                        .into_iter()
                        .any(|event| self.say(epoch, event).is_err())
                    {
                        break;
                    }
                }
                Err(loss) => {
                    if !self.recover(&mut open, loss, &mut deferred) {
                        break;
                    }
                }
            }
        }
        if let Some((_, mut session)) = open {
            session.close(false);
        }
    }

    fn say(&self, epoch: u64, event: Event) -> Result<(), ()> {
        self.replies.send(Reply { epoch, event }).map_err(|_| ())
    }

    /// Act on one request; false when the player is gone.
    fn handle(
        &self,
        open: &mut Option<(u64, Session)>,
        request: Request,
        deferred: &mut VecDeque<Request>,
    ) -> bool {
        let result = match request {
            Request::Open {
                epoch,
                address,
                receiver_id,
            } => {
                if let Some((active, session)) = open.as_mut() {
                    if session.handoff(address, &receiver_id) {
                        *active = epoch;
                        return true;
                    }
                }
                if let Some((_, mut old)) = open.take() {
                    old.close(!receiver_id.is_empty() && old.receiver_id != receiver_id);
                }
                match Session::open(address, self.timing) {
                    Ok(mut session) => {
                        session.receiver_id = receiver_id;
                        *open = Some((epoch, session));
                        Ok(())
                    }
                    Err(loss) => return self.say(epoch, Event::Lost(loss)).is_ok(),
                }
            }
            Request::Release { epoch } => {
                if open.as_ref().is_some_and(|(active, _)| *active == epoch) {
                    if let Some((_, mut old)) = open.take() {
                        old.close(false);
                    }
                }
                Ok(())
            }
            Request::Close { stop_app } => {
                if let Some((_, mut old)) = open.take() {
                    old.close(stop_app);
                }
                Ok(())
            }
            other => match open {
                Some((epoch, session)) => Self::command(*epoch, session, other),
                None => Ok(()),
            },
        };
        match result {
            Ok(()) => true,
            Err(loss) => self.recover(open, loss, deferred),
        }
    }

    fn recover(
        &self,
        open: &mut Option<(u64, Session)>,
        mut loss: Loss,
        deferred: &mut VecDeque<Request>,
    ) -> bool {
        let Some((epoch, mut session)) = open.take() else {
            return true;
        };
        if session.can_rejoin() && matches!(loss, Loss::Disconnected(_) | Loss::Unreachable) {
            if self.say(epoch, Event::Reconnecting).is_err() {
                return false;
            }
            // One second with normal timing, scaled down with the heartbeat in tests.
            let unit = self.timing.ping_every / 5;
            let deadline = Instant::now() + unit * 20;
            for delay in [0, 1, 2, 4, 8] {
                let due = (Instant::now() + unit * delay).min(deadline);
                // Spend part of the existing backoff on mDNS only after a failed direct try.
                if delay == 1 || delay == 4 {
                    session.rediscover(due);
                }
                loop {
                    match self
                        .requests
                        .rx
                        .recv_timeout(due.saturating_duration_since(Instant::now()))
                    {
                        Ok(Request::Release { epoch: owner }) if owner == epoch => {
                            deferred.clear();
                            return true;
                        }
                        Ok(request @ (Request::Open { .. } | Request::Close { .. })) => {
                            deferred.clear();
                            deferred.push_back(request);
                            return true;
                        }
                        Ok(request) => {
                            deferred.push_back(request);
                            if Instant::now() >= due {
                                break;
                            }
                        }
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return false,
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => break,
                    }
                }
                if Instant::now() >= deadline {
                    break;
                }
                match session.rejoin(deadline) {
                    Ok(events) => {
                        *open = Some((epoch, session));
                        return events
                            .into_iter()
                            .all(|event| self.say(epoch, event).is_ok());
                    }
                    Err(Loss::Unreachable | Loss::Disconnected(_)) => {}
                    Err(reason) => {
                        loss = reason;
                        break;
                    }
                }
            }
        }
        deferred.clear();
        self.say(epoch, Event::Lost(loss)).is_ok()
    }

    fn command(epoch: u64, session: &mut Session, request: Request) -> Result<(), Loss> {
        match request {
            Request::Load { epoch: asked, load } if asked == epoch => session.load(*load),
            Request::Next { epoch: asked, next } if asked == epoch => session.set_next(next),
            Request::Chapter {
                epoch: asked,
                entry,
                title,
            } if asked == epoch => session.chapter(entry, title),
            Request::Chapter { .. } | Request::Load { .. } | Request::Next { .. } => Ok(()),
            Request::Rebind {
                epoch: asked,
                entry,
                old,
                new,
            } if asked == epoch => session.rebind(entry, old, new),
            Request::Rebind { .. } => Ok(()),
            Request::Transport {
                epoch: owner,
                revision,
                playing,
            } if owner == epoch => session.transport(playing, Some(revision)),
            Request::Transport { .. } => Ok(()),
            Request::Play => session.play(),
            Request::Pause => session.pause(),
            Request::Seek(ms) => session.seek(ms),
            Request::SkipSeconds(delta) => session.skip_seconds(delta),
            Request::SeekMode { entry, mode } => {
                session.set_seek_mode(entry, mode);
                Ok(())
            }
            Request::Volume(level) => session.set_volume(f64::from(level)),
            Request::Track {
                epoch: asked,
                audio,
                id,
            } if epoch == asked => session.select_track(audio, id),
            Request::Track { .. } => Ok(()),
            Request::Rate(rate) => session.set_rate(f64::from(rate)),
            Request::Open { .. } | Request::Release { .. } | Request::Close { .. } => Ok(()),
        }
    }
}
