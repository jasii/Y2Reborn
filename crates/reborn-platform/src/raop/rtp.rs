//! The packets of a RAOP stream: audio on the data port, sync and resend packets on the control
//! port, timing packets on the timing port. All fields are big endian.
//!
//! * audio (12-byte RTP header, payload type 96): `80 60 | seq | timestamp | ssrc`, the payload
//!   after it; the first packet after a start or a flush carries the marker bit (`80 e0`).
//! * sync (20 bytes, to the receiver's control port, once a second): `80 d4 00 07 | the
//!   timestamp playing now | NTP time now | the timestamp of now`. The first after a start has
//!   the extension bit (`90 d4`). The timestamp playing now is the latest sent less the
//!   receiver's latency: the receiver plays a packet that long after the sync names it.
//! * resend request (8 bytes, from the receiver to our control port): `80 d5 | seq | first
//!   missed | count`; the answer is `80 d6 | seq` followed by the original packet.
//! * timing request (32 bytes, from the receiver to our timing port): `80 d2 00 07 | 0 | 0 | 0 |
//!   its send time`; the answer is `80 d3 00 07 | 0 | its send time | our receive time | our
//!   send time`, every time an NTP timestamp of 32-bit seconds and 32-bit fraction.

use std::time::{SystemTime, UNIX_EPOCH};

/// Seconds between 1900 (the NTP epoch) and 1970.
const NTP_UNIX_OFFSET: u64 = 2_208_988_800;

/// An NTP timestamp: seconds since 1900 and a binary fraction of a second.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ntp {
    pub seconds: u32,
    pub fraction: u32,
}

impl Ntp {
    pub fn now() -> Ntp {
        let since = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        Ntp {
            seconds: (since.as_secs() + NTP_UNIX_OFFSET) as u32,
            fraction: ((u64::from(since.subsec_nanos()) << 32) / 1_000_000_000) as u32,
        }
    }

    pub fn to_bytes(self) -> [u8; 8] {
        let mut bytes = [0; 8];
        bytes[..4].copy_from_slice(&self.seconds.to_be_bytes());
        bytes[4..].copy_from_slice(&self.fraction.to_be_bytes());
        bytes
    }
}

/// A packet of audio: the RTP header and `payload`.
pub fn audio(marker: bool, seq: u16, timestamp: u32, ssrc: u32, payload: &[u8]) -> Vec<u8> {
    let mut packet = Vec::with_capacity(12 + payload.len());
    packet.push(0x80);
    packet.push(if marker { 0xe0 } else { 0x60 });
    packet.extend_from_slice(&seq.to_be_bytes());
    packet.extend_from_slice(&timestamp.to_be_bytes());
    packet.extend_from_slice(&ssrc.to_be_bytes());
    packet.extend_from_slice(payload);
    packet
}

/// A sync packet. `now_timestamp` is the timestamp the stream has reached at `time`;
/// `latency` (frames) is what the receiver buffers.
pub fn sync(first: bool, now_timestamp: u32, latency: u32, time: Ntp) -> [u8; 20] {
    let mut packet = [0; 20];
    packet[0] = if first { 0x90 } else { 0x80 };
    packet[1] = 0xd4;
    packet[2..4].copy_from_slice(&7u16.to_be_bytes());
    packet[4..8].copy_from_slice(&now_timestamp.wrapping_sub(latency).to_be_bytes());
    packet[8..16].copy_from_slice(&time.to_bytes());
    packet[16..20].copy_from_slice(&now_timestamp.to_be_bytes());
    packet
}

/// A sync packet of AirPlay 2, which tells the stream's time on the PTP clock: `80 d7 00 07 |
/// the timestamp playing now | PTP time in nanoseconds | the timestamp of that time | the PTP
/// clock's identity`. The first after a start has the extension bit.
pub fn sync_ptp(
    first: bool,
    now_timestamp: u32,
    latency: u32,
    time_ns: u64,
    clock_id: u64,
) -> [u8; 28] {
    let mut packet = [0; 28];
    packet[0] = if first { 0x90 } else { 0x80 };
    packet[1] = 0xd7;
    packet[2..4].copy_from_slice(&7u16.to_be_bytes());
    packet[4..8].copy_from_slice(&now_timestamp.wrapping_sub(latency).to_be_bytes());
    packet[8..16].copy_from_slice(&time_ns.to_be_bytes());
    packet[16..20].copy_from_slice(&now_timestamp.to_be_bytes());
    packet[20..28].copy_from_slice(&clock_id.to_be_bytes());
    packet
}

/// What a receiver asks for on the control port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Resend {
    pub first: u16,
    pub count: u16,
}

/// The packets a resend request asks for.
pub fn parse_resend(packet: &[u8]) -> Option<Resend> {
    if packet.len() < 8 || packet[1] & 0x7f != 0x55 {
        return None;
    }
    Some(Resend {
        first: u16::from_be_bytes([packet[4], packet[5]]),
        count: u16::from_be_bytes([packet[6], packet[7]]),
    })
}

/// The answer to a resend request: the packet as it was sent, behind a 4-byte header.
pub fn resent(request_seq: [u8; 2], original: &[u8]) -> Vec<u8> {
    let mut packet = Vec::with_capacity(4 + original.len());
    packet.extend_from_slice(&[0x80, 0xd6]);
    packet.extend_from_slice(&request_seq);
    packet.extend_from_slice(original);
    packet
}

/// The answer to a timing request, `None` for anything else. `received` is when the request
/// arrived, `sent` when the answer leaves.
pub fn timing_reply(request: &[u8], received: Ntp, sent: Ntp) -> Option<[u8; 32]> {
    if request.len() < 32 || request[1] & 0x7f != 0x52 {
        return None;
    }
    let mut reply = [0; 32];
    reply[0] = 0x80;
    reply[1] = 0xd3;
    reply[2..4].copy_from_slice(&request[2..4]);
    reply[8..16].copy_from_slice(&request[24..32]);
    reply[16..24].copy_from_slice(&received.to_bytes());
    reply[24..32].copy_from_slice(&sent.to_bytes());
    Some(reply)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_airplay_2_sync_packet_names_the_ptp_time_and_clock() {
        let packet = sync_ptp(
            true,
            90_000,
            77_175,
            0x0102_0304_0506_0708,
            0xaabb_ccdd_eeff_0011,
        );
        assert_eq!(&packet[..4], &[0x90, 0xd7, 0, 7]);
        assert_eq!(
            u32::from_be_bytes([packet[4], packet[5], packet[6], packet[7]]),
            12_825
        );
        assert_eq!(&packet[8..16], &[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(
            u32::from_be_bytes([packet[16], packet[17], packet[18], packet[19]]),
            90_000
        );
        assert_eq!(
            &packet[20..],
            &[0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff, 0, 0x11]
        );
        assert_eq!(sync_ptp(false, 1, 1, 0, 0)[0], 0x80);
    }

    #[test]
    fn an_audio_packet_has_the_rtp_header_then_the_payload() {
        let packet = audio(false, 0x0102, 0x0a0b_0c0d, 0x1111_2222, &[9, 8, 7]);
        assert_eq!(
            packet,
            [0x80, 0x60, 1, 2, 0x0a, 0x0b, 0x0c, 0x0d, 0x11, 0x11, 0x22, 0x22, 9, 8, 7]
        );
        assert_eq!(audio(true, 0, 0, 0, &[])[1], 0xe0);
    }

    #[test]
    fn a_sync_packet_names_the_timestamp_playing_and_the_one_reached() {
        let time = Ntp {
            seconds: 0xaabb_ccdd,
            fraction: 0x0102_0304,
        };
        let packet = sync(true, 100_000, 88_200, time);
        assert_eq!(packet[..4], [0x90, 0xd4, 0, 7]);
        assert_eq!(
            u32::from_be_bytes([packet[4], packet[5], packet[6], packet[7]]),
            11_800
        );
        assert_eq!(packet[8..16], [0xaa, 0xbb, 0xcc, 0xdd, 1, 2, 3, 4]);
        assert_eq!(
            u32::from_be_bytes([packet[16], packet[17], packet[18], packet[19]]),
            100_000
        );
        assert_eq!(sync(false, 5, 10, time)[0], 0x80);
        // Before the latency has passed the timestamp wraps, as RTP timestamps do.
        assert_eq!(sync(false, 5, 10, time)[4..8], 0xffff_fffbu32.to_be_bytes());
    }

    #[test]
    fn a_resend_request_is_read_and_answered_with_the_original() {
        let request = [0x80, 0xd5, 0, 1, 0x12, 0x34, 0, 3];
        assert_eq!(
            parse_resend(&request),
            Some(Resend {
                first: 0x1234,
                count: 3
            })
        );
        assert_eq!(parse_resend(&request[..7]), None);
        assert_eq!(parse_resend(&[0x80, 0xd4, 0, 1, 0, 0, 0, 3]), None);
        let answer = resent([0, 1], &[0x80, 0x60, 1]);
        assert_eq!(answer, [0x80, 0xd6, 0, 1, 0x80, 0x60, 1]);
    }

    #[test]
    fn a_timing_reply_echoes_the_senders_time_and_adds_ours() {
        let mut request = [0u8; 32];
        request[0] = 0x80;
        request[1] = 0xd2;
        request[3] = 7;
        request[24..32].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        let received = Ntp {
            seconds: 10,
            fraction: 20,
        };
        let sent = Ntp {
            seconds: 11,
            fraction: 21,
        };
        let reply = timing_reply(&request, received, sent).unwrap_or([0; 32]);
        assert_eq!(reply[..4], [0x80, 0xd3, 0, 7]);
        assert_eq!(reply[8..16], [1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(reply[16..24], received.to_bytes());
        assert_eq!(reply[24..32], sent.to_bytes());
        assert_eq!(timing_reply(&request[..31], received, sent), None);
        request[1] = 0xd3;
        assert_eq!(timing_reply(&request, received, sent), None);
    }

    #[test]
    fn the_ntp_clock_is_in_the_1900_epoch() {
        let now = Ntp::now();
        // 2020-01-01 is 3_786_825_600 s after 1900.
        assert!(now.seconds > 3_786_825_600);
    }
}
