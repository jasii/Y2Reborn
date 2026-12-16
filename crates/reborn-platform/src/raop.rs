//! AirPlay 1 (RAOP) sender: the player decodes, equalises and sends the sound; the receiver
//! only plays it.
//!
//! A session is an RTSP conversation over TCP (`OPTIONS`, `ANNOUNCE` with the description of an
//! Apple Lossless stream, `SETUP` with our control and timing ports, `RECORD`, then `SET_PARAMETER`
//! for the volume, `FLUSH` and `TEARDOWN`) and an RTP stream over UDP: 352 frames of 44.1 kHz
//! 16-bit stereo per packet, each carried as a verbatim (uncompressed) ALAC frame, with sync
//! packets on the control port, resend requests answered from the history, and timing requests
//! answered on the timing port. A receiver that insists on encryption (TXT `et` without 0) gets
//! AES-128-CBC with a key wrapped under the receivers' RSA public key.
//!
//! * [`alac`]: the verbatim frame. [`rtp`]: the packets. [`rtsp`]: the text protocol.
//! * [`sdp`]: the ANNOUNCE body. [`crypto`]: the key and the AES.
//! * [`stream`]: the pacer, the history and the threads behind [`Stream`] and [`Pipe`].
//!
//! `examples/raop_send.rs` sends a WAV file to a receiver.

use rtsp::{Client, Request, Response};
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::time::Duration;
use stream::{Setup, Wire};

pub mod airplay2;
pub mod alac;
pub mod crypto;
mod metadata;
pub(crate) use metadata::png;
pub mod rtp;
pub mod rtsp;
pub mod sdp;
mod stream;

#[cfg(test)]
mod fake_receiver_tests;

pub use stream::{progress_text, volume_db, Pipe, Stream};

/// The only rate and frame size: 44.1 kHz, 352 frames of 16-bit stereo per packet.
pub const SAMPLE_RATE: u32 = 44_100;
pub const FRAMES: usize = 352;

/// The receiver's buffer when it does not say: two seconds.
const DEFAULT_LATENCY: u32 = 88_200;

/// The most latency taken from a receiver (five seconds), and the least (a quarter second).
const LATENCY_RANGE: (u32, u32) = (SAMPLE_RATE / 4, SAMPLE_RATE * 5);

/// How long connecting to a receiver may take.
const CONNECT_TIME: Duration = Duration::from_secs(3);

/// Why a session could not be made, or ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The network: no connection, a socket, a broken conversation.
    Io(String),
    /// The receiver is protected by a password.
    Password,
    /// The receiver wants something this sender does not do.
    Unsupported(String),
    /// The receiver refused a request.
    Refused { method: String, status: u16 },
    /// The receiver's answer did not make sense.
    Protocol(String),
}

impl Error {
    /// A sentence for the log.
    pub fn text(&self) -> String {
        match self {
            Error::Io(why) => format!("network error: {why}"),
            Error::Password => "needs a password".into(),
            Error::Unsupported(what) => what.clone(),
            Error::Refused { method, status } => format!("{method} refused ({status})"),
            Error::Protocol(why) => why.clone(),
        }
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Error {
        Error::Io(error.to_string())
    }
}

/// What the receiver's TXT records say it accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Support {
    /// An unencrypted stream is accepted (`et` has 0, or is not given).
    pub clear: bool,
    /// An RSA/AES stream is accepted (`et` has 1).
    pub rsa: bool,
    /// A password protects the receiver (`pw`).
    pub password: bool,
}

impl Support {
    pub fn of(txt: &[(String, String)]) -> Support {
        let value = |key: &str| {
            txt.iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(key))
                .map(|(_, value)| value.as_str())
        };
        let types: Vec<&str> = value("et")
            .map(|list| list.split(',').map(str::trim).collect())
            .unwrap_or_default();
        let password = matches!(value("pw"), Some("true" | "1" | "yes"))
            || value("sf")
                .and_then(|flags| u32::from_str_radix(flags.trim_start_matches("0x"), 16).ok())
                .is_some_and(|flags| flags & 0x80 != 0);
        Support {
            clear: types.is_empty() || types.contains(&"0"),
            rsa: types.contains(&"1"),
            password,
        }
    }
}

/// A receiver to send to.
#[derive(Debug, Clone)]
pub struct Target {
    pub address: Ipv4Addr,
    /// The RAOP service's port.
    pub port: u16,
    pub support: Support,
    /// The receiver's volume to start at, 0 to 100.
    pub volume: u8,
}

/// The parameters of a header such as `Transport`, by name.
fn parameter(header: &str, name: &str) -> Option<u16> {
    header.split(';').find_map(|part| {
        let (key, value) = part.split_once('=')?;
        (key.trim() == name).then(|| value.trim().parse().ok())?
    })
}

fn random_u32() -> Result<u32, Error> {
    let mut bytes = [0u8; 4];
    openssl::rand::rand_bytes(&mut bytes).map_err(|e| Error::Io(e.to_string()))?;
    Ok(u32::from_be_bytes(bytes))
}

/// The receiver's buffer in frames, from the `Audio-Latency` header of the RECORD answer.
fn latency_of(response: &Response) -> u32 {
    response
        .header("Audio-Latency")
        .and_then(|text| text.trim().parse::<u32>().ok())
        .map_or(DEFAULT_LATENCY, |frames| {
            frames.clamp(LATENCY_RANGE.0, LATENCY_RANGE.1)
        })
}

/// An answer that must be a success.
fn ok(method: &str, response: Response) -> Result<Response, Error> {
    match response.status {
        200..=299 => Ok(response),
        401 => Err(Error::Password),
        status => Err(Error::Refused {
            method: method.to_owned(),
            status,
        }),
    }
}

/// Make a session with `target` and start its threads. The stream is silent until a [`Pipe`]
/// is written to.
pub fn connect(target: &Target) -> Result<Stream, Error> {
    if target.support.password {
        return Err(Error::Password);
    }
    if !target.support.clear && !target.support.rsa {
        return Err(Error::Unsupported(
            "This AirPlay device needs a newer AirPlay".into(),
        ));
    }
    let address = SocketAddr::new(IpAddr::V4(target.address), target.port);
    let tcp = TcpStream::connect_timeout(&address, CONNECT_TIME)?;
    let local = match tcp.local_addr()?.ip() {
        IpAddr::V4(local) => local,
        IpAddr::V6(_) => return Err(Error::Unsupported("IPv6 is not used".into())),
    };
    let audio = UdpSocket::bind((local, 0))?;
    let control = UdpSocket::bind((local, 0))?;
    let timing = UdpSocket::bind((local, 0))?;
    let (control_port, timing_port) = (control.local_addr()?.port(), timing.local_addr()?.port());

    let instance = format!("{:08X}{:08X}", random_u32()?, random_u32()?);
    let mut client = Client::new(
        tcp,
        vec![
            ("User-Agent", "Reborn AirPlay".into()),
            ("Client-Instance", instance.clone()),
            ("DACP-ID", instance),
            ("Active-Remote", random_u32()?.to_string()),
        ],
    )?;
    let session = random_u32()?;
    let uri = format!("rtsp://{local}/{session}");
    let rtsp_error = |error: io::Error| Error::Io(error.to_string());

    ok(
        "OPTIONS",
        client
            .call(Request {
                method: "OPTIONS",
                uri: "*",
                headers: Vec::new(),
                body: None,
            })
            .map_err(rtsp_error)?,
    )?;

    let key = if target.support.clear {
        None
    } else {
        Some(crypto::StreamKey::random().map_err(Error::Unsupported)?)
    };
    let wrapped = match &key {
        Some(key) => Some(key.wrapped().map_err(Error::Unsupported)?),
        None => None,
    };
    let iv = key.as_ref().map(crypto::StreamKey::iv_text);
    let keys = wrapped
        .as_deref()
        .zip(iv.as_deref())
        .map(|(wrapped_key, iv)| sdp::Keys { wrapped_key, iv });
    let body = sdp::announce(session, local, target.address, keys);
    ok(
        "ANNOUNCE",
        client
            .call(Request {
                method: "ANNOUNCE",
                uri: &uri,
                headers: Vec::new(),
                body: Some(("application/sdp", body.into_bytes())),
            })
            .map_err(rtsp_error)?,
    )?;

    let timing = stream::start_timing(timing)?;
    let transport = format!(
        "RTP/AVP/UDP;unicast;interleaved=0-1;mode=record;control_port={control_port};\
         timing_port={timing_port}"
    );
    let setup = ok(
        "SETUP",
        client
            .call(Request {
                method: "SETUP",
                uri: &uri,
                headers: vec![("Transport", transport)],
                body: None,
            })
            .map_err(rtsp_error)?,
    )?;
    let answer = setup
        .header("Transport")
        .ok_or_else(|| Error::Protocol("SETUP answered without a Transport".into()))?;
    let port = |name: &str| parameter(answer, name);
    let audio_port = port("server_port")
        .ok_or_else(|| Error::Protocol("the receiver named no audio port".into()))?;
    let control_to = port("control_port")
        .ok_or_else(|| Error::Protocol("the receiver named no control port".into()))?;
    if let Some(id) = setup.header("Session") {
        client.set_session(id);
    }

    let seq = random_u32()? as u16;
    let timestamp = random_u32()?;
    let record = ok(
        "RECORD",
        client
            .call(Request {
                method: "RECORD",
                uri: &uri,
                headers: vec![
                    ("Range", "npt=0-".into()),
                    ("RTP-Info", format!("seq={seq};rtptime={timestamp}")),
                ],
                body: None,
            })
            .map_err(rtsp_error)?,
    )?;
    let latency = latency_of(&record);
    let level = format!("volume: {:.6}\r\n", volume_db(target.volume));
    ok(
        "SET_PARAMETER",
        client
            .call(Request {
                method: "SET_PARAMETER",
                uri: &uri,
                headers: Vec::new(),
                body: Some(("text/parameters", level.into_bytes())),
            })
            .map_err(rtsp_error)?,
    )?;

    let wire = Wire {
        audio,
        control,
        timing: Some(timing),
        audio_to: SocketAddr::new(IpAddr::V4(target.address), audio_port),
        control_to: SocketAddr::new(IpAddr::V4(target.address), control_to),
    };
    let setup = Setup {
        latency,
        cipher: match key {
            Some(key) => stream::Cipher::Aes(key),
            None => stream::Cipher::Clear,
        },
        clock: stream::Clock::Ntp,
        ssrc: random_u32()?,
    };
    Stream::start(
        wire,
        setup,
        seq,
        timestamp,
        client,
        uri,
        stream::command_channel(),
    )
    .map_err(Error::Io)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn txt(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn a_receiver_that_offers_both_gets_the_clear_stream() {
        let support = Support::of(&txt(&[("et", "0,1")]));
        assert_eq!(
            support,
            Support {
                clear: true,
                rsa: true,
                password: false
            }
        );
        assert!(Support::of(&[]).clear);
    }

    #[test]
    fn a_receiver_that_insists_on_encryption_is_known_by_its_et() {
        let support = Support::of(&txt(&[("et", "1,3")]));
        assert_eq!((support.clear, support.rsa), (false, true));
        let apple = Support::of(&txt(&[("et", "3,5")]));
        assert_eq!((apple.clear, apple.rsa), (false, false));
    }

    #[test]
    fn a_password_shows_in_pw_or_the_status_flags() {
        assert!(Support::of(&txt(&[("pw", "true")])).password);
        assert!(!Support::of(&txt(&[("pw", "false")])).password);
        assert!(Support::of(&txt(&[("sf", "0x84")])).password);
        assert!(!Support::of(&txt(&[("sf", "0x4")])).password);
    }

    #[test]
    fn transport_parameters_are_read_by_name() {
        let header = "RTP/AVP/UDP;unicast;mode=record;server_port=6000;control_port=6001";
        assert_eq!(parameter(header, "server_port"), Some(6000));
        assert_eq!(parameter(header, "control_port"), Some(6001));
        assert_eq!(parameter(header, "timing_port"), None);
        assert_eq!(parameter("server_port=abc", "server_port"), None);
    }

    #[test]
    fn the_latency_is_the_receivers_within_reason() {
        let answer = |latency: Option<&str>| Response {
            status: 200,
            reason: "OK".into(),
            headers: latency
                .map(|l| vec![("Audio-Latency".to_owned(), l.to_owned())])
                .unwrap_or_default(),
            body: Vec::new(),
        };
        assert_eq!(latency_of(&answer(Some("88200"))), 88_200);
        assert_eq!(latency_of(&answer(None)), DEFAULT_LATENCY);
        assert_eq!(latency_of(&answer(Some("1"))), SAMPLE_RATE / 4);
        assert_eq!(latency_of(&answer(Some("9999999"))), SAMPLE_RATE * 5);
        assert_eq!(latency_of(&answer(Some("soon"))), DEFAULT_LATENCY);
    }

    #[test]
    fn a_receiver_with_a_password_is_not_tried() {
        let target = Target {
            address: Ipv4Addr::LOCALHOST,
            port: 1,
            support: Support::of(&txt(&[("pw", "true")])),
            volume: 20,
        };
        assert_eq!(connect(&target).err(), Some(Error::Password));
        let newer = Target {
            support: Support::of(&txt(&[("et", "4")])),
            ..target
        };
        assert!(matches!(connect(&newer).err(), Some(Error::Unsupported(_))));
    }

    #[test]
    fn an_unauthorized_answer_is_a_password() {
        let answer = |status| Response {
            status,
            reason: String::new(),
            headers: Vec::new(),
            body: Vec::new(),
        };
        assert_eq!(ok("ANNOUNCE", answer(401)).err(), Some(Error::Password));
        assert!(matches!(
            ok("ANNOUNCE", answer(453)).err(),
            Some(Error::Refused { status: 453, .. })
        ));
        assert!(ok("ANNOUNCE", answer(200)).is_ok());
    }
}
