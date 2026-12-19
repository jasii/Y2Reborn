//! The AirPlay 2 conversation: connect, ask what the receiver is, pair, agree the timing,
//! set the stream up and start it.

mod mirror;
use super::bplist::{self, Value};
use super::channel::{self, Keys};
use super::crypto;
use super::pairing::{self, Pairing, Peer};
use super::ptp::Master;
use super::{Error, Info};
use crate::raop::rtsp::{Client, Request, Response};
use crate::raop::stream::{self, Cipher, Clock, Setup, Wire};
use crate::raop::{volume_db, Stream, FRAMES, SAMPLE_RATE};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::time::Duration;

/// The latency of a realtime stream: the receiver plays a packet this many frames after the
/// sync packets say it is due (what every AirPlay 2 sender uses, about 1.75 seconds).
pub const LATENCY: u32 = 77_175;

/// How long connecting to a receiver may take.
const CONNECT_TIME: Duration = Duration::from_secs(3);

/// The content type of a property list body.
const PLIST: &str = "application/x-apple-binary-plist";

/// The format of the stream's `SETUP`: Apple Lossless, 44.1 kHz, 16 bits, two channels.
const AUDIO_FORMAT: i64 = 0x40000;

/// An AirPlay 2 receiver to send to.
#[derive(Debug, Clone)]
pub struct Target {
    pub address: Ipv4Addr,
    /// The `_airplay._tcp` service's port (7000 usually).
    pub port: u16,
    /// The receiver's volume to start at, 0 to 100.
    pub volume: u8,
}

/// How the receiver gets the time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Timing {
    Ntp,
    Ptp,
}

/// A connection, and our address on it.
struct Conn {
    client: Client,
    local: Ipv4Addr,
}

fn random_u32() -> Result<u32, Error> {
    let bytes = crypto::random_array::<4>().map_err(Error::Protocol)?;
    Ok(u32::from_be_bytes(bytes))
}

fn open(target: &Target) -> Result<Conn, Error> {
    let address = SocketAddr::new(IpAddr::V4(target.address), target.port);
    let tcp = TcpStream::connect_timeout(&address, CONNECT_TIME)?;
    let local = match tcp.local_addr()?.ip() {
        IpAddr::V4(local) => local,
        IpAddr::V6(_) => return Err(Error::Unsupported("IPv6 is not used".into())),
    };
    let instance = format!("{:08X}{:08X}", random_u32()?, random_u32()?);
    let client = Client::new(
        tcp,
        vec![
            ("User-Agent", "AirPlay/409.16".into()),
            ("Client-Instance", instance.clone()),
            ("DACP-ID", instance),
            ("Active-Remote", random_u32()?.to_string()),
        ],
    )?;
    Ok(Conn { client, local })
}

/// An answer that must be a success.
fn ok(method: &str, response: Response) -> Result<Response, Error> {
    match response.status {
        200..=299 => Ok(response),
        453 | 503 => Err(Error::Busy),
        470 => Err(Error::Unpaired),
        status => Err(Error::Refused {
            method: method.to_owned(),
            status,
        }),
    }
}

impl Peer for Client {
    fn post(&mut self, path: &str, hkp: &str, body: &[u8]) -> Result<Vec<u8>, Error> {
        let answer = self.call(Request {
            method: "POST",
            uri: path,
            headers: vec![("X-Apple-HKP", hkp.to_owned())],
            body: Some(("application/octet-stream", body.to_vec())),
        })?;
        match answer.status {
            200..=299 => Ok(answer.body),
            453 | 503 => Err(Error::Busy),
            470 | 401 | 403 => Err(Error::PairingRefused),
            status => Err(Error::Refused {
                method: format!("POST {path}"),
                status,
            }),
        }
    }
}

/// `GET /info`: what the receiver is and can do.
fn read_info(client: &mut Client) -> Result<Info, Error> {
    let answer = ok(
        "GET /info",
        client.call(Request {
            method: "GET",
            uri: "/info",
            headers: Vec::new(),
            body: None,
        })?,
    )?;
    let plist = bplist::decode(&answer.body).map_err(|e| Error::Protocol(e.to_string()))?;
    Ok(Info::from_plist(&plist))
}

/// Ask a receiver what it is, changing nothing on it: `GET /info` and nothing more.
pub fn query(address: Ipv4Addr, port: u16) -> Result<Info, Error> {
    let target = Target {
        address,
        port,
        volume: 0,
    };
    read_info(&mut open(&target)?.client)
}

/// From here on the conversation is encrypted under keys made from `secret`.
fn secure(client: &mut Client, secret: &[u8]) -> Result<(), Error> {
    let keys = Keys::control(secret).map_err(Error::Protocol)?;
    let halves = channel::halves(client.stream()?, client.stream()?, &keys);
    client.switch(halves)?;
    Ok(())
}

/// A receiver that does not take transient pairing, or does not know the pairing we hold, needs
/// the code from its screen.
fn needs_pin(error: Error) -> Error {
    match error {
        Error::WrongPin | Error::Unpaired | Error::PairingRefused => Error::PinNeeded,
        other => other,
    }
}

fn authenticate(
    client: &mut Client,
    info: &Info,
    pairing: Option<&Pairing>,
) -> Result<Vec<u8>, Error> {
    let secret = match pairing {
        Some(kept) => pairing::verify(client, kept)?,
        None if info.transient() => pairing::setup_transient(client).map_err(needs_pin)?,
        None => return Err(Error::PinNeeded),
    };
    secure(client, &secret)?;
    Ok(secret)
}

/// Some receivers advertise the port just before they begin listening.
/// A missing port is optional. A port explicitly requested must work.
fn open_events(
    client: &mut Client,
    address: Ipv4Addr,
    port: u16,
    keys: &Keys,
) -> Result<(), Error> {
    let address = SocketAddr::new(IpAddr::V4(address), port);
    for attempt in 0..5 {
        match TcpStream::connect_timeout(&address, Duration::from_secs(1)) {
            Ok(tcp) => {
                let halves = channel::halves(tcp.try_clone()?, tcp.try_clone()?, keys);
                client.listen_for_events(tcp, halves)?;
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused && attempt < 4 => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => return Err(Error::Io(format!("event connection: {e}"))),
        }
    }
    Ok(())
}

/// A request with a property list body, and the property list that answers.
fn call_plist(client: &mut Client, method: &str, uri: &str, body: &Value) -> Result<Value, Error> {
    let answer = ok(
        method,
        client.call(Request {
            method,
            uri,
            headers: Vec::new(),
            body: Some((PLIST, bplist::encode(body))),
        })?,
    )?;
    // AirPlay 2 receivers (iOS's own flow, shairport-sync, OwnTone) tie a session to the
    // connection and name none; one that does name a session in its SETUP answer is given it back.
    if let Some(session) = answer.header("Session").filter(|_| method == "SETUP") {
        client.set_session(session);
    }
    if answer.body.is_empty() {
        return Ok(Value::Dict(Vec::new()));
    }
    bplist::decode(&answer.body).map_err(|e| Error::Protocol(e.to_string()))
}

fn port_of(value: &Value, key: &str) -> Option<u16> {
    value
        .get(key)
        .and_then(Value::as_int)
        .and_then(|port| u16::try_from(port).ok())
        .filter(|port| *port != 0)
}

/// The first `SETUP`: who we are and how the time is kept.
fn first_setup(
    conn: &mut Conn,
    uri: &str,
    timing: Timing,
    timing_port: u16,
    mirror_id: Option<&str>,
) -> Result<Value, Error> {
    let mac = crypto::random_array::<6>().map_err(Error::Protocol)?;
    let device = mac
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":");
    let local = conn.local.to_string();
    let session_id = match mirror_id {
        Some(id) => id.to_owned(),
        None => pairing::uuid()?,
    };
    let mut entries = vec![
        ("deviceID", Value::text(&device)),
        ("macAddress", Value::text(&device)),
        ("sessionUUID", Value::text(&session_id)),
        ("name", Value::text("Reborn")),
        ("model", Value::text("Reborn")),
        ("osName", Value::text("Linux")),
        ("osVersion", Value::text("1")),
        ("osBuildVersion", Value::text("1")),
        ("sourceVersion", Value::text("409.16")),
        ("senderSupportsRelay", Value::Bool(false)),
    ];
    if mirror_id.is_some() {
        entries.extend([
            ("isScreenMirroringSession", Value::Bool(true)),
            ("combinedGetInfoWithControlSetup", Value::Bool(true)),
            ("updateSessionRequest", Value::Bool(false)),
        ]);
    }
    match timing {
        Timing::Ntp => {
            entries.push(("timingProtocol", Value::text("NTP")));
            entries.push(("timingPort", Value::Int(i64::from(timing_port))));
        }
        Timing::Ptp => {
            entries.push(("timingProtocol", Value::text("PTP")));
            entries.push((
                "timingPeerInfo",
                Value::dict(vec![
                    ("Addresses", Value::Array(vec![Value::text(&local)])),
                    ("ID", Value::text(&local)),
                ]),
            ));
        }
    }
    call_plist(&mut conn.client, "SETUP", uri, &Value::dict(entries))
}

/// Bounds are in sample frames. Keep the advertised range when a bound is absent.
fn stream_latency(stream: &Value) -> Result<u32, Error> {
    let frames = |key| {
        stream
            .get(key)
            .and_then(Value::as_int)
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| *n > 0)
    };
    let min = frames("latencyMin")
        .unwrap_or(SAMPLE_RATE / 4)
        .max(SAMPLE_RATE / 4);
    let max = frames("latencyMax")
        .unwrap_or(SAMPLE_RATE * 2)
        .min(SAMPLE_RATE * 2);
    if min > max {
        return Err(Error::Protocol("incompatible stream latency".into()));
    }
    Ok(LATENCY.clamp(min, max))
}

#[test]
fn latency_obeys_both_limits_and_rejects_inverted_ranges() {
    let bounds = |min, max| {
        Value::dict(vec![
            ("latencyMin", Value::Int(min)),
            ("latencyMax", Value::Int(max)),
        ])
    };
    assert_eq!(stream_latency(&bounds(80000, 88000)), Ok(80000));
    assert_eq!(stream_latency(&bounds(12000, 22050)), Ok(22050));
    assert_eq!(stream_latency(&bounds(0, 0)), Ok(LATENCY));
    assert!(stream_latency(&bounds(50000, 40000)).is_err());
}

/// The second `SETUP`: the stream. The receiver answers with where to send audio and control.
fn stream_setup(
    client: &mut Client,
    uri: &str,
    control_port: u16,
    key: &[u8; 32],
) -> Result<(u16, u16, u32), Error> {
    let stream = Value::dict(vec![
        ("audioFormat", Value::Int(AUDIO_FORMAT)),
        ("audioMode", Value::text("default")),
        ("controlPort", Value::Int(i64::from(control_port))),
        ("ct", Value::Int(2)),
        ("isMedia", Value::Bool(true)),
        ("latencyMax", Value::Int(i64::from(SAMPLE_RATE) * 2)),
        ("latencyMin", Value::Int(i64::from(SAMPLE_RATE) / 4)),
        ("shk", Value::Data(key.to_vec())),
        ("spf", Value::Int(FRAMES as i64)),
        ("sr", Value::Int(i64::from(SAMPLE_RATE))),
        ("type", Value::Int(96)),
        ("supportsDynamicStreamID", Value::Bool(false)),
        ("streamConnectionID", Value::Int(i64::from(random_u32()?))),
    ]);
    let body = Value::dict(vec![("streams", Value::Array(vec![stream]))]);
    let answer = call_plist(client, "SETUP", uri, &body)?;
    let first = answer
        .get("streams")
        .and_then(Value::as_array)
        .and_then(<[Value]>::first)
        .ok_or_else(|| Error::Protocol("SETUP answered without a stream".into()))?;
    let data = port_of(first, "dataPort")
        .ok_or_else(|| Error::Protocol("the receiver named no audio port".into()))?;
    let control = port_of(first, "controlPort")
        .ok_or_else(|| Error::Protocol("the receiver named no control port".into()))?;
    Ok((data, control, stream_latency(first)?))
}

/// Identify a failing operation without including a request, URL or pairing data.
fn stage(label: &str, error: Error) -> Error {
    match error {
        Error::Refused { status, .. } => Error::Refused {
            method: label.into(),
            status,
        },
        Error::Io(why) => Error::Io(format!("{label}: {why}")),
        Error::Protocol(why) => Error::Protocol(format!("{label}: {why}")),
        other => other,
    }
}

type TimingOwner = std::sync::Arc<std::sync::Mutex<stream::Timing>>;

fn start_session(
    conn: &mut Conn,
    address: Ipv4Addr,
    timing: Timing,
    keys: &Keys,
    uri: &str,
    mirror_id: Option<&str>,
) -> Result<(Option<TimingOwner>, bool), Error> {
    let (ntp, port) = match timing {
        Timing::Ntp => {
            let socket = UdpSocket::bind((conn.local, 0))?;
            let port = socket.local_addr()?.port();
            (Some(stream::start_timing(socket)?), port)
        }
        Timing::Ptp => (None, 0),
    };
    // The sender answers clock probes. The receiver need not advertise a return port.
    let answer = match first_setup(conn, uri, timing, port, mirror_id) {
        Err(Error::Refused {
            status: 400 | 415 | 461 | 501 | 551,
            ..
        }) if timing == Timing::Ntp => {
            return Err(Error::TimingUnsupported("NTP timing was refused".into()))
        }
        result => result.map_err(|e| stage("session setup", e))?,
    };
    if timing == Timing::Ntp
        && answer
            .get("timingProtocol")
            .and_then(Value::as_str)
            .is_some_and(|p| p.eq_ignore_ascii_case("PTP"))
    {
        return Err(Error::TimingUnsupported("receiver requires PTP".into()));
    }
    if let Some(port) = port_of(&answer, "eventPort") {
        open_events(&mut conn.client, address, port, keys)?;
    }
    Ok((ntp, answer.get("skipRecord") == Some(&Value::Bool(true))))
}

fn record(
    client: &mut Client,
    uri: &str,
    headers: Vec<(&'static str, String)>,
) -> Result<(), Error> {
    ok(
        "RECORD",
        client.call(Request {
            method: "RECORD",
            uri,
            headers,
            body: None,
        })?,
    )?;
    Ok(())
}

/// One try at a session with the timing `timing`.
fn attempt(target: &Target, pairing: Option<&Pairing>, timing: Timing) -> Result<Stream, Error> {
    let mut conn = open(target).map_err(|e| stage("connect", e))?;
    let info = read_info(&mut conn.client)?;
    let secret =
        authenticate(&mut conn.client, &info, pairing).map_err(|e| stage("authentication", e))?;

    let event_keys = Keys::events(&secret).map_err(Error::Protocol)?;
    drop(secret);
    let local = conn.local;
    let control = UdpSocket::bind((local, 0))?;
    let control_port = control.local_addr()?.port();
    let uri = format!("rtsp://{local}/{}", random_u32()?);
    let (ntp, _) = start_session(&mut conn, target.address, timing, &event_keys, &uri, None)?;
    let clock = match timing {
        Timing::Ntp => Clock::Ntp,
        Timing::Ptp => Clock::Ptp(Master::start(local, target.address)?),
    };

    // Some TVs accept both orderings but play silently if the stream is set up first.
    let seq = random_u32()? as u16;
    let timestamp = random_u32()?;
    record(
        &mut conn.client,
        &uri,
        vec![
            ("Range", "npt=0-".into()),
            ("RTP-Info", format!("seq={seq};rtptime={timestamp}")),
        ],
    )?;
    if timing == Timing::Ptp {
        call_peers(&mut conn.client, &uri, local, target.address)?;
    }
    let key = crypto::random_array::<32>().map_err(Error::Protocol)?;
    let (data_port, control_to, latency) = stream_setup(&mut conn.client, &uri, control_port, &key)
        .map_err(|e| stage("stream setup", e))?;
    let level = format!("volume: {:.6}\r\n", volume_db(target.volume));
    let reply = conn.client.call(Request {
        method: "SET_PARAMETER",
        uri: &uri,
        headers: Vec::new(),
        body: Some(("text/parameters", level.into_bytes())),
    })?;
    // Samsung Q70 applies the requested volume but answers 500 (pyatv #2660).
    // Keep remote control there. Unsupported parameters need local gain instead.
    let volume_status = reply.status;
    if !matches!(volume_status, 405 | 451 | 500 | 501) {
        ok("SET_PARAMETER volume", reply)?;
    }

    let wire = Wire {
        audio: UdpSocket::bind((local, 0))?,
        control,
        timing: ntp,
        audio_to: SocketAddr::new(IpAddr::V4(target.address), data_port),
        control_to: SocketAddr::new(IpAddr::V4(target.address), control_to),
    };
    let setup = Setup {
        latency,
        cipher: Cipher::Chacha(key),
        clock,
        ssrc: random_u32()?,
    };
    let stream = Stream::start(
        wire,
        setup,
        seq,
        timestamp,
        conn.client,
        uri,
        stream::command_channel(),
    )
    .map_err(Error::Io)?;
    stream.configure_volume(volume_status, target.volume);
    Ok(stream)
}

/// The PTP peer list includes the receiver and sender addresses.
fn call_peers(
    client: &mut Client,
    uri: &str,
    local: Ipv4Addr,
    peer: Ipv4Addr,
) -> Result<(), Error> {
    let list = Value::Array(vec![
        Value::text(&peer.to_string()),
        Value::text(&local.to_string()),
    ]);
    ok(
        "SETPEERS",
        client.call(Request {
            method: "SETPEERS",
            uri,
            headers: Vec::new(),
            body: Some(("/peer-list-changed", bplist::encode(&list))),
        })?,
    )?;
    Ok(())
}

/// Keep clock and event sockets alive for the lifetime of URL playback.
/// Photos and status-only reconnections use the authenticated channel alone.
pub(crate) struct VideoControl {
    screen: Box<mirror::Screen>,
    conn: Conn,
    keys: Keys,
    address: Ipv4Addr,
    ntp: Option<TimingOwner>,
    ptp: Option<Master>,
    port: u16,
    pairing: Option<Pairing>,
    recovery: Option<Client>,
    pub(crate) info: Info,
    uri: String,
    pub(crate) id: String,
}

impl VideoControl {
    pub(crate) fn client(&mut self) -> &mut Client {
        self.recovery.as_mut().unwrap_or(&mut self.conn.client)
    }

    pub(crate) fn begin(&mut self) -> Result<(), Error> {
        match self.begin_with(Timing::Ntp) {
            Err(Error::TimingUnsupported(_)) => {
                // Only initial timing negotiation can retry. No URL has been sent.
                self.conn.client.shutdown();
                *self = video_control(self.address, self.port, self.pairing.as_ref())?;
                self.begin_with(Timing::Ptp)
            }
            result => result,
        }
    }

    fn begin_with(&mut self, timing: Timing) -> Result<(), Error> {
        let local = self.conn.local;
        let uri = format!("rtsp://{local}/{}", random_u32()?);
        self.ntp = start_session(&mut self.conn, self.address, timing, &self.keys, &uri, None)?.0;
        if timing == Timing::Ptp {
            self.ptp = Some(Master::start(local, self.address)?);
        }
        self.uri = uri.clone();
        self.feedback()?;
        record(self.client(), &uri, Vec::new())?;
        if timing == Timing::Ptp {
            call_peers(&mut self.conn.client, &uri, local, self.address)?;
        }
        Ok(())
    }

    pub(crate) fn video_stream(&mut self, request: &Value) -> Result<Value, Error> {
        call_plist(&mut self.conn.client, "SETUP", &self.uri, request)
    }

    pub(crate) fn reconnect(&mut self, port: u16, pairing: Option<&Pairing>) -> Result<(), Error> {
        // The original connection owns the event socket. Closing it can end playback.
        // Keep at most one additional control connection, without repeating RECORD or /play.
        self.recovery = Some(open_control(self.address, port, pairing)?);
        Ok(())
    }

    pub(crate) fn feedback(&mut self) -> Result<(), Error> {
        let answer = self.client().call(Request {
            method: "POST",
            uri: "/feedback",
            headers: Vec::new(),
            body: None,
        })?;
        // Some TVs do not implement feedback. Their control stream remains usable.
        if !matches!(answer.status, 404 | 405 | 501) {
            ok("feedback", answer)?;
        }
        Ok(())
    }
}

/// Open an authenticated, encrypted AirPlay 2 control connection.
pub fn open_control(
    address: Ipv4Addr,
    port: u16,
    pairing: Option<&Pairing>,
) -> Result<Client, Error> {
    Ok(video_control(address, port, pairing)?.conn.client)
}

pub(crate) fn video_control(
    address: Ipv4Addr,
    port: u16,
    pairing: Option<&Pairing>,
) -> Result<VideoControl, Error> {
    let target = Target {
        address,
        port,
        volume: 0,
    };
    let mut conn = open(&target).map_err(|e| stage("connect", e))?;
    let info = read_info(&mut conn.client)?;
    let secret =
        authenticate(&mut conn.client, &info, pairing).map_err(|e| stage("authentication", e))?;
    let keys = Keys::events(&secret).map_err(Error::Protocol)?;
    let screen = mirror::Screen::prepare(&secret).map_err(Error::Protocol)?;
    Ok(VideoControl {
        screen: Box::new(screen),
        conn,
        keys,
        address,
        ntp: None,
        ptp: None,
        port,
        pairing: pairing.cloned(),
        recovery: None,
        info,
        uri: String::new(),
        id: pairing::uuid()?,
    })
}

/// Make a session with `target` and start its threads; the stream is silent until a pipe is
/// written to. `pairing` is what a PIN pairing left (without it the receiver must take transient
/// pairing, or the answer is [`Error::PinNeeded`]). The receiver's clock is NTP if it accepts,
/// else PTP with us the master.
pub fn connect(target: &Target, pairing: Option<&Pairing>) -> Result<Stream, Error> {
    match attempt(target, pairing, Timing::Ntp) {
        Err(Error::TimingUnsupported(_)) => attempt(target, pairing, Timing::Ptp),
        other => other,
    }
}

/// A pairing with a code in progress: the receiver shows the code once [`PinSession::start`]
/// has been asked, and [`PinSession::finish`] pairs with it.
pub struct PinSession {
    client: Client,
}

impl PinSession {
    /// Ask the receiver to show a code.
    pub fn start(target: &Target) -> Result<PinSession, Error> {
        let mut conn = open(target).map_err(|e| stage("connect", e))?;
        ok(
            "POST /pair-pin-start",
            conn.client.call(Request {
                method: "POST",
                uri: "/pair-pin-start",
                headers: Vec::new(),
                body: Some(("application/octet-stream", Vec::new())),
            })?,
        )?;
        Ok(PinSession {
            client: conn.client,
        })
    }

    /// Pair with the code entered; the pairing to keep.
    pub fn finish(mut self, pin: &str) -> Result<Pairing, Error> {
        let pairing = pairing::setup_pin(&mut self.client, pin);
        self.client.shutdown();
        pairing
    }
}
