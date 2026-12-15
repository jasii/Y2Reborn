//! Asking a SUB/WAVE station for a song, and following the request until the station is done.
//!
//! The text is typed on the keyboard of the SubWave screen and sent (`POST /request`) with the
//! requester name from the state file. The station answers with a receipt; the player then asks
//! where the request stands (`GET /request/<id>`) every 3 s for up to 2 min, on the worker, and
//! the status page shows what the station says: the DJ's own line, the song it matched, how
//! many songs play first, and how it ended. A request the station no longer knows (`404`) ends
//! the asking, as does any final status. The station's own words show for a refusal (requests
//! closed, too fast, bad text).
//!
//! As elsewhere, every question carries a sequence number and an answer to an older one is
//! dropped, and no call is made on the main loop.
use crate::*;
use reborn_platform::subwave::api::{Client, Error, RequestAck, RequestStatus};
use reborn_platform::subwave::Saved;
use reborn_ui::{RequestPhase, RequestView};
use std::sync::mpsc::{channel, Receiver, Sender};

/// How often the station is asked where a request stands.
const POLL_EVERY: Duration = Duration::from_secs(3);
/// How long the player keeps asking.
const POLL_FOR: Duration = Duration::from_secs(120);
/// A question unanswered for this long is asked again (curl's own limit is shorter).
const GIVE_UP: Duration = Duration::from_secs(30);

/// What to ask the station.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Call {
    Submit { text: String, name: String },
    Poll(String),
}

struct Request {
    sequence: u64,
    station: Saved,
    call: Call,
}

#[derive(Debug)]
enum Answer {
    Receipt(RequestAck),
    Status(RequestStatus),
}

/// The worker's answer to the request with the same `sequence`.
pub(crate) struct Reply {
    sequence: u64,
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
                Call::Submit { text, name } => client.request(text, name).map(Answer::Receipt),
                Call::Poll(id) => client.request_status(id).map(Answer::Status),
            };
            let reply = Reply {
                sequence: request.sequence,
                result,
            };
            if self.replies.send(reply).is_err() {
                return;
            }
        }
    }
}

// ------------------------------------------------------------------ what answers mean

/// What the screen does after an answer.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Next {
    pub(crate) view: RequestView,
    /// The id to ask about, when the request is not settled.
    pub(crate) follow: Option<String>,
    /// Ask again after this long (the station asked for a wait).
    pub(crate) wait: Option<Duration>,
}

fn refused(mut view: RequestView, message: String) -> Next {
    view.phase = RequestPhase::Refused;
    view.message = message;
    Next {
        view,
        follow: None,
        wait: None,
    }
}

/// The words for a refused or failed call.
fn say(error: &Error) -> String {
    match error {
        Error::Network(_) => "Couldn't reach the station".into(),
        Error::Off => "The station does not take requests.".into(),
        other => other.to_string(),
    }
}

/// The answer to the submit: the receipt starts the asking, a refusal says why.
pub(crate) fn after_submit(view: RequestView, result: Result<RequestAck, Error>) -> Next {
    match result {
        Ok(RequestAck {
            request_id: Some(id),
            success: true,
            ..
        }) => {
            let mut view = view;
            view.phase = RequestPhase::Waiting;
            Next {
                view,
                follow: Some(id),
                wait: None,
            }
        }
        Ok(ack) if ack.success => {
            let mut view = view;
            view.phase = RequestPhase::Accepted;
            view.message = ack.message.unwrap_or_default();
            Next {
                view,
                follow: None,
                wait: None,
            }
        }
        Ok(ack) => refused(
            view,
            ack.message
                .unwrap_or_else(|| "The station gave no receipt for the request.".into()),
        ),
        Err(error) => refused(view, say(&error)),
    }
}

fn song_line(status: &RequestStatus) -> String {
    let Some(track) = &status.track else {
        return String::new();
    };
    match (track.title.as_deref(), track.artist.as_deref()) {
        (Some(title), Some(artist)) => format!("{title} · {artist}"),
        (Some(title), None) => title.to_owned(),
        (None, Some(artist)) => artist.to_owned(),
        (None, None) => String::new(),
    }
}

/// The answer to a poll for request `id`.
pub(crate) fn after_poll(
    view: RequestView,
    id: &str,
    result: Result<RequestStatus, Error>,
) -> Next {
    let keep = |view: RequestView, wait: Option<Duration>| Next {
        view,
        follow: Some(id.to_owned()),
        wait,
    };
    let status = match result {
        Ok(status) => status,
        // A moment without a connection is not the end of the request.
        Err(Error::Network(_)) => return keep(view, None),
        Err(Error::RetryAfter { secs, .. }) => {
            return keep(view, Some(Duration::from_secs(secs.clamp(1, 30))));
        }
        Err(error) => return refused(view, say(&error)),
    };
    let mut view = view;
    if let Some(ack) = &status.ack {
        view.ack.clone_from(ack);
    }
    let song = song_line(&status);
    if !song.is_empty() {
        view.song = song;
    }
    view.position = status.queue_position.or(view.position);
    let said = status.message.clone().unwrap_or_default();
    match status.status.as_str() {
        "pending" => {
            view.phase = RequestPhase::Waiting;
            keep(view, None)
        }
        "resolved" => {
            view.phase = RequestPhase::Accepted;
            view.message = said;
            Next {
                view,
                follow: None,
                wait: None,
            }
        }
        "failed" => {
            view.phase = RequestPhase::Declined;
            view.message = said;
            Next {
                view,
                follow: None,
                wait: None,
            }
        }
        // `unknown`, or a status this player does not know: the station has settled it.
        _ => {
            view.phase = RequestPhase::Unknown;
            Next {
                view,
                follow: None,
                wait: None,
            }
        }
    }
}

// ----------------------------------------------------------------------- the control

/// A request being followed.
#[derive(Debug, Clone)]
struct Following {
    id: String,
    since: Instant,
    next_poll: Instant,
}

/// What the poll does at `now`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Due {
    Wait,
    Ask,
    GiveUp,
}

/// Is it time to ask, to wait, or to stop asking? `since`: when the receipt came.
pub(crate) fn due(since: Instant, next_poll: Instant, now: Instant) -> Due {
    if now.saturating_duration_since(since) >= POLL_FOR {
        Due::GiveUp
    } else if now >= next_poll {
        Due::Ask
    } else {
        Due::Wait
    }
}

/// The request's questions and answers.
pub(crate) struct Requests {
    requests: Option<Sender<Request>>,
    replies: Receiver<Reply>,
    sequence: u64,
    /// What is in flight, and since when.
    in_flight: Option<(Call, Instant)>,
    following: Option<Following>,
}

impl Requests {
    pub(crate) fn new() -> Requests {
        let (requests, queue) = channel::<Request>();
        let (replies_tx, replies) = channel();
        let worker = Worker {
            requests: queue,
            replies: replies_tx,
        };
        let requests = std::thread::Builder::new()
            .name("subwave-request".into())
            .spawn(move || worker.run())
            .ok()
            .map(|_| requests);
        Requests {
            requests,
            replies,
            sequence: 0,
            in_flight: None,
            following: None,
        }
    }

    /// Forget the request in progress: another station starts, or this one stops.
    pub(crate) fn reset(&mut self) {
        self.sequence += 1;
        self.in_flight = None;
        self.following = None;
    }

    /// Hand the question to the worker; `false` when there is no worker to take it.
    fn send(&mut self, station: &Saved, call: Call, now: Instant) -> bool {
        self.sequence += 1;
        self.in_flight = Some((call.clone(), now));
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

    /// Is a request being sent (not yet answered, and not given up on)?
    fn submitting(&self, now: Instant) -> bool {
        self.in_flight.as_ref().is_some_and(|(call, at)| {
            matches!(call, Call::Submit { .. }) && now.saturating_duration_since(*at) < GIVE_UP
        })
    }

    fn busy(&self, now: Instant) -> bool {
        self.in_flight
            .as_ref()
            .is_some_and(|(_, at)| now.saturating_duration_since(*at) < GIVE_UP)
    }
}

impl Runtime {
    /// Forget the request in progress and the page about it.
    pub(crate) fn subwave_request_reset(&mut self) {
        self.subwave.asks.reset();
    }

    /// The Request row's keyboard was sent: ask the station for the song.
    pub(crate) fn subwave_request(&mut self, text: String) -> Result<(), String> {
        let saved = self
            .subwave
            .following
            .clone()
            .ok_or("no SUB/WAVE station is playing")?;
        let name = self.subwave.requester().to_owned();
        let requests = &mut self.subwave.asks;
        let now = Instant::now();
        if requests.submitting(now) {
            return Err("Already sending a request".into());
        }
        // A request still being followed gives way to the new one.
        requests.following = None;
        if !requests.send(&saved, Call::Submit { text, name }, now) {
            return Err("Couldn't send the request".into());
        }
        self.dirty.mark_render();
        Ok(())
    }

    /// Save the name requests go under.
    pub(crate) fn subwave_name(&mut self, name: &str) -> Result<(), String> {
        let path = self.subwave.path().to_owned();
        let mut state = self.subwave.state().clone();
        state.set_requester(name);
        state
            .save(&path)
            .map_err(|e| format!("Couldn't save the name: {e}"))?;
        self.ui.flash(if state.requester.is_empty() {
            "Requests go without a name".to_owned()
        } else {
            format!("Requests go as {}", state.requester)
        });
        self.ui.subwave.name.clone_from(&state.requester);
        self.subwave.set_state(state);
        self.dirty.mark_render();
        Ok(())
    }

    /// Follow the request: take the station's answers, and ask again when it is time.
    pub(crate) fn subwave_request_tick(&mut self) {
        let Some(saved) = self.subwave.following.clone() else {
            return;
        };
        let now = Instant::now();
        while let Ok(reply) = self.subwave.asks.replies.try_recv() {
            let requests = &mut self.subwave.asks;
            if reply.sequence != requests.sequence {
                continue;
            }
            let asked = requests.in_flight.take().map(|(call, _)| call);
            let view = self.ui.subwave.sent.clone();
            let next = match (asked, reply.result) {
                (Some(Call::Submit { .. }), Ok(Answer::Receipt(ack))) => {
                    after_submit(view, Ok(ack))
                }
                (Some(Call::Submit { .. }), Err(error)) => after_submit(view, Err(error)),
                (Some(Call::Poll(id)), Ok(Answer::Status(status))) => {
                    after_poll(view, &id, Ok(status))
                }
                (Some(Call::Poll(id)), Err(error)) => after_poll(view, &id, Err(error)),
                _ => continue,
            };
            let requests = &mut self.subwave.asks;
            let wait = next.wait.unwrap_or(POLL_EVERY);
            requests.following = next.follow.map(|id| Following {
                since: requests
                    .following
                    .as_ref()
                    .filter(|f| f.id == id)
                    .map_or(now, |f| f.since),
                id,
                next_poll: now + wait,
            });
            self.ui.subwave.sent = next.view;
            self.dirty.mark_render();
        }
        let requests = &mut self.subwave.asks;
        let Some(following) = requests.following.clone() else {
            return;
        };
        match due(following.since, following.next_poll, now) {
            Due::Wait => {}
            Due::GiveUp => {
                // A poll still out is forgotten: its late reply must not undo the timeout.
                requests.sequence += 1;
                requests.in_flight = None;
                requests.following = None;
                self.ui.subwave.sent.phase = RequestPhase::TimedOut;
                self.dirty.mark_render();
            }
            Due::Ask => {
                if !requests.busy(now) {
                    let _ = requests.send(&saved, Call::Poll(following.id), now);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
