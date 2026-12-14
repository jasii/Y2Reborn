use super::*;
use reborn_platform::subwave::api::RequestTrack;

fn sent() -> RequestView {
    RequestView {
        text: "something calm".into(),
        ..RequestView::default()
    }
}

fn status(status: &str) -> RequestStatus {
    RequestStatus {
        status: status.into(),
        ..RequestStatus::default()
    }
}

#[test]
fn a_receipt_starts_the_asking() {
    let ack = RequestAck {
        message: None,
        success: true,
        request_id: Some("r-1".into()),
        status: "pending".into(),
    };
    let next = after_submit(sent(), Ok(ack));
    assert_eq!(next.view.phase, RequestPhase::Waiting);
    assert_eq!(next.view.text, "something calm");
    assert_eq!(next.follow.as_deref(), Some("r-1"));
}

#[test]
fn a_success_without_an_id_needs_no_polling() {
    let next = after_submit(
        sent(),
        Ok(RequestAck {
            success: true,
            ..Default::default()
        }),
    );
    assert_eq!(next.view.phase, RequestPhase::Accepted);
    assert_eq!(next.follow, None);
}

#[test]
fn a_reply_without_success_or_an_id_is_refused() {
    let next = after_submit(sent(), Ok(RequestAck::default()));
    assert_eq!(next.view.phase, RequestPhase::Refused);
    assert_eq!(next.follow, None);
}

#[test]
fn a_refusal_shows_the_stations_words() {
    let closed = Error::Closed {
        message: "Requests are closed during Harbour Session.".into(),
    };
    let next = after_submit(sent(), Err(closed));
    assert_eq!(next.view.phase, RequestPhase::Refused);
    assert_eq!(
        next.view.message,
        "Requests are closed during Harbour Session."
    );
    let bad = Error::Rejected {
        message: "Keep it under 280 characters.".into(),
    };
    assert_eq!(
        after_submit(sent(), Err(bad)).view.message,
        "Keep it under 280 characters."
    );
    let slow = Error::RetryAfter {
        secs: 30,
        message: Some("Easy there: one request every 30 seconds.".into()),
    };
    assert_eq!(
        after_submit(sent(), Err(slow)).view.message,
        "Easy there: one request every 30 seconds."
    );
    let slow = Error::RetryAfter {
        secs: 30,
        message: None,
    };
    assert_eq!(
        after_submit(sent(), Err(slow)).view.message,
        "Try again in 30s."
    );
    let net = Error::Network("curl: (28) timed out".into());
    assert_eq!(
        after_submit(sent(), Err(net)).view.message,
        "Couldn't reach the station"
    );
    assert_eq!(
        after_submit(sent(), Err(Error::Unauthorized)).view.message,
        "Wrong station password."
    );
}

#[test]
fn a_pending_request_is_asked_about_again() {
    let mut pending = status("pending");
    pending.ack = Some("On it.".into());
    let next = after_poll(sent(), "r-1", Ok(pending));
    assert_eq!(next.view.phase, RequestPhase::Waiting);
    assert_eq!(next.view.ack, "On it.");
    assert_eq!(next.follow.as_deref(), Some("r-1"));
}

#[test]
fn a_taken_request_shows_the_song_and_its_place_in_the_queue() {
    let mut resolved = status("resolved");
    resolved.success = true;
    resolved.ack = Some("Coming right up.".into());
    resolved.queue_position = Some(2);
    resolved.outcome = Some("matched".into());
    resolved.track = Some(RequestTrack {
        title: Some("Springtime".into()),
        artist: Some("Hannes".into()),
    });
    let next = after_poll(sent(), "r-1", Ok(resolved));
    assert_eq!(next.view.phase, RequestPhase::Accepted);
    assert_eq!(next.view.song, "Springtime · Hannes");
    assert_eq!(next.view.position, Some(2));
    assert_eq!(next.view.ack, "Coming right up.");
    assert_eq!(next.follow, None, "settled: no more asking");
}

#[test]
fn a_failed_request_says_why_and_stops() {
    let mut failed = status("failed");
    failed.message = Some("Nothing like that in the library.".into());
    let next = after_poll(sent(), "r-1", Ok(failed));
    assert_eq!(next.view.phase, RequestPhase::Declined);
    assert_eq!(next.view.message, "Nothing like that in the library.");
    assert_eq!(next.follow, None);
}

#[test]
fn a_request_the_station_does_not_know_stops_the_asking() {
    let next = after_poll(sent(), "r-1", Ok(status("unknown")));
    assert_eq!(next.view.phase, RequestPhase::Unknown);
    assert_eq!(next.follow, None);
}

#[test]
fn a_poll_that_could_not_connect_or_must_wait_is_tried_again() {
    let before = RequestView {
        phase: RequestPhase::Waiting,
        ack: "On it.".into(),
        ..sent()
    };
    let next = after_poll(before.clone(), "r-1", Err(Error::Network("x".into())));
    assert_eq!(next.view, before);
    assert_eq!(next.follow.as_deref(), Some("r-1"));
    let later = Error::RetryAfter {
        secs: 500,
        message: None,
    };
    let next = after_poll(before, "r-1", Err(later));
    assert_eq!(next.wait, Some(Duration::from_secs(30)), "bounded wait");
    assert_eq!(next.follow.as_deref(), Some("r-1"));
}

#[test]
fn another_refusal_while_asking_ends_it() {
    let next = after_poll(sent(), "r-1", Err(Error::Unauthorized));
    assert_eq!(next.view.phase, RequestPhase::Refused);
    assert_eq!(next.follow, None);
}

#[test]
fn the_station_is_asked_every_three_seconds_for_two_minutes() {
    let start = Instant::now();
    let next = start + POLL_EVERY;
    assert_eq!(
        due(start, next, start + Duration::from_millis(2_999)),
        Due::Wait
    );
    assert_eq!(due(start, next, start + Duration::from_secs(3)), Due::Ask);
    assert_eq!(due(start, next, start + Duration::from_secs(119)), Due::Ask);
    let late = start + Duration::from_secs(119);
    assert_eq!(due(start, late + POLL_EVERY, late), Due::Wait);
    assert_eq!(
        due(start, next, start + Duration::from_secs(120)),
        Due::GiveUp
    );
}

fn without_worker() -> Requests {
    let (_, replies) = channel();
    Requests {
        requests: None,
        replies,
        sequence: 0,
        in_flight: None,
        following: None,
    }
}

fn station() -> Saved {
    Saved {
        url: "https://radio.example.com".into(),
        password: "pw".into(),
        name: "radio.example.com".into(),
        format: reborn_platform::subwave::Format::Mp3,
        net: Default::default(),
    }
}

#[test]
fn a_question_with_no_worker_is_not_left_in_flight() {
    let mut requests = without_worker();
    assert!(!requests.send(&station(), Call::Poll("r-1".into()), Instant::now()));
    assert_eq!(requests.in_flight, None);
}

#[test]
fn a_submit_in_flight_blocks_another_until_it_is_given_up() {
    let start = Instant::now();
    let mut requests = without_worker();
    let submit = Call::Submit {
        text: "calm".into(),
        name: String::new(),
    };
    requests.in_flight = Some((submit, start));
    assert!(requests.submitting(start + Duration::from_secs(29)));
    assert!(!requests.submitting(start + GIVE_UP));
    requests.in_flight = Some((Call::Poll("r-1".into()), start));
    assert!(!requests.submitting(start));
}
