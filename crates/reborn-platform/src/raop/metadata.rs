//! Coalesce Now Playing changes before encoding artwork on the control thread.
use super::rtsp::{Client, Request};
use std::sync::atomic::{AtomicU8, Ordering};
pub(super) const TEXT: u8 = 1;
pub(super) const IMAGE: u8 = 2;
pub(super) const PROGRESS: u8 = 4;

pub(super) struct Capabilities(AtomicU8);
impl Default for Capabilities {
    fn default() -> Self {
        Self(AtomicU8::new(TEXT | IMAGE | PROGRESS))
    }
}
impl Capabilities {
    pub(super) fn configure(&self, txt: &[(String, String)]) {
        // Missing md is common on paired receivers. An explicit list is authoritative.
        if let Some((_, md)) = txt.iter().find(|(k, _)| k.eq_ignore_ascii_case("md")) {
            let mask = md
                .split(',')
                .map(|v| match v.trim() {
                    "0" => TEXT,
                    "1" => IMAGE,
                    "2" => PROGRESS,
                    _ => 0,
                })
                .fold(0, |a, b| a | b);
            self.0.fetch_and(mask, Ordering::Relaxed);
        }
    }
    pub(super) fn supports(&self, kind: u8) -> bool {
        self.0.load(Ordering::Relaxed) & kind != 0
    }
    pub(super) fn response(&self, kind: u8, status: u16) {
        if matches!(status, 400 | 405 | 415 | 451 | 501) {
            self.0.fetch_and(!kind, Ordering::Relaxed);
        }
    }
}
use flate2::{write::ZlibEncoder, Compression, Crc};
use std::io::{self, Write};

#[derive(Default)]
pub(super) struct Latest {
    key: Option<(u64, String, String, String, Option<u64>)>,
    pending: Option<Update>,
    sent_art: bool,
}

pub(super) struct Update {
    tags: Vec<u8>,
    cover: Option<(Vec<u8>, usize)>,
    clear: bool,
}

impl Latest {
    pub(super) fn update(
        &mut self,
        entry: u64,
        title: &str,
        artist: &str,
        album: &str,
        art: Option<(&[u8], usize)>,
    ) -> bool {
        self.publish(
            entry,
            title,
            artist,
            album,
            art.map(|(pixels, n)| {
                let mut crc = Crc::new();
                crc.update(pixels);
                (pixels, n, u64::from(crc.sum()))
            }),
        )
    }

    pub(super) fn publish(
        &mut self,
        entry: u64,
        title: &str,
        artist: &str,
        album: &str,
        art: Option<(&[u8], usize, u64)>,
    ) -> bool {
        let art = art.filter(|(bytes, n, _)| (1..=256).contains(n) && bytes.len() == n * n * 4);
        let revision = art.map(|(_, _, revision)| revision);
        if self.key.as_ref().is_some_and(|(id, t, a, b, image)| {
            *id == entry && t == title && a == artist && b == album && *image == revision
        }) {
            return false;
        }
        self.key = Some((entry, title.into(), artist.into(), album.into(), revision));
        let mut fields = Vec::new();
        for (tag, text) in [(b"minm", title), (b"asar", artist), (b"asal", album)] {
            let end = text.floor_char_boundary(1024);
            dmap(&mut fields, tag, &text.as_bytes()[..end]);
        }
        let mut tags = Vec::new();
        dmap(&mut tags, b"mlit", &fields);
        let cover = art.map(|(bytes, n, _)| (bytes.to_vec(), n));
        self.pending
            .replace(Update {
                tags,
                cover,
                clear: self.sent_art && art.is_none(),
            })
            .is_none()
    }

    pub(super) fn take(&mut self) -> Option<Update> {
        let update = self.pending.take()?;
        self.sent_art = update.cover.is_some();
        Some(update)
    }
}

fn dmap(out: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]) {
    out.extend(tag);
    out.extend((data.len() as u32).to_be_bytes());
    out.extend(data);
}

impl Update {
    pub(super) fn send(
        self,
        client: &mut Client,
        uri: &str,
        seq: u16,
        time: u32,
        caps: &Capabilities,
    ) -> io::Result<()> {
        let mut send = |kind, mime: &str, bytes| -> io::Result<()> {
            // Receivers may decline optional metadata while continuing audio.
            if !caps.supports(kind) {
                return Ok(());
            }
            let reply = client.call(Request {
                method: "SET_PARAMETER",
                uri,
                headers: vec![("RTP-Info", format!("seq={seq};rtptime={time}"))],
                body: Some((mime, bytes)),
            })?;
            caps.response(kind, reply.status);
            Ok(())
        };
        send(TEXT, "application/x-dmap-tagged", self.tags)?;
        if let Some((pixels, n)) = self.cover {
            send(IMAGE, "image/png", png(&pixels, n)?)?;
        } else if self.clear {
            send(IMAGE, "image/none", Vec::new())?;
        }
        Ok(())
    }
}

fn chunk(out: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]) {
    let mut crc = Crc::new();
    crc.update(tag);
    crc.update(data);
    out.extend((data.len() as u32).to_be_bytes());
    out.extend(tag);
    out.extend(data);
    out.extend(crc.sum().to_be_bytes());
}

pub(crate) fn png(pixels: &[u8], side: usize) -> io::Result<Vec<u8>> {
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let size = (side as u32).to_be_bytes();
    let mut header = size.repeat(2);
    header.extend([8, 6, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &header);
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    for row in pixels.chunks_exact(4 * side) {
        encoder.write_all(&[0])?;
        encoder.write_all(row)?;
    }
    chunk(&mut out, b"IDAT", &encoder.finish()?);
    chunk(&mut out, b"IEND", &[]);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn capabilities_honor_advertised_subsets_and_per_type_refusals() {
        for (md, mask) in [
            ("", 0),
            ("0", TEXT),
            ("1", IMAGE),
            ("2", PROGRESS),
            ("0, 2", TEXT | PROGRESS),
        ] {
            let caps = Capabilities::default();
            caps.configure(&[("MD".into(), md.into())]);
            assert_eq!(caps.0.load(Ordering::Relaxed), mask);
        }
        let caps = Capabilities::default();
        caps.configure(&[]);
        assert!(caps.supports(IMAGE));
        caps.response(IMAGE, 415);
        assert!(!caps.supports(IMAGE));
        assert!(caps.supports(TEXT) && caps.supports(PROGRESS));
    }

    #[test]
    fn coalesces_changes_and_accepts_late_art() {
        let mut latest = Latest::default();
        assert!(latest.update(1, "Old", "", "", None));
        assert!(!latest.update(2, "É", "B", "C", None));
        assert_eq!(
            latest.take().unwrap().tags,
            b"mlit\0\0\0\x1cminm\0\0\0\x02\xc3\x89asar\0\0\0\x01Basal\0\0\0\x01C"
        );
        assert!(!latest.update(2, "É", "B", "C", None));
        assert!(latest.update(2, "É", "B", "C", Some((&[1, 2, 3, 4], 1))));
        assert!(latest.take().unwrap().cover.is_some());
        assert!(latest.update(3, "New", "", "", None));
        assert!(latest.take().unwrap().clear);
    }

    #[test]
    fn png_retains_rgba_scanlines() {
        let data = png(&[1, 2, 3, 255], 1).unwrap();
        assert_eq!(&data[37..41], b"IDAT");
        let mut pixels = Vec::new();
        flate2::read::ZlibDecoder::new(&data[41..])
            .read_to_end(&mut pixels)
            .unwrap();
        assert_eq!(pixels, [0, 1, 2, 3, 255]);
    }
}

#[test]
fn review_ap_corrected_art() {
    let mut latest = Latest::default();
    assert!(latest.update(1, "Song", "Artist", "Album", Some((&[0, 1, 2, 255], 1))));
    assert!(latest.take().is_some());
    assert!(
        latest.update(1, "Song", "Artist", "Album", Some((&[9, 8, 7, 255], 1))),
        "updated artwork suppressed"
    );
}
