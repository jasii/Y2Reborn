//! Convert only formats the receiver cannot decode. Each HTTP request owns its
//! decoder and holds the same mount/cache guard as local playback.
use super::{BoundDecoder, Cancel, DspConfig, OutputSpec, PcmFormat, Track};
use reborn_platform::cast_formats::playable_of;
use reborn_platform::cast_http::{Served, Source};
use std::io::{self, Cursor, Read};
use std::path::Path;
use std::sync::Arc;

mod wav;

pub(crate) fn cast_wav(track: &Track, music: &Path) -> Result<Served, String> {
    let wav = wav::Wave::new(track.duration_ms)?;
    let track = track.clone();
    let music = music.to_owned();
    let open = Arc::new(move |start, count| {
        wav.range(start, count, |ms| {
            let spec = OutputSpec {
                rate: wav.rate,
                format: PcmFormat::S16LE,
            };
            let cancel = Cancel::new().map_err(io::Error::other)?;
            let mut decoder = BoundDecoder::open_at(
                &track,
                ms,
                &music,
                spec,
                DspConfig::with_volume(100),
                cancel,
            )
            .map_err(io::Error::other)?;
            if ms > 0 {
                decoder.seek(ms).map_err(io::Error::other)?;
            }
            Ok(Frames {
                decoder,
                pending: Cursor::default(),
            })
        })
    });
    Ok(Served {
        source: Source::Generated {
            len: wav.len(),
            open,
        },
        playable: playable_of("audio/wav"),
    })
}

struct Frames {
    decoder: BoundDecoder,
    pending: Cursor<Vec<u8>>,
}

impl Read for Frames {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.pending.position() == self.pending.get_ref().len() as u64 {
            let Some(pcm) = self.decoder.read().map_err(io::Error::other)? else {
                return Ok(0);
            };
            self.pending = Cursor::new(pcm.data);
        }
        self.pending.read(buf)
    }
}
