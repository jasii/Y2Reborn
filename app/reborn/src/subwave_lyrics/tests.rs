use super::*;
use reborn_platform::subwave::api::LyricLine;

fn clock(started_ms: Option<u64>, seen: Instant) -> SongClock {
    SongClock::observe(None, 1, ("Song", "Artist", Some("s1")), started_ms, seen)
}

#[test]
fn the_position_is_the_time_since_the_song_went_on_air() {
    let now = Instant::now();
    let song = clock(Some(1_000_000), now);
    assert_eq!(song.position_ms(0, now, 1_012_500), 12_500);
}

#[test]
fn the_stations_offset_is_added_and_never_goes_below_the_start() {
    let now = Instant::now();
    let song = clock(Some(1_000_000), now);
    assert_eq!(song.position_ms(2_900, now, 1_010_000), 12_900);
    assert_eq!(song.position_ms(-4_000, now, 1_010_000), 6_000);
    assert_eq!(song.position_ms(-30_000, now, 1_010_000), 0);
}

#[test]
fn a_start_a_little_ahead_of_the_players_clock_is_the_start() {
    let now = Instant::now();
    let song = clock(Some(1_001_500), now);
    assert_eq!(song.position_ms(0, now, 1_000_000), 0);
}

#[test]
fn without_a_usable_start_the_time_since_the_song_was_seen_counts() {
    let seen = Instant::now();
    let later = seen + Duration::from_secs(7);
    // The feed has no start.
    assert_eq!(clock(None, seen).position_ms(0, later, 5), 7_000);
    // The start is far in the future: the clocks disagree.
    assert_eq!(clock(Some(9_000_000), seen).position_ms(0, later, 5), 7_000);
    // The start is hours back: not this song.
    let hours = 4 * 3600 * 1000;
    assert_eq!(
        clock(Some(1_000), seen).position_ms(0, later, 1_000 + hours),
        7_000
    );
}

#[test]
fn the_same_song_keeps_its_clock_and_another_gets_a_new_one() {
    let now = Instant::now();
    let song = clock(None, now);
    let again = SongClock::observe(
        Some(song.clone()),
        2,
        ("Song", "Artist", Some("s1")),
        Some(42),
        now + Duration::from_secs(15),
    );
    assert_eq!(again.serial, 1, "same song");
    assert_eq!(again.started_ms, Some(42), "the start arrived later");
    assert_eq!(again.seen, song.seen);
    let next = SongClock::observe(
        Some(again),
        2,
        ("Other", "Artist", Some("s2")),
        None,
        now + Duration::from_secs(200),
    );
    assert_eq!(next.serial, 2);
    assert_eq!(next.id.as_deref(), Some("s2"));
}

fn lines(synced: bool, lines: &[(Option<i64>, &str)]) -> api::Lyrics {
    api::Lyrics {
        synced,
        lines: lines
            .iter()
            .map(|(start_ms, text)| LyricLine {
                start_ms: *start_ms,
                text: (*text).to_owned(),
            })
            .collect(),
        ..api::Lyrics::default()
    }
}

#[test]
fn synced_lines_are_timed_and_the_line_at_the_position_is_the_active_one() {
    let document = document(&lines(
        true,
        &[
            (Some(12_500), "First"),
            (Some(15_300), "Second"),
            (Some(20_000), "Third"),
        ],
    ))
    .expect("lyrics");
    assert!(document.synced);
    assert_eq!(document.active(0), None);
    assert_eq!(document.active(12_500), Some(0));
    assert_eq!(document.active(17_000), Some(1));
    assert_eq!(document.active(99_000), Some(2));
}

#[test]
fn lines_out_of_order_or_without_a_time_are_put_in_order() {
    let document = document(&lines(
        true,
        &[
            (Some(9_000), "B"),
            (None, "B2"),
            (Some(1_000), "A"),
            (Some(-5), "Z"),
        ],
    ))
    .expect("lyrics");
    let times: Vec<u64> = document.lines.iter().map(|l| l.at_ms).collect();
    assert_eq!(times, [0, 1_000, 9_000, 9_000]);
    assert_eq!(&*document.lines[2].text, "B");
}

#[test]
fn unsynced_lyrics_are_plain_lines_with_no_active_one() {
    let document =
        document(&lines(false, &[(None, "One"), (None, ""), (None, "Two")])).expect("lyrics");
    assert!(!document.synced);
    assert_eq!(document.lines.len(), 2);
    assert_eq!(document.active(60_000), None);
    // A station that says synced with no time on any line has plain lines too.
    let odd = document_of(true, &[(None, "One")]);
    assert!(!odd.synced);
}

fn document_of(synced: bool, spec: &[(Option<i64>, &str)]) -> Lyrics {
    document(&lines(synced, spec)).expect("lyrics")
}

#[test]
fn no_lines_is_no_lyrics_and_control_characters_are_dropped() {
    assert!(document(&lines(true, &[])).is_none());
    assert!(document(&lines(true, &[(Some(1), "  ")])).is_none());
    let shown = document_of(true, &[(Some(1), "Hel\u{7}lo\u{1b}[0m")]);
    assert!(!shown.lines[0].text.contains('\u{7}'));
    assert!(!shown.lines[0].text.contains('\u{1b}'));
}

fn answered(shown: State, pending: bool) -> Result<Answer, Error> {
    Ok(Answer::Lyrics {
        shown,
        offset_ms: -1_500,
        pending,
    })
}

#[test]
fn lyrics_are_shown_with_the_stations_offset() {
    let ready = State::Ready(Arc::new(Prepared::new(document_of(
        true,
        &[(Some(1), "A")],
    ))));
    let out = outcome(answered(ready, false));
    assert!(matches!(out.shown, Some(State::Ready(_))));
    assert_eq!(out.offset_ms, Some(-1_500));
    assert_eq!(out.retry, None);
}

#[test]
fn a_lookup_still_running_is_asked_again_unless_the_lyrics_are_timed_already() {
    let timed = State::Ready(Arc::new(Prepared::new(document_of(
        true,
        &[(Some(1), "A")],
    ))));
    assert_eq!(outcome(answered(timed, true)).retry, None);
    let plain = State::Ready(Arc::new(Prepared::new(document_of(false, &[(None, "A")]))));
    assert_eq!(outcome(answered(plain, true)).retry, Some(Retry::Pending));
    assert_eq!(
        outcome(answered(State::Missing, true)).retry,
        Some(Retry::Pending)
    );
    assert_eq!(outcome(answered(State::Missing, false)).retry, None);
}

#[test]
fn each_refusal_is_answered_in_its_own_way() {
    let off = outcome(Err(Error::Off));
    assert!(off.off && matches!(off.shown, Some(State::Missing)));
    let gone = outcome(Err(Error::Gone { song_id: None }));
    assert_eq!(
        (gone.retry, gone.shown.is_none()),
        (Some(Retry::Gone), true)
    );
    let wait = |secs| {
        outcome(Err(Error::RetryAfter {
            secs,
            message: None,
        }))
        .retry
    };
    assert_eq!(wait(7), Some(Retry::Later(Duration::from_secs(7))));
    assert_eq!(wait(0), Some(Retry::Later(Duration::from_secs(1))));
    assert_eq!(wait(9_999), Some(Retry::Later(Duration::from_secs(60))));
    let wrong = outcome(Err(Error::Unauthorized));
    assert!(matches!(wrong.shown, Some(State::Failed(ref why)) if why.contains("password")));
    assert_eq!(wrong.retry, None);
    let net = outcome(Err(Error::Network("curl: (7)".into())));
    assert!(
        matches!(net.shown, Some(State::Failed(ref why)) if why == "Couldn't reach the station")
    );
    assert_eq!(net.retry, Some(Retry::Network));
    let closed = outcome(Err(Error::Closed {
        message: "Lyrics are closed".into(),
    }));
    assert!(matches!(closed.shown, Some(State::Failed(ref why)) if why == "Lyrics are closed"));
}

#[test]
fn the_stations_switches_set_the_rows() {
    let state = StationState {
        lyrics: api::LyricsSwitch { enabled: true },
        ..StationState::default()
    };
    assert_eq!(
        outcome(Ok(Answer::Switches(state))).switches,
        Some((true, true))
    );
    let closed = StationState {
        requests: api::RequestsSwitch {
            open: Some(false),
            message: None,
        },
        ..StationState::default()
    };
    assert_eq!(
        outcome(Ok(Answer::Switches(closed))).switches,
        Some((false, false))
    );
}

#[test]
fn a_gone_song_keeps_the_song_the_station_names() {
    let named = outcome(Err(Error::Gone {
        song_id: Some("s2".into()),
    }));
    assert_eq!(named.retry, Some(Retry::Gone));
    assert_eq!(named.on_air.as_deref(), Some("s2"));
    assert_eq!(outcome(Err(Error::Gone { song_id: None })).on_air, None);
}

#[test]
fn a_question_with_no_worker_is_not_left_in_flight() {
    let (_, replies) = channel();
    let mut lyricist = Lyricist {
        requests: None,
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
    };
    let station = Saved {
        url: "https://radio.example.com".into(),
        password: "pw".into(),
        name: "radio.example.com".into(),
        format: reborn_platform::subwave::Format::Mp3,
        net: Default::default(),
    };
    assert!(!lyricist.send(&station, Call::Switches, Instant::now()));
    assert_eq!(lyricist.in_flight, None);
}
