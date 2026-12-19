//! An AirPlay 2 receiver in the test: the pairing of a HomeKit accessory, and an RTSP server
//! that speaks it (plain until paired, then in encrypted frames) with UDP sockets for audio and
//! control on 127.0.0.1. The sender talks to it as to a real one.

use super::bplist::{self, Value};
use super::channel::{Keys, Opener, Sealer};
use super::crypto::{self, Curve, Identity};
use super::pairing::{self, Pairing, Peer};
use super::session::{PinSession, Target};
use super::srp;
use super::tlv8::{kind, Tlv};
use super::{connect, Error};
use crate::raop::{alac, Stream};
use openssl::hash::MessageDigest;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const USER: &str = "Pair-Setup";

/// The receiver's side of HomeKit pairing, with no network under it.
struct Accessory {
    pin: String,
    identity: Identity,
    id: Vec<u8>,
    salt: Vec<u8>,
    server: Option<srp::Server>,
    key: Vec<u8>,
    /// The sender this accessory has paired with (its Ed25519 key and name).
    controller: Option<([u8; 32], Vec<u8>)>,
    verifying: Option<Verifying>,
    /// The secret agreed by a transient setup or a verify.
    secret: Option<Vec<u8>>,
    hkp: Vec<String>,
    flags: Vec<Vec<u8>>,
    /// Answer the first message with this error code.
    refuse: Option<u8>,
}

struct Verifying {
    ours: [u8; 32],
    theirs: Vec<u8>,
    shared: Vec<u8>,
    key: [u8; 32],
}

fn error_tlv(state: u8, code: u8) -> Vec<u8> {
    Tlv::new()
        .with(kind::STATE, &[state])
        .with(kind::ERROR, &[code])
        .encode()
}

impl Accessory {
    fn new(pin: &str, seed: u8) -> Accessory {
        Accessory {
            pin: pin.to_owned(),
            identity: Identity::from_seed(&[seed; 32]).unwrap(),
            id: b"AA:BB:CC:DD:EE:FF".to_vec(),
            salt: vec![0x5a; 16],
            server: None,
            key: Vec::new(),
            controller: None,
            verifying: None,
            secret: None,
            hkp: Vec::new(),
            flags: Vec::new(),
            refuse: None,
        }
    }

    fn handle(&mut self, path: &str, body: &[u8]) -> Vec<u8> {
        let tlv = Tlv::decode(body).unwrap();
        let state = tlv.get(kind::STATE).unwrap()[0];
        match (path, state) {
            ("/pair-setup", 1) => self.setup_m1(&tlv),
            ("/pair-setup", 3) => self.setup_m3(&tlv),
            ("/pair-setup", 5) => self.setup_m5(&tlv),
            ("/pair-verify", 1) => self.verify_m1(&tlv),
            ("/pair-verify", 3) => self.verify_m3(&tlv),
            _ => error_tlv(state + 1, 1),
        }
    }

    fn setup_m1(&mut self, tlv: &Tlv) -> Vec<u8> {
        if let Some(code) = self.refuse {
            return error_tlv(2, code);
        }
        if let Some(flags) = tlv.get(kind::FLAGS) {
            self.flags.push(flags.to_vec());
        }
        let server = srp::Server::new(
            srp::Group::homekit().unwrap(),
            MessageDigest::sha512(),
            USER,
            &self.pin,
            &self.salt,
            &crypto::random(32).unwrap(),
        )
        .unwrap();
        let answer = Tlv::new()
            .with(kind::STATE, &[2])
            .with(kind::PUBLIC_KEY, &server.public())
            .with(kind::SALT, &self.salt);
        self.server = Some(server);
        answer.encode()
    }

    fn setup_m3(&mut self, tlv: &Tlv) -> Vec<u8> {
        let a_pub = tlv.get(kind::PUBLIC_KEY).unwrap();
        let proof = tlv.get(kind::PROOF).unwrap();
        let server = self.server.as_ref().unwrap();
        let (m1, m2, key) = server.expected(USER, &self.salt, a_pub).unwrap();
        if m1 != proof {
            return error_tlv(4, 2);
        }
        self.key = key.clone();
        if !self.flags.is_empty() {
            self.secret = Some(key);
        }
        Tlv::new()
            .with(kind::STATE, &[4])
            .with(kind::PROOF, &m2)
            .encode()
    }

    fn setup_m5(&mut self, tlv: &Tlv) -> Vec<u8> {
        let key = crypto::derive_key(
            &self.key,
            "Pair-Setup-Encrypt-Salt",
            "Pair-Setup-Encrypt-Info",
        )
        .unwrap();
        let plain = crypto::open(
            &key,
            &crypto::label_nonce(b"PS-Msg05"),
            &[],
            tlv.get(kind::ENCRYPTED_DATA).unwrap(),
        )
        .unwrap();
        let inner = Tlv::decode(&plain).unwrap();
        let (id, public, signature) = (
            inner.get(kind::IDENTIFIER).unwrap(),
            inner.get(kind::PUBLIC_KEY).unwrap(),
            inner.get(kind::SIGNATURE).unwrap(),
        );
        let sign = crypto::derive_key(
            &self.key,
            "Pair-Setup-Controller-Sign-Salt",
            "Pair-Setup-Controller-Sign-Info",
        )
        .unwrap();
        let signed = [sign.as_slice(), id, public].concat();
        if !crypto::verify(public, &signed, signature) {
            return error_tlv(6, 2);
        }
        self.controller = Some((<[u8; 32]>::try_from(public).unwrap(), id.to_vec()));
        let accessory_key = crypto::derive_key(
            &self.key,
            "Pair-Setup-Accessory-Sign-Salt",
            "Pair-Setup-Accessory-Sign-Info",
        )
        .unwrap();
        let mine = self.identity.public().unwrap();
        let signed = [accessory_key.as_slice(), &self.id, &mine].concat();
        let inner = Tlv::new()
            .with(kind::IDENTIFIER, &self.id)
            .with(kind::PUBLIC_KEY, &mine)
            .with(kind::SIGNATURE, &self.identity.sign(&signed).unwrap());
        let sealed = crypto::seal(
            &key,
            &crypto::label_nonce(b"PS-Msg06"),
            &[],
            &inner.encode(),
        )
        .unwrap();
        Tlv::new()
            .with(kind::STATE, &[6])
            .with(kind::ENCRYPTED_DATA, &sealed)
            .encode()
    }

    fn verify_m1(&mut self, tlv: &Tlv) -> Vec<u8> {
        let theirs = tlv.get(kind::PUBLIC_KEY).unwrap().to_vec();
        let curve = Curve::generate().unwrap();
        let ours = curve.public().unwrap();
        let shared = curve.shared(&theirs).unwrap();
        let key = crypto::derive_key(
            &shared,
            "Pair-Verify-Encrypt-Salt",
            "Pair-Verify-Encrypt-Info",
        )
        .unwrap();
        let signed = [ours.as_slice(), &self.id, &theirs].concat();
        let inner = Tlv::new()
            .with(kind::IDENTIFIER, &self.id)
            .with(kind::SIGNATURE, &self.identity.sign(&signed).unwrap());
        let sealed = crypto::seal(
            &key,
            &crypto::label_nonce(b"PV-Msg02"),
            &[],
            &inner.encode(),
        )
        .unwrap();
        self.verifying = Some(Verifying {
            ours,
            theirs,
            shared,
            key,
        });
        Tlv::new()
            .with(kind::STATE, &[2])
            .with(kind::PUBLIC_KEY, &ours)
            .with(kind::ENCRYPTED_DATA, &sealed)
            .encode()
    }

    fn verify_m3(&mut self, tlv: &Tlv) -> Vec<u8> {
        let v = self.verifying.take().unwrap();
        let Some(plain) = crypto::open(
            &v.key,
            &crypto::label_nonce(b"PV-Msg03"),
            &[],
            tlv.get(kind::ENCRYPTED_DATA).unwrap(),
        ) else {
            return error_tlv(4, 2);
        };
        let inner = Tlv::decode(&plain).unwrap();
        let (id, signature) = (
            inner.get(kind::IDENTIFIER).unwrap(),
            inner.get(kind::SIGNATURE).unwrap(),
        );
        let known = self
            .controller
            .as_ref()
            .filter(|(_, name)| name.as_slice() == id);
        let signed = [v.theirs.as_slice(), id, &v.ours].concat();
        match known {
            Some((public, _)) if crypto::verify(public, &signed, signature) => {
                self.secret = Some(v.shared);
                Tlv::new().with(kind::STATE, &[4]).encode()
            }
            _ => error_tlv(4, 2),
        }
    }
}

impl Peer for Accessory {
    fn post(&mut self, path: &str, hkp: &str, body: &[u8]) -> Result<Vec<u8>, Error> {
        self.hkp.push(hkp.to_owned());
        Ok(self.handle(path, body))
    }
}

/// A pairing made by PIN setup with a fresh accessory, and that accessory.
fn paired() -> (Pairing, Accessory) {
    let mut accessory = Accessory::new("1234", 7);
    let pairing = pairing::setup_pin(&mut accessory, "1234").unwrap();
    (pairing, accessory)
}

#[test]
fn transient_pairing_leaves_both_sides_the_srp_key() {
    let mut accessory = Accessory::new("3939", 7);
    let secret = pairing::setup_transient(&mut accessory).unwrap();
    assert_eq!(secret.len(), 64);
    assert_eq!(accessory.secret.as_deref(), Some(secret.as_slice()));
    assert_eq!(accessory.flags, vec![vec![0x10]]);
    assert!(accessory.hkp.iter().all(|h| h == "4"));
    assert_eq!(accessory.hkp.len(), 2);
}

#[test]
fn a_receiver_with_another_code_is_a_wrong_code() {
    let mut accessory = Accessory::new("1234", 7);
    assert_eq!(
        pairing::setup_transient(&mut accessory).err(),
        Some(Error::WrongPin)
    );
    let mut accessory = Accessory::new("1234", 7);
    assert_eq!(
        pairing::setup_pin(&mut accessory, "4321").err(),
        Some(Error::WrongPin)
    );
}

#[test]
fn errors_from_the_receiver_have_their_own_words() {
    for (code, want) in [
        (3, Error::Busy),
        (5, Error::Busy),
        (7, Error::Busy),
        (6, Error::PairingRefused),
        (4, Error::PairingRefused),
    ] {
        let mut accessory = Accessory::new("1234", 7);
        accessory.refuse = Some(code);
        assert_eq!(
            pairing::setup_pin(&mut accessory, "1234").err(),
            Some(want),
            "error code {code}"
        );
    }
}

#[test]
fn pin_pairing_leaves_each_side_the_others_key() {
    let (pairing, accessory) = paired();
    assert!(accessory.hkp.iter().all(|h| h == "3"));
    assert_eq!(accessory.hkp.len(), 3);
    assert_eq!(
        pairing.accessory_public,
        accessory.identity.public().unwrap()
    );
    assert_eq!(pairing.accessory_id, accessory.id);
    let (public, name) = accessory.controller.clone().unwrap();
    assert_eq!(name, pairing.identifier.as_bytes());
    assert_eq!(
        public,
        Identity::from_seed(&pairing.seed)
            .unwrap()
            .public()
            .unwrap()
    );
    assert_eq!(pairing.identifier.len(), 36);
}

#[test]
fn pair_verify_agrees_a_secret_with_a_receiver_that_knows_us() {
    let (pairing, mut accessory) = paired();
    let secret = pairing::verify(&mut accessory, &pairing).unwrap();
    assert_eq!(secret.len(), 32);
    assert_eq!(accessory.secret.as_deref(), Some(secret.as_slice()));
    // A second session agrees a different secret.
    let again = pairing::verify(&mut accessory, &pairing).unwrap();
    assert_ne!(again, secret);
}

#[test]
fn pair_verify_refuses_another_receiver_and_a_receiver_that_forgot_us() {
    let (pairing, _) = paired();
    let mut impostor = Accessory::new("1234", 9);
    impostor.controller = Some((
        Identity::from_seed(&pairing.seed)
            .unwrap()
            .public()
            .unwrap(),
        pairing.identifier.as_bytes().to_vec(),
    ));
    assert_eq!(
        pairing::verify(&mut impostor, &pairing).err(),
        Some(Error::Unpaired)
    );
    let mut forgetful = Accessory::new("1234", 7);
    assert_eq!(
        pairing::verify(&mut forgetful, &pairing).err(),
        Some(Error::Unpaired)
    );
}

#[test]
fn an_audio_packet_is_the_header_the_sealed_frame_the_tag_and_the_nonce() {
    let key = [0x42u8; 32];
    let frame = alac::verbatim(&vec![9u8; alac::PCM_BYTES]).unwrap();
    let mut packet = crate::raop::rtp::audio(true, 7, 0x0102_0304, 0xa1a2_a3a4, &[]);
    let tail = crypto::seal_audio(&key, 5, &packet, &frame).unwrap();
    packet.extend_from_slice(&tail);
    assert_eq!(packet.len(), 12 + frame.len() + 16 + 8);
    assert_eq!(&packet[..4], &[0x80, 0xe0, 0, 7]);
    // The nonce is the last eight bytes, after four zero bytes.
    assert_eq!(&packet[packet.len() - 8..], &5u64.to_le_bytes());
    assert_eq!(crypto::open_audio(&key, &packet), Some(frame.clone()));
    // The timestamp and SSRC (bytes 4 to 12) are authenticated; the sequence number is not.
    let mut moved = packet.clone();
    moved[5] ^= 1;
    assert_eq!(crypto::open_audio(&key, &moved), None);
    let mut renumbered = packet.clone();
    renumbered[3] ^= 1;
    assert_eq!(crypto::open_audio(&key, &renumbered), Some(frame));
    assert_eq!(crypto::open_audio(&[0u8; 32], &packet), None);
}

/// One request the receiver saw.
#[derive(Clone, Debug)]
struct Seen {
    conn: usize,
    method: String,
    protocol: String,
    uri: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    fn plist(&self) -> Value {
        bplist::decode(&self.body).unwrap()
    }

    /// The method, and the path unless it is the session's URI.
    fn name(&self) -> String {
        if self.uri.starts_with("rtsp://") {
            self.method.clone()
        } else {
            format!("{} {}", self.method, self.uri)
        }
    }
}

#[derive(Clone)]
struct Config {
    pin: String,
    /// Offer transient pairing (feature bit 48).
    transient: bool,
    /// The sender this receiver is already paired with.
    controller: Option<([u8; 32], Vec<u8>)>,
    /// Refuse a SETUP that asks for NTP timing.
    refuse_ntp: bool,
    setup_error: Option<u16>,
    video_v2: bool,
    play_404: bool,
    no_events: bool,
    reject_flush: bool,
    decline_queue: bool,
    photo_status: u16,
    cache_miss: bool,
    feedback_status: u16,
    screen_port: Option<u16>,
    volume_status: u16,
    info_status: u16,
    reject_image: bool,
    finish: Option<bool>,
    sparse: bool,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            pin: "3939".into(),
            transient: true,
            controller: None,
            refuse_ntp: false,
            setup_error: None,
            video_v2: false,
            play_404: false,
            no_events: false,
            reject_flush: false,
            decline_queue: false,
            photo_status: 200,
            cache_miss: false,
            feedback_status: 200,
            screen_port: None,
            volume_status: 200,
            info_status: 200,
            reject_image: false,
            finish: None,
            sparse: false,
        }
    }
}

struct Receiver {
    port: u16,
    seen: Arc<Mutex<Vec<Seen>>>,
    audio: Arc<Mutex<Vec<Vec<u8>>>>,
    control: Arc<Mutex<Vec<Vec<u8>>>>,
    /// The key the stream's SETUP gave.
    shk: Arc<Mutex<Option<[u8; 32]>>>,
    done: Arc<AtomicBool>,
}

impl Drop for Receiver {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Release);
    }
}

fn collect(socket: UdpSocket, into: Arc<Mutex<Vec<Vec<u8>>>>, done: Arc<AtomicBool>) {
    let _ = socket.set_read_timeout(Some(Duration::from_millis(50)));
    thread::spawn(move || {
        let mut buffer = [0u8; 2048];
        while !done.load(Ordering::Acquire) {
            if let Ok(length) = socket.recv(&mut buffer) {
                into.lock().unwrap().push(buffer[..length].to_vec());
            }
        }
    });
}

fn read_request(reader: &mut impl BufRead, conn: usize) -> Option<Seen> {
    let mut line = String::new();
    if reader.read_line(&mut line).ok()? == 0 {
        return None;
    }
    let mut parts = line.split(' ');
    let method = parts.next()?.to_owned();
    let uri = parts.next()?.to_owned();
    let protocol = parts.next()?.trim().to_owned();
    let mut headers = Vec::new();
    loop {
        line.clear();
        reader.read_line(&mut line).ok()?;
        let text = line.trim_end();
        if text.is_empty() {
            break;
        }
        let (name, value) = text.split_once(':')?;
        headers.push((name.trim().to_owned(), value.trim().to_owned()));
    }
    let length = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    Some(Seen {
        conn,
        method,
        protocol,
        uri,
        headers,
        body,
    })
}

fn respond(writer: &mut dyn Write, cseq: &str, status: u16, body: &[u8]) -> bool {
    let mut bytes = format!("RTSP/1.0 {status} X\r\nCSeq: {cseq}\r\n").into_bytes();
    if !body.is_empty() {
        bytes.extend_from_slice(
            format!(
                "Content-Type: application/octet-stream\r\nContent-Length: {}\r\n",
                body.len()
            )
            .as_bytes(),
        );
    }
    bytes.extend_from_slice(b"\r\n");
    bytes.extend_from_slice(body);
    writer.write_all(&bytes).is_ok()
}

#[derive(Clone, Copy)]
struct Ports {
    data: u16,
    control: u16,
    timing: u16,
}

fn info_plist(config: &Config) -> Vec<u8> {
    let features: i64 = if config.transient {
        1 << 48 | 1 << 41
    } else {
        1 << 46 | 1 << 41
    };
    bplist::encode(&Value::dict(vec![
        (
            "features",
            Value::Int(features | (i64::from(config.video_v2 && !config.sparse) << 49)),
        ),
        ("statusFlags", Value::Int(4)),
        (
            "deviceID",
            Value::text(if config.sparse {
                ""
            } else {
                "AA:BB:CC:DD:EE:FF"
            }),
        ),
        ("name", Value::text("Test")),
        ("model", Value::text("Fake1,1")),
        ("pi", Value::text("0000")),
    ]))
}

/// A paired speaker may wait for a clock reply before accepting the first SETUP.
fn require_clock(port: i64) {
    let clock = UdpSocket::bind("127.0.0.1:0").unwrap();
    clock
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut probe = [0u8; 32];
    probe[..4].copy_from_slice(&[0x80, 0xd2, 0, 7]);
    clock
        .send_to(&probe, (Ipv4Addr::LOCALHOST, port as u16))
        .unwrap();
    let mut reply = [0u8; 32];
    assert_eq!(clock.recv(&mut reply).unwrap(), 32);
    assert_eq!(reply[..4], [0x80, 0xd3, 0, 7]);
}

struct Events {
    writer: Sealer<TcpStream>,
    reader: BufReader<Opener<TcpStream>>,
    seq: u32,
}
impl Events {
    fn send(&mut self, path: &str, body: &[u8]) {
        self.seq += 1;
        let mut request = format!(
            "POST /{path} RTSP/1.0\r\nCSeq: {}\r\nContent-Length: {}\r\n\r\n",
            self.seq,
            body.len()
        )
        .into_bytes();
        request.extend(body);
        self.writer.write_all(&request).unwrap();
        let reply = crate::raop::rtsp::read_response(&mut self.reader).unwrap();
        assert_eq!(reply.status, 200);
        assert_eq!(reply.header("CSeq"), Some(self.seq.to_string().as_str()));
    }

    fn command(&mut self, command: Value) {
        let data = Value::Data(bplist::encode(&command));
        let payload = Value::dict(vec![("params", Value::dict(vec![("data", data)]))]);
        self.send("command", &bplist::encode(&payload));
    }
}

/// Hold RECORD for a generic event ACK. Playback status only follows a matching request.
fn require_event(listener: &TcpListener, secret: &[u8]) -> Events {
    listener.set_nonblocking(true).unwrap();
    let (socket, _) = listener.accept().unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let send = crypto::derive_key(secret, "Events-Salt", "Events-Write-Encryption-Key").unwrap();
    let receive = crypto::derive_key(secret, "Events-Salt", "Events-Read-Encryption-Key").unwrap();
    let mut events = Events {
        writer: Sealer::new(socket.try_clone().unwrap(), send),
        reader: BufReader::new(Opener::new(socket, receive)),
        seq: 41,
    };
    events.send("event", b"abc");
    events
}

#[derive(Default)]
struct Player {
    stream: bool,
    item: Option<String>,
    property: bool,
    message: i64,
    paused: bool,
    position: i64,
}

impl Player {
    fn command(&mut self, req: &Seen, events: &mut Events) -> Option<()> {
        if !self.stream || req.header("X-Apple-StreamID") != Some("7") || req.protocol != "RTSP/1.0"
        {
            return None;
        }
        let outer = req.plist();
        let command = bplist::decode(outer.get("params")?.get("data")?.as_data()?).ok()?;
        let kind = command.get("type")?.as_str()?;
        if matches!(kind, "seek" | "playbackInfo") {
            if command.get("kind")?.as_str()? != "request"
                || command.get("messageID")?.as_int()? != self.message + 1
            {
                return None;
            }
            self.message += 1;
        }
        match kind {
            "insertPlayQueueItem" if self.item.is_none() => {
                let item = command.get("item")?;
                let url = item.get("Content-Location")?.as_str()?;
                let expected = if url.contains(".m3u8") {
                    "streaming"
                } else {
                    "file"
                };
                if item.get("mediaType")?.as_str()? != expected {
                    return None;
                }
                self.item = Some(item.get("uuid")?.as_str()?.to_owned());
                if let Some(start) = item.get("Start-Position") {
                    self.position = start.get("value")?.as_int()?
                        / (start.get("timescale")?.as_int()? / 1000).max(1);
                }
            }
            "setProperty"
                if self.item.is_some()
                    && command.get("property")?.as_str()? == "actionAtItemEnd"
                    && command.get("value")?.as_int()? == 1 =>
            {
                self.property = true
            }
            "setRate" if self.property => {
                self.paused = match command.get("rate")? {
                    Value::Real(0.0) => true,
                    Value::Real(1.0) => false,
                    _ => return None,
                }
            }
            "seek" if self.property => {
                if self.item.as_deref() != command.get("item")?.get("uuid")?.as_str() {
                    return None;
                }
                let time = command.get("time")?;
                if time.get("timescale")?.as_int()? != 1000 {
                    return None;
                }
                self.position = time.get("value")?.as_int()?;
                events.command(Value::dict(vec![
                    ("type", Value::text("seek")),
                    ("kind", Value::text("response")),
                    ("messageID", Value::Int(self.message)),
                    ("position", time.clone()),
                ]));
            }
            "playbackInfo" if self.property => {
                let position = Value::dict(vec![
                    ("value", Value::Int(self.position)),
                    ("timescale", Value::Int(1000)),
                ]);
                let state = if self.paused { "paused" } else { "playing" };
                let info = Value::dict(vec![
                    ("playbackState", Value::text(state)),
                    ("position", position),
                ]);
                events.command(Value::dict(vec![
                    ("type", Value::text("playbackInfo")),
                    ("kind", Value::text("response")),
                    ("messageID", Value::Int(self.message)),
                    ("info", info),
                ]));
            }
            _ => return None,
        }
        Some(())
    }
}

fn setup_answer(request: &Seen, config: &Config, ports: Ports, event_port: u16) -> (u16, Vec<u8>) {
    let plist = request.plist();
    if let Some(streams) = plist.get("streams") {
        let stream = &streams.as_array().unwrap()[0];
        assert_eq!(stream.get("type").and_then(Value::as_int), Some(96));
        return (
            200,
            bplist::encode(&Value::dict(vec![(
                "streams",
                Value::Array(vec![Value::dict(vec![
                    ("dataPort", Value::Int(i64::from(ports.data))),
                    ("controlPort", Value::Int(i64::from(ports.control))),
                    ("type", Value::Int(96)),
                    (
                        "latencyMax",
                        Value::Int(if config.controller.is_some() {
                            44100
                        } else {
                            88200
                        }),
                    ),
                ])]),
            )])),
        );
    }
    let ntp = plist.get("timingProtocol").and_then(Value::as_str) == Some("NTP");
    if let Some(status) = config.setup_error {
        return (status, Vec::new());
    }
    if ntp && config.refuse_ntp {
        return (400, Vec::new());
    }
    let mut entries = vec![("eventPort", Value::Int(i64::from(event_port)))];
    if ntp && config.controller.is_some() {
        // Only the sender needs to supply an NTP port.
        require_clock(plist.get("timingPort").and_then(Value::as_int).unwrap());
    } else if ntp {
        entries.push(("timingPort", Value::Int(i64::from(ports.timing))));
    } else {
        entries.push(("timingPort", Value::Int(0)));
    }
    (200, bplist::encode(&Value::dict(entries)))
}

fn serve(
    stream: TcpStream,
    conn: usize,
    config: Config,
    ports: Ports,
    seen: Arc<Mutex<Vec<Seen>>>,
    shk: Arc<Mutex<Option<[u8; 32]>>>,
) {
    let mut accessory = Accessory::new(&config.pin, 7);
    accessory.controller = config.controller.clone();
    let mut reader: BufReader<Box<dyn Read + Send>> =
        BufReader::new(Box::new(stream.try_clone().unwrap()));
    let mut writer: Box<dyn Write + Send> = Box::new(stream.try_clone().unwrap());
    let events = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut secret_for_events = None;
    let mut socket = None;
    let mut screen_feedback = None;
    let mut player = Player::default();
    while let Some(request) = read_request(&mut reader, conn) {
        let cseq = request.header("CSeq").unwrap_or("0").to_owned();
        let name = request.name();
        seen.lock().unwrap().push(request.clone());
        let mut secure = None;
        let (status, body) = match name.as_str() {
            "GET /info" => (200, info_plist(&config)),
            "POST /pair-pin-start" => (200, Vec::new()),
            "POST /pair-setup" | "POST /pair-verify" => {
                let path = request.uri.clone();
                let answer = accessory.handle(&path, &request.body);
                if let Some(secret) = accessory.secret.take() {
                    secure = Some(secret);
                }
                (200, answer)
            }
            "POST /play" if config.play_404 => (404, Vec::new()),
            "RECORD"
                if !config.no_events
                    && (config.controller.is_some() || config.video_v2 || config.play_404) =>
            {
                socket = Some(require_event(
                    &events,
                    secret_for_events.as_deref().unwrap(),
                ));
                (200, Vec::new())
            }
            "FLUSH" if config.reject_flush => (455, Vec::new()),
            "POST /command" => {
                let accepted = socket
                    .as_mut()
                    .and_then(|events| player.command(&request, events))
                    .is_some();
                (if accepted { 200 } else { 400 }, Vec::new())
            }
            "SET_PARAMETER" if request.body.starts_with(b"volume:") => {
                (config.volume_status, Vec::new())
            }
            "SET_PARAMETER"
                if config.reject_image && request.header("Content-Type") == Some("image/png") =>
            {
                (415, Vec::new())
            }
            "GET /playback-info" => (
                config.info_status,
                bplist::encode(&Value::dict(vec![
                    ("duration", Value::Real(90.0)),
                    ("position", Value::Real(12.5)),
                    ("rate", Value::Real(1.0)),
                ])),
            ),
            "SETUP"
                if request
                    .plist()
                    .get("streams")
                    .and_then(Value::as_array)
                    .and_then(|s| s.first())
                    .and_then(|s| s.get("type"))
                    .and_then(Value::as_int)
                    == Some(110) =>
            {
                let body = request.plist();
                let descriptor = &body.get("streams").unwrap().as_array().unwrap()[0];
                let id = descriptor
                    .get("streamConnectionID")
                    .unwrap()
                    .as_int()
                    .unwrap();
                let secret = secret_for_events.as_deref().unwrap();
                *shk.lock().unwrap() = Some(
                    crypto::derive_key(
                        secret,
                        &format!("DataStream-Salt{id}"),
                        "DataStream-Output-Encryption-Key",
                    )
                    .unwrap(),
                );
                screen_feedback = Some(200);
                match config.screen_port {
                    Some(0) => (403, Vec::new()),
                    None => (501, Vec::new()),
                    Some(port) => {
                        let event = Value::dict(vec![("type", Value::text("forceKeyFrame"))]);
                        socket
                            .as_mut()
                            .unwrap()
                            .send("event", &bplist::encode(&event));
                        let stream = Value::dict(vec![
                            ("type", Value::Int(110)),
                            ("dataPort", Value::Int(i64::from(port))),
                        ]);
                        (
                            200,
                            bplist::encode(&Value::dict(vec![(
                                "streams",
                                Value::Array(vec![stream]),
                            )])),
                        )
                    }
                }
            }
            "SETUP"
                if request
                    .plist()
                    .get("streams")
                    .and_then(Value::as_array)
                    .and_then(|s| s.first())
                    .and_then(|s| s.get("type"))
                    .and_then(Value::as_int)
                    == Some(130) =>
            {
                let setup = request.plist();
                let channel = &setup.get("streams").unwrap().as_array().unwrap()[0];
                assert_eq!(channel.get("controlType").unwrap().as_int(), Some(1));
                assert_eq!(
                    channel.get("channelID").unwrap().as_str(),
                    Some("AA:BB:CC:DD:EE:FF-RCS-2")
                );
                assert!(socket.is_some());
                if config.decline_queue {
                    (501, Vec::new())
                } else {
                    player.stream = true;
                    let stream =
                        Value::dict(vec![("streamID", Value::Int(7)), ("type", Value::Int(130))]);
                    (
                        200,
                        bplist::encode(&Value::dict(vec![("streams", Value::Array(vec![stream]))])),
                    )
                }
            }
            "SETUP" => {
                if let Some(streams) = request.plist().get("streams") {
                    let key = streams.as_array().unwrap()[0]
                        .get("shk")
                        .and_then(Value::as_data)
                        .unwrap();
                    *shk.lock().unwrap() = <[u8; 32]>::try_from(key).ok();
                }
                let port = if !config.no_events
                    && (config.controller.is_some() || config.video_v2 || config.play_404)
                {
                    events.local_addr().unwrap().port()
                } else {
                    0
                };
                setup_answer(&request, &config, ports, port)
            }
            "PUT /photo"
                if config.cache_miss
                    && request.header("X-Apple-AssetAction") == Some("displayCached") =>
            {
                (412, Vec::new())
            }
            "PUT /photo" => (config.photo_status, Vec::new()),
            "POST /feedback" => {
                // The first response acknowledges the frame. Fail only its idle heartbeat.
                let status = screen_feedback
                    .as_mut()
                    .map_or(200, |code| std::mem::replace(code, config.feedback_status));
                (status, Vec::new())
            }
            "RECORD"
            | "POST /play"
            | "POST /stop"
            | "POST /rate?value=1.000000"
            | "SETPEERS"
            | "SET_PARAMETER"
            | "FLUSH"
            | "TEARDOWN" => (200, Vec::new()),
            _ => (501, Vec::new()),
        };
        if let Some(ended) = config
            .finish
            .filter(|_| player.message == 1 && name == "POST /command")
        {
            let events = socket.as_mut().unwrap();
            for _ in 0..15 {
                events.command(Value::dict(vec![
                    ("type", Value::text("playbackState")),
                    ("name", Value::text("loading")),
                ]));
            }
            let reason = if ended { "ended" } else { "interrupted" };
            events.command(Value::dict(vec![
                ("type", Value::text("playbackState")),
                ("name", Value::text("stopped")),
                ("reason", Value::text(reason)),
            ]));
            // Close both channels immediately after the last ACK, without answering the poll.
            return;
        }
        if !respond(&mut writer, &cseq, status, &body) {
            return;
        }
        if let Some(secret) = secure {
            let keys = Keys::control(&secret).unwrap();
            secret_for_events = Some(secret.to_vec());
            // The sender's write key is our read key.
            reader = BufReader::new(Box::new(Opener::new(
                stream.try_clone().unwrap(),
                keys.write,
            )));
            writer = Box::new(Sealer::new(stream.try_clone().unwrap(), keys.read));
        }
    }
}

impl Receiver {
    fn start(config: Config) -> Receiver {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let done = Arc::new(AtomicBool::new(false));
        let sockets = [(); 3].map(|()| UdpSocket::bind("127.0.0.1:0").unwrap());
        let ports = Ports {
            data: sockets[0].local_addr().unwrap().port(),
            control: sockets[1].local_addr().unwrap().port(),
            timing: sockets[2].local_addr().unwrap().port(),
        };
        let receiver = Receiver {
            port,
            seen: Arc::default(),
            audio: Arc::default(),
            control: Arc::default(),
            shk: Arc::default(),
            done: done.clone(),
        };
        let [audio, control, timing] = sockets;
        collect(audio, receiver.audio.clone(), done.clone());
        collect(control, receiver.control.clone(), done.clone());
        drop(timing);
        let (seen, shk) = (receiver.seen.clone(), receiver.shk.clone());
        thread::spawn(move || {
            for (conn, stream) in listener.incoming().flatten().enumerate() {
                let (config, seen, shk) = (config.clone(), seen.clone(), shk.clone());
                thread::spawn(move || serve(stream, conn, config, ports, seen, shk));
            }
        });
        receiver
    }

    fn target(&self) -> Target {
        Target {
            address: Ipv4Addr::LOCALHOST,
            port: self.port,
            volume: 20,
        }
    }

    fn names(&self, conn: usize) -> Vec<String> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|s| s.conn == conn)
            .map(Seen::name)
            .collect()
    }

    fn request(&self, name: &str, nth: usize) -> Seen {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|s| s.name() == name)
            .nth(nth)
            .cloned()
            .unwrap_or_else(|| panic!("no {name} number {nth}"))
    }

    fn key(&self) -> [u8; 32] {
        self.shk
            .lock()
            .unwrap()
            .expect("the stream's SETUP gave no key")
    }

    fn packets(&self) -> Vec<Vec<u8>> {
        self.audio.lock().unwrap().clone()
    }
}

fn wait_for(what: &str, mut condition: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(8);
    while Instant::now() < end {
        if condition() {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for {what}");
}

/// Distinct stereo PCM: frame `i` is (3i, -5i) wrapped.
fn music(frames: usize) -> Vec<u8> {
    (0..frames)
        .flat_map(|i| {
            let left = (i as i32 * 3) as i16;
            let right = (i as i32 * -5) as i16;
            let mut frame = left.to_le_bytes().to_vec();
            frame.extend_from_slice(&right.to_le_bytes());
            frame
        })
        .collect()
}

fn play(stream: &Stream, pcm: &[u8]) {
    let pipe = stream.pipe();
    let mut at = 0;
    let end = Instant::now() + Duration::from_secs(10);
    while at < pcm.len() {
        assert!(Instant::now() < end, "the pipe stopped taking audio");
        at += pipe.write(&pcm[at..]).unwrap() * 4;
    }
    // Keep the pipe: dropping it would discard what is not sent yet.
    std::mem::forget(pipe);
}

#[test]
fn volume_refusals_do_not_hide_pairing_errors() {
    let receiver = Receiver::start(Config {
        volume_status: 500,
        ..Default::default()
    });
    let stream = connect(&receiver.target(), None).unwrap();
    stream.set_volume(60);
    wait_for("later volume", || {
        receiver
            .seen
            .lock()
            .unwrap()
            .iter()
            .any(|r| r.body.starts_with(b"volume: -12."))
    });
    let unsupported = Receiver::start(Config {
        volume_status: 451,
        ..Default::default()
    });
    let local = connect(&unsupported.target(), None).unwrap();
    local.set_volume(0);
    let locked = Receiver::start(Config {
        volume_status: 470,
        ..Default::default()
    });
    assert!(matches!(
        connect(&locked.target(), None),
        Err(Error::Unpaired)
    ));
}

#[test]
fn text_only_receivers_get_no_art_or_progress() {
    let receiver = Receiver::start(Config::default());
    let stream = connect(&receiver.target(), None).unwrap();
    stream.configure_metadata(&[("md".into(), "0".into())]);
    stream.now_playing(1, "Song", "Artist", "Album", Some((&[1, 2, 3, 255], 1)));
    stream.progress(1000, 30000);
    stream.set_volume(60);
    wait_for("volume", || {
        receiver
            .seen
            .lock()
            .unwrap()
            .iter()
            .any(|s| s.body.starts_with(b"volume: -12."))
    });
    assert_eq!(
        receiver.request("SET_PARAMETER", 1).header("Content-Type"),
        Some("application/x-dmap-tagged")
    );
    assert!(receiver
        .request("SET_PARAMETER", 2)
        .body
        .starts_with(b"volume:"));
    stream.close();
}

#[test]
fn a_session_is_paired_encrypted_set_up_and_carries_sealed_music() {
    let receiver = Receiver::start(Config {
        reject_image: true,
        ..Default::default()
    });
    let stream = connect(&receiver.target(), None).unwrap();
    assert_eq!(stream.latency_ms(), 1750);

    assert_eq!(
        receiver.names(0),
        [
            "GET /info",
            "POST /pair-setup",
            "POST /pair-setup",
            "SETUP",
            "RECORD",
            "SETUP",
            "SET_PARAMETER"
        ]
    );
    assert_eq!(
        receiver
            .request("POST /pair-setup", 0)
            .header("X-Apple-HKP"),
        Some("4")
    );
    let first = receiver.request("SETUP", 0).plist();
    assert_eq!(
        first.get("timingProtocol").and_then(Value::as_str),
        Some("NTP")
    );
    assert!(first.get("timingPort").and_then(Value::as_int).unwrap() > 0);
    let second = receiver.request("SETUP", 1);
    assert_eq!(
        second.header("Content-Type"),
        Some("application/x-apple-binary-plist")
    );
    let stream_plist = second.plist();
    let described = &stream_plist
        .get("streams")
        .and_then(Value::as_array)
        .unwrap()[0];
    for (key, want) in [("ct", 2), ("spf", 352), ("sr", 44_100), ("type", 96)] {
        assert_eq!(
            described.get(key).and_then(Value::as_int),
            Some(want),
            "{key}"
        );
    }
    assert_eq!(
        described
            .get("shk")
            .and_then(Value::as_data)
            .map(<[u8]>::len),
        Some(32)
    );
    let record = receiver.request("RECORD", 0);
    assert_eq!(record.header("Range"), Some("npt=0-"));
    assert!(record.header("RTP-Info").unwrap().starts_with("seq="));
    let volume = receiver.request("SET_PARAMETER", 0);
    assert_eq!(
        String::from_utf8_lossy(&volume.body),
        "volume: -24.000000\r\n"
    );

    stream.now_playing(1, "Chapter", "Author", "Book", Some((&[1, 2, 3, 255], 1)));
    wait_for("artwork", || {
        receiver
            .seen
            .lock()
            .unwrap()
            .iter()
            .any(|s| s.header("Content-Type") == Some("image/png"))
    });
    let tags = receiver.request("SET_PARAMETER", 1);
    assert_eq!(
        tags.header("Content-Type"),
        Some("application/x-dmap-tagged")
    );
    assert!(tags.body.windows(7).any(|s| s == b"Chapter"));
    let image = receiver.request("SET_PARAMETER", 2);
    assert!(image.body.starts_with(b"\x89PNG"));
    assert!(image.header("RTP-Info").unwrap().contains(";rtptime="));
    assert_eq!(image.header("RTP-Info"), tags.header("RTP-Info"));

    // A 415 for artwork disables just the artwork, while text, volume and music continue.
    stream.now_playing(2, "Second", "Author", "Book", Some((&[9, 8, 7, 255], 1)));
    stream.set_volume(60);
    wait_for("volume after cover refusal", || {
        receiver
            .seen
            .lock()
            .unwrap()
            .iter()
            .any(|r| r.body.starts_with(b"volume: -12."))
    });
    assert_eq!(
        receiver.request("SET_PARAMETER", 3).header("Content-Type"),
        Some("application/x-dmap-tagged")
    );
    assert_eq!(
        receiver.request("SET_PARAMETER", 4).header("Content-Type"),
        Some("text/parameters")
    );
    let pcm = music(352 * 12);
    play(&stream, &pcm);
    wait_for("the music", || receiver.packets().len() >= 12);
    let key = receiver.key();
    let mut packets = receiver.packets();
    packets.sort_by_key(|p| u16::from_be_bytes([p[2], p[3]]));
    let mut heard = Vec::new();
    for (n, packet) in packets.iter().enumerate() {
        assert_eq!(packet[0], 0x80);
        assert_eq!(packet[1], if n == 0 { 0xe0 } else { 0x60 });
        let frame = crypto::open_audio(&key, packet).expect("every packet opens");
        assert_eq!(packet.len(), 12 + frame.len() + 16 + 8);
        heard.extend(alac::decode(&frame).unwrap());
    }
    assert_eq!(heard, pcm[..heard.len()]);
    assert!(heard.len() >= 352 * 4 * 12);
    // The nonces are not repeated.
    let mut nonces: Vec<&[u8]> = packets.iter().map(|p| &p[p.len() - 8..]).collect();
    nonces.sort();
    nonces.dedup();
    assert_eq!(nonces.len(), packets.len());
    // The clock the receiver is told is NTP: 20-byte sync packets on the control port.
    wait_for("a sync", || {
        receiver
            .control
            .lock()
            .unwrap()
            .iter()
            .any(|p| p.len() == 20 && p[1] == 0xd4)
    });

    // The connection is kept alive with feedback, and the session ends with a TEARDOWN.
    wait_for("feedback", || {
        receiver
            .seen
            .lock()
            .unwrap()
            .iter()
            .any(|s| s.name() == "POST /feedback")
    });
    stream.close();
    wait_for("the teardown", || {
        receiver
            .seen
            .lock()
            .unwrap()
            .iter()
            .any(|s| s.method == "TEARDOWN")
    });
}

#[test]
fn access_denied_is_not_a_clock_failure() {
    let receiver = Receiver::start(Config {
        setup_error: Some(403),
        ..Config::default()
    });
    let error = connect(&receiver.target(), None).err().unwrap();
    assert_eq!(error.text(), "session setup refused (403)");
    assert!(receiver.names(1).is_empty());
}

#[test]
fn a_receiver_that_refuses_ntp_is_tried_again_with_ptp() {
    let receiver = Receiver::start(Config {
        refuse_ntp: true,
        ..Config::default()
    });
    // Whether the PTP ports can be bound here decides how this ends; what was asked is the point.
    let _ = connect(&receiver.target(), None);
    wait_for("the second try", || {
        receiver
            .seen
            .lock()
            .unwrap()
            .iter()
            .any(|s| s.conn == 1 && s.method == "SETUP")
    });
    let ntp = receiver.request("SETUP", 0).plist();
    assert_eq!(
        ntp.get("timingProtocol").and_then(Value::as_str),
        Some("NTP")
    );
    let ptp = receiver
        .seen
        .lock()
        .unwrap()
        .iter()
        .find(|s| s.conn == 1 && s.method == "SETUP")
        .unwrap()
        .plist();
    assert_eq!(
        ptp.get("timingProtocol").and_then(Value::as_str),
        Some("PTP")
    );
    let info = ptp.get("timingPeerInfo").unwrap();
    assert_eq!(
        info.get("Addresses").and_then(Value::as_array).unwrap()[0].as_str(),
        Some("127.0.0.1")
    );
    // The pairing was made again for the new connection.
    assert_eq!(
        receiver.names(1)[..3],
        ["GET /info", "POST /pair-setup", "POST /pair-setup"]
    );
}

#[test]
fn a_receiver_without_transient_pairing_asks_for_a_code() {
    let receiver = Receiver::start(Config {
        transient: false,
        ..Config::default()
    });
    assert_eq!(
        connect(&receiver.target(), None).err(),
        Some(Error::PinNeeded)
    );
    assert_eq!(receiver.names(0), ["GET /info"]);
}

#[test]
fn a_receiver_that_wants_another_code_than_3939_asks_for_one_too() {
    let receiver = Receiver::start(Config {
        pin: "1234".into(),
        ..Config::default()
    });
    assert_eq!(
        connect(&receiver.target(), None).err(),
        Some(Error::PinNeeded)
    );
}

#[test]
fn a_terminal_event_survives_a_full_queue_and_immediate_disconnect() {
    use crate::airplay_video::{AirPlayVideo, Mode};
    for ended in [true, false] {
        let tv = Receiver::start(Config {
            video_v2: true,
            finish: Some(ended),
            ..Default::default()
        });
        let target = tv.target();
        let mut client =
            AirPlayVideo::connect(Mode::AirPlay2, target.address, target.port, None).unwrap();
        client
            .play("https://media.example/movie.mp4", 0, 90000)
            .unwrap();
        let status = client.playback_info().unwrap();
        assert_eq!((status.ended, status.stopped), (ended, !ended));
    }
}

#[test]
fn video_setup_retries_only_clock_refusal_and_requires_remote_events() {
    use crate::airplay_video::{AirPlayVideo, Mode};
    for (refuse_ntp, no_events) in [(true, false), (false, true), (false, false)] {
        let tv = Receiver::start(Config {
            video_v2: true,
            refuse_ntp,
            no_events,
            setup_error: (!refuse_ntp && !no_events).then_some(403),
            ..Default::default()
        });
        let target = tv.target();
        let mut client =
            AirPlayVideo::connect(Mode::AirPlay2, target.address, target.port, None).unwrap();
        let result = client.play("https://media.example/movie.mp4", 0, 90000);
        assert!(!tv
            .names(0)
            .iter()
            .any(|n| n == "POST /command" || n == "POST /play"));
        if refuse_ntp {
            let ptp = tv.request("SETUP", 1).plist();
            assert_eq!(ptp.get("timingProtocol").unwrap().as_str(), Some("PTP"));
            match result {
                Ok(()) => assert!(tv.names(1).iter().any(|n| n == "SETPEERS")),
                Err(reason) => assert!(reason.contains("PTP port"), "{reason}"),
            }
        } else {
            assert!(result
                .unwrap_err()
                .contains(if no_events { "event channel" } else { "403" }));
            assert!(tv.names(1).is_empty());
        }
    }
}

#[test]
fn tv_remote_video_uses_commands_on_v2_or_legacy_404() {
    use crate::airplay_video::{AirPlayVideo, Mode};
    for video_v2 in [true, false] {
        let tv = Receiver::start(Config {
            video_v2,
            play_404: !video_v2,
            ..Default::default()
        });
        let target = tv.target();
        let mut video =
            AirPlayVideo::connect(Mode::AirPlay2, target.address, target.port, None).unwrap();
        video
            .play("https://media.example/movie.m3u8?key=x", 10000, 90000)
            .unwrap();
        assert_eq!(tv.names(0).iter().any(|s| s == "POST /play"), !video_v2);
        let status = video.playback_info().unwrap();
        assert!(status.active);
        assert_eq!(status.position_ms, 10000);
        video.set_rate(false).unwrap();
        video.scrub(42500).unwrap();
        let after = video.playback_info().unwrap();
        assert!(after.paused);
        assert_eq!(after.position_ms, 42500);
        assert_eq!(after.seek_ack_ms, Some(42500));
        video.set_rate(true).unwrap();
        assert!(!video.playback_info().unwrap().paused);
        let command = |n| {
            let req = tv.request("POST /command", n);
            assert_eq!(req.header("X-Apple-StreamID"), Some("7"));
            bplist::decode(
                req.plist()
                    .get("params")
                    .unwrap()
                    .get("data")
                    .unwrap()
                    .as_data()
                    .unwrap(),
            )
            .unwrap()
        };
        let queue = command(0);
        assert_eq!(
            queue.get("type").unwrap().as_str(),
            Some("insertPlayQueueItem")
        );
        let item = queue.get("item").unwrap();
        assert_eq!(item.get("mediaType").unwrap().as_str(), Some("streaming"));
        assert_eq!(
            item.get("Start-Position")
                .unwrap()
                .get("value")
                .unwrap()
                .as_int(),
            Some(10000000000)
        );
        assert_eq!(command(4).get("rate"), Some(&Value::Real(0.0)));
        assert_eq!(
            command(5)
                .get("time")
                .unwrap()
                .get("value")
                .unwrap()
                .as_int(),
            Some(42500)
        );
        video.stop().unwrap();
    }
}

#[test]
fn paired_video_sets_up_events_records_and_resumes_in_seconds() {
    use crate::airplay_video::{AirPlayVideo, Mode};
    let config = Config {
        transient: false,
        ..Config::default()
    };
    let tv = Receiver::start(config.clone());
    let target = tv.target();
    assert!(matches!(
        AirPlayVideo::try_connect(Mode::AirPlay2, target.address, target.port, None),
        Err(Error::PinNeeded)
    ));
    let pairing = PinSession::start(&target)
        .unwrap()
        .finish(&config.pin)
        .unwrap();
    let paired = Config {
        controller: Some((
            Identity::from_seed(&pairing.seed)
                .unwrap()
                .public()
                .unwrap(),
            pairing.identifier.as_bytes().to_vec(),
        )),
        ..config
    };
    let remote = Receiver::start(Config {
        video_v2: true,
        sparse: true,
        ..paired.clone()
    });
    let target = remote.target();
    let mut v2 =
        AirPlayVideo::connect(Mode::AirPlay2, target.address, target.port, Some(&pairing)).unwrap();
    let hints = crate::cast_discovery::VideoHints {
        features: 1 << 49,
        device_id: Some("AA:BB:CC:DD:EE:FF".into()),
        ..Default::default()
    };
    v2.play_discovered("https://media.example/file.mp4", 8000, 90000, &hints)
        .unwrap();
    assert_eq!(v2.playback_info().unwrap().position_ms, 8000);
    assert!(!remote.names(0).iter().any(|n| n == "POST /play"));
    v2.stop().unwrap();
    let apple = Receiver::start(Config {
        video_v2: true,
        sparse: true,
        ..paired.clone()
    });
    let target = apple.target();
    let mut tv =
        AirPlayVideo::connect(Mode::AirPlay2, target.address, target.port, Some(&pairing)).unwrap();
    let dual = crate::cast_discovery::VideoHints {
        apple_tv: true,
        features: 0x3C17_7FDE_4A7F_DFD5,
        ..hints.clone()
    };
    tv.play_movie("https://media.example/file.mp4", 8000, 90000, &dual)
        .unwrap();
    assert!(tv.uses_queue());
    assert_eq!(tv.playback_info().unwrap().position_ms, 8000);
    assert!(!apple.names(0).iter().any(|n| n == "POST /play"));
    for _ in 0..12 {
        tv.keep_alive().unwrap();
        assert!(tv.playback_info().unwrap().active);
    }
    assert_eq!(apple.names(0).iter().filter(|n| *n == "RECORD").count(), 1);
    tv.stop().unwrap();
    let hybrid = Receiver::start(Config {
        decline_queue: true,
        video_v2: true,
        sparse: true,
        ..paired.clone()
    });
    let target = hybrid.target();
    let mut http =
        AirPlayVideo::connect(Mode::AirPlay2, target.address, target.port, Some(&pairing)).unwrap();
    http.play_movie("https://media.example/file.mp4", 8000, 90000, &dual)
        .unwrap();
    assert!(!http.uses_queue());
    assert!(http.playback_info().unwrap().active);
    assert_eq!(
        hybrid
            .names(0)
            .iter()
            .filter(|n| *n == "POST /play")
            .count(),
        1
    );
    http.stop().unwrap();
    let legacy_photo = Receiver::start(Config {
        photo_status: 405,
        video_v2: true,
        sparse: true,
        ..paired.clone()
    });
    let target = legacy_photo.target();
    let mut slideshow =
        AirPlayVideo::connect(Mode::AirPlay2, target.address, target.port, Some(&pairing)).unwrap();
    assert!(!slideshow.try_photo(&[255, 216, 255, 217]).unwrap());
    assert_eq!(legacy_photo.request("PUT /photo", 1).protocol, "RTSP/1.0");
    assert_eq!(
        legacy_photo
            .request("PUT /photo", 0)
            .header("X-Apple-AssetKey"),
        legacy_photo
            .request("PUT /photo", 1)
            .header("X-Apple-AssetKey")
    );
    slideshow
        .play_movie("https://media.example/file.mp4", 8000, 90000, &dual)
        .unwrap();
    assert!(slideshow.playback_info().unwrap().active);
    slideshow.stop().unwrap();
    let photos = Receiver::start(paired.clone());
    let target = photos.target();
    let mut sender =
        AirPlayVideo::connect(Mode::AirPlay2, target.address, target.port, Some(&pairing)).unwrap();
    let jpeg = [0xff, 0xd8, 0xff, 0xd9];
    sender.show_photo(&jpeg).unwrap();
    let photo = photos.request("PUT /photo", 0);
    assert_eq!(photo.protocol, "HTTP/1.1");
    assert_eq!(photo.header("Content-Type"), Some("image/jpeg"));
    assert!(photo.header("X-Apple-Session-ID").is_some());
    assert_eq!(photo.body, jpeg);
    assert_eq!(photo.header("X-Apple-Transition"), Some("None"));
    assert!(photo.header("X-Apple-AssetKey").is_some());
    sender.preload_photo(&jpeg, 2);
    sender.preload_photo(&jpeg, 0x2002);
    sender.show_photo(&jpeg).unwrap();
    let cached = photos.request("PUT /photo", 1);
    let display = photos.request("PUT /photo", 2);
    assert_eq!(cached.header("X-Apple-AssetAction"), Some("cacheOnly"));
    assert_eq!(display.header("X-Apple-AssetAction"), Some("displayCached"));
    assert_eq!(
        display.header("X-Apple-AssetKey"),
        cached.header("X-Apple-AssetKey")
    );
    assert!(display.body.is_empty());
    let misses = Receiver::start(Config {
        cache_miss: true,
        ..paired.clone()
    });
    let target = misses.target();
    let mut retry =
        AirPlayVideo::connect(Mode::AirPlay2, target.address, target.port, Some(&pairing)).unwrap();
    retry.preload_photo(&jpeg, 0x2002);
    retry.show_photo(&jpeg).unwrap();
    assert_eq!(misses.request("PUT /photo", 2).body, jpeg);
    for info_status in [403, 500, 401] {
        let tv = Receiver::start(Config {
            info_status,
            ..paired.clone()
        });
        let target = tv.target();
        let mut player =
            AirPlayVideo::connect(Mode::AirPlay2, target.address, target.port, Some(&pairing))
                .unwrap();
        player.play("https://media.example/movie", 0, 0).unwrap();
        let probe = player.probe_movie();
        if info_status == 401 {
            assert!(probe.is_err());
        } else {
            assert!(matches!(probe, Ok(None)));
        }
        assert!(player.playback_info().is_err());
    }
    let known = Receiver::start(paired);
    let target = known.target();
    let mut client =
        AirPlayVideo::connect(Mode::AirPlay2, target.address, target.port, Some(&pairing)).unwrap();
    client
        .play("https://media.example/movie", 12500, 0)
        .unwrap();
    assert_eq!(client.playback_info().unwrap().position_ms, 12500);
    assert_eq!(
        &known.names(0)[3..],
        [
            "SETUP",
            "POST /feedback",
            "RECORD",
            "POST /play",
            "POST /rate?value=1.000000",
            "POST /feedback",
            "GET /playback-info",
        ]
    );
    let play = known.request("POST /play", 0);
    assert_eq!(play.protocol, "HTTP/1.1");
    assert_eq!(play.header("X-Apple-ProtocolVersion"), Some("1"));
    assert_eq!(
        play.plist().get("Start-Position-Seconds"),
        Some(&Value::Real(12.5))
    );
    assert_eq!(
        play.plist().get("uuid").and_then(Value::as_str),
        play.header("X-Apple-Session-ID")
    );
    assert_eq!(known.request("RECORD", 0).protocol, "RTSP/1.0");
    assert!(client.ready_for_replacement());
    client
        .play("https://media.example/second", 34000, 120000)
        .unwrap();
    let names = known.names(0);
    for (method, count) in [
        ("SETUP", 1),
        ("RECORD", 1),
        ("POST /play", 2),
        ("POST /stop", 0),
    ] {
        assert_eq!(names.iter().filter(|n| n.as_str() == method).count(), count);
    }
    client.refresh_playback_info(Some(&pairing)).unwrap();
    assert_eq!(
        known
            .request("GET /playback-info", 1)
            .header("X-Apple-Session-ID"),
        play.header("X-Apple-Session-ID")
    );
    assert!(!known
        .names(1)
        .iter()
        .any(|n| n == "POST /play" || n == "RECORD"));
}

#[test]
fn a_pin_session_pairs_with_the_code_and_a_kept_pairing_verifies() {
    let config = Config {
        pin: "2468".into(),
        transient: false,
        ..Config::default()
    };
    let receiver = Receiver::start(config.clone());
    let wrong = PinSession::start(&receiver.target()).unwrap();
    assert_eq!(wrong.finish("0000").err(), Some(Error::WrongPin));
    let session = PinSession::start(&receiver.target()).unwrap();
    let pairing = session.finish("2468").unwrap();
    assert_eq!(receiver.request("POST /pair-pin-start", 0).conn, 0);

    // A receiver that holds the other half of this pairing takes the session.
    let controller = (
        Identity::from_seed(&pairing.seed)
            .unwrap()
            .public()
            .unwrap(),
        pairing.identifier.as_bytes().to_vec(),
    );
    let known = Receiver::start(Config {
        controller: Some(controller),
        ..config
    });
    // This receiver is the same accessory as the one paired with (seed 7).
    let stream = connect(&known.target(), Some(&pairing)).unwrap();
    assert_eq!(stream.latency_ms(), 1000);
    assert_eq!(
        known.names(0)[..6],
        [
            "GET /info",
            "POST /pair-verify",
            "POST /pair-verify",
            "SETUP",
            "RECORD",
            "SETUP"
        ]
    );
    assert_eq!(
        known.request("POST /pair-verify", 0).header("X-Apple-HKP"),
        Some("3")
    );
    stream.close();

    // One that does not know us is Unpaired, which the player answers by asking for the code.
    let stranger = Receiver::start(Config {
        transient: false,
        ..Config::default()
    });
    assert_eq!(
        connect(&stranger.target(), Some(&pairing)).err(),
        Some(Error::Unpaired)
    );
}

#[test]
fn review_ap_flush_refused() {
    let receiver = Receiver::start(Config {
        reject_flush: true,
        ..Default::default()
    });
    let stream = connect(&receiver.target(), None).unwrap();
    let pipe = stream.pipe();
    play(&stream, &music(44100));
    wait_for("audio", || !receiver.packets().is_empty());
    pipe.pause(true);
    wait_for("flush", || {
        receiver
            .seen
            .lock()
            .unwrap()
            .iter()
            .any(|r| r.name() == "FLUSH")
    });
    wait_for("rejected flush", || stream.lost().is_some());
    assert!(stream.retryable_loss());
    let loss = stream.lost();
    stream.close();
    assert!(loss.is_some(), "rejected FLUSH left stream healthy");
}

#[test]
fn apple_tv_photo_uses_one_authenticated_screen_for_multiple_images() {
    use crate::airplay_video::{AirPlayVideo, Mode};
    let data = TcpListener::bind("127.0.0.1:0").unwrap();
    let tv = Receiver::start(Config {
        video_v2: true,
        photo_status: 404,
        screen_port: Some(data.local_addr().unwrap().port()),
        ..Config::default()
    });
    let mut client =
        AirPlayVideo::connect(Mode::AirPlay2, Ipv4Addr::LOCALHOST, tv.port, None).unwrap();
    let mut hints = crate::cast_discovery::VideoHints {
        features: 1 << 7,
        ..Default::default()
    };
    assert!(!client.can_mirror_photo(&hints));
    hints.photo_mode = crate::cast_discovery::PhotoMode::Mirror;
    assert!(client.can_mirror_photo(&hints));
    hints.photo_mode = crate::cast_discovery::PhotoMode::Automatic;
    hints.apple_tv = true;
    assert!(client.can_mirror_photo(&hints));
    assert!(!client.try_photo(b"test").unwrap());
    assert_eq!(client.photo_status(), Some((404, 404)));
    let send = |client: &mut AirPlayVideo, bytes: &[u8]| {
        client
            .mirror_photo(b"avcc", (640, 480), bytes, None)
            .unwrap()
    };
    assert!(send(&mut client, b"first"));
    let (mut socket, _) = data.accept().unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let key = tv.shk.lock().unwrap().unwrap();
    let read_packet = |socket: &mut TcpStream| {
        let mut header = [0; 128];
        socket.read_exact(&mut header).unwrap();
        let len = u32::from_le_bytes(header[..4].try_into().unwrap()) as usize;
        assert!(len < 1024);
        let mut payload = vec![0; len];
        socket.read_exact(&mut payload).unwrap();
        (header, payload)
    };
    let read_frame = |socket: &mut TcpStream, n| {
        let (format, config) = read_packet(socket);
        assert_eq!(format[4], 1);
        assert_eq!(config, b"avcc");
        assert_eq!(&format[16..20], &640f32.to_le_bytes());
        let (header, sealed) = read_packet(socket);
        assert_eq!(&header[4..6], &[0, 16]);
        assert_eq!(&format[8..16], &header[8..16]);
        crypto::open(&key, &crypto::counter_nonce(n), &header, &sealed).unwrap()
    };
    assert_eq!(read_frame(&mut socket, 0), b"first");
    assert!(client.screen_heartbeat(true).unwrap());
    assert_eq!(read_packet(&mut socket).0[4], 2);
    client
        .refresh_photo(b"avcc", (640, 480), b"refresh")
        .unwrap();
    assert_eq!(read_frame(&mut socket, 1), b"refresh");
    assert!(send(&mut client, b"second"));
    assert_eq!(read_frame(&mut socket, 2), b"second");
    client.stop().unwrap();
    assert_eq!(socket.read(&mut [0; 1]).unwrap(), 0);
    let names = tv.names(0);
    assert_eq!(names.iter().filter(|n| *n == "SETUP").count(), 3);
    assert!(!names.iter().any(|n| n == "POST /play"));
    assert_eq!(
        tv.request("SETUP", 0)
            .plist()
            .get("isScreenMirroringSession"),
        Some(&Value::Bool(true))
    );
}

#[test]
fn unsupported_screen_reconnects_for_movie_but_denied_access_does_not() {
    use crate::airplay_video::{AirPlayVideo, Mode};
    for port in [None, Some(0)] {
        let tv = Receiver::start(Config {
            screen_port: port,
            photo_status: 405,
            ..Default::default()
        });
        let mut client =
            AirPlayVideo::connect(Mode::AirPlay2, Ipv4Addr::LOCALHOST, tv.port, None).unwrap();
        assert!(!client.try_photo(b"image").unwrap());
        let result = client.mirror_photo(b"config", (640, 480), b"image", None);
        if port.is_some() {
            assert!(result.is_err());
            assert!(tv.names(1).is_empty());
        } else {
            assert_eq!(result, Ok(false));
            client
                .play("http://example.invalid/photo.mp4", 0, 300000)
                .unwrap();
            assert!(tv.names(1).iter().any(|n| n == "POST /play"));
        }
    }
}

#[test]
fn initial_screen_feedback_recovers_only_compatible_failures() {
    use crate::airplay_video::{AirPlayVideo, Mode};
    for status in [500, 403] {
        let data = TcpListener::bind("127.0.0.1:0").unwrap();
        let tv = Receiver::start(Config {
            video_v2: true,
            screen_port: Some(data.local_addr().unwrap().port()),
            feedback_status: status,
            ..Default::default()
        });
        let mut client =
            AirPlayVideo::connect(Mode::AirPlay2, Ipv4Addr::LOCALHOST, tv.port, None).unwrap();
        assert!(client
            .mirror_photo(b"avcc", (640, 480), b"photo", None)
            .unwrap());
        let result = client.probe_screen(None);
        if status == 403 {
            assert!(result.is_err());
            assert!(tv.names(1).is_empty());
        } else {
            assert_eq!(result, Ok(None));
            assert_eq!(client.screen_reason(), Some("Screen 500"));
            assert!(!client.mirroring());
        }
    }
}
