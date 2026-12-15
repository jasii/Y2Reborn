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
}

impl Default for Config {
    fn default() -> Config {
        Config {
            pin: "3939".into(),
            transient: true,
            controller: None,
            refuse_ntp: false,
            setup_error: None,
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
        ("features", Value::Int(features)),
        ("statusFlags", Value::Int(4)),
        ("deviceID", Value::text("AA:BB:CC:DD:EE:FF")),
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

/// Hold the RECORD response until an encrypted notification is acknowledged.
fn require_event(listener: &TcpListener, secret: &[u8]) -> TcpStream {
    listener.set_nonblocking(true).unwrap();
    let (socket, _) = listener.accept().unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let send = crypto::derive_key(secret, "Events-Salt", "Events-Write-Encryption-Key").unwrap();
    let receive = crypto::derive_key(secret, "Events-Salt", "Events-Read-Encryption-Key").unwrap();
    Sealer::new(&socket, send)
        .write_all(b"POST /event RTSP/1.0\r\nCSeq: 42\r\nContent-Length: 3\r\n\r\nabc")
        .unwrap();
    let mut reader = BufReader::new(Opener::new(&socket, receive));
    let reply = crate::raop::rtsp::read_response(&mut reader).unwrap();
    assert_eq!(reply.status, 200);
    assert_eq!(reply.header("CSeq"), Some("42"));
    socket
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
    let mut _event_socket = None;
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
            "RECORD" if config.controller.is_some() => {
                _event_socket = Some(require_event(
                    &events,
                    secret_for_events.as_deref().unwrap(),
                ));
                (200, Vec::new())
            }
            "GET /playback-info" => (
                200,
                bplist::encode(&Value::dict(vec![
                    ("duration", Value::Real(90.0)),
                    ("position", Value::Real(12.5)),
                    ("rate", Value::Real(1.0)),
                ])),
            ),
            "SETUP" => {
                if let Some(streams) = request.plist().get("streams") {
                    let key = streams.as_array().unwrap()[0]
                        .get("shk")
                        .and_then(Value::as_data)
                        .unwrap();
                    *shk.lock().unwrap() = <[u8; 32]>::try_from(key).ok();
                }
                let port = if config.controller.is_some() {
                    events.local_addr().unwrap().port()
                } else {
                    0
                };
                setup_answer(&request, &config, ports, port)
            }
            _ => (200, Vec::new()),
        };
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
fn a_session_is_paired_encrypted_set_up_and_carries_sealed_music() {
    let receiver = Receiver::start(Config::default());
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
    let known = Receiver::start(Config {
        controller: Some((
            Identity::from_seed(&pairing.seed)
                .unwrap()
                .public()
                .unwrap(),
            pairing.identifier.as_bytes().to_vec(),
        )),
        ..config
    });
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
