//! The SubWave screen's Like row: what the station says about the song on air and a like sent
//! on the listener's behalf.
//!
//! The calls run on a worker thread. Every question carries a sequence number and an answer to
//! an older one is dropped. While the screen is open the status (`GET /like`) is asked when the
//! song changes, no faster than every 10 s, and once a minute otherwise for the count. A like
//! (`POST /like`) names the song the status named; if that song is over the station says so and
//! the screen asks again.
use crate::*;
use reborn_platform::subwave::api::{Client, Error, LikeAck, LikeStatus};
use reborn_platform::subwave::Saved;
use reborn_ui::{LikeView, RadioSegment};
use std::sync::mpsc::{channel, Receiver, Sender};

/// The status is not asked more often than this, however often the song changes.
const MIN_GAP: Duration = Duration::from_secs(10);
/// The count is refreshed this often while the song stays.
const REFRESH_EVERY: Duration = Duration::from_secs(60);
/// A question unanswered for this long is asked again (curl's own limit is shorter).
const GIVE_UP: Duration = Duration::from_secs(30);

/// What to ask the station.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Call {
    Status,
    Like(String),
}

/// One question for the worker.
struct Request {
    sequence: u64,
    station: Saved,
    call: Call,
}

/// What the station answered.
#[derive(Debug, PartialEq, Eq)]
enum Answer {
    Status(LikeStatus),
    Liked(LikeAck),
}

/// The worker's answer to the request with the same `sequence`.
pub(crate) struct Reply {
    sequence: u64,
    call: Call,
    result: Result<Answer, Error>,
}

/// Calls the station, one question at a time, on its own thread.
struct Worker {
    requests: Receiver<Request>,
    replies: Sender<Reply>,
}

impl Worker {
    fn run(self) {
        while let Ok(request) = self.requests.recv() {
            let client = Client::new(&request.station);
            let result = match &request.call {
                Call::Status => client.like_status().map(Answer::Status),
                Call::Like(song_id) => client.like(song_id).map(Answer::Liked),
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

/// What is on air, as far as the screen can tell whether the song changed.
type Air = (Option<(String, String)>, Option<RadioSegment>);

/// The Like row's questions and answers.
pub(crate) struct Likes {
    requests: Option<Sender<Request>>,
    replies: Receiver<Reply>,
    sequence: u64,
    asked: Option<Instant>,
    in_flight: Option<Call>,
    /// The song the last status named: what a like is for.
    song_id: Option<String>,
    /// What was on air when the status was last asked.
    seen: Option<Air>,
    /// Ask again at once (the station said the song is over).
    refresh: bool,
}

impl Likes {
    pub(crate) fn new() -> Likes {
        let (requests, queue) = channel::<Request>();
        let (replies_tx, replies) = channel();
        let worker = Worker {
            requests: queue,
            replies: replies_tx,
        };
        let requests = std::thread::Builder::new()
            .name("subwave-like".into())
            .spawn(move || worker.run())
            .ok()
            .map(|_| requests);
        Likes {
            requests,
            replies,
            sequence: 0,
            asked: None,
            in_flight: None,
            song_id: None,
            seen: None,
            refresh: false,
        }
    }

    /// Forget everything: another station starts, or this one stops.
    pub(crate) fn reset(&mut self) {
        self.sequence += 1;
        self.asked = None;
        self.in_flight = None;
        self.song_id = None;
        self.seen = None;
        self.refresh = false;
    }

    /// Is it time to ask for the status? `changed`: the song is not the one last asked about.
    fn status_due(&self, changed: bool, now: Instant) -> bool {
        let since = self.asked.map(|at| now.saturating_duration_since(at));
        match (&self.in_flight, since) {
            (Some(Call::Like(_)), Some(since)) => since >= GIVE_UP,
            (Some(Call::Like(_)), None) => false,
            (Some(Call::Status), Some(since)) => since >= GIVE_UP,
            (Some(Call::Status), None) => false,
            (None, None) => true,
            (None, Some(since)) => {
                self.refresh || since >= REFRESH_EVERY || (changed && since >= MIN_GAP)
            }
        }
    }

    /// Hand the question to the worker; `false` when there is no worker to take it.
    fn send(&mut self, station: &Saved, call: Call) -> bool {
        self.sequence += 1;
        self.asked = Some(Instant::now());
        self.in_flight = Some(call.clone());
        self.refresh = false;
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

    /// Is a like out and not yet given up on?
    fn liking(&self, now: Instant) -> bool {
        match (&self.in_flight, self.asked) {
            (Some(Call::Like(_)), Some(at)) => now.saturating_duration_since(at) < GIVE_UP,
            (Some(Call::Like(_)), None) => true,
            (Some(Call::Status) | None, _) => false,
        }
    }
}

/// What an answer changes on screen.
#[derive(Debug, Default, PartialEq, Eq)]
struct Outcome {
    like: Option<LikeView>,
    /// The song a like is for; the outer `Some` says it changed.
    song_id: Option<Option<String>>,
    flash: Option<String>,
    refresh: bool,
}

fn view(liked: bool, count: u64) -> LikeView {
    if liked {
        LikeView::Liked { count }
    } else {
        LikeView::Open { count }
    }
}

/// How the screen takes the station's answer to `call`.
fn outcome(call: &Call, result: Result<Answer, Error>) -> Outcome {
    let mut out = Outcome::default();
    let asked_like = matches!(call, Call::Like(_));
    match result {
        Ok(Answer::Status(status)) => {
            let song_id = status.song_id.filter(|_| status.enabled);
            out.like = Some(match &song_id {
                Some(_) => view(status.liked, status.count),
                None => LikeView::Hidden,
            });
            out.song_id = Some(song_id);
        }
        Ok(Answer::Liked(ack)) => {
            out.like = Some(view(ack.liked || ack.ok || ack.already_liked, ack.count));
            if ack.already_liked {
                out.flash = Some("Already liked".into());
            }
        }
        Err(Error::Off) => {
            out.like = Some(LikeView::Hidden);
            out.song_id = Some(None);
        }
        Err(Error::Gone { .. }) => {
            out.refresh = true;
            if asked_like {
                out.flash = Some("That song just ended".into());
            }
        }
        Err(Error::RetryAfter { secs, .. }) => {
            if asked_like {
                out.flash = Some(format!("Try again in {secs}s"));
            }
        }
        Err(error @ (Error::Unauthorized | Error::Closed { .. } | Error::Rejected { .. })) => {
            out.flash = Some(error.to_string());
        }
        Err(Error::Network(_)) => {
            if asked_like {
                out.flash = Some("Couldn't reach the station".into());
            }
        }
    }
    out
}

impl Runtime {
    /// Forget the Like row: another station starts, or this one stops.
    pub(crate) fn subwave_screen_reset(&mut self) {
        self.subwave.likes.reset();
        self.subwave_station_reset();
        self.subwave_request_reset();
        if self.ui.subwave != reborn_ui::SubWaveView::default() {
            self.ui.subwave = reborn_ui::SubWaveView::default();
            self.dirty.mark_render();
        }
    }

    /// Keep the Like row current while the SubWave screen is open.
    pub(crate) fn subwave_screen_tick(&mut self) {
        let Some(saved) = self
            .subwave
            .following
            .clone()
            .filter(|_| self.model.screen == Screen::SubWave)
        else {
            return;
        };
        self.collect_likes();
        let air: Air = (self.ui.radio.song.clone(), self.ui.radio.segment.clone());
        let changed = self.subwave.likes.seen.as_ref() != Some(&air);
        let online = self.ui.wifi.status != WifiStatus::Disconnected;
        let playing = self.model.playback == reborn_core::PlaybackState::Playing;
        if !(online && playing && self.subwave.likes.status_due(changed, Instant::now())) {
            return;
        }
        if changed && self.subwave.likes.seen.is_some() {
            // What the row says belongs to the song before.
            self.subwave.likes.song_id = None;
            if self.ui.subwave.like != LikeView::Hidden {
                self.ui.subwave.like = LikeView::Hidden;
                self.dirty.mark_render();
            }
        }
        self.subwave.likes.seen = Some(air);
        let _ = self.subwave.likes.send(&saved, Call::Status);
    }

    /// Take the worker's answers; one to an older question is dropped.
    fn collect_likes(&mut self) {
        while let Ok(reply) = self.subwave.likes.replies.try_recv() {
            let likes = &mut self.subwave.likes;
            if reply.sequence != likes.sequence {
                continue;
            }
            likes.in_flight = None;
            let out = outcome(&reply.call, reply.result);
            likes.refresh |= out.refresh;
            if let Some(song_id) = out.song_id {
                likes.song_id = song_id;
            }
            if let Some(like) = out.like {
                self.ui.subwave.like = like;
            }
            if let Some(message) = out.flash {
                self.ui.flash(message);
            }
            self.dirty.mark_render();
        }
    }

    /// The Like row was selected: like the song the screen shows.
    pub(crate) fn subwave_like(&mut self) -> Result<(), String> {
        let saved = self
            .subwave
            .following
            .clone()
            .ok_or("no SUB/WAVE station is playing")?;
        if matches!(self.ui.subwave.like, LikeView::Liked { .. }) {
            self.ui.flash("Already liked");
            return Ok(());
        }
        let likes = &mut self.subwave.likes;
        if likes.liking(Instant::now()) {
            return Ok(());
        }
        let song_id = likes.song_id.clone().ok_or("Nothing to like right now")?;
        if !likes.send(&saved, Call::Like(song_id)) {
            return Err("Couldn't send the like".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(enabled: bool, id: Option<&str>, liked: bool, count: u64) -> Answer {
        Answer::Status(LikeStatus {
            enabled,
            song_id: id.map(str::to_owned),
            liked,
            count,
        })
    }

    #[test]
    fn status_shows_the_count_and_whether_it_is_liked() {
        let out = outcome(&Call::Status, Ok(status(true, Some("s1"), false, 4)));
        assert_eq!(out.like, Some(LikeView::Open { count: 4 }));
        assert_eq!(out.song_id, Some(Some("s1".into())));
        let out = outcome(&Call::Status, Ok(status(true, Some("s1"), true, 5)));
        assert_eq!(out.like, Some(LikeView::Liked { count: 5 }));
    }

    #[test]
    fn disabled_or_unlikeable_hides_the_row() {
        let out = outcome(&Call::Status, Ok(status(false, Some("s1"), false, 0)));
        assert_eq!(out.like, Some(LikeView::Hidden));
        assert_eq!(out.song_id, Some(None));
        let out = outcome(&Call::Status, Ok(status(true, None, false, 0)));
        assert_eq!(out.like, Some(LikeView::Hidden));
        let out = outcome(&Call::Status, Err(Error::Off));
        assert_eq!(out.like, Some(LikeView::Hidden));
    }

    #[test]
    fn a_like_marks_the_row_liked_with_the_new_count() {
        let ack = LikeAck {
            ok: true,
            song_id: Some("s1".into()),
            liked: true,
            already_liked: false,
            count: 7,
        };
        let out = outcome(&Call::Like("s1".into()), Ok(Answer::Liked(ack)));
        assert_eq!(out.like, Some(LikeView::Liked { count: 7 }));
        assert_eq!(out.flash, None);
    }

    #[test]
    fn an_already_liked_reply_needs_no_other_flags() {
        let ack = LikeAck {
            already_liked: true,
            count: 2,
            ..Default::default()
        };
        let out = outcome(&Call::Like("s1".into()), Ok(Answer::Liked(ack)));
        assert_eq!(out.like, Some(LikeView::Liked { count: 2 }));
    }

    #[test]
    fn a_song_that_ended_refreshes_the_screen() {
        let call = Call::Like("s1".into());
        let out = outcome(&call, Err(Error::Gone { song_id: None }));
        assert!(out.refresh);
        assert_eq!(out.like, None);
        assert!(out.flash.is_some());
        // The status call itself says nothing.
        let out = outcome(&Call::Status, Err(Error::Gone { song_id: None }));
        assert!(out.refresh && out.flash.is_none());
    }

    #[test]
    fn a_cooldown_shows_the_wait_and_a_refusal_the_stations_words() {
        let call = Call::Like("s1".into());
        let wait = Error::RetryAfter {
            secs: 2,
            message: None,
        };
        assert_eq!(
            outcome(&call, Err(wait.clone())).flash.as_deref(),
            Some("Try again in 2s")
        );
        // A status poll that hits the limit stays quiet.
        assert_eq!(outcome(&Call::Status, Err(wait)).flash, None);
        let closed = Error::Closed {
            message: "Likes are closed".into(),
        };
        assert_eq!(
            outcome(&call, Err(closed)).flash.as_deref(),
            Some("Likes are closed")
        );
        let net = Error::Network("timeout".into());
        assert_eq!(
            outcome(&call, Err(net.clone())).flash.as_deref(),
            Some("Couldn't reach the station")
        );
        assert_eq!(outcome(&Call::Status, Err(net)), Outcome::default());
    }

    fn idle() -> Likes {
        let (_, replies) = channel();
        Likes {
            requests: None,
            replies,
            sequence: 0,
            asked: None,
            in_flight: None,
            song_id: None,
            seen: None,
            refresh: false,
        }
    }

    #[test]
    fn the_status_is_asked_on_a_song_change_but_not_faster_than_every_10_seconds() {
        let start = Instant::now();
        let mut likes = idle();
        assert!(likes.status_due(false, start), "first ask at once");
        likes.asked = Some(start);
        assert!(!likes.status_due(true, start + Duration::from_secs(9)));
        assert!(likes.status_due(true, start + Duration::from_secs(10)));
        assert!(!likes.status_due(false, start + Duration::from_secs(59)));
        assert!(likes.status_due(false, start + Duration::from_secs(60)));
        likes.refresh = true;
        assert!(likes.status_due(false, start + Duration::from_secs(1)));
    }

    #[test]
    fn nothing_is_asked_while_a_question_is_out() {
        let start = Instant::now();
        let mut likes = idle();
        likes.asked = Some(start);
        likes.in_flight = Some(Call::Status);
        assert!(!likes.status_due(true, start + Duration::from_secs(20)));
        assert!(likes.status_due(true, start + Duration::from_secs(30)));
        likes.in_flight = Some(Call::Like("s1".into()));
        assert!(!likes.status_due(true, start + Duration::from_secs(29)));
        assert!(likes.liking(start + Duration::from_secs(29)));
        // A like whose reply is lost does not block the row for ever.
        assert!(likes.status_due(true, start + Duration::from_secs(30)));
        assert!(!likes.liking(start + Duration::from_secs(30)));
    }

    #[test]
    fn a_question_with_no_worker_is_not_left_in_flight() {
        let mut likes = idle();
        let station = Saved {
            url: "https://radio.example.com".into(),
            password: "pw".into(),
            name: "radio.example.com".into(),
            format: reborn_platform::subwave::Format::Mp3,
            net: Default::default(),
        };
        assert!(!likes.send(&station, Call::Status));
        assert_eq!(likes.in_flight, None);
    }
}
