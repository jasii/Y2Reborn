//! A RAOP receiver in the test: TCP for RTSP, UDP for audio, control and timing, on 127.0.0.1.
//! It records what the sender says and sends, so the whole conversation and the audio can be
//! checked without a real receiver.

use super::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Instant;

/// A request the fake received.
#[derive(Clone, Debug)]
struct Seen {
    method: String,
    headers: Vec<(String, String)>,
    body: String,
}

impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

#[derive(Default)]
struct Options {
    /// Answer this method with this status instead of 200.
    refuse: Option<(&'static str, u16)>,
}

struct Fake {
    port: u16,
    seen: Arc<Mutex<Vec<Seen>>>,
    audio: Arc<Mutex<Vec<Vec<u8>>>>,
    control: Arc<Mutex<Vec<Vec<u8>>>>,
    hang_up: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
}

impl Drop for Fake {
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

fn read_request(reader: &mut BufReader<TcpStream>) -> Option<Seen> {
    let mut line = String::new();
    if reader.read_line(&mut line).ok()? == 0 {
        return None;
    }
    let method = line.split(' ').next()?.to_owned();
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
        method,
        headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    })
}

impl Fake {
    fn start(options: Options) -> Fake {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let done = Arc::new(AtomicBool::new(false));
        let audio_socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let control_socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let ports = (
            audio_socket.local_addr().unwrap().port(),
            control_socket.local_addr().unwrap().port(),
        );
        let fake = Fake {
            port,
            seen: Arc::default(),
            audio: Arc::default(),
            control: Arc::default(),
            hang_up: Arc::default(),
            done: done.clone(),
        };
        collect(audio_socket, fake.audio.clone(), done.clone());
        collect(control_socket, fake.control.clone(), done.clone());
        let (seen, hang_up) = (fake.seen.clone(), fake.hang_up.clone());
        thread::spawn(move || {
            let Ok((stream, _)) = listener.accept() else {
                return;
            };
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);
            while let Some(request) = read_request(&mut reader) {
                let status = options
                    .refuse
                    .filter(|(method, _)| *method == request.method)
                    .map_or(200, |(_, status)| status);
                let mut extra = String::new();
                if request.method == "SETUP" {
                    extra = format!(
                        "Transport: RTP/AVP/UDP;unicast;mode=record;server_port={};\
                         control_port={};timing_port=9\r\nSession: 1\r\n",
                        ports.0, ports.1
                    );
                }
                if request.method == "RECORD" {
                    extra = "Audio-Latency: 11025\r\n".into();
                }
                let cseq = request.header("CSeq").unwrap_or("0").to_owned();
                seen.lock().unwrap().push(request);
                let answer = format!("RTSP/1.0 {status} X\r\nCSeq: {cseq}\r\n{extra}\r\n");
                if writer.write_all(answer.as_bytes()).is_err() {
                    return;
                }
                if hang_up.load(Ordering::Acquire) {
                    return;
                }
            }
        });
        fake
    }

    fn target(&self, support: Support) -> Target {
        Target {
            address: Ipv4Addr::LOCALHOST,
            port: self.port,
            support,
            volume: 20,
        }
    }

    fn methods(&self) -> Vec<String> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .map(|s| s.method.clone())
            .collect()
    }

    fn request(&self, method: &str) -> Option<Seen> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|s| s.method == method)
            .cloned()
    }

    fn audio_packets(&self) -> Vec<Vec<u8>> {
        self.audio.lock().unwrap().clone()
    }

    fn syncs(&self) -> Vec<Vec<u8>> {
        self.control
            .lock()
            .unwrap()
            .iter()
            .filter(|p| p.len() == 20)
            .cloned()
            .collect()
    }

    /// The sender's control and timing ports, from its SETUP.
    fn client_ports(&self) -> (u16, u16) {
        let setup = self.request("SETUP").unwrap();
        let transport = setup.header("Transport").unwrap();
        (
            parameter(transport, "control_port").unwrap(),
            parameter(transport, "timing_port").unwrap(),
        )
    }
}

const CLEAR: Support = Support {
    clear: true,
    rsa: true,
    password: false,
};

fn wait_for(what: &str, mut condition: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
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

/// Write all of `pcm` into the pipe, as a sink thread does.
fn play(pipe: &Pipe, pcm: &[u8]) {
    let mut at = 0;
    let end = Instant::now() + Duration::from_secs(10);
    while at < pcm.len() {
        assert!(Instant::now() < end, "the pipe stopped taking audio");
        at += pipe.write(&pcm[at..]).unwrap() * 4;
    }
}

/// The PCM of the packets, in sequence order from the first one.
fn decoded(packets: &[Vec<u8>]) -> Vec<u8> {
    let mut packets: Vec<&Vec<u8>> = packets.iter().filter(|p| p.len() > 12).collect();
    packets.sort_by_key(|p| u16::from_be_bytes([p[2], p[3]]));
    packets
        .iter()
        .flat_map(|p| alac::decode(&p[12..]).unwrap())
        .collect()
}

#[test]
fn the_handshake_goes_in_order_and_says_what_the_stream_is() {
    let fake = Fake::start(Options::default());
    let stream = connect(&fake.target(CLEAR)).unwrap();
    assert_eq!(
        fake.methods(),
        ["OPTIONS", "ANNOUNCE", "SETUP", "RECORD", "SET_PARAMETER"]
    );
    let announce = fake.request("ANNOUNCE").unwrap();
    assert_eq!(announce.header("Content-Type"), Some("application/sdp"));
    assert!(announce.body.contains("a=rtpmap:96 AppleLossless"));
    assert!(announce
        .body
        .contains("a=fmtp:96 352 0 16 40 10 14 2 255 0 0 44100"));
    assert!(!announce.body.contains("rsaaeskey"));
    let setup = fake.request("SETUP").unwrap();
    let transport = setup.header("Transport").unwrap();
    assert!(transport.contains("mode=record") && transport.contains("control_port="));
    let record = fake.request("RECORD").unwrap();
    assert!(record.header("RTP-Info").unwrap().starts_with("seq="));
    assert_eq!(record.header("Session"), Some("1"));
    assert_eq!(
        fake.request("SET_PARAMETER").unwrap().body,
        "volume: -24.000000\r\n"
    );
    assert_eq!(stream.latency_ms(), 250);
}

#[test]
fn a_receiver_that_wants_encryption_gets_a_wrapped_key() {
    let fake = Fake::start(Options::default());
    let rsa_only = Support {
        clear: false,
        rsa: true,
        password: false,
    };
    let stream = connect(&fake.target(rsa_only)).unwrap();
    let body = fake.request("ANNOUNCE").unwrap().body;
    let key = body
        .lines()
        .find_map(|l| l.strip_prefix("a=rsaaeskey:"))
        .unwrap();
    assert_eq!(key.len(), 342);
    assert!(body
        .lines()
        .any(|l| l.starts_with("a=aesiv:") && !l.ends_with('=')));
    let pipe = stream.pipe();
    play(&pipe, &music(alac::PCM_BYTES / 4 * 3));
    wait_for("encrypted audio", || fake.audio_packets().len() >= 3);
    let packet = &fake.audio_packets()[0];
    assert_eq!(packet.len(), 12 + alac::FRAME_BYTES);
    // The test decoder accepts any seven matching header bits. Random
    // ciphertext can pass that check, so compare the actual plaintext.
    let clear = alac::verbatim(&music(alac::PCM_BYTES / 4)).unwrap();
    assert_ne!(&packet[12..], clear.as_slice());
}

#[test]
fn a_receiver_with_a_password_is_told_so() {
    let fake = Fake::start(Options {
        refuse: Some(("ANNOUNCE", 401)),
    });
    assert_eq!(connect(&fake.target(CLEAR)).err(), Some(Error::Password));
    let refused = Fake::start(Options {
        refuse: Some(("SETUP", 453)),
    });
    assert!(matches!(
        connect(&refused.target(CLEAR)).err(),
        Some(Error::Refused { status: 453, .. })
    ));
}

#[test]
fn the_music_arrives_whole_in_order_with_syncs() {
    let fake = Fake::start(Options::default());
    let stream = connect(&fake.target(CLEAR)).unwrap();
    let pipe = stream.pipe();
    let frames = FRAMES * 40;
    let pcm = music(frames);
    play(&pipe, &pcm);
    wait_for("40 packets", || fake.audio_packets().len() >= 40);
    let packets = fake.audio_packets();
    assert_eq!(packets[0][1], 0xe0);
    assert!(packets[1..].iter().all(|p| p[1] == 0x60));
    let seqs: Vec<u16> = packets
        .iter()
        .map(|p| u16::from_be_bytes([p[2], p[3]]))
        .collect();
    assert!(seqs.windows(2).all(|w| w[1] == w[0].wrapping_add(1)));
    let stamps: Vec<u32> = packets
        .iter()
        .map(|p| u32::from_be_bytes([p[4], p[5], p[6], p[7]]))
        .collect();
    assert!(stamps
        .windows(2)
        .all(|w| w[1] == w[0].wrapping_add(FRAMES as u32)));
    assert_eq!(decoded(&packets), pcm);
    wait_for("a sync", || !fake.syncs().is_empty());
    let sync = &fake.syncs()[0];
    assert_eq!(sync[0], 0x90);
    let now = u32::from_be_bytes([sync[16], sync[17], sync[18], sync[19]]);
    assert_eq!(now, stamps[0]);
    let playing = u32::from_be_bytes([sync[4], sync[5], sync[6], sync[7]]);
    assert_eq!(playing, now.wrapping_sub(11_025));
}

#[test]
fn the_delay_counts_what_is_written_and_not_yet_heard() {
    let fake = Fake::start(Options::default());
    let stream = connect(&fake.target(CLEAR)).unwrap();
    let pipe = stream.pipe();
    assert_eq!(pipe.delay(), 0);
    play(&pipe, &music(FRAMES * 20));
    let delay = pipe.delay();
    assert!(delay > 0 && delay <= (FRAMES * 20) as u64, "{delay}");
    // The receiver's quarter second has passed in a moment, then the rest plays out.
    wait_for("the music to be heard", || pipe.delay() == 0);
}

#[test]
fn a_missed_packet_is_sent_again_and_the_clock_is_answered() {
    let fake = Fake::start(Options::default());
    let stream = connect(&fake.target(CLEAR)).unwrap();
    let pipe = stream.pipe();
    play(&pipe, &music(FRAMES * 10));
    wait_for("10 packets", || fake.audio_packets().len() >= 10);
    let (control, timing) = fake.client_ports();
    let me = UdpSocket::bind("127.0.0.1:0").unwrap();
    me.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let packets = fake.audio_packets();
    let wanted = u16::from_be_bytes([packets[3][2], packets[3][3]]);
    let mut request = vec![0x80, 0xd5, 0, 1];
    request.extend_from_slice(&wanted.to_be_bytes());
    request.extend_from_slice(&2u16.to_be_bytes());
    me.send_to(&request, ("127.0.0.1", control)).unwrap();
    let mut buffer = [0u8; 2048];
    for original in &packets[3..5] {
        let length = me.recv(&mut buffer).unwrap();
        assert_eq!(buffer[..4], [0x80, 0xd6, 0, 1]);
        assert_eq!(&buffer[4..length], original.as_slice());
    }
    let mut ask = [0u8; 32];
    ask[0] = 0x80;
    ask[1] = 0xd2;
    ask[3] = 7;
    ask[24..32].copy_from_slice(&[9, 8, 7, 6, 5, 4, 3, 2]);
    me.send_to(&ask, ("127.0.0.1", timing)).unwrap();
    let length = me.recv(&mut buffer).unwrap();
    assert_eq!(length, 32);
    assert_eq!(buffer[..4], [0x80, 0xd3, 0, 7]);
    assert_eq!(buffer[8..16], [9, 8, 7, 6, 5, 4, 3, 2]);
}

#[test]
fn a_pause_flushes_and_resuming_sends_the_unheard_music_again() {
    let fake = Fake::start(Options::default());
    let stream = connect(&fake.target(CLEAR)).unwrap();
    let pipe = stream.pipe();
    let pcm = music(FRAMES * 120);
    play(&pipe, &pcm);
    wait_for("audio", || fake.audio_packets().len() >= 60);
    pipe.pause(true);
    // Only the paused clock is stable. The last packet can end in silence.
    let remaining = pipe.delay() as usize;
    let packets = remaining.div_ceil(FRAMES);
    let flush = fake.request("FLUSH").unwrap();
    assert!(flush.header("RTP-Info").unwrap().contains("rtptime="));
    let before = fake.audio_packets().len();
    thread::sleep(Duration::from_millis(300));
    assert_eq!(
        fake.audio_packets().len(),
        before,
        "nothing is sent while paused"
    );
    pipe.pause(false);
    wait_for("the rest", || {
        fake.audio_packets().len() >= before + packets
    });
    let again = fake.audio_packets()[before..].to_vec();
    assert_eq!(again[0][1], 0xe0);
    let music_again = decoded(&again);
    // What plays after the pause starts at the first frame not heard before it.
    assert_eq!(again.len(), packets);
    let bytes = remaining * 4;
    assert_eq!(music_again[..bytes], pcm[pcm.len() - bytes..]);
    assert!(music_again[bytes..].iter().all(|&byte| byte == 0));
}

#[test]
fn skipping_discards_and_the_next_song_starts_clean() {
    let fake = Fake::start(Options::default());
    let stream = connect(&fake.target(CLEAR)).unwrap();
    let pipe = stream.pipe();
    play(&pipe, &music(FRAMES * 40));
    wait_for("audio", || fake.audio_packets().len() >= 10);
    pipe.discard();
    assert!(fake.request("FLUSH").is_some());
    assert_eq!(pipe.delay(), 0);
    let before = fake.audio_packets().len();
    let next: Vec<u8> = music(FRAMES * 4).iter().map(|b| b ^ 0x55).collect();
    play(&pipe, &next);
    wait_for("the next song", || fake.audio_packets().len() >= before + 4);
    let packets = fake.audio_packets();
    assert_eq!(packets[before][1], 0xe0);
    assert_eq!(decoded(&packets[before..before + 4]), next);
}

#[test]
fn the_volume_progress_and_teardown_reach_the_receiver() {
    let fake = Fake::start(Options::default());
    let stream = connect(&fake.target(CLEAR)).unwrap();
    stream.set_volume(50);
    wait_for("the volume", || {
        fake.request("SET_PARAMETER")
            .is_some_and(|s| s.body.contains("-15.000000"))
    });
    stream.set_volume(0);
    wait_for("the mute", || {
        fake.request("SET_PARAMETER")
            .is_some_and(|s| s.body.contains("-144.000000"))
    });
    stream.progress(10_000, 200_000);
    wait_for("the progress", || {
        fake.request("SET_PARAMETER")
            .is_some_and(|s| s.body.starts_with("progress: "))
    });
    stream.close();
    wait_for("the teardown", || fake.request("TEARDOWN").is_some());
}

#[test]
fn a_receiver_that_hangs_up_is_lost() {
    let fake = Fake::start(Options::default());
    let stream = connect(&fake.target(CLEAR)).unwrap();
    assert_eq!(stream.lost(), None);
    // The next answer is its last: it closes the connection after it.
    fake.hang_up.store(true, Ordering::Release);
    stream.set_volume(10);
    wait_for("the loss", || stream.lost().is_some());
    let pipe = stream.pipe();
    // A lost stream takes no more music, and a write does not fail loudly.
    assert_eq!(pipe.write(&music(10)).unwrap(), 0);
}
