//! A seekable RIFF representation without a temporary copy of the song.
use std::io::{self, Cursor, Read};

const HEADER: u64 = 44;
const FRAME: u32 = 4;

#[derive(Clone, Copy)]
pub(super) struct Wave {
    pub rate: u32,
    bytes: u32,
}

impl Wave {
    pub fn new(ms: u64) -> Result<Self, String> {
        if ms == 0 {
            return Err("Need a duration to cast this format".into());
        }
        // Integer frames per millisecond keep byte ranges aligned with decoder seeks.
        // Use a lower rate for long books to fit both RIFF size fields.
        for rate in [48_000, 24_000, 16_000, 8_000] {
            let bytes = ms.saturating_mul(u64::from(rate / 1000 * FRAME));
            if bytes <= u64::from(u32::MAX - 36) {
                return Ok(Self {
                    rate,
                    bytes: bytes as u32,
                });
            }
        }
        Err("Too long to cast as WAV".into())
    }

    pub fn len(self) -> u64 {
        HEADER + u64::from(self.bytes)
    }

    fn header(self) -> Vec<u8> {
        let mut data = Vec::with_capacity(HEADER as usize);
        data.extend(b"RIFF");
        data.extend((36 + self.bytes).to_le_bytes());
        data.extend(b"WAVEfmt ");
        data.extend(16u32.to_le_bytes());
        data.extend(1u16.to_le_bytes());
        data.extend(2u16.to_le_bytes());
        data.extend(self.rate.to_le_bytes());
        data.extend((self.rate * FRAME).to_le_bytes());
        data.extend((FRAME as u16).to_le_bytes());
        data.extend(16u16.to_le_bytes());
        data.extend(b"data");
        data.extend(self.bytes.to_le_bytes());
        data
    }

    pub fn range<R: Read + 'static>(
        self,
        start: u64,
        count: u64,
        open: impl FnOnce(u64) -> io::Result<R>,
    ) -> io::Result<Box<dyn Read>> {
        let mut header = Cursor::new(self.header());
        header.set_position(start.min(HEADER));
        if start + count <= HEADER {
            return Ok(Box::new(header.take(count)));
        }
        let offset = start.saturating_sub(HEADER);
        let per_ms = u64::from(self.rate / 1000 * FRAME);
        let mut pcm = open(offset / per_ms)?;
        let mut skip = [0; 192];
        pcm.read_exact(&mut skip[..(offset % per_ms) as usize])?;
        // Absorb small metadata rounding errors, never mask a long truncated stream.
        let tail = io::repeat(0).take(per_ms * 100);
        Ok(Box::new(header.chain(pcm).chain(tail).take(count)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_probe_does_not_open_the_track() {
        let wave = Wave::new(1000).unwrap();
        let mut data = Vec::new();
        wave.range(0, HEADER, |_| -> io::Result<io::Empty> { panic!() })
            .unwrap()
            .read_to_end(&mut data)
            .unwrap();
        assert_eq!(data.len(), 44);
        assert_eq!(&data[..4], b"RIFF");
        assert_eq!(&data[4..8], &192036u32.to_le_bytes());
        assert_eq!(&data[40..], &192000u32.to_le_bytes());
        assert_eq!(wave.len(), 192044);
    }

    #[test]
    fn partial_ranges_can_cross_the_header_or_split_a_frame() {
        let wave = Wave::new(2).unwrap();
        let read = |start, count| {
            let mut bytes = Vec::new();
            wave.range(start, count, |ms| {
                Ok(Cursor::new(
                    (ms * 192..384).map(|i| i as u8).collect::<Vec<_>>(),
                ))
            })
            .unwrap()
            .read_to_end(&mut bytes)
            .unwrap();
            bytes
        };
        assert_eq!(read(42, 5), [0, 0, 0, 1, 2]);
        assert_eq!(read(44 + 195, 3), [195, 196, 197]);
        assert_eq!(read(wave.len() - 1, 1), [127]);
    }

    #[test]
    fn long_books_reduce_rate_before_riff_overflows() {
        assert_eq!(Wave::new(8 * 3600000).unwrap().rate, 24000);
        assert!(Wave::new(u64::MAX).is_err());
        assert!(Wave::new(0).is_err());
    }
}
