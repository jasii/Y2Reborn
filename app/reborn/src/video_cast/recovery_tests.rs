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
            let body = format!("<key>duration</key><real>{duration}</real>");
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
            ("POST /scrub?position=70.000 ", 200, String::new()),
            ("GET /playback-info ", 200, String::new()),
            ("GET /playback-info ", 200, at(70)),
            ("POST /scrub?position=55.000 ", 200, String::new()),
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
    let skip = |n| {
        jobs.send(AirPlayJob::Command(TransportCommand::SkipSeconds(n)))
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
    assert!(
        matches!(poll(),AirPlayReply::Info{info,..} if info.position_ms==70_000 && info.paused)
    );
    skip(-15);
    assert!(matches!(poll(),AirPlayReply::Info{info,..} if info.position_ms==55_000));
    drop(jobs);
    worker.join().unwrap();
    server.join().unwrap();
}
