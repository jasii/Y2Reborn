//! The encrypted control channel of AirPlay 2 (HomeKit's framing): the RTSP bytes go in frames
//! of up to 1024 bytes, each a 2-byte little-endian length (which is also the AAD), the
//! ChaCha20-Poly1305 ciphertext of that many bytes and the 16-byte tag. The nonce of a frame is
//! a counter, one per direction, starting at 0.

use super::crypto::{self, TAG};
use crate::raop::rtsp::Halves;
use std::io::{self, Read, Write};

/// The most plaintext in a frame.
pub const FRAME: usize = 1024;

/// The two keys of a channel, from the sender's side: `write` seals what is sent, `read` opens
/// what arrives.
#[derive(Clone)]
pub struct Keys {
    pub write: [u8; 32],
    pub read: [u8; 32],
}

impl Keys {
    /// The receiver initiates events, so it writes with the Events-Write key.
    pub(super) fn events(secret: &[u8]) -> Result<Keys, String> {
        Ok(Keys {
            write: crypto::derive_key(secret, "Events-Salt", "Events-Read-Encryption-Key")?,
            read: crypto::derive_key(secret, "Events-Salt", "Events-Write-Encryption-Key")?,
        })
    }

    /// The control channel keys from the secret both sides hold.
    pub fn control(secret: &[u8]) -> Result<Keys, String> {
        Ok(Keys {
            write: crypto::derive_key(secret, "Control-Salt", "Control-Write-Encryption-Key")?,
            read: crypto::derive_key(secret, "Control-Salt", "Control-Read-Encryption-Key")?,
        })
    }
}

fn bad(text: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, text.to_owned())
}

/// The sending half.
pub struct Sealer<W: Write> {
    inner: W,
    key: [u8; 32],
    counter: u64,
}

impl<W: Write> Sealer<W> {
    pub fn new(inner: W, key: [u8; 32]) -> Sealer<W> {
        Sealer {
            inner,
            key,
            counter: 0,
        }
    }
}

impl<W: Write> Write for Sealer<W> {
    /// Seals at most one frame of `data` and sends it whole.
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let take = data.len().min(FRAME);
        if take == 0 {
            return Ok(0);
        }
        let length = (take as u16).to_le_bytes();
        let sealed = crypto::seal(
            &self.key,
            &crypto::counter_nonce(self.counter),
            &length,
            &data[..take],
        )
        .map_err(io::Error::other)?;
        self.counter += 1;
        let mut frame = Vec::with_capacity(2 + sealed.len());
        frame.extend_from_slice(&length);
        frame.extend_from_slice(&sealed);
        self.inner.write_all(&frame)?;
        Ok(take)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// The receiving half.
pub struct Opener<R: Read> {
    inner: R,
    key: [u8; 32],
    counter: u64,
    plain: Vec<u8>,
    at: usize,
}

impl<R: Read> Opener<R> {
    pub fn new(inner: R, key: [u8; 32]) -> Opener<R> {
        Opener {
            inner,
            key,
            counter: 0,
            plain: Vec::new(),
            at: 0,
        }
    }

    /// Read and open the next frame.
    fn next_frame(&mut self) -> io::Result<()> {
        let mut length = [0u8; 2];
        self.inner.read_exact(&mut length)?;
        let size = usize::from(u16::from_le_bytes(length));
        if size > FRAME {
            return Err(bad("an encrypted frame that is too long"));
        }
        let mut sealed = vec![0u8; size + TAG];
        self.inner.read_exact(&mut sealed)?;
        let plain = crypto::open(
            &self.key,
            &crypto::counter_nonce(self.counter),
            &length,
            &sealed,
        )
        .ok_or_else(|| bad("an encrypted frame that does not authenticate"))?;
        self.counter += 1;
        self.plain = plain;
        self.at = 0;
        Ok(())
    }
}

impl<R: Read> Read for Opener<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        while self.at >= self.plain.len() {
            self.next_frame()?;
        }
        let take = out.len().min(self.plain.len() - self.at);
        out[..take].copy_from_slice(&self.plain[self.at..self.at + take]);
        self.at += take;
        Ok(take)
    }
}

/// The halves of an encrypted connection over `tcp` (clones of the same stream).
pub fn halves(reader: std::net::TcpStream, writer: std::net::TcpStream, keys: &Keys) -> Halves {
    Halves {
        reader: Box::new(Opener::new(reader, keys.read)),
        writer: Box::new(Sealer::new(writer, keys.write)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn keys() -> Keys {
        Keys::control(&[5u8; 64]).unwrap()
    }

    #[test]
    fn the_two_control_keys_differ_and_come_from_the_secret() {
        let a = keys();
        assert_ne!(a.write, a.read);
        assert_eq!(a.write, Keys::control(&[5u8; 64]).unwrap().write);
        assert_ne!(a.write, Keys::control(&[6u8; 64]).unwrap().write);
    }

    #[test]
    fn a_frame_is_a_length_the_ciphertext_and_a_tag() {
        let mut out = Vec::new();
        let mut sealer = Sealer::new(&mut out, [1u8; 32]);
        assert_eq!(sealer.write(b"hello").unwrap(), 5);
        assert_eq!(out.len(), 2 + 5 + TAG);
        assert_eq!(&out[..2], &[5, 0]);
        // The length is the AAD and the first frame's nonce is counter 0.
        let plain = crypto::open(&[1u8; 32], &crypto::counter_nonce(0), &[5, 0], &out[2..]);
        assert_eq!(plain.as_deref(), Some(b"hello".as_slice()));
    }

    #[test]
    fn long_writes_are_cut_in_frames_of_1024_with_a_counter_each() {
        let data: Vec<u8> = (0..2500).map(|i| i as u8).collect();
        let mut wire = Vec::new();
        {
            let mut sealer = Sealer::new(&mut wire, [2u8; 32]);
            sealer.write_all(&data).unwrap();
            assert_eq!(sealer.counter, 3);
        }
        assert_eq!(wire.len(), 2500 + 3 * (2 + TAG));
        let mut opener = Opener::new(Cursor::new(wire), [2u8; 32]);
        let mut back = vec![0u8; data.len()];
        opener.read_exact(&mut back).unwrap();
        assert_eq!(back, data);
    }

    #[test]
    fn a_tampered_or_reordered_frame_is_refused() {
        let mut wire = Vec::new();
        {
            let mut sealer = Sealer::new(&mut wire, [3u8; 32]);
            sealer.write_all(b"first").unwrap();
            sealer.write_all(b"second").unwrap();
        }
        let first = 2 + 5 + TAG;
        let mut flipped = wire.clone();
        flipped[3] ^= 1;
        let mut out = [0u8; 5];
        assert!(Opener::new(Cursor::new(flipped), [3u8; 32])
            .read_exact(&mut out)
            .is_err());
        // The second frame first: the counter is wrong.
        let swapped: Vec<u8> = [&wire[first..], &wire[..first]].concat();
        assert!(Opener::new(Cursor::new(swapped), [3u8; 32])
            .read_exact(&mut out)
            .is_err());
        // A length past the frame size.
        let mut huge = wire.clone();
        huge[0] = 0xff;
        huge[1] = 0xff;
        assert!(Opener::new(Cursor::new(huge), [3u8; 32])
            .read_exact(&mut out)
            .is_err());
    }
}
