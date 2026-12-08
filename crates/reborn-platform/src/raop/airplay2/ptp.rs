//! A minimal PTP master (IEEE 1588 with the 802.1AS profile), the clock an AirPlay 2 receiver
//! plays our stream against.
//!
//! The receiver's `nqptp` listens to the clocks named in `SETPEERS` and works out how far each
//! is from its own. All it needs is the master saying it is one (Announce) and what its time is
//! (a Sync, then a Follow_Up carrying the time the Sync left). The master sends them from its own
//! ports 319 (event) and 320 (general) to the receiver's ports of the same numbers, as nqptp
//! accepts nothing else. Its time is the system clock, in nanoseconds since 1970.
//!
//! The sync packets of the audio stream name this clock by its identity ([`Master::clock_id`]).

use super::Error;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The event and general ports of PTP.
pub const EVENT_PORT: u16 = 319;
pub const GENERAL_PORT: u16 = 320;

/// A Sync and its Follow_Up go this often, an Announce every eighth time.
const SYNC_EVERY: Duration = Duration::from_millis(125);
const ANNOUNCE_EVERY: u64 = 8;

const SYNC: u8 = 0x0;
const FOLLOW_UP: u8 = 0x8;
const ANNOUNCE: u8 = 0xb;

/// The length of the common header.
const HEADER: usize = 34;

/// 802.1AS sets the transport-specific nibble of the first byte to 1.
const TRANSPORT_SPECIFIC: u8 = 0x10;

/// Flags: two-step (Sync is followed by Follow_Up) and the PTP timescale.
const TWO_STEP: u16 = 0x0200;
const PTP_TIMESCALE: u16 = 0x0008;

/// The common header of a message: `length` is the whole message.
fn header(kind: u8, length: usize, flags: u16, clock_id: u64, seq: u16, control: u8) -> Vec<u8> {
    let mut bytes = vec![0u8; HEADER];
    bytes[0] = TRANSPORT_SPECIFIC | kind;
    bytes[1] = 2;
    bytes[2..4].copy_from_slice(&(length as u16).to_be_bytes());
    bytes[6..8].copy_from_slice(&flags.to_be_bytes());
    bytes[20..28].copy_from_slice(&clock_id.to_be_bytes());
    bytes[28..30].copy_from_slice(&1u16.to_be_bytes());
    bytes[30..32].copy_from_slice(&seq.to_be_bytes());
    bytes[32] = control;
    // The interval, as a power of two of seconds: 1 s for an Announce, 1/8 s for the others.
    bytes[33] = if kind == ANNOUNCE { 0 } else { 0xfd };
    bytes
}

/// An Announce: this is a clock, and the best one (priorities 248, class 248, accuracy 254).
pub fn announce(clock_id: u64, seq: u16) -> Vec<u8> {
    let mut bytes = header(ANNOUNCE, HEADER + 30, PTP_TIMESCALE, clock_id, seq, 5);
    bytes.extend_from_slice(&[0; 10]);
    bytes.extend_from_slice(&37i16.to_be_bytes());
    bytes.push(0);
    bytes.push(248);
    bytes.extend_from_slice(&[248, 0xfe, 0xff, 0xff]);
    bytes.push(248);
    bytes.extend_from_slice(&clock_id.to_be_bytes());
    bytes.extend_from_slice(&0u16.to_be_bytes());
    bytes.push(0xa0);
    bytes
}

/// A Sync: its time is in the Follow_Up that follows.
pub fn sync(clock_id: u64, seq: u16) -> Vec<u8> {
    let mut bytes = header(
        SYNC,
        HEADER + 10,
        TWO_STEP | PTP_TIMESCALE,
        clock_id,
        seq,
        0,
    );
    bytes.extend_from_slice(&[0; 10]);
    bytes
}

/// The Follow_Up of a Sync: the time `time_ns` the Sync left, with the 802.1AS information TLV.
pub fn follow_up(clock_id: u64, seq: u16, time_ns: u64) -> Vec<u8> {
    let mut bytes = header(FOLLOW_UP, HEADER + 10 + 32, PTP_TIMESCALE, clock_id, seq, 2);
    let seconds = time_ns / 1_000_000_000;
    bytes.extend_from_slice(&(seconds >> 32).to_be_bytes()[6..]);
    bytes.extend_from_slice(&(seconds as u32).to_be_bytes());
    bytes.extend_from_slice(&((time_ns % 1_000_000_000) as u32).to_be_bytes());
    bytes.extend_from_slice(&3u16.to_be_bytes());
    bytes.extend_from_slice(&28u16.to_be_bytes());
    bytes.extend_from_slice(&[0x00, 0x80, 0xc2, 0, 0, 1]);
    bytes.extend_from_slice(&[0; 22]);
    bytes
}

/// A running master. It stops when dropped.
pub struct Master {
    clock_id: u64,
    stop: Arc<AtomicBool>,
}

impl Master {
    /// The time now, nanoseconds since 1970.
    pub fn now_ns() -> u64 {
        let since = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        since.as_nanos() as u64
    }

    /// Start as the master of `peer`, from ports 319 and 320 of `local`. Those ports are
    /// privileged, and taken when a PTP daemon runs here: the error says which.
    pub fn start(local: Ipv4Addr, peer: Ipv4Addr) -> Result<Master, Error> {
        let bind = |port: u16| {
            UdpSocket::bind(SocketAddrV4::new(local, port)).map_err(|e| {
                Error::TimingUnsupported(format!("PTP port {port} is not available here: {e}"))
            })
        };
        Master::start_on(
            (bind(EVENT_PORT)?, bind(GENERAL_PORT)?),
            (
                SocketAddr::new(peer.into(), EVENT_PORT),
                SocketAddr::new(peer.into(), GENERAL_PORT),
            ),
        )
    }

    /// Start with sockets already made, sending to the receiver's `(event, general)` addresses.
    pub fn start_on(
        sockets: (UdpSocket, UdpSocket),
        peer: (SocketAddr, SocketAddr),
    ) -> Result<Master, Error> {
        let (event, general) = sockets;
        let mut identity = [0u8; 8];
        openssl::rand::rand_bytes(&mut identity).map_err(|e| Error::Io(e.to_string()))?;
        // An identity made from an address (EUI-64 style) has FF FE in the middle; ours is random,
        // with the "locally administered" bit set.
        identity[0] |= 0x02;
        let clock_id = u64::from_be_bytes(identity);
        let stop = Arc::new(AtomicBool::new(false));
        let running = stop.clone();
        thread::Builder::new()
            .name("ptp-master".into())
            .spawn(move || run(&event, &general, peer, clock_id, &running))
            .map_err(|e| Error::Io(format!("could not start a thread: {e}")))?;
        Ok(Master { clock_id, stop })
    }

    /// The identity the sync packets of the stream name.
    pub fn clock_id(&self) -> u64 {
        self.clock_id
    }
}

impl Drop for Master {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

fn run(
    event: &UdpSocket,
    general: &UdpSocket,
    peer: (SocketAddr, SocketAddr),
    clock_id: u64,
    stop: &AtomicBool,
) {
    let mut seq: u16 = 0;
    let mut round: u64 = 0;
    while !stop.load(Ordering::Acquire) {
        if round.is_multiple_of(ANNOUNCE_EVERY) {
            let _ = general.send_to(&announce(clock_id, (round / ANNOUNCE_EVERY) as u16), peer.1);
        }
        let _ = event.send_to(&sync(clock_id, seq), peer.0);
        let left = Master::now_ns();
        let _ = general.send_to(&follow_up(clock_id, seq, left), peer.1);
        seq = seq.wrapping_add(1);
        round += 1;
        thread::sleep(SYNC_EVERY);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: u64 = 0x0211_2233_4455_6677;

    #[test]
    fn the_header_names_the_type_the_clock_and_the_sequence() {
        let bytes = sync(ID, 0x0102);
        assert_eq!(bytes.len(), 44);
        assert_eq!(&bytes[..4], &[0x10, 2, 0, 44]);
        assert_eq!(&bytes[6..8], &[0x02, 0x08]);
        assert_eq!(&bytes[20..28], &ID.to_be_bytes());
        assert_eq!(&bytes[28..32], &[0, 1, 1, 2]);
        assert_eq!(&bytes[32..34], &[0, 0xfd]);
    }

    #[test]
    fn an_announce_names_itself_the_grandmaster() {
        let bytes = announce(ID, 7);
        assert_eq!(bytes.len(), 64);
        assert_eq!(bytes[0], 0x1b);
        assert_eq!(u16::from_be_bytes([bytes[2], bytes[3]]), 64);
        assert_eq!(bytes[32], 5);
        // Priority 1, class, accuracy, variance, priority 2, grandmaster, steps, source.
        assert_eq!(bytes[47], 248);
        assert_eq!(&bytes[48..52], &[248, 0xfe, 0xff, 0xff]);
        assert_eq!(bytes[52], 248);
        assert_eq!(&bytes[53..61], &ID.to_be_bytes());
        assert_eq!(&bytes[61..63], &[0, 0]);
    }

    #[test]
    fn a_follow_up_carries_the_time_in_seconds_and_nanoseconds() {
        let time = 1_700_000_000u64 * 1_000_000_000 + 123_456_789;
        let bytes = follow_up(ID, 9, time);
        assert_eq!(bytes.len(), 76);
        assert_eq!(bytes[0], 0x18);
        assert_eq!(u16::from_be_bytes([bytes[2], bytes[3]]), 76);
        assert_eq!(bytes[32], 2);
        assert_eq!(&bytes[34..36], &[0, 0]);
        assert_eq!(
            u32::from_be_bytes([bytes[36], bytes[37], bytes[38], bytes[39]]),
            1_700_000_000
        );
        assert_eq!(
            u32::from_be_bytes([bytes[40], bytes[41], bytes[42], bytes[43]]),
            123_456_789
        );
        assert_eq!(&bytes[44..48], &[0, 3, 0, 28]);
        assert_eq!(&bytes[48..51], &[0x00, 0x80, 0xc2]);
    }

    #[test]
    fn a_master_sends_announce_sync_and_follow_up_to_its_peer() {
        let local = |port: u16| UdpSocket::bind(("127.0.0.1", port)).unwrap();
        let (event, general) = (local(0), local(0));
        let (listen_event, listen_general) = (local(0), local(0));
        for socket in [&listen_event, &listen_general] {
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
        }
        let master = Master::start_on(
            (event, general),
            (
                listen_event.local_addr().unwrap(),
                listen_general.local_addr().unwrap(),
            ),
        )
        .unwrap();
        let mut buffer = [0u8; 128];
        let (length, _) = listen_event.recv_from(&mut buffer).unwrap();
        assert_eq!((length, buffer[0] & 0x0f), (44, SYNC));
        let mut kinds = Vec::new();
        for _ in 0..2 {
            let (length, _) = listen_general.recv_from(&mut buffer).unwrap();
            assert!(length >= 64);
            kinds.push(buffer[0] & 0x0f);
            assert_eq!(&buffer[20..28], &master.clock_id().to_be_bytes());
        }
        assert_eq!(kinds, vec![ANNOUNCE, FOLLOW_UP]);
    }
}
