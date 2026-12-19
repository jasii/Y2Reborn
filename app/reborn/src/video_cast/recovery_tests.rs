use super::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;

#[test]
fn a_failed_airplay_poll_recovers_position_without_replaying_the_video() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
    let port = listener.local_addr().expect("address").port();
    let (jobs, rx) = channel();
    let (tx, replies) = channel();
    let worker = std::thread::spawn(move || airplay_worker(rx, tx));
    jobs.send(AirPlayJob::Play {
        hints: Default::default(),
        epoch: 1,
        mode: AirPlayMode::AirPlay1,
        address: Ipv4Addr::LOCALHOST,
        port,
        pairing: None,
        url: "http://media/film.m3u8".into(),
        start_ms: 0,
        duration_ms: 600_000,
    })
    .expect("play");
    let server = std::thread::spawn(move || {
        for (request, status, body) in [
            ("POST /play ", 200, ""),
            ("GET /playback-info ", 503, ""),
            ("GET /playback-info ", 200,
             "<key>duration</key><real>600</real><key>position</key><real>18.5</real><key>rate</key><real>0</real>"),
            ("GET /playback-info ",200,"<plist><dict/></plist>"),
            ("GET /playback-info ",200,"<plist><dict></dict></plist>"),
        ] {
            let (mut socket, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(&socket);
            let mut line = String::new();
            reader.read_line(&mut line).expect("request");
            assert!(line.starts_with(request));
            let mut length = 0;
            loop {
                line.clear();
                assert!(reader.read_line(&mut line).expect("header") > 0);
                if line == "\r\n" { break; }
                if let Some(n) = line.strip_prefix("Content-Length: ") {
                    length = n.trim().parse().expect("length");
                }
            }
            reader.read_exact(&mut vec![0; length]).expect("body");
            write!(socket, "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\n\r\n{body}", body.len())
                .expect("reply");
        }
    });
    let poll = || {
        jobs.send(AirPlayJob::Poll(1)).expect("poll");
        replies
            .recv_timeout(Duration::from_secs(5))
            .expect("status")
    };
    assert!(matches!(poll(), AirPlayReply::PollMissed { epoch: 1 }));
    let AirPlayReply::Info { info, .. } = poll() else {
        panic!("missing status")
    };
    assert!(info.paused);
    assert_eq!(info.position_ms, 18_500);
    assert!(matches!(poll(), AirPlayReply::Preparing(1)));
    assert!(matches!(poll(), AirPlayReply::Stopped { epoch: 1 }));
    drop(jobs);
    worker.join().expect("worker");
    server.join().expect("receiver");
}

#[test]
fn airplay_one_handoff_keeps_identity_and_ignores_the_old_film() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let (jobs, rx) = channel();
    let (tx, replies) = channel();
    let worker = std::thread::spawn(move || airplay_worker(rx, tx));
    let server = std::thread::spawn(move || {
        let mut session = None;
        for (method, duration) in [
            ("POST /play ", 0),
            ("GET /playback-info ", 120),
            ("POST /play ", 0),
            ("GET /playback-info ", 120),
            ("GET /playback-info ", 0),
            ("GET /playback-info ", 360),
            ("POST /stop ", 0),
        ] {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut reader = BufReader::new(&socket);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert!(line.starts_with(method), "{line}");
            let mut length = 0;
            let mut id = None;
            loop {
                line.clear();
                assert!(reader.read_line(&mut line).unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
                if let Some(value) = line.strip_prefix("Content-Length: ") {
                    length = value.trim().parse().unwrap();
                }
                if let Some(value) = line.strip_prefix("X-Apple-Session-ID: ") {
                    id = Some(value.trim().to_owned());
                }
            }
            let id = id.unwrap();
            assert_eq!(session.get_or_insert_with(|| id.clone()), &id);
            reader.read_exact(&mut vec![0; length]).unwrap();
            let body = if duration > 0 {
                format!(
                    "<key>duration</key><real>{duration}</real><key>position</key><real>0</real>"
                )
            } else {
                String::new()
            };
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    let play = |epoch, duration_ms| {
        jobs.send(AirPlayJob::Play {
            hints: Default::default(),
            epoch,
            mode: AirPlayMode::AirPlay1,
            address: Ipv4Addr::LOCALHOST,
            port,
            pairing: None,
            url: format!("http://media/{epoch}"),
            start_ms: 0,
            duration_ms,
        })
        .unwrap()
    };
    let poll = |epoch| {
        jobs.send(AirPlayJob::Poll(epoch)).unwrap();
        replies.recv_timeout(Duration::from_secs(3)).unwrap()
    };
    let (done, released) = channel();
    jobs.send(AirPlayJob::WaitForAudio(released)).unwrap();
    play(1, 120000);
    done.send(()).unwrap();
    assert!(matches!(poll(1), AirPlayReply::Info { epoch: 1, .. }));
    play(2, 360000);
    jobs.send(AirPlayJob::Poll(1)).unwrap();
    assert!(matches!(poll(2), AirPlayReply::Preparing(2)));
    assert!(matches!(poll(2), AirPlayReply::Preparing(2)));
    assert!(matches!(poll(2), AirPlayReply::Info { epoch: 2, .. }));
    let (done, released) = channel();
    jobs.send(AirPlayJob::Stop(Some(done))).unwrap();
    released.recv_timeout(Duration::from_secs(3)).unwrap();
    drop(jobs);
    worker.join().unwrap();
    server.join().unwrap();
}

#[test]
fn a_different_movie_must_not_regain_controls() {
    assert!(compatible_duration(600_000, 599_900));
    assert!(!compatible_duration(600_000, 0));
    assert!(!compatible_duration(600_000, 700_000));
}

#[test]
fn airplay_scrub_checks_the_tv_before_retrying_and_keeps_pause() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let (jobs, rx) = channel();
    let (tx, replies) = channel();
    let worker = std::thread::spawn(move || airplay_worker(rx, tx));
    let server = std::thread::spawn(move || {
        let paused = "<key>duration</key><real>600</real><key>rate</key><real>0</real>";
        let at = |s| format!("{paused}<key>position</key><real>{s}</real>");
        for (request, status, body) in [
            ("POST /play ", 200, String::new()),
            ("GET /playback-info ", 200, at(10)),
            ("POST /scrub?position=40.000 ", 503, String::new()),
            // Lost acknowledgement. The first skip already worked.
            ("GET /playback-info ", 200, at(40)),
            ("POST /scrub?position=70.000 ", 503, String::new()),
            ("GET /playback-info ", 200, at(40)),
            ("GET /playback-info ", 200, at(40)),
            ("POST /scrub?position=70.000 ", 200, String::new()),
            ("GET /playback-info ", 200, String::new()),
            ("GET /playback-info ", 200, at(70)),
            ("POST /scrub?position=55.000 ", 200, String::new()),
            // Do not repeat an accepted seek on the first stale sample.
            ("GET /playback-info ", 200, at(70)),
            // A healthy receiver may send a position without repeating the duration.
            (
                "GET /playback-info ",
                200,
                "<key>position</key><real>55</real><key>rate</key><real>0</real>".into(),
            ),
        ] {
            let (mut socket, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&socket);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert!(line.starts_with(request), "{line} expected {request}");
            let mut length = 0;
            loop {
                line.clear();
                assert!(reader.read_line(&mut line).unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
                if let Some(n) = line.strip_prefix("Content-Length: ") {
                    length = n.trim().parse().unwrap();
                }
            }
            reader.read_exact(&mut vec![0; length]).unwrap();
            write!(
                socket,
                "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    jobs.send(AirPlayJob::Play {
        hints: Default::default(),
        epoch: 1,
        mode: AirPlayMode::AirPlay1,
        address: Ipv4Addr::LOCALHOST,
        port,
        pairing: None,
        url: "http://media/film.m3u8".into(),
        start_ms: 0,
        duration_ms: 600_000,
    })
    .unwrap();
    let reply = || replies.recv_timeout(Duration::from_secs(4)).unwrap();
    // A key event still queued for the previous movie cannot move this one.
    jobs.send(AirPlayJob::Command(0, TransportCommand::SkipSeconds(30)))
        .unwrap();
    let skip = |n| {
        jobs.send(AirPlayJob::Command(1, TransportCommand::SkipSeconds(n)))
            .unwrap()
    };
    let poll = || {
        jobs.send(AirPlayJob::Poll(1)).unwrap();
        reply()
    };
    assert!(matches!(poll(),AirPlayReply::Info{info,..} if info.paused));
    skip(30);
    assert!(matches!(reply(), AirPlayReply::PollMissed { .. }));
    assert!(
        matches!(poll(),AirPlayReply::Info{info,..} if info.position_ms==40_000 && info.paused)
    );
    skip(30);
    assert!(matches!(reply(), AirPlayReply::PollMissed { .. }));
    assert!(matches!(poll(), AirPlayReply::Preparing(1)));
    assert!(matches!(poll(), AirPlayReply::Preparing(1)));
    assert!(matches!(poll(), AirPlayReply::Preparing(1)));
    assert!(
        matches!(poll(),AirPlayReply::Info{info,..} if info.position_ms==70_000 && info.paused)
    );
    skip(-15);
    assert!(matches!(poll(), AirPlayReply::Preparing(1)));
    assert!(matches!(poll(),AirPlayReply::Info{info,..} if info.position_ms==55_000));
    drop(jobs);
    worker.join().unwrap();
    server.join().unwrap();
}

fn review_poll(inputs: &[&str]) -> Vec<AirPlayReply> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let (jobs, rx) = channel();
    let (tx, replies) = channel();
    let worker = std::thread::spawn(move || airplay_worker(rx, tx));
    jobs.send(AirPlayJob::Play {
        hints: Default::default(),
        epoch: 1,
        mode: AirPlayMode::AirPlay1,
        address: Ipv4Addr::LOCALHOST,
        port,
        pairing: None,
        url: "http://media/film.m3u8".into(),
        start_ms: 0,
        duration_ms: 600000,
    })
    .unwrap();
    let mut results = Vec::new();
    listener.set_nonblocking(true).unwrap();
    for (i, body) in std::iter::once("")
        .chain(inputs.iter().copied())
        .enumerate()
    {
        if i > 0 {
            jobs.send(AirPlayJob::Poll(1)).unwrap()
        }
        let due = Instant::now() + Duration::from_secs(3);
        let (mut socket, _) = loop {
            match listener.accept() {
                Ok(pair) => break pair,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < due => {
                    std::thread::sleep(Duration::from_millis(5))
                }
                Err(e) => panic!("Missing poll {i}: {e}"),
            }
        };
        let mut reader = BufReader::new(&socket);
        let mut length = 0;
        for line in reader.by_ref().lines() {
            let line = line.unwrap();
            if line.is_empty() {
                break;
            }
            if let Some(n) = line.strip_prefix("Content-Length: ") {
                length = n.trim().parse().unwrap()
            }
        }
        reader.read_exact(&mut vec![0; length]).unwrap();
        write!(
            socket,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        drop(socket);
        if i > 0 {
            results.push(replies.recv_timeout(Duration::from_secs(3)).unwrap());
        }
    }
    drop(jobs);
    worker.join().unwrap();
    results
}
const REVIEW_PAUSED: &str = concat!(
    "<key>duration</key><real>600</real>",
    "<key>position</key><real>90</real>",
    "<key>rate</key><real>0</real>"
);

#[test]
fn review_ap_other_movie() {
    let r = review_poll(&[
        REVIEW_PAUSED,
        "<key>duration</key><real>1800</real><key>position</key><real>333</real>",
    ]);
    assert!(
        !matches!(&r[1],AirPlayReply::Info{info,..} if info.position_ms==333000),
        "accepted 333s from different movie"
    );
}
#[test]
fn review_ap_missing_clock() {
    let r = review_poll(&[
        REVIEW_PAUSED,
        "<key>duration</key><real>600</real><key>rate</key><real>0</real>",
    ]);
    assert!(
        matches!(&r[1],AirPlayReply::Info{info,..} if info.position_ms==90_000 && info.paused),
        "reset paused clock to zero"
    );
}
#[test]
fn review_ap_missing_rate() {
    let r = review_poll(&[
        REVIEW_PAUSED,
        "<key>duration</key><real>600</real><key>position</key><real>90</real>",
    ]);
    assert!(
        matches!(&r[1],AirPlayReply::Info{info,..} if info.paused),
        "missing rate implicitly resumed playback"
    );
}
#[test]
fn review_ap_loading() {
    let loading = concat!(
        "<key>readyToPlay</key><false/><key>duration</key><real>600</real>",
        "<key>position</key><real>0</real>"
    );
    let r = review_poll(&[loading]);
    assert!(
        matches!(&r[0], AirPlayReply::Preparing(1)),
        "loading treated as playing"
    );
}

#[test]
fn temporary_mismatch_recovers_but_persistent_takeover_detaches() {
    let foreign = "<key>duration</key><real>1800</real><key>position</key><real>333</real>";
    let replies = review_poll(&[REVIEW_PAUSED, foreign, REVIEW_PAUSED, foreign, foreign]);
    assert!(matches!(replies[1], AirPlayReply::PollMissed { .. }));
    assert!(matches!(&replies[2],AirPlayReply::Info{info,..} if info.position_ms==90_000));
    assert!(matches!(
        replies[4],
        AirPlayReply::Failed { fatal: true, .. }
    ));
}

#[test]
fn airplay_buffering_preserves_the_movie_and_has_a_deadline() {
    let loading = "<key>readyToPlay</key><false/>";
    let mut polls = vec![REVIEW_PAUSED];
    polls.extend([loading; 12]);
    polls.push(REVIEW_PAUSED);
    let replies = review_poll(&polls);
    assert!(replies[1..13]
        .iter()
        .all(|r| matches!(r, AirPlayReply::Preparing(1))));
    assert!(matches!(replies.last(), Some(AirPlayReply::Info { .. })));
    let stalled = review_poll(&[loading; 20]);
    assert!(
        matches!(&stalled[19], AirPlayReply::Disconnected(1, why) if why.contains("buffering"))
    );
}

#[test]
fn airplay_media_error_preserves_only_the_code() {
    let replies = review_poll(&[
        "<key>error</key><dict><key>code</key><integer>-11850</integer><key>url</key><string>secret</string></dict>"
    ]);
    assert!(
        matches!(&replies[0], AirPlayReply::Disconnected(1, why) if why == "AirPlay video error -11850")
    );
}

#[test]
fn repeated_loss_offers_resume_instead_of_replaying() {
    let replies = review_poll(&[REVIEW_PAUSED, "", "", "", ""]);
    assert!(matches!(replies[4], AirPlayReply::Disconnected(1, _)));
}

#[test]
fn explicit_zero_still_rewinds_a_paused_movie() {
    let replies = review_poll(&[REVIEW_PAUSED, "<key>position</key><real>0</real>"]);
    assert!(
        matches!(&replies[1],AirPlayReply::Info{info,..} if info.position_ms==0 && info.paused)
    );
}

#[test]
fn airplay_photos_acknowledge_each_display_and_stop_once() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("listen");
    let port = listener.local_addr().expect("local").port();
    let (jobs, rx) = channel();
    let (tx, replies) = channel();
    let worker = std::thread::spawn(move || airplay_worker(rx, tx));
    let server = std::thread::spawn(move || {
        for (request, bytes) in [
            ("PUT /photo ", b"one".as_slice()),
            ("PUT /photo ", b"two"),
            ("POST /stop ", b""),
        ] {
            let (mut socket, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(&socket);
            let mut line = String::new();
            reader.read_line(&mut line).expect("start");
            assert!(line.starts_with(request), "{line}");
            let mut header = String::new();
            loop {
                line.clear();
                assert!(reader.read_line(&mut line).expect("read") > 0);
                if line == "\r\n" {
                    break;
                }
                header.push_str(&line);
            }
            if !bytes.is_empty() {
                assert!(header.contains("Content-Type: image/jpeg"));
            }
            let mut body = vec![0; bytes.len()];
            reader.read_exact(&mut body).expect("body");
            assert_eq!(body, bytes);
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                .expect("response");
        }
    });
    for (epoch, bytes) in [(1, b"one"), (2, b"two")] {
        jobs.send(AirPlayJob::Photo {
            hints: Default::default(),
            epoch,
            mode: AirPlayMode::AirPlay1,
            address: Ipv4Addr::LOCALHOST,
            port,
            pairing: None,
            jpeg: bytes.to_vec(),
        })
        .expect("photo");
        assert!(
            matches!(replies.recv_timeout(Duration::from_secs(4)),Ok(AirPlayReply::PhotoShown(id)) if id==epoch)
        );
    }
    jobs.send(AirPlayJob::Stop(None)).expect("stop");
    assert!(matches!(
        replies.recv_timeout(Duration::from_secs(4)),
        Ok(AirPlayReply::Stopped { epoch: 2 })
    ));
    drop(jobs);
    server.join().expect("server");
    worker.join().expect("worker");
}

#[test]
fn still_is_bounded_and_has_one_pixel_frame() {
    assert!(super::still::encode(1280, 720, &[]).is_err());
    let mp4 = super::still::encode(191, 319, &vec![255; 191 * 319 * 4]).unwrap();
    assert!(mp4.windows(4).any(|v| v == b"avcC"));
    assert!(mp4.len() < 110000);
}

#[test]
fn mirrored_photo_is_a_length_prefixed_idr_with_alternating_ids() {
    use super::still::Picture;
    assert!(Picture::new(1281, 720, &[]).is_err());
    let mut p = Picture::new(191, 319, &vec![255; 191 * 319 * 4]).unwrap();
    assert_eq!(p.size, (1280, 720));
    assert_eq!(p.config[0], 1);
    assert_eq!(
        u32::from_be_bytes(p.data[..4].try_into().unwrap()) as usize,
        p.data.len() - 4
    );
    assert_eq!(p.data[4], 0x65);
    assert_eq!((p.data[6] >> 4) & 7, 2);
    p.next_id();
    assert_eq!((p.data[6] >> 4) & 7, 3);
}
