//! The session description the ANNOUNCE carries: one audio stream of Apple Lossless, 352 frames
//! per packet, 16 bit, 2 channels, 44.1 kHz, with the key and IV when the stream is encrypted.

use std::net::Ipv4Addr;

/// The `fmtp` parameters: frames per packet, compatible version, bit depth, the rice history,
/// initial history and limit, channels, maximum run, maximum frame bytes, average bit rate and
/// the sample rate.
const FMTP: &str = "352 0 16 40 10 14 2 255 0 0 44100";

/// The key a receiver unwraps and the IV that goes with it, both text as the lines carry them.
pub struct Keys<'a> {
    pub wrapped_key: &'a str,
    pub iv: &'a str,
}

/// The body of the ANNOUNCE from `local` (us) to `remote` (the receiver).
pub fn announce(session: u32, local: Ipv4Addr, remote: Ipv4Addr, keys: Option<Keys<'_>>) -> String {
    let mut lines = vec![
        "v=0".to_owned(),
        format!("o=iTunes {session} 0 IN IP4 {local}"),
        "s=iTunes".to_owned(),
        format!("c=IN IP4 {remote}"),
        "t=0 0".to_owned(),
        "m=audio 0 RTP/AVP 96".to_owned(),
        "a=rtpmap:96 AppleLossless".to_owned(),
        format!("a=fmtp:96 {FMTP}"),
    ];
    if let Some(keys) = keys {
        lines.push(format!("a=rsaaeskey:{}", keys.wrapped_key));
        lines.push(format!("a=aesiv:{}", keys.iv));
    }
    let mut text = lines.join("\r\n");
    text.push_str("\r\n");
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCAL: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 2);
    const REMOTE: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 9);

    #[test]
    fn a_clear_stream_is_one_alac_audio_line() {
        assert_eq!(
            announce(1234, LOCAL, REMOTE, None),
            "v=0\r\no=iTunes 1234 0 IN IP4 10.0.0.2\r\ns=iTunes\r\nc=IN IP4 10.0.0.9\r\n\
             t=0 0\r\nm=audio 0 RTP/AVP 96\r\na=rtpmap:96 AppleLossless\r\n\
             a=fmtp:96 352 0 16 40 10 14 2 255 0 0 44100\r\n"
        );
    }

    #[test]
    fn an_encrypted_stream_names_its_key_and_iv() {
        let keys = Keys {
            wrapped_key: "KEY",
            iv: "IV",
        };
        let text = announce(1, LOCAL, REMOTE, Some(keys));
        assert!(text.ends_with("a=rsaaeskey:KEY\r\na=aesiv:IV\r\n"));
    }
}
