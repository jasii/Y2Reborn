//! One foreground photo and at most one look-ahead. Never queue a whole album.
use super::{Client, Receiver, Reply, Sender};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub(super) enum Picture {
    Local(u32, u32, Vec<u8>),
    Direct(String, &'static str),
    Bytes(Vec<u8>, &'static str),
}

pub(super) struct Fetch {
    pub client: Client,
    pub cache: PathBuf,
    pub target: String,
    pub asset: String,
    pub generation: u64,
    pub direct: bool,
    pub jpeg: bool,
    pub preload: bool,
    pub next: Option<String>,
}

impl Fetch {
    fn load(&self, id: &str) -> Result<Picture, String> {
        if self.direct {
            if let Some((url, mime)) = self.client.direct_photo(id) {
                return Ok(Picture::Direct(url, mime));
            }
        }
        let dir = self.cache.join("immich");
        let base = dir.join(format!("full_{:016x}", reborn_core::logo_key(id)));
        if self.target.is_empty() {
            if let Some(path) = cached(&base) {
                if let Ok(photo) = local(&path) {
                    return Ok(photo);
                }
                let _ = std::fs::remove_file(path);
            }
            let (key, _) = reborn_ui::immich::cover_address(id);
            let thumb = self.cache.join(format!("immich_{key:016x}"));
            let small = cached(&thumb).and_then(|path| local(&path).ok());
            // Some servers generate thumbnails large enough to fill the Y2.
            if matches!(
                small,
                Some(Picture::Local(480, _, _) | Picture::Local(_, 360, _))
            ) {
                return small.ok_or_else(|| "Thumbnail unavailable".into());
            }
            return self
                .local_preview(id, &base)
                .or_else(|why| small.ok_or(why));
        }
        let saved = cached(&base).and_then(|p| {
            (std::fs::metadata(&p).ok()?.len() <= 4 * 1024 * 1024)
                .then(|| std::fs::read(p).ok())
                .flatten()
        });
        let bytes = match saved {
            Some(bytes) if format_of(&bytes).is_some() => bytes,
            _ => self
                .client
                .fetch_preview(id)
                .map_err(|e| super::redact(&e.to_string()))?,
        };
        let mime = format_of(&bytes).ok_or("Unsupported Immich preview")?;
        if self.jpeg || (self.target.starts_with("ap:") && mime != "image/jpeg") {
            return to_jpeg(&bytes, mime).map(|data| Picture::Bytes(data, "image/jpeg"));
        }
        Ok(Picture::Bytes(bytes, mime))
    }

    fn local_preview(&self, id: &str, base: &Path) -> Result<Picture, String> {
        let bytes = self
            .client
            .fetch_preview(id)
            .map_err(|e| super::redact(&e.to_string()))?;
        let path = save(base, &bytes)?;
        let picture = local(&path);
        if let Some(dir) = base.parent() {
            super::prune_full_photo_cache(dir, 32 * 1024 * 1024);
        }
        picture
    }
}

fn local(path: &Path) -> Result<Picture, String> {
    let (w, h, rgba) = reborn_media::decode_photo(path, 480, 360)?;
    Ok(Picture::Local(w, h, rgba))
}

fn cached(base: &Path) -> Option<PathBuf> {
    ["webp", "jpg", "png"]
        .into_iter()
        .map(|ext| base.with_extension(ext))
        .find(|p| p.is_file())
}

pub(super) fn save(base: &Path, bytes: &[u8]) -> Result<PathBuf, String> {
    let ext = match format_of(bytes) {
        Some("image/webp") => "webp",
        Some("image/png") => "png",
        Some("image/jpeg") => "jpg",
        _ => return Err("Unsupported Immich preview".into()),
    };
    let path = base.with_extension(ext);
    let tmp = base.with_extension("tmp");
    if let Some(dir) = base.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(&tmp, bytes)
        .and_then(|()| std::fs::rename(&tmp, &path))
        .map_err(|e| e.to_string())?;
    Ok(path)
}

/// A stop or account change invalidates the cache even if another request follows immediately.
pub(super) fn run(rx: Receiver<Option<Fetch>>, replies: Sender<Reply>) {
    let mut cached = None;
    let mut queued = None;
    while let Some(first) = queued.take().or_else(|| rx.recv().ok()) {
        let mut latest = first;
        for request in rx.try_iter() {
            cached = None;
            latest = request;
        }
        let Some(fetch) = latest else {
            cached = None;
            continue;
        };
        let picture = match cached.take() {
            Some((generation, asset, target, direct, jpeg, data))
                if generation == fetch.generation
                    && asset == fetch.asset
                    && target == fetch.target
                    && direct == fetch.direct
                    && jpeg == fetch.jpeg =>
            {
                Ok(data)
            }
            _ => fetch.load(&fetch.asset),
        };
        queued = rx.try_recv().ok();
        if queued.is_some() {
            continue;
        }
        let success = picture.is_ok();
        if replies
            .send(Reply::PhotoReady {
                target_id: fetch.target.clone(),
                asset_id: fetch.asset.clone(),
                generation: fetch.generation,
                picture,
            })
            .is_err()
        {
            return;
        }
        if let Some(next) = fetch.next.as_ref().filter(|_| success) {
            if let Ok(data) = fetch.load(next) {
                if fetch.preload {
                    if let Picture::Bytes(bytes, "image/jpeg") = &data {
                        let _ = replies.send(Reply::Preload(
                            fetch.target.clone(),
                            fetch.generation,
                            bytes.clone(),
                        ));
                    }
                }
                cached = Some((
                    fetch.generation.wrapping_add(1),
                    next.clone(),
                    fetch.target,
                    fetch.direct,
                    fetch.jpeg,
                    data,
                ));
            }
        }
    }
}

fn format_of(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some("image/webp")
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else {
        None
    }
}

pub(crate) fn decode_cast(bytes: &[u8], mime: &str) -> Result<(u32, u32, Vec<u8>), String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let ext = match mime {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        _ => "webp",
    };
    let path = std::env::temp_dir().join(format!(
        "immich-{}-{}.{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
        ext
    ));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .map_err(|e| e.to_string())?;
    let decoded = file
        .write_all(bytes)
        .map_err(|e| e.to_string())
        .and_then(|()| reborn_media::decode_photo(&path, 1280, 720));
    let _ = std::fs::remove_file(path);
    decoded
}
fn to_jpeg(bytes: &[u8], mime: &str) -> Result<Vec<u8>, String> {
    let (w, h, rgba) = decode_cast(bytes, mime)?;
    let mut out = Vec::new();
    jpeg_encoder::Encoder::new(&mut out, 88)
        .encode(&rgba, w as u16, h as u16, jpeg_encoder::ColorType::Rgba)
        .map_err(|e| e.to_string())?;
    Ok(out)
}

/// Fetch time and PIN entry do not consume the display interval. Repeated
/// player status messages and acknowledgements from older loads are ignored.
#[derive(Default)]
pub(super) enum Clock {
    #[default]
    Loading,
    Sent(u64, Instant),
    Visible(Instant),
}

impl Clock {
    pub fn shown(&mut self, epoch: u64) {
        if matches!(self,Self::Sent(id,_) if *id == epoch) {
            *self = Self::Visible(Instant::now());
        }
    }
    pub fn due(&self, interval: Duration) -> bool {
        matches!(self,Self::Visible(start) if start.elapsed() >= interval)
    }
    pub fn expired(&self) -> bool {
        matches!(self,Self::Sent(_,start) if start.elapsed()>=Duration::from_secs(45))
    }
    pub fn restart(&mut self) {
        if matches!(self, Self::Visible(_)) {
            *self = Self::Visible(Instant::now());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn slow_loading_does_not_skip_a_slide_or_reset_on_status_updates() {
        let mut clock = Clock::Loading;
        assert!(!clock.due(Duration::ZERO));
        clock = Clock::Sent(10, Instant::now());
        clock.shown(9);
        assert!(!clock.due(Duration::ZERO));
        clock.shown(10);
        assert!(clock.due(Duration::ZERO));
        clock = Clock::Visible(Instant::now() - Duration::from_secs(15));
        clock.shown(10);
        assert!(clock.due(Duration::from_secs(10)));
        clock.restart();
        assert!(!clock.due(Duration::from_secs(10)));
    }
    #[test]
    fn webp_preview_converts_to_airplay_jpeg() {
        let bytes = include_bytes!("../../../../assets/fixtures/artwork-external.webp");
        let jpeg = to_jpeg(bytes, "image/webp").expect("WebP to JPEG");
        assert_eq!(format_of(&jpeg), Some("image/jpeg"));
        assert!(jpeg.ends_with(&[0xff, 0xd9]));
    }

    #[test]
    fn preview_formats_are_identified_from_bytes() {
        assert_eq!(format_of(b"RIFFxxxxWEBP"), Some("image/webp"));
        assert_eq!(format_of(b"\xff\xd8\xff"), Some("image/jpeg"));
        assert_eq!(format_of(b"\x89PNG\r\n\x1a\n"), Some("image/png"));
        assert_eq!(format_of(b"<html>login"), None);
    }
}

/// Retry at most once. Never send a key to a receiver during recovery.
#[derive(Default)]
pub(super) struct CastAttempt {
    pub epoch: Option<u64>,
    pub direct: bool,
    pub jpeg: bool,
    pub failure: Option<String>,
}

impl CastAttempt {
    pub fn retry(&mut self, epoch: u64, message: &str) -> bool {
        if self.epoch != Some(epoch) || self.jpeg || self.failure.is_some() {
            return false;
        }
        if !(message.starts_with("LOAD_FAILED")
            || message.starts_with("ERROR")
            || message == "The receiver couldn't play this")
        {
            return false;
        }
        self.failure = Some(message.to_owned());
        self.jpeg = !self.direct || message.contains("DECODE");
        self.direct = false;
        self.epoch = None;
        true
    }
}

#[test]
fn recovery_is_scoped_to_one_slide_and_never_escalates_to_direct() {
    let mut attempt = CastAttempt {
        epoch: Some(5),
        direct: true,
        ..Default::default()
    };
    assert!(!attempt.retry(4, "LOAD_FAILED"));
    assert!(!attempt.retry(5, "LOAD_CANCELLED"));
    assert!(attempt.retry(5, "LOAD_FAILED"));
    assert!(!attempt.direct && !attempt.jpeg);
    attempt.epoch = Some(6);
    assert!(!attempt.retry(6, "LOAD_FAILED"));
    let mut relay = CastAttempt {
        epoch: Some(9),
        ..Default::default()
    };
    assert!(relay.retry(9, "The receiver couldn't play this"));
    assert!(relay.jpeg && !relay.direct);
}
