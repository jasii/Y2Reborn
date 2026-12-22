//! A Chromecast made of a local TLS server (a self-signed certificate made here), driven
//! through the real worker: connect, launch, load, preload, advance, and the ways a receiver
//! is lost.
use super::messages::{self as msg, Media};
use super::proto::{take_frame, CastMessage, Payload};
use super::*;
use openssl::asn1::Asn1Time;
use openssl::ec::{EcGroup, EcKey};
use openssl::hash::MessageDigest;
use openssl::nid::Nid;
use openssl::pkey::PKey;
use openssl::ssl::{ErrorCode, SslAcceptor, SslMethod, SslStream};
use openssl::x509::{X509Builder, X509NameBuilder};
use serde_json::{json, Value};
use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

pub(super) fn identity() -> &'static (PKey<openssl::pkey::Private>, openssl::x509::X509) {
    static KEY: std::sync::OnceLock<(PKey<openssl::pkey::Private>, openssl::x509::X509)> =
        std::sync::OnceLock::new();
    KEY.get_or_init(|| {
        let key = PKey::from_rsa(openssl::rsa::Rsa::generate(2048).unwrap()).unwrap();
        let cert = certificate(&key);
        (key, cert)
    })
}

fn certificate(key: &PKey<openssl::pkey::Private>) -> openssl::x509::X509 {
    let mut name = X509NameBuilder::new().unwrap();
    name.append_entry_by_nid(Nid::COMMONNAME, "test device")
        .unwrap();
    let name = name.build();
    let mut cert = X509Builder::new().unwrap();
    cert.set_version(2).unwrap();
    cert.set_subject_name(&name).unwrap();
    cert.set_issuer_name(&name).unwrap();
    cert.set_pubkey(key).unwrap();
    cert.set_not_before(&Asn1Time::days_from_now(0).unwrap())
        .unwrap();
    cert.set_not_after(&Asn1Time::days_from_now(1).unwrap())
        .unwrap();
    cert.sign(key, MessageDigest::sha256()).unwrap();
    cert.build()
}

pub(super) fn signed(nonce: &[u8], tls: &[u8]) -> Vec<u8> {
    use super::proto::put_bytes;
    let (key, cert) = identity();
    let mut signer = openssl::sign::Signer::new(MessageDigest::sha256(), key).unwrap();
    signer.update(nonce).unwrap();
    signer.update(tls).unwrap();
    let mut fields = Vec::new();
    put_bytes(&mut fields, 1, &signer.sign_to_vec().unwrap());
    put_bytes(&mut fields, 2, &cert.to_der().unwrap());
    put_bytes(&mut fields, 5, nonce);
    fields.extend([48, 1]);
    let mut body = Vec::new();
    put_bytes(&mut body, 2, &fields);
    body
}

fn acceptor() -> SslAcceptor {
    identity();
    let group = EcGroup::from_curve_name(Nid::X9_62_PRIME256V1).unwrap();
    let key = PKey::from_ec_key(EcKey::generate(&group).unwrap()).unwrap();
    let mut name = X509NameBuilder::new().unwrap();
    name.append_entry_by_nid(Nid::COMMONNAME, "fake-chromecast")
        .unwrap();
    let name = name.build();
    let mut cert = X509Builder::new().unwrap();
    cert.set_version(2).unwrap();
    cert.set_subject_name(&name).unwrap();
    cert.set_issuer_name(&name).unwrap();
    cert.set_pubkey(&key).unwrap();
    cert.set_not_before(&Asn1Time::days_from_now(0).unwrap())
        .unwrap();
    cert.set_not_after(&Asn1Time::days_from_now(1).unwrap())
        .unwrap();
    cert.sign(&key, MessageDigest::sha256()).unwrap();
    let mut builder = SslAcceptor::mozilla_intermediate_v5(SslMethod::tls()).unwrap();
    builder.set_private_key(&key).unwrap();
    builder.set_certificate(&cert.build()).unwrap();
    builder.build()
}

/// What a test makes the fake do besides answering.
enum Act {
    /// The receiver moves on to its next queue item by itself.
    Advance,
    /// The queue ends.
    Finish,
    /// The app is closed from a remote.
    CloseApp,
    /// Someone else loads something.
    Interrupt,
    /// The connection breaks.
    Drop,
    /// Drop the socket but keep the running media session.
    Reconnect,
    ReplaceMedia,
    /// Stop answering pings.
    Silent,
    /// Say the player's state with no media change.
    Raw(CastMessage),
    /// The Default Media Receiver was already running before the player connected.
    AppRunning,
    /// Leave LAUNCH unanswered.
    HoldLaunch,
}

#[derive(Debug, Clone)]
struct Got {
    namespace: String,
    to: String,
    body: Value,
}

impl Got {
    fn kind(&self) -> &str {
        self.body.get("type").and_then(Value::as_str).unwrap_or("")
    }
}

struct Fake {
    address: SocketAddr,
    log: Arc<Mutex<Vec<Got>>>,
    acts: Sender<Act>,
    thread: Option<JoinHandle<()>>,
}

#[derive(Default)]
struct State {
    app: bool,
    media_id: i64,
    queue: Vec<(i64, String)>,
    at: usize,
    next_id: i64,
    position: f64,
    playing: bool,
    volume: f64,
    silent: bool,
    finished: bool,
    hold_launch: bool,
    /// Launches that restarted a running app: each one starts a new session.
    relaunches: u32,
}

impl Fake {
    fn start() -> Fake {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let log = Arc::new(Mutex::new(Vec::new()));
        let (acts, rx) = channel();
        let seen = log.clone();
        let acceptor = acceptor();
        let thread = std::thread::spawn(move || {
            let Ok((tcp, _)) = listener.accept() else {
                return;
            };
            if let Ok(stream) = acceptor.accept(tcp) {
                let mut resume = None;
                serve(stream, &seen, &rx, &mut resume);
                if resume.is_some() {
                    listener.set_nonblocking(true).unwrap();
                    let until = Instant::now() + Duration::from_secs(4);
                    while Instant::now() < until {
                        if let Ok((tcp, _)) = listener.accept() {
                            tcp.set_nonblocking(false).unwrap();
                            if let Ok(second) = acceptor.accept(tcp) {
                                serve(second, &seen, &rx, &mut resume);
                            }
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                }
            }
        });
        Fake {
            address,
            log,
            acts,
            thread: Some(thread),
        }
    }

    fn act(&self, act: Act) {
        self.acts.send(act).unwrap();
    }

    fn got(&self, kind: &str) -> Vec<Got> {
        let log = self.log.lock().unwrap();
        log.iter().filter(|g| g.kind() == kind).cloned().collect()
    }

    fn wait_for(&self, kind: &str, count: usize) -> Vec<Got> {
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            let found = self.got(kind);
            if found.len() >= count || Instant::now() > end {
                return found;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        let _ = self.acts.send(Act::Drop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn reply(stream: &mut SslStream<TcpStream>, from: &str, ns: &str, body: Value) -> bool {
    let message = CastMessage::text(from, msg::SENDER, ns, body.to_string());
    stream.write_all(&message.frame()).is_ok()
}

fn media_status(state: &State, player: &str, with_media: bool, request: u64) -> Value {
    let (item, content) = state.queue.get(state.at).cloned().unwrap_or_default();
    let player = if state.finished { "IDLE" } else { player };
    let mut status = json!({
        "mediaSessionId": state.media_id,
        "playerState": player,
        "currentTime": state.position,
        "currentItemId": item,
    });
    if state.finished {
        status["idleReason"] = json!("FINISHED");
    }
    if with_media {
        status["media"] = json!({"contentId": content});
    }
    json!({"type": "MEDIA_STATUS", "requestId": request, "status": [status]})
}

fn receiver_status(state: &State, request: u64) -> Value {
    let apps = if state.app {
        let session = format!("sess-{}", state.relaunches + 1);
        json!([{"appId": "CC1AD845", "transportId": "web-1", "sessionId": session}])
    } else {
        json!([])
    };
    json!({"type": "RECEIVER_STATUS", "requestId": request, "status": {
        "applications": apps, "volume": {"level": state.volume, "muted": false}}})
}

fn state_name(state: &State) -> &'static str {
    if state.playing {
        "PLAYING"
    } else {
        "PAUSED"
    }
}

fn serve(
    mut stream: SslStream<TcpStream>,
    log: &Arc<Mutex<Vec<Got>>>,
    acts: &Receiver<Act>,
    resume: &mut Option<State>,
) {
    let _ = stream
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(20)));
    let mut state = resume.take().unwrap_or_else(|| State {
        volume: 1.0,
        next_id: 1,
        ..State::default()
    });
    let mut buffer = Vec::new();
    loop {
        while let Ok(act) = acts.try_recv() {
            let alive = match act {
                Act::Reconnect | Act::ReplaceMedia => {
                    if matches!(act, Act::ReplaceMedia) {
                        state.queue[state.at].1 = "http://other/movie".into();
                    }
                    *resume = Some(state);
                    return;
                }
                Act::Drop => return,
                Act::Silent => {
                    state.silent = true;
                    true
                }
                Act::Advance => {
                    state.at += 1;
                    state.position = 0.0;
                    state.playing = true;
                    let status = media_status(&state, "PLAYING", false, 0);
                    reply(&mut stream, "web-1", msg::NS_MEDIA, status)
                }
                Act::Finish => {
                    state.playing = false;
                    state.finished = true;
                    let status = media_status(&state, "IDLE", false, 0);
                    reply(&mut stream, "web-1", msg::NS_MEDIA, status)
                }
                Act::Interrupt => {
                    let mut status = media_status(&state, "IDLE", false, 0);
                    status["status"][0]["idleReason"] = json!("INTERRUPTED");
                    reply(&mut stream, "web-1", msg::NS_MEDIA, status)
                }
                Act::CloseApp => {
                    state.app = false;
                    reply(
                        &mut stream,
                        msg::RECEIVER,
                        msg::NS_RECEIVER,
                        receiver_status(&state, 0),
                    )
                }
                Act::Raw(message) => stream.write_all(&message.frame()).is_ok(),
                Act::AppRunning => {
                    state.app = true;
                    true
                }
                Act::HoldLaunch => {
                    state.hold_launch = true;
                    true
                }
            };
            if !alive {
                return;
            }
        }
        let mut chunk = [0u8; 8192];
        match stream.ssl_read(&mut chunk) {
            Ok(0) => return,
            Ok(count) => buffer.extend_from_slice(&chunk[..count]),
            Err(error) if matches!(error.code(), ErrorCode::WANT_READ | ErrorCode::WANT_WRITE) => {}
            Err(error)
                if error.io_error().is_some_and(|e| {
                    matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    )
                }) => {}
            Err(_) => return,
        }
        while let Ok(Some(message)) = take_frame(&mut buffer) {
            if let Payload::Binary(bytes) = &message.payload {
                assert_eq!(message.namespace, super::auth::NS);
                assert_eq!(&bytes[..4], &[10, 20, 18, 16]);
                assert_eq!(&bytes[20..], &[24, 1]);
                let der = stream.ssl().certificate().unwrap().to_der().unwrap();
                let proof = signed(&bytes[4..20], &der);
                let response = CastMessage {
                    source: msg::RECEIVER.into(),
                    destination: msg::SENDER.into(),
                    namespace: super::auth::NS.into(),
                    payload: Payload::Binary(proof),
                };
                if stream.write_all(&response.frame()).is_err() {
                    return;
                }
                continue;
            }
            let Payload::Text(text) = &message.payload else {
                unreachable!()
            };
            let body: Value = serde_json::from_str(text).unwrap_or_default();
            log.lock().unwrap().push(Got {
                namespace: message.namespace.clone(),
                to: message.destination.clone(),
                body: body.clone(),
            });
            if message.namespace == msg::NS_MEDIA && message.destination != "web-1" {
                return;
            }
            if message.namespace == msg::NS_RECEIVER && message.destination != msg::RECEIVER {
                return;
            }
            if !answer(&mut stream, &mut state, &message.namespace, &body) {
                return;
            }
        }
    }
}

fn items_of(body: &Value) -> Vec<String> {
    body.get("items")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|i| i.get("media")?.get("contentId")?.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

fn answer(stream: &mut SslStream<TcpStream>, state: &mut State, ns: &str, body: &Value) -> bool {
    let kind = body.get("type").and_then(Value::as_str).unwrap_or("");
    let request = body.get("requestId").and_then(Value::as_u64).unwrap_or(0);
    let time = |body: &Value| {
        body.get("currentTime")
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
    };
    if state.silent {
        return true;
    }
    if ns == msg::NS_MEDIA
        && !matches!(kind, "LOAD" | "QUEUE_LOAD" | "GET_STATUS")
        && body["mediaSessionId"].as_i64() != Some(state.media_id)
    {
        return reply(
            stream,
            "web-1",
            ns,
            json!({"type":"INVALID_PLAYER_STATE","requestId":request}),
        );
    }
    match (ns, kind) {
        (msg::NS_HEARTBEAT, "PING") => reply(stream, msg::RECEIVER, ns, json!({"type": "PONG"})),
        (msg::NS_RECEIVER, "GET_STATUS") => {
            reply(stream, msg::RECEIVER, ns, receiver_status(state, request))
        }
        (msg::NS_RECEIVER, "LAUNCH") if state.hold_launch => true,
        (msg::NS_RECEIVER, "LAUNCH") => {
            // Like a real receiver, launching the running app restarts it.
            if state.app {
                state.relaunches += 1;
            }
            state.app = true;
            reply(stream, msg::RECEIVER, ns, receiver_status(state, request))
        }
        (msg::NS_RECEIVER, "STOP") => {
            state.app = false;
            reply(stream, msg::RECEIVER, ns, receiver_status(state, request))
        }
        (msg::NS_RECEIVER, "SET_VOLUME") => {
            state.volume = body
                .get("volume")
                .and_then(|v| v.get("level"))
                .and_then(Value::as_f64)
                .unwrap_or(state.volume);
            reply(stream, msg::RECEIVER, ns, receiver_status(state, request))
        }
        (msg::NS_MEDIA, "LOAD" | "QUEUE_LOAD") => {
            let urls = if kind == "LOAD" {
                body.get("media")
                    .and_then(|m| m.get("contentId"))
                    .and_then(Value::as_str)
                    .map(|u| vec![u.to_owned()])
                    .unwrap_or_default()
            } else {
                items_of(body)
            };
            let media = &body["items"][0]["media"];
            if media["metadata"]["title"] == "loopback-fetch"
                && !(read_relay(&media["contentId"], b"UDIO")
                    && read_relay(&media["metadata"]["images"][0]["url"], b"PNG"))
            {
                return reply(
                    stream,
                    "web-1",
                    ns,
                    json!({"type":"LOAD_FAILED","requestId":request}),
                );
            }
            // A receiver that never answers the load.
            if urls.iter().any(|u| u.contains("mute")) {
                return true;
            }
            // A random hexadecimal relay token can also contain "bad".
            if urls.iter().any(|u| {
                u.ends_with("/bad.mp3") || (state.media_id > 0 && u.contains("fail-reload"))
            }) {
                let failed = json!({"type": "LOAD_FAILED", "requestId": request});
                return reply(stream, "web-1", ns, failed);
            }
            state.media_id += 1;
            state.queue.clear();
            for url in urls {
                state.queue.push((state.next_id, url));
                state.next_id += 1;
            }
            state.at = 0;
            state.playing = body["autoplay"]
                .as_bool()
                .or_else(|| body["items"][0]["autoplay"].as_bool())
                .unwrap_or(true);
            state.finished = false;
            state.position = body
                .get("currentTime")
                .and_then(Value::as_f64)
                .or_else(|| body["items"][0]["startTime"].as_f64())
                .unwrap_or_default();
            if state.queue[0].1.contains("no-ack") {
                return true;
            }
            let buffering = media_status(state, "BUFFERING", true, request);
            reply(stream, "web-1", ns, buffering)
                && reply(
                    stream,
                    "web-1",
                    ns,
                    media_status(state, state_name(state), true, request),
                )
        }
        (msg::NS_MEDIA, "QUEUE_INSERT") => {
            if items_of(body).iter().any(|u| u.contains("reject-insert")) {
                return reply(
                    stream,
                    "web-1",
                    ns,
                    json!({"type":"INVALID_REQUEST","requestId":request}),
                );
            }
            if items_of(body).iter().any(|url| url.contains("lost-insert")) {
                return true;
            }
            for url in items_of(body) {
                state.queue.push((state.next_id, url));
                state.next_id += 1;
            }
            reply(
                stream,
                "web-1",
                ns,
                media_status(state, state_name(state), false, request),
            )
        }
        (msg::NS_MEDIA, "QUEUE_GET_ITEM_IDS") => {
            let ids: Vec<i64> = state.queue.iter().map(|(id, _)| *id).collect();
            let body = json!({"type": "ITEM_IDS", "requestId": request, "itemIds": ids});
            reply(stream, "web-1", ns, body)
        }
        (msg::NS_MEDIA, "QUEUE_REMOVE") => {
            let gone: Vec<i64> = body
                .get("itemIds")
                .and_then(Value::as_array)
                .map(|ids| ids.iter().filter_map(Value::as_i64).collect())
                .unwrap_or_default();
            state.queue.retain(|(id, _)| !gone.contains(id));
            reply(
                stream,
                "web-1",
                ns,
                media_status(state, state_name(state), false, request),
            )
        }
        (msg::NS_MEDIA, "PAUSE" | "PLAY") => {
            if state.queue[state.at].1.contains("reject-transport") {
                let error = json!({"type":"INVALID_PLAYER_STATE", "requestId":request});
                return reply(stream, "web-1", ns, error);
            }
            state.playing = kind == "PLAY";
            reply(
                stream,
                "web-1",
                ns,
                media_status(state, state_name(state), false, request),
            )
        }
        (msg::NS_MEDIA, "SEEK") => {
            let url = &state.queue[state.at].1;
            if url.contains("reject-seek") {
                let error = json!({"type":"INVALID_PLAYER_STATE", "requestId":request});
                return reply(stream, "web-1", ns, error);
            }
            if url.contains("fail-seek") {
                let mut buffering = media_status(state, "BUFFERING", false, request);
                buffering["status"][0]
                    .as_object_mut()
                    .unwrap()
                    .remove("currentTime");
                let mut idle = media_status(state, "IDLE", false, 0);
                idle["status"][0]["idleReason"] = json!("ERROR");
                return reply(stream, "web-1", ns, buffering) && reply(stream, "web-1", ns, idle);
            }
            if url.contains("hold-seek") {
                return true;
            }
            state.position = time(body);
            reply(
                stream,
                "web-1",
                ns,
                media_status(state, state_name(state), false, request),
            )
        }
        (msg::NS_MEDIA, "GET_STATUS") => reply(
            stream,
            "web-1",
            ns,
            media_status(state, state_name(state), true, request),
        ),
        (msg::NS_MEDIA, "QUEUE_UPDATE" | "SET_PLAYBACK_RATE") => reply(
            stream,
            "web-1",
            ns,
            media_status(state, state_name(state), false, request),
        ),
        (msg::NS_CONNECTION, "CONNECT" | "CLOSE") | (msg::NS_HEARTBEAT, "PONG") => true,
        _ => reply(
            stream,
            "web-1",
            ns,
            json!({"type":"INVALID_REQUEST","requestId":request}),
        ),
    }
}

fn read_relay(value: &Value, expected: &[u8]) -> bool {
    use std::io::Read;
    let Some((port, path)) = value
        .as_str()
        .and_then(|s| s.strip_prefix("http://127.0.0.1:"))
        .and_then(|s| s.split_once('/'))
    else {
        return false;
    };
    let Ok(port) = port.parse::<u16>() else {
        return false;
    };
    let mut stream = TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    write!(
        stream,
        "GET /{path} HTTP/1.1\r\nRange: bytes=1-{}\r\n\r\n",
        expected.len()
    )
    .unwrap();
    let mut data = Vec::new();
    stream.read_to_end(&mut data).unwrap();
    data.starts_with(b"HTTP/1.1 206 ") && data.ends_with(expected)
}

// ------------------------------------------------------------------- tests

struct Harness {
    fake: Fake,
    requests: super::Commands,
    replies: Receiver<Reply>,
    thread: Option<JoinHandle<()>>,
}

fn quick() -> Timing {
    Timing {
        ping_every: Duration::from_millis(60),
        missed_limit: 3,
        launch_timeout: Duration::from_secs(5),
        advance_timeout: Duration::from_millis(400),
        load_timeout: Duration::from_secs(5),
    }
}

impl Harness {
    fn start(timing: Timing) -> Harness {
        Harness::start_with(timing, false)
    }

    /// `app_running`: the receiver already runs the Default Media Receiver.
    fn start_with(timing: Timing, app_running: bool) -> Harness {
        let fake = Fake::start();
        if app_running {
            fake.act(Act::AppRunning);
        }
        let (requests, rx) = super::request_channel();
        let (tx, replies) = channel();
        let worker = Worker {
            requests: rx,
            replies: tx,
            timing,
        };
        let thread = std::thread::spawn(move || worker.run());
        requests
            .send(Request::Open {
                receiver_id: "tv".into(),
                epoch: 1,
                address: fake.address,
            })
            .unwrap();
        Harness {
            fake,
            requests,
            replies,
            thread: Some(thread),
        }
    }

    fn send(&self, request: Request) {
        self.requests.send(request).unwrap();
    }

    /// Events until one matches, within five seconds.
    #[track_caller]
    fn until(&self, mut pick: impl FnMut(&Event) -> bool) -> Event {
        let end = Instant::now() + Duration::from_secs(5);
        let mut last = None;
        while Instant::now() < end {
            if let Ok(reply) = self.replies.recv_timeout(Duration::from_millis(50)) {
                if pick(&reply.event) {
                    return reply.event;
                }
                last = Some(reply.event);
            }
        }
        panic!("the event never came, last event was {last:?}");
    }

    fn none_within(&self, wait: Duration, mut bad: impl FnMut(&Event) -> bool) -> bool {
        let end = Instant::now() + wait;
        while Instant::now() < end {
            if let Ok(reply) = self.replies.recv_timeout(Duration::from_millis(20)) {
                if bad(&reply.event) {
                    return false;
                }
            }
        }
        true
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = self.requests.send(Request::Close { stop_app: false });
        drop(std::mem::replace(
            &mut self.requests,
            super::request_channel().0,
        ));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn media(name: &str) -> Media {
    Media {
        url: format!("http://10.0.0.2:5000/tok/{name}.mp3"),
        content_type: "audio/mpeg".into(),
        live: false,
        title: name.into(),
        artist: "Artist".into(),
        album: "Album".into(),
        album_artist: "Artist".into(),
        track_number: 1,
        disc_number: 0,
        duration_ms: 180_000,
        images: vec!["http://10.0.0.2:5000/tok/cover.jpg".into()],
    }
}

fn item(entry: u64, name: &str) -> Item {
    Item {
        entry,
        media: media(name),
    }
}

fn load(current: Item, next: Option<Item>, start_ms: u64) -> Request {
    Request::Load {
        epoch: 1,
        load: Box::new(Load {
            current,
            next,
            start_ms,
            autoplay: true,
        }),
    }
}

fn is_playing(entry: u64) -> impl FnMut(&Event) -> bool {
    move |e| matches!(e, Event::Status(s) if s.entry == entry && s.state == PlayerState::Playing)
}

#[test]
fn handoff_keeps_one_connection_across_songs_a_book_and_two_plex_videos() {
    let h = Harness::start(Timing::default());
    let changes = [
        ("song", "audio/mpeg"),
        ("book", "audio/mp4"),
        ("plex-one", "video/mp4"),
        ("plex-two", "video/mp4"),
        ("another-song", "audio/mpeg"),
    ];
    for (index, (name, mime)) in changes.into_iter().enumerate() {
        let epoch = index as u64 + 1;
        if index > 0 {
            h.send(Request::Pause);
            h.send(Request::Open {
                receiver_id: "tv".into(),
                epoch,
                address: h.fake.address,
            });
            // A terminal event from the previous owner must leave this handoff intact.
            h.send(Request::Release { epoch: epoch - 1 });
        }
        let mut current = item(1, name);
        current.media.content_type = mime.into();
        h.send(Request::Load {
            epoch,
            load: Box::new(Load {
                current,
                next: None,
                start_ms: 0,
                autoplay: true,
            }),
        });
        loop {
            let reply = h.replies.recv_timeout(Duration::from_secs(3)).unwrap();
            assert!(!matches!(
                reply.event,
                Event::Lost(_) | Event::Ended { .. } | Event::Failed { .. }
            ));
            if is_playing(1)(&reply.event) {
                assert_eq!(reply.epoch, epoch);
                break;
            }
        }
        if index > 0 {
            for (state, reason) in [
                ("IDLE", "INTERRUPTED"),
                ("IDLE", "FINISHED"),
                ("IDLE", "ERROR"),
                ("PLAYING", ""),
            ] {
                let stale = json!({"type":"MEDIA_STATUS","requestId":0,"status":[{
                    "mediaSessionId": index, "playerState":state, "idleReason":reason,
                    "currentTime": 99.0
                }]});
                h.fake.act(Act::Raw(CastMessage::text(
                    "web-1",
                    msg::SENDER,
                    msg::NS_MEDIA,
                    stale.to_string(),
                )));
            }
            assert!(h.none_within(Duration::from_millis(140), |event| !matches!(
                event,
                Event::Volume(_)
            )));
        }
    }
    assert_eq!(h.fake.got("CONNECT").len(), 2); // receiver and app
    assert_eq!(h.fake.got("LAUNCH").len(), 1);
    assert_eq!(h.fake.got("QUEUE_LOAD").len(), 3);
    assert_eq!(h.fake.got("LOAD").len(), 2);
    assert!(h.fake.got("STOP").is_empty());
    assert!(h.fake.got("CLOSE").is_empty());
    h.fake.act(Act::Interrupt);
    h.until(|event| matches!(event, Event::Lost(Loss::TakenOver)));
}

#[test]
fn handoff_polls_for_a_missing_ack_and_pauses_only_the_new_session() {
    let h = Harness::start(Timing {
        ping_every: Duration::from_millis(180),
        ..Timing::default()
    });
    h.send(load(item(1, "first"), None, 0));
    h.until(is_playing(1));
    h.send(load(item(2, "no-ack"), None, 0));
    h.send(Request::Pause);
    h.until(|event| matches!(event, Event::Status(st) if st.entry == 2 && st.state == PlayerState::Paused));
    let pauses = h.fake.got("PAUSE");
    assert_eq!(pauses.len(), 1);
    assert_eq!(pauses[0].body["mediaSessionId"], json!(2));
    assert_eq!(h.fake.got("QUEUE_LOAD").len(), 2);
}

#[test]
fn handoff_recovers_a_lost_load_ack_without_restarting_the_video() {
    let h = Harness::start(Timing::default());
    h.send(load(item(1, "first"), None, 0));
    h.until(is_playing(1));
    h.send(load(item(2, "no-ack"), None, 0));
    h.fake.wait_for("QUEUE_LOAD", 2);
    h.fake.act(Act::Reconnect);
    h.until(|e| matches!(e, Event::Reconnecting));
    h.until(is_playing(2));
    assert_eq!(h.fake.got("LAUNCH").len(), 1);
    assert_eq!(h.fake.got("QUEUE_LOAD").len(), 2);
}

#[test]
fn it_connects_launches_the_media_receiver_and_loads_the_queue() {
    let h = Harness::start(Timing::default());
    h.send(load(item(1, "one"), Some(item(2, "two")), 12_500));
    let event = h.until(is_playing(1));
    assert_eq!(
        event,
        Event::Status(Status {
            entry: 1,
            state: PlayerState::Playing,
            position_ms: 12_500,
            reported_ms: Some(12_500),
            rate_milli: 1000
        })
    );
    // The conversation, in order: connect, ask, launch, connect to the app, queue.
    let log = h.fake.log.lock().unwrap().clone();
    let kinds: Vec<(&str, &str)> = log.iter().map(|g| (g.to.as_str(), g.kind())).collect();
    assert_eq!(kinds[0], ("receiver-0", "CONNECT"));
    assert_eq!(kinds[1], ("receiver-0", "GET_STATUS"));
    assert_eq!(kinds[2], ("receiver-0", "LAUNCH"));
    assert_eq!(log[2].body.get("appId"), Some(&json!("CC1AD845")));
    assert_eq!(kinds[3], ("web-1", "CONNECT"));
    assert_eq!(kinds[4], ("web-1", "QUEUE_LOAD"));
    let queue = &log[4].body;
    let items = queue.get("items").and_then(Value::as_array).unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["startTime"], json!(0.0));
    assert_eq!(queue["currentTime"], json!(12.5));
    assert_eq!(items[0]["media"]["metadata"]["metadataType"], json!(3));
    assert_eq!(items[0]["media"]["metadata"]["title"], json!("one"));
    assert_eq!(
        items[0]["media"]["metadata"]["images"][0]["url"],
        json!("http://10.0.0.2:5000/tok/cover.jpg")
    );
    assert_eq!(items[0]["media"]["streamType"], json!("BUFFERED"));
    assert_eq!(items[1]["media"]["metadata"]["title"], json!("two"));
    assert_eq!(queue["sessionId"], json!("sess-1"));
}

#[test]
fn when_the_receiver_moves_on_the_player_hears_it_and_preloads_the_next() {
    let h = Harness::start(Timing::default());
    h.send(load(item(1, "one"), Some(item(2, "two")), 0));
    h.until(is_playing(1));
    h.fake.act(Act::Advance);
    assert_eq!(
        h.until(|e| matches!(e, Event::Advanced { .. })),
        Event::Advanced { entry: 2 }
    );
    h.until(is_playing(2));
    // Nothing is queued after song 2 yet: the player says what comes next.
    h.send(Request::Next {
        epoch: 1,
        next: Some(item(3, "three")),
    });
    let inserts = h.fake.wait_for("QUEUE_INSERT", 1);
    assert_eq!(inserts.len(), 1);
    assert_eq!(inserts[0].body["mediaSessionId"], json!(1));
    assert_eq!(
        inserts[0].body["items"][0]["media"]["metadata"]["title"],
        json!("three")
    );
    // Asking again for the same next song sends nothing more.
    h.send(Request::Next {
        epoch: 1,
        next: Some(item(3, "three")),
    });
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(h.fake.got("QUEUE_INSERT").len(), 1);
    // The receiver goes on to it: the player hears entry 3.
    h.fake.act(Act::Advance);
    assert_eq!(
        h.until(|e| matches!(e, Event::Advanced { .. })),
        Event::Advanced { entry: 3 }
    );
}

#[test]
fn a_different_next_song_replaces_the_held_one_without_touching_the_current() {
    let h = Harness::start(Timing::default());
    h.send(load(item(1, "one"), Some(item(2, "two")), 30_000));
    h.until(is_playing(1));
    h.send(Request::Next {
        epoch: 1,
        next: Some(item(9, "nine")),
    });
    let removes = h.fake.wait_for("QUEUE_REMOVE", 1);
    assert_eq!(removes.len(), 1);
    // The held next song has the receiver's item id 2 (the current one is 1).
    assert_eq!(removes[0].body["itemIds"], json!([2]));
    let inserts = h.fake.wait_for("QUEUE_INSERT", 1);
    assert_eq!(
        inserts[0].body["items"][0]["media"]["metadata"]["title"],
        json!("nine")
    );
    // The current song was neither reloaded nor the app launched again.
    assert_eq!(h.fake.got("QUEUE_LOAD").len(), 1);
    assert_eq!(h.fake.got("LAUNCH").len(), 1);
    // The receiver goes on to the new next song.
    h.fake.act(Act::Advance);
    assert_eq!(
        h.until(|e| matches!(e, Event::Advanced { .. })),
        Event::Advanced { entry: 9 }
    );
}

#[test]
fn a_next_song_that_goes_away_is_removed_and_the_current_one_plays_on() {
    let h = Harness::start(Timing::default());
    h.send(load(item(1, "one"), Some(item(2, "two")), 30_000));
    h.until(is_playing(1));
    h.send(Request::Next {
        epoch: 1,
        next: None,
    });
    let removes = h.fake.wait_for("QUEUE_REMOVE", 1);
    assert_eq!(removes[0].body["itemIds"], json!([2]));
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(
        h.fake.got("QUEUE_LOAD").len(),
        1,
        "no reload of the current song"
    );
    assert!(h.fake.got("QUEUE_INSERT").is_empty());
    // With nothing queued, the song's end is the end of the queue.
    h.fake.act(Act::Finish);
    assert_eq!(
        h.until(|e| matches!(e, Event::Ended { .. })),
        Event::Ended { entry: 1 }
    );
}

#[test]
fn a_running_media_receiver_is_joined_without_a_launch() {
    let h = Harness::start_with(Timing::default(), true);
    // The player connects to the app and asks how its media is doing, on its own.
    let connects = h.fake.wait_for("CONNECT", 2);
    assert_eq!(connects.len(), 2);
    assert!(connects.iter().any(|g| g.to == "web-1"));
    let end = Instant::now() + Duration::from_secs(5);
    while !h
        .fake
        .got("GET_STATUS")
        .iter()
        .any(|g| g.namespace == msg::NS_MEDIA && g.to == "web-1")
    {
        assert!(Instant::now() < end, "no media GET_STATUS to the app");
        std::thread::sleep(Duration::from_millis(10));
    }
    h.send(load(item(1, "one"), None, 0));
    h.until(is_playing(1));
    assert!(h.fake.got("LAUNCH").is_empty());
}

#[test]
fn a_load_sent_right_after_connecting_joins_the_running_receiver() {
    let h = Harness::start_with(Timing::default(), true);
    h.send(load(item(1, "one"), None, 0));
    h.until(is_playing(1));
    assert!(
        h.none_within(Duration::from_millis(300), |e| matches!(e, Event::Lost(_))),
        "the load relaunched the receiver and lost the session it joined"
    );
    assert!(h.fake.got("LAUNCH").is_empty());
}

#[test]
fn only_an_error_naming_the_launch_ends_it() {
    let h = Harness::start(Timing::default());
    h.fake.act(Act::HoldLaunch);
    h.send(load(item(1, "one"), None, 0));
    let launch = h.fake.wait_for("LAUNCH", 1);
    let request = launch[0].body["requestId"].as_u64().unwrap();
    let error = |kind: &str, id: u64| {
        CastMessage::text(
            msg::RECEIVER,
            msg::SENDER,
            msg::NS_RECEIVER,
            json!({"type": kind, "requestId": id}).to_string(),
        )
    };
    h.fake
        .act(Act::Raw(error("INVALID_REQUEST", request + 1000)));
    assert!(
        h.none_within(Duration::from_millis(300), |e| matches!(e, Event::Lost(_))),
        "an error of another request ended the launch"
    );
    h.fake.act(Act::Raw(error("LAUNCH_ERROR", request)));
    let lost = h.until(|e| matches!(e, Event::Lost(_)));
    assert!(matches!(lost, Event::Lost(Loss::Refused(_))), "{lost:?}");
}

#[test]
fn an_error_of_the_old_media_is_not_the_answer_to_a_load_in_flight() {
    let timing = Timing {
        load_timeout: Duration::from_millis(900),
        ..quick()
    };
    let h = Harness::start(timing);
    h.send(load(item(1, "one"), None, 0));
    h.until(is_playing(1));
    h.send(load(item(3, "mute"), None, 0));
    h.fake.wait_for("QUEUE_LOAD", 2);
    let old = json!({"type": "MEDIA_STATUS", "requestId": 0, "status": [{
        "mediaSessionId": 1, "playerState": "IDLE", "idleReason": "ERROR",
        "media": {"contentId": media("one").url}}]});
    h.fake.act(Act::Raw(CastMessage::text(
        "web-1",
        msg::SENDER,
        msg::NS_MEDIA,
        old.to_string(),
    )));
    let quiet = h.none_within(Duration::from_millis(300), |e| {
        matches!(e, Event::Failed { .. })
    });
    assert!(quiet, "the old media's error failed the song being loaded");
}

#[test]
fn a_status_with_the_loads_request_id_answers_it_without_a_content_id() {
    let h = Harness::start(Timing::default());
    h.send(load(item(1, "one"), None, 0));
    h.until(is_playing(1));
    h.send(load(item(3, "mute"), None, 0));
    let loads = h.fake.wait_for("QUEUE_LOAD", 2);
    let request = loads[1].body["requestId"].as_u64().unwrap();
    let answer = json!({"type": "MEDIA_STATUS", "requestId": request, "status": [{
        "mediaSessionId": 2, "playerState": "PLAYING", "currentTime": 1.0,
        "currentItemId": 77}]});
    h.fake.act(Act::Raw(CastMessage::text(
        "web-1",
        msg::SENDER,
        msg::NS_MEDIA,
        answer.to_string(),
    )));
    h.until(is_playing(3));
}

#[test]
fn a_seek_on_an_offset_source_loads_it_again_from_there() {
    let h = Harness::start(Timing::default());
    h.send(load(item(1, "one"), Some(item(2, "two")), 0));
    h.until(is_playing(1));
    h.send(Request::SeekMode {
        entry: 1,
        mode: Seek::Offset,
    });
    h.send(Request::Seek(90_500));
    let loads = h.fake.wait_for("QUEUE_LOAD", 2);
    assert_eq!(loads.len(), 2);
    let items = loads[1].body["items"].as_array().unwrap();
    assert_eq!(
        items[0]["media"]["contentId"],
        json!(format!("{}?t=90", media("one").url))
    );
    assert_eq!(items[0]["startTime"], json!(0.0));
    assert_eq!(items[1]["media"]["contentId"], json!(media("two").url));
    // The receiver counts from the start of the new stream; the player is told the song's.
    h.until(|e| {
        matches!(e, Event::Status(s)
            if s.entry == 1 && s.state == PlayerState::Playing && s.position_ms >= 90_000)
    });
    assert!(h.fake.got("SEEK").is_empty());
}

#[test]
fn a_seek_on_a_source_that_cannot_seek_changes_nothing() {
    let h = Harness::start(Timing::default());
    h.send(load(item(1, "one"), None, 0));
    h.until(is_playing(1));
    h.send(Request::SeekMode {
        entry: 1,
        mode: Seek::Unavailable,
    });
    h.send(Request::Seek(60_000));
    let moved = h.none_within(
        Duration::from_millis(400),
        |e| matches!(e, Event::Status(s) if s.position_ms >= 59_000),
    );
    assert!(moved, "the position moved on a source that cannot seek");
    assert!(h.fake.got("SEEK").is_empty());
    assert_eq!(h.fake.got("QUEUE_LOAD").len(), 1);
}

#[test]
fn a_next_song_set_before_the_first_status_is_inserted_when_it_comes() {
    let h = Harness::start(Timing::default());
    h.send(load(item(1, "one"), None, 0));
    // The app is not up yet: there is no media session to insert into.
    h.send(Request::Next {
        epoch: 1,
        next: Some(item(2, "two")),
    });
    h.until(is_playing(1));
    let inserts = h.fake.wait_for("QUEUE_INSERT", 1);
    assert_eq!(inserts.len(), 1);
    let items = inserts[0].body["items"].as_array().unwrap();
    assert_eq!(items[0]["media"]["metadata"]["title"], json!("two"));
    assert_eq!(h.fake.got("QUEUE_LOAD").len(), 1);
}

#[test]
fn a_load_the_receiver_never_answers_fails_after_the_timeout() {
    let timing = Timing {
        load_timeout: Duration::from_millis(300),
        ..quick()
    };
    let h = Harness::start(timing);
    h.send(load(item(4, "mute"), None, 0));
    let event = h.until(|e| matches!(e, Event::Failed { .. }));
    assert!(matches!(event, Event::Failed { entry: 4, .. }), "{event:?}");
}

#[test]
fn a_status_of_the_old_media_does_not_answer_a_load_in_flight() {
    let timing = Timing {
        load_timeout: Duration::from_millis(600),
        ..quick()
    };
    let h = Harness::start(timing);
    h.send(load(item(1, "one"), Some(item(2, "two")), 0));
    h.until(is_playing(1));
    // The next song is loaded, but the receiver does not answer; the old song's status comes.
    h.send(load(item(3, "mute"), Some(item(2, "two")), 0));
    h.fake.wait_for("QUEUE_LOAD", 2);
    let old = json!({"type": "MEDIA_STATUS", "requestId": 0, "status": [{
        "mediaSessionId": 1, "playerState": "PLAYING", "currentTime": 55.0,
        "currentItemId": 1, "media": {"contentId": media("one").url}}]});
    h.fake.act(Act::Raw(CastMessage::text(
        "web-1",
        msg::SENDER,
        msg::NS_MEDIA,
        old.to_string(),
    )));
    let quiet = h.none_within(Duration::from_millis(300), |e| {
        matches!(e, Event::Status(_) | Event::Advanced { .. })
    });
    assert!(quiet, "the old media's status was taken for the answer");
    let event = h.until(|e| matches!(e, Event::Failed { .. }));
    assert!(matches!(event, Event::Failed { entry: 3, .. }), "{event:?}");
}

#[test]
fn audio_seek_recovery_keeps_the_queue_and_the_pause_state() {
    for (mime, mode) in [
        ("audio/mp4", "fail-seek"),
        ("audio/mpeg", "reject-seek"),
        ("audio/wav", "fail-seek"),
    ] {
        let h = Harness::start(Timing::default());
        let mut current = item(1, mode);
        current.media.content_type = mime.into();
        h.send(load(current, Some(item(2, "next")), 0));
        h.until(is_playing(1));
        h.send(Request::Pause);
        h.until(|e| matches!(e, Event::Status(s) if s.state == PlayerState::Paused));
        h.send(Request::Seek(32_500));
        h.until(|e| {
            matches!(e, Event::Status(s)
            if s.entry == 1 && s.state == PlayerState::Paused && s.position_ms == 32_500)
        });
        let loads = h.fake.got("QUEUE_LOAD");
        assert_eq!(loads.len(), 2);
        assert_eq!(items_of(&loads[0].body), items_of(&loads[1].body));
        h.send(Request::Play);
        h.until(is_playing(1));
        h.fake.act(Act::Advance);
        h.until(is_playing(2));
        assert_eq!(h.fake.got("LAUNCH").len(), 1);
    }
}

#[test]
fn a_failed_audio_seek_reload_keeps_the_requested_book_position_for_play() {
    for mode in [Seek::Receiver, Seek::Offset] {
        let h = Harness::start(Timing::default());
        let mut book = item(1, "fail-seek-fail-reload");
        book.media.content_type = "audio/mp4".into();
        book.media.duration_ms = 144_000_000;
        h.send(load(book, Some(item(2, "next")), 0));
        h.until(is_playing(1));
        h.send(Request::SeekMode { entry: 1, mode });
        h.send(Request::Seek(112_345_678));
        h.until(|e| {
            assert!(!matches!(
                e,
                Event::Failed { .. } | Event::Advanced { .. } | Event::Ended { .. }
            ));
            matches!(
                e,
                Event::SeekFailed {
                    entry: 1,
                    position_ms: 112_345_678
                }
            )
        });
        assert_eq!(h.fake.got("QUEUE_LOAD").len(), 2);
        h.send(load(item(1, "retry"), Some(item(2, "next")), 10_000));
        h.until(is_playing(1));
        assert_eq!(h.fake.got("LAUNCH").len(), 1);
    }
}

fn plex_movie(mode: &str) -> Item {
    let mut movie = item(1, "movie");
    movie.media.content_type = "application/x-mpegURL".into();
    movie.media.url = format!("http://plex/video/:/transcode/universal/start.m3u8?session={mode}");
    movie
}

#[test]
fn plex_skip_forward_back_and_chapter_seek_keep_the_session() {
    let h = Harness::start(Timing::default());
    h.send(load(plex_movie("normal"), None, 60_000));
    h.until(is_playing(1));
    h.send(Request::SkipSeconds(30));
    h.until(|e| matches!(e, Event::Status(s) if (90_000..92_000).contains(&s.position_ms)));
    h.send(Request::SkipSeconds(-15));
    h.until(|e| matches!(e, Event::Status(s) if (75_000..77_000).contains(&s.position_ms)));
    h.send(Request::Seek(12_000));
    h.until(|e| matches!(e, Event::Status(s) if s.position_ms == 12_000));
    h.send(Request::SkipSeconds(-15));
    h.until(|e| matches!(e, Event::Status(s) if s.position_ms == 0));
    h.send(Request::Seek(170_000));
    h.until(|e| matches!(e, Event::Status(s) if s.position_ms == 170_000));
    h.send(Request::SkipSeconds(30));
    h.until(|e| matches!(e, Event::Status(s) if s.position_ms == 179_000));
    assert_eq!(h.fake.got("LOAD").len(), 1);
    assert_eq!(h.fake.got("SEEK").len(), 6);
    assert!(h.fake.got("STOP").is_empty());
}

#[test]
fn pause_wakes_a_quiet_plex_session_before_the_next_heartbeat() {
    let h = Harness::start(Timing::default());
    h.send(load(plex_movie("movie"), None, 60_000));
    h.until(is_playing(1));
    std::thread::sleep(Duration::from_millis(350));
    let sent = Instant::now();
    h.send(Request::Pause);
    h.until(|e| matches!(e, Event::Status(s) if s.state == PlayerState::Paused));
    assert!(sent.elapsed() < Duration::from_secs(2));
}

#[test]
fn a_failed_plex_seek_reloads_once_on_the_same_receiver_and_preserves_pause() {
    for mode in ["reject-seek", "fail-seek"] {
        let h = Harness::start(Timing::default());
        h.send(load(plex_movie(mode), None, 60_000));
        h.until(is_playing(1));
        h.send(Request::Pause);
        h.until(|e| matches!(e, Event::Status(s) if s.state == PlayerState::Paused));
        h.send(Request::SkipSeconds(30));
        h.until(|e| {
            assert!(!matches!(e, Event::Lost(_) | Event::Ended { .. } | Event::Failed { .. }));
            matches!(e, Event::Status(s) if s.state == PlayerState::Paused && s.position_ms == 90_000)
        });
        let loads = h.fake.got("LOAD");
        assert_eq!(loads.len(), 2);
        assert_eq!(loads[1].body["media"], loads[0].body["media"]);
        assert_eq!(loads[1].body["autoplay"], false);
        assert_eq!(h.fake.got("LAUNCH").len(), 1);
        assert!(h.fake.got("STOP").is_empty());
        h.send(Request::Play);
        h.until(is_playing(1));
        assert_eq!(h.fake.got("PLAY")[0].body["mediaSessionId"], 2);
    }
}

#[test]
fn a_playing_plex_movie_continues_after_a_seek_error() {
    let h = Harness::start(Timing::default());
    h.send(load(plex_movie("fail-seek"), None, 60_000));
    h.until(is_playing(1));
    h.send(Request::SkipSeconds(30));
    h.until(|event| {
        assert!(!matches!(
            event,
            Event::Failed { .. } | Event::Lost(_) | Event::Ended { .. }
        ));
        matches!(event, Event::Status(s)
            if s.state == PlayerState::Playing && (90_000..92_000).contains(&s.position_ms))
    });
    assert_eq!(h.fake.got("LOAD").len(), 2);
    assert_eq!(h.fake.got("LAUNCH").len(), 1);
    h.send(Request::Pause);
    h.until(|e| matches!(e, Event::Status(s) if s.state == PlayerState::Paused));
    assert_eq!(h.fake.got("PAUSE")[0].body["mediaSessionId"], 2);
}

#[test]
fn a_failed_seek_reload_reports_failure_once_and_allows_another_movie() {
    let h = Harness::start(Timing::default());
    h.send(load(plex_movie("fail-seek-fail-reload"), None, 60_000));
    h.until(is_playing(1));
    h.send(Request::SkipSeconds(30));
    h.until(|e| matches!(e, Event::Failed { entry: 1, .. }));
    h.send(load(plex_movie("replacement"), None, 0));
    h.until(|event| {
        assert!(!matches!(
            event,
            Event::Failed { .. } | Event::Lost(_) | Event::Ended { .. }
        ));
        is_playing(1)(event)
    });
    assert_eq!(h.fake.got("LOAD").len(), 3);
    assert_eq!(h.fake.got("LAUNCH").len(), 1);
}

#[test]
fn rapid_plex_skips_combine_while_the_first_seek_is_pending() {
    let h = Harness::start(Timing::default());
    h.send(load(plex_movie("hold-seek"), None, 10_000));
    h.until(is_playing(1));
    h.send(Request::Pause);
    h.until(|e| matches!(e, Event::Status(s) if s.state == PlayerState::Paused));
    h.send(Request::SkipSeconds(30));
    h.send(Request::SkipSeconds(30));
    h.send(Request::SkipSeconds(30));
    // The volume reply proves the worker has consumed all three button presses.
    h.send(Request::Volume(0.43));
    h.until(|e| matches!(e, Event::Volume(v) if (*v - 0.43).abs() < 0.001));
    let first = h.fake.wait_for("SEEK", 1);
    let status = json!({"type":"MEDIA_STATUS", "requestId":first[0].body["requestId"],
        "status":[{"mediaSessionId":1, "playerState":"PAUSED", "currentTime":40.0}]});
    h.fake.act(Act::Raw(CastMessage::text(
        "web-1",
        msg::SENDER,
        msg::NS_MEDIA,
        status.to_string(),
    )));
    let seeks = h.fake.wait_for("SEEK", 2);
    assert_eq!(seeks[1].body["currentTime"], 100.0);
}

#[test]
fn transport_and_volume_reach_the_receiver() {
    let h = Harness::start(Timing::default());
    h.send(load(item(1, "one"), None, 0));
    h.until(is_playing(1));
    h.send(Request::Pause);
    h.until(|e| matches!(e, Event::Status(s) if s.state == PlayerState::Paused));
    assert_eq!(h.fake.got("PAUSE")[0].body["mediaSessionId"], json!(1));
    h.send(Request::Seek(90_000));
    h.until(|e| matches!(e, Event::Status(s) if s.position_ms == 90_000));
    assert_eq!(h.fake.got("SEEK")[0].body["currentTime"], json!(90.0));
    h.send(Request::Play);
    h.until(is_playing(1));
    h.send(Request::Volume(0.35));
    let volume = h.until(|e| matches!(e, Event::Volume(v) if (*v - 0.35).abs() < 0.001));
    assert!(matches!(volume, Event::Volume(_)));
    assert_eq!(h.fake.got("SET_VOLUME")[0].to, "receiver-0");
}

#[test]
fn a_station_loads_as_a_live_stream_with_no_queue() {
    let h = Harness::start(Timing::default());
    let mut station = item(1, "radio");
    station.media.live = true;
    station.media.images.clear();
    h.send(load(station, Some(item(2, "ignored")), 0));
    h.until(is_playing(1));
    let loads = h.fake.got("LOAD");
    assert_eq!(loads.len(), 1);
    assert_eq!(loads[0].body["media"]["streamType"], json!("LIVE"));
    assert!(h.fake.got("QUEUE_LOAD").is_empty());
    // A live stream has no queue to preload into.
    h.send(Request::Next {
        epoch: 1,
        next: Some(item(3, "three")),
    });
    std::thread::sleep(Duration::from_millis(150));
    assert!(h.fake.got("QUEUE_INSERT").is_empty());
}

#[test]
fn the_end_of_the_queue_and_a_refused_song_are_told() {
    let h = Harness::start(Timing::default());
    h.send(load(item(1, "one"), None, 0));
    h.until(is_playing(1));
    h.fake.act(Act::Finish);
    assert_eq!(
        h.until(|e| matches!(e, Event::Ended { .. })),
        Event::Ended { entry: 1 }
    );
    h.send(load(item(2, "bad"), None, 0));
    let failed = h.until(|e| matches!(e, Event::Failed { .. }));
    assert!(matches!(failed, Event::Failed { entry: 2, .. }));
}

#[test]
fn a_finish_with_a_song_queued_waits_for_the_receiver_to_go_on() {
    let h = Harness::start(quick());
    h.send(load(item(1, "one"), Some(item(2, "two")), 0));
    h.until(is_playing(1));
    h.fake.act(Act::Finish);
    // The receiver should start the next song; this one never does, so it ends after a while.
    assert!(h.none_within(Duration::from_millis(150), |e| matches!(
        e,
        Event::Ended { .. }
    )));
    h.until(|e| matches!(e, Event::Ended { entry: 1 }));
}

#[test]
fn a_closed_app_is_a_loss() {
    let h = Harness::start(Timing::default());
    h.send(load(item(1, "one"), None, 0));
    h.until(is_playing(1));
    h.fake.act(Act::CloseApp);
    // The status after the next beat or at once: either way the app is gone.
    assert_eq!(
        h.until(|e| matches!(e, Event::Lost(_))),
        Event::Lost(Loss::AppClosed)
    );
}

#[test]
fn another_sender_taking_over_is_a_loss() {
    let h = Harness::start(Timing::default());
    h.send(load(item(1, "one"), None, 0));
    h.until(is_playing(1));
    h.fake.act(Act::Interrupt);
    assert_eq!(
        h.until(|e| matches!(e, Event::Lost(_))),
        Event::Lost(Loss::TakenOver)
    );
}

#[test]
fn recovery_joins_the_running_item_without_a_second_load() {
    let h = Harness::start(Timing::default());
    h.send(load(item(1, "one"), None, 0));
    h.until(is_playing(1));
    h.fake.act(Act::Reconnect);
    h.until(|event| matches!(event, Event::Reconnecting));
    h.send(Request::Pause);
    h.until(|event| {
        matches!(
            event,
            Event::Status(Status {
                state: PlayerState::Paused,
                ..
            })
        )
    });
    assert_eq!(h.fake.got("LAUNCH").len(), 1);
    assert_eq!(h.fake.got("QUEUE_LOAD").len(), 1);
}

#[test]
fn changed_player_address_moves_the_verified_queue_once_and_preserves_pause() {
    let h = Harness::start(Timing::default());
    h.send(load(item(1, "one"), Some(item(2, "two")), 12000));
    h.until(is_playing(1));
    h.fake.act(Act::Reconnect);
    h.until(|event| matches!(event, Event::Reconnecting));
    h.until(is_playing(1));
    h.send(Request::Pause);
    h.until(|e| {
        matches!(
            e,
            Event::Status(Status {
                state: PlayerState::Paused,
                ..
            })
        )
    });
    h.send(Request::Rebind {
        epoch: 1,
        entry: 1,
        old: "10.0.0.2:5000".parse().unwrap(),
        new: "10.0.0.7:6100".parse().unwrap(),
    });
    let loads = h.fake.wait_for("QUEUE_LOAD", 2);
    let items = &loads[1].body["items"];
    assert_eq!(
        items[0]["media"]["contentId"],
        "http://10.0.0.7:6100/tok/one.mp3"
    );
    assert_eq!(
        items[1]["media"]["contentId"],
        "http://10.0.0.7:6100/tok/two.mp3"
    );
    assert_eq!(items[0]["autoplay"], false);
    assert!(loads[1].body["currentTime"].as_f64().unwrap() >= 12.);
    assert_eq!(h.fake.got("LAUNCH").len(), 1);
}

#[test]
fn another_senders_media_is_left_alone_after_a_reconnect() {
    let h = Harness::start(Timing::default());
    h.send(load(item(1, "one"), None, 0));
    h.until(is_playing(1));
    h.fake.act(Act::ReplaceMedia);
    h.until(|event| matches!(event, Event::Reconnecting));
    h.send(Request::Pause);
    assert_eq!(
        h.until(|e| matches!(e, Event::Lost(_))),
        Event::Lost(Loss::TakenOver)
    );
    assert!(h.fake.got("PAUSE").is_empty());
    assert!(h.fake.got("STOP").is_empty());
    assert_eq!(h.fake.got("QUEUE_LOAD").len(), 1);
}

#[test]
fn closing_during_recovery_cancels_the_old_session() {
    let h = Harness::start(Timing::default());
    h.send(load(item(1, "one"), None, 0));
    h.until(is_playing(1));
    h.fake.act(Act::Drop);
    h.until(|event| matches!(event, Event::Reconnecting));
    h.send(Request::Close { stop_app: true });
    let other = Fake::start();
    h.send(Request::Open {
        receiver_id: String::new(),
        epoch: 1,
        address: other.address,
    });
    h.send(load(item(2, "two"), None, 0));
    h.until(is_playing(2));
    assert_eq!(other.got("QUEUE_LOAD").len(), 1);
}

#[test]
fn a_broken_connection_is_a_loss_after_retries() {
    let h = Harness::start(quick());
    h.send(load(item(1, "one"), None, 0));
    h.until(is_playing(1));
    h.fake.act(Act::Drop);
    let lost = h.until(|e| matches!(e, Event::Lost(_)));
    assert!(
        matches!(lost, Event::Lost(Loss::Disconnected(_))),
        "{lost:?}"
    );
}

#[test]
fn three_missed_heartbeats_drop_the_receiver() {
    let h = Harness::start(quick());
    h.send(load(item(1, "one"), None, 0));
    h.until(is_playing(1));
    h.fake.act(Act::Silent);
    let started = Instant::now();
    assert_eq!(
        h.until(|e| matches!(e, Event::Lost(_))),
        Event::Lost(Loss::Unreachable)
    );
    // Three beats of 60 ms went unanswered, so not at once and not much later.
    assert!(
        started.elapsed() >= Duration::from_millis(120),
        "{:?}",
        started.elapsed()
    );
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[test]
fn the_receiver_pinging_the_player_is_answered() {
    let h = Harness::start(Timing::default());
    h.send(load(item(1, "one"), None, 0));
    h.until(is_playing(1));
    let ping = CastMessage::text(msg::RECEIVER, msg::SENDER, msg::NS_HEARTBEAT, msg::ping());
    h.fake.act(Act::Raw(ping));
    let pongs = h.fake.wait_for("PONG", 1);
    assert_eq!(pongs.len(), 1);
    assert_eq!(pongs[0].namespace, msg::NS_HEARTBEAT);
}

#[test]
fn an_unreachable_receiver_says_so_and_a_new_open_starts_again() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let dead = listener.local_addr().unwrap();
    drop(listener);
    let (requests, rx) = super::request_channel();
    let (tx, replies) = channel();
    let worker = Worker {
        requests: rx,
        replies: tx,
        timing: Timing::default(),
    };
    let thread = std::thread::spawn(move || worker.run());
    requests
        .send(Request::Open {
            receiver_id: String::new(),
            epoch: 4,
            address: dead,
        })
        .unwrap();
    let reply = replies.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(reply.epoch, 4);
    assert!(
        matches!(reply.event, Event::Lost(Loss::Refused(_))),
        "{:?}",
        reply.event
    );
    // A command with no session open is ignored.
    requests.send(Request::Pause).unwrap();
    let fake = Fake::start();
    requests
        .send(Request::Open {
            receiver_id: String::new(),
            epoch: 5,
            address: fake.address,
        })
        .unwrap();
    requests.send(load(item(1, "one"), None, 0)).unwrap();
    // The load carries the old epoch (1): the new session ignores it.
    std::thread::sleep(Duration::from_millis(300));
    assert!(fake.got("LAUNCH").is_empty());
    drop(requests);
    assert!(thread.join().is_ok());
}

#[test]
fn leaving_can_end_the_receivers_player() {
    let h = Harness::start(Timing::default());
    h.send(load(item(1, "one"), None, 0));
    h.until(is_playing(1));
    h.send(Request::Close { stop_app: true });
    let stops = h.fake.wait_for("STOP", 1);
    assert_eq!(stops[0].body["sessionId"], json!("sess-1"));
    assert_eq!(stops[0].namespace, msg::NS_RECEIVER);
    let closes = h.fake.wait_for("CLOSE", 1);
    assert!(!closes.is_empty());
}

fn audit_status(h: &Harness, status: Value) {
    h.fake.act(Act::Raw(CastMessage::text(
        "web-1",
        msg::SENDER,
        msg::NS_MEDIA,
        json!({"type":"MEDIA_STATUS","requestId":0,"status":[status]}).to_string(),
    )));
}
#[test]
fn audit_missing_clock() {
    let h = Harness::start(Timing::default());
    h.send(load(item(1, "book"), None, 90_000));
    h.until(is_playing(1));
    audit_status(&h, json!({"mediaSessionId":1,"playerState":"PAUSED"}));
    let Event::Status(s) =
        h.until(|e| matches!(e,Event::Status(s) if s.state==PlayerState::Paused))
    else {
        panic!()
    };
    assert!(s.position_ms >= 90_000, "paused at {}", s.position_ms);
    assert_eq!(s.reported_ms, None);
    audit_status(&h, json!({"mediaSessionId":1,"playerState":"PLAYING"}));
    assert!(matches!(
        h.until(is_playing(1)),
        Event::Status(Status {
            reported_ms: None,
            ..
        })
    ));
}
#[test]
fn audit_cancelled() {
    let h = Harness::start(Timing::default());
    h.send(load(plex_movie("a"), None, 42_000));
    h.until(is_playing(1));
    audit_status(
        &h,
        json!({"mediaSessionId":1,"playerState":"IDLE","idleReason":"CANCELLED"}),
    );
    assert!(
        !h.none_within(Duration::from_millis(450), |e| matches!(
            e,
            Event::Stopped { entry: 1 }
        )),
        "no terminal event"
    );
}
#[test]
fn audit_other_content() {
    let h = Harness::start(Timing::default());
    h.send(load(item(1, "book"), Some(item(2, "book2")), 0));
    h.until(is_playing(1));
    audit_status(
        &h,
        json!({"mediaSessionId":1,"currentItemId":99,"playerState":"PLAYING","media":{"contentId":"http://other.example/unrelated"},"currentTime":23}),
    );
    h.until(|e| matches!(e, Event::Lost(Loss::TakenOver)));
}
#[test]
fn audit_seek_ack() {
    let h = Harness::start(Timing::default());
    h.send(load(plex_movie("hold-seek"), None, 60_000));
    h.until(is_playing(1));
    h.send(Request::Seek(120_000));
    let id = h.fake.wait_for("SEEK", 1)[0].body["requestId"]
        .as_u64()
        .unwrap();
    h.fake.act(Act::Raw(CastMessage::text("web-1",msg::SENDER,msg::NS_MEDIA,json!({"type":"MEDIA_STATUS","requestId":id,"status":[{"mediaSessionId":1,"playerState":"PLAYING","currentTime":60.0}]}).to_string())));
    assert!(
        h.none_within(
            Duration::from_millis(450),
            |e| matches!(e,Event::Status(s) if s.position_ms==60_000)
        ),
        "accepted pre-seek position"
    );
}
#[test]
fn audit_seek_loading() {
    let h = Harness::start(Timing::default());
    h.send(load(plex_movie("hold-seek"), None, 60_000));
    h.until(is_playing(1));
    h.send(Request::Seek(120_000));
    h.fake.wait_for("SEEK", 1);
    audit_status(
        &h,
        json!({"mediaSessionId":1,"playerState":"IDLE","extendedStatus":{"playerState":"LOADING"}}),
    );
    audit_status(
        &h,
        json!({"mediaSessionId":1,"playerState":"IDLE","idleReason":"ERROR"}),
    );
    assert!(
        h.none_within(Duration::from_millis(450), |e| matches!(
            e,
            Event::Failed { .. }
        )),
        "lost seek recovery"
    );
    assert_eq!(h.fake.got("LOAD").len(), 2);
}

#[test]
fn audit_playback_rate() {
    let h = Harness::start(Timing::default());
    h.send(load(plex_movie("double"), None, 30_000));
    h.until(is_playing(1));
    audit_status(
        &h,
        json!({"mediaSessionId":1,"playerState":"PLAYING","currentTime":40.0,"playbackRate":2.0}),
    );
    h.until(|e| matches!(e,Event::Status(s) if s.position_ms==40_000));
    std::thread::sleep(Duration::from_millis(1000));
    h.send(Request::SkipSeconds(30));
    let target = h.fake.wait_for("SEEK", 1)[0].body["currentTime"]
        .as_f64()
        .unwrap();
    assert!((71.75..72.75).contains(&target), "target {target}");
}
#[test]
fn releasing_clockless_radio_leaves_the_receiver_playing() {
    let h = Harness::start(Timing::default());
    let mut station = item(1, "radio");
    station.media.live = true;
    station.media.duration_ms = 0;
    h.send(load(station, None, 0));
    h.until(is_playing(1));
    h.send(Request::Release { epoch: 1 });
    h.fake.wait_for("CLOSE", 1);
    assert!(h.fake.got("PAUSE").is_empty());
    assert!(h.fake.got("STOP").is_empty());
}

#[test]
fn transport_result_correlates_with_the_requested_pause() {
    for (path, accepted) in [("normal", true), ("reject-transport", false)] {
        let h = Harness::start(Timing::default());
        h.send(load(plex_movie(path), None, 30_000));
        h.until(is_playing(1));
        h.send(Request::Transport {
            epoch: 1,
            revision: 42,
            playing: false,
        });
        let result = h.until(|e| matches!(e, Event::Transport { .. }));
        assert_eq!(
            result,
            Event::Transport {
                revision: 42,
                playing: false,
                accepted
            }
        );
    }
}

#[test]
fn audit_buffering_after_pause() {
    let h = Harness::start(Timing::default());
    h.send(load(plex_movie("reject-seek"), None, 30_000));
    h.until(is_playing(1));
    h.send(Request::Pause);
    h.until(|e| matches!(e,Event::Status(s) if s.state==PlayerState::Paused));
    audit_status(
        &h,
        json!({"mediaSessionId":1,"playerState":"BUFFERING","currentTime":30.0}),
    );
    h.until(|e| matches!(e,Event::Status(s) if s.state==PlayerState::Buffering));
    h.send(Request::Seek(45_000));
    assert_eq!(h.fake.wait_for("LOAD", 2)[1].body["autoplay"], false);
}
#[test]
fn audit_wrong_seek_capability() {
    let h = Harness::start(Timing::default());
    h.send(load(plex_movie("normal"), None, 30_000));
    h.until(is_playing(1));
    audit_status(
        &h,
        json!({"mediaSessionId":1,"playerState":"PLAYING","currentTime":33.0,"supportedMediaCommands":1}),
    );
    h.until(|e| matches!(e,Event::Status(s) if s.position_ms==33_000));
    h.send(Request::Seek(90_000));
    h.send(Request::Pause);
    h.fake.wait_for("PAUSE", 1);
    assert!(
        h.fake.got("SEEK").is_empty(),
        "sent SEEK despite pause-only mask"
    );
}

#[test]
fn receiver_fetches_audio_and_cover_and_updates_chapter_without_reload() {
    use crate::cast_http::{Served, Server, Source, COVER};
    let server = Server::start(std::net::Ipv4Addr::LOCALHOST).unwrap();
    let mut book = item(1, "loopback-fetch");
    let audio = Served {
        source: Source::Generated {
            len: 5,
            open: Arc::new(|start, _| {
                Ok(Box::new(std::io::Cursor::new(&b"AUDIO"[start as usize..])))
            }),
        },
        playable: crate::cast_formats::playable_of("audio/mpeg"),
    };
    let cover = Served::cover(1, || Some(vec![1, 2, 3, 255]));
    book.media.images = vec![server.url(COVER | 1, &cover.playable)];
    book.media.url = server.url(1, &audio.playable);
    server.add(1, audio);
    server.add(COVER | 1, cover);
    let h = Harness::start(Timing::default());
    h.send(load(book, None, 0));
    h.until(is_playing(1));
    h.send(Request::Chapter {
        entry: 1,
        epoch: 1,
        title: "Chapter 2".into(),
    });
    let sent = h.fake.wait_for("QUEUE_UPDATE", 1);
    assert_eq!(
        sent[0].body["items"][0]["media"]["metadata"]["title"],
        "Chapter 2"
    );
    assert_eq!(h.fake.got("QUEUE_LOAD").len(), 1);
}

#[test]
fn book_rate_is_sent_after_loading_and_restored_after_rejected_seek() {
    let h = Harness::start(Timing::default());
    h.send(load(item(1, "reject-seek"), None, 10000));
    h.send(Request::Rate(1.5));
    h.until(is_playing(1));
    let rates = h.fake.wait_for("SET_PLAYBACK_RATE", 1);
    assert_eq!(rates[0].body["playbackRate"], 1.5);
    h.send(Request::Seek(60000));
    let rates = h.fake.wait_for("SET_PLAYBACK_RATE", 2);
    assert_eq!(rates[1].body["mediaSessionId"], 2);
    assert_eq!(rates[1].body["playbackRate"], 1.5);
}

#[test]
fn rejected_insert_rebuilds_queue_once() {
    let h = Harness::start(Timing::default());
    h.send(load(item(1, "first"), None, 5000));
    h.until(is_playing(1));
    h.send(Request::Next {
        epoch: 1,
        next: Some(item(2, "reject-insert")),
    });
    let loads = h.fake.wait_for("QUEUE_LOAD", 2);
    assert_eq!(items_of(&loads[1].body).len(), 2);
    h.until(is_playing(1));
    assert_eq!(h.fake.got("QUEUE_INSERT").len(), 1);
}

#[test]
fn lost_insert_reply_reconciles_only_after_verified_rejoin() {
    let h = Harness::start(Timing::default());
    h.send(load(item(1, "book"), None, 54000));
    h.until(is_playing(1));
    h.send(Request::Pause);
    h.until(|e| matches!(e,Event::Status(s) if s.state==PlayerState::Paused));
    h.send(Request::Next {
        epoch: 1,
        next: Some(item(2, "lost-insert")),
    });
    h.fake.wait_for("QUEUE_INSERT", 1);
    h.fake.act(Act::Reconnect);
    h.until(|e| matches!(e, Event::Reconnecting));
    let loads = h.fake.wait_for("QUEUE_LOAD", 2);
    let items = &loads[1].body["items"];
    assert_eq!(items[0]["autoplay"], false);
    assert_eq!(loads[1].body["currentTime"], 54.0);
    assert_eq!(items_of(&loads[1].body).len(), 2);
    assert_eq!(h.fake.got("QUEUE_INSERT").len(), 1);
}

#[test]
fn empty_status_requires_confirmation_and_stops_only_once() {
    let h = Harness::start(Timing::default());
    h.send(load(item(1, "book"), None, 54000));
    h.until(is_playing(1));
    let empty = || {
        h.fake.act(Act::Raw(CastMessage::text(
            "web-1",
            msg::SENDER,
            msg::NS_MEDIA,
            json!({"type":"MEDIA_STATUS","status":[]}).to_string(),
        )))
    };
    empty();
    audit_status(
        &h,
        json!({"mediaSessionId":1,"playerState":"PLAYING","currentTime":55}),
    );
    h.until(is_playing(1));
    empty();
    assert!(h.none_within(Duration::from_millis(160), |e| matches!(
        e,
        Event::Stopped { .. }
    )));
    empty();
    h.until(|e| matches!(e, Event::Stopped { entry: 1 }));
    empty();
    assert!(h.none_within(Duration::from_millis(160), |e| matches!(
        e,
        Event::Stopped { .. } | Event::Ended { .. }
    )));
}

#[test]
fn music_photos_and_video_share_one_receiver_app() {
    let h = Harness::start(Timing::default());
    h.send(load(item(1, "song"), None, 0));
    h.until(is_playing(1));
    for (entry, mime) in [(2, "image/jpeg"), (3, "image/webp"), (4, "video/mp4")] {
        let mut asset = item(entry, "asset");
        asset.media.content_type = mime.into();
        asset.media.url = format!("http://10.0.0.2:5000/test/{entry}");
        asset.media.duration_ms = 0;
        h.send(load(asset, None, 0));
        h.until(is_playing(entry));
    }
    assert_eq!(h.fake.got("LAUNCH").len(), 1);
    assert_eq!(h.fake.got("QUEUE_LOAD").len(), 1);
    let loads = h.fake.got("LOAD");
    assert_eq!(loads.len(), 3);
    for load in &loads[..2] {
        let message = &load.body;
        assert_eq!(message["media"]["metadata"]["metadataType"], 4);
        assert_eq!(message["media"]["streamType"], "NONE");
        assert!(message.get("currentTime").is_none());
    }
}
#[test]
fn resume_is_only_for_the_first_play() {
    let h = Harness::start(Timing::default());
    h.send(load(item(1, "book"), None, 42000));
    h.until(is_playing(1));
    let q = &h.fake.got("QUEUE_LOAD")[0].body;
    assert_eq!(
        (&q["currentTime"], &q["items"][0]["startTime"]),
        (&json!(42.0), &json!(0.0))
    );
}
#[test]
fn queue_repair_keeps_pending_seek() {
    let h = Harness::start(Timing::default());
    h.send(load(item(1, "hold-seek"), None, 10000));
    h.until(is_playing(1));
    h.send(Request::Seek(90000));
    h.fake.wait_for("SEEK", 1);
    h.send(Request::Next {
        epoch: 1,
        next: Some(item(2, "reject-insert")),
    });
    let q = &h.fake.wait_for("QUEUE_LOAD", 2)[1].body;
    let start = q["currentTime"]
        .as_f64()
        .or(q["items"][0]["startTime"].as_f64())
        .unwrap();
    assert!(start >= 89., "resumed at {start}");
}
#[test]
fn skip_is_ignored_for_still_images() {
    let h = Harness::start(Timing::default());
    let mut p = item(1, "photo");
    p.media.content_type = "image/jpeg".into();
    p.media.duration_ms = 0;
    h.send(load(p, None, 0));
    h.until(is_playing(1));
    h.send(Request::SkipSeconds(30));
    h.send(Request::Pause);
    h.fake.wait_for("PAUSE", 1);
    assert!(h.fake.got("SEEK").is_empty());
}
#[test]
fn pause_only_receiver_gets_no_rate_command() {
    let h = Harness::start(Timing::default());
    h.send(load(item(1, "book"), None, 0));
    h.until(is_playing(1));
    audit_status(
        &h,
        json!({"mediaSessionId":1,"playerState":"PLAYING","currentTime":33.0,"supportedMediaCommands":1}),
    );
    h.until(|e| matches!(e,Event::Status(s) if s.position_ms==33000));
    h.send(Request::Rate(1.5));
    h.send(Request::Pause);
    h.fake.wait_for("PAUSE", 1);
    assert!(h.fake.got("SET_PLAYBACK_RATE").is_empty());
}
