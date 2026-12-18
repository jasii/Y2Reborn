//! Playing the files of Audiobookshelf books: the stream cache and the fetches that fill it.
//!
//! The machinery is the Navidrome one (`navidrome_stream`): a file arrives through one download
//! job into `<cache>/<stem>.<ext>.part`, is renamed when whole, and plays through a pipe while
//! it arrives or as a file when it is whole. What differs is the address (a server-relative
//! path on the signed-in server, fetched with the bearer token) and that the server sends the
//! original. Resume and seek-dependent containers such as m4b use HTTP ranges when available.

use crate::audiobookshelf::{Client, Error};
use crate::navidrome_stream::{
    self as stream, Attach, Fetch, Fetched, OpenError, Opened, Prefetch, Protect, Seek,
    SEEKING_FORMATS,
};
use reborn_core::Track;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;

/// Cover size asked for the Now Playing picture.
const COVER_SIZE: u32 = 256;

/// The account and the cache that decide how a book's file plays.
#[derive(Clone, Debug)]
pub struct Setup {
    pub client: Client,
    pub cache_dir: PathBuf,
    /// The browser requests the same 256-pixel item artwork.
    pub browse_dir: PathBuf,
    pub cap_bytes: u64,
}

static SETUP: Mutex<Option<Setup>> = Mutex::new(None);

/// The player's current setup, set by the application when the account or a setting changes
/// (`None`: signed out). The decoder thread reads it when a book's file opens.
pub fn configure(setup: Option<Setup>) {
    if let Ok(mut slot) = SETUP.lock() {
        *slot = setup;
    }
}

pub fn setup() -> Option<Setup> {
    SETUP.lock().ok().and_then(|slot| slot.clone())
}

/// The part of a queue entry the cache needs: the file's address and its extension.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct File {
    pub address: String,
    pub ext: String,
}

impl File {
    /// `None` for anything but a file of an Audiobookshelf book.
    pub fn of(track: &Track) -> Option<File> {
        track.is_audiobookshelf().then(|| File {
            address: track.path.to_string_lossy().into_owned(),
            ext: track.codec.clone(),
        })
    }

    fn extension(&self) -> String {
        let ext: String = self
            .ext
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(5)
            .collect();
        if ext.is_empty() {
            "bin".to_owned()
        } else {
            ext.to_ascii_lowercase()
        }
    }

    /// The container has to seek to be read: it arrives whole before it plays.
    fn needs_whole(&self) -> bool {
        SEEKING_FORMATS
            .iter()
            .any(|f| self.ext.eq_ignore_ascii_case(f))
    }
}

impl Setup {
    /// Where the whole file is (or will be) in the cache.
    pub fn cache_path(&self, file: &File) -> PathBuf {
        let stem = stream::file_stem(&file.address);
        self.cache_dir.join(format!("{stem}.{}", file.extension()))
    }

    /// The file is whole on the player.
    pub fn is_cached(&self, file: &File) -> bool {
        fs::metadata(self.cache_path(file)).is_ok_and(|m| m.is_file() && m.len() > 0)
    }

    /// A verified range stream can reopen at a new position without a complete cache file.
    pub fn seek_policy(&self, file: &File) -> Seek {
        if self.is_cached(file) {
            Seek::Free
        } else if self.client.is_seekable(&file.address) {
            Seek::Restart
        } else {
            Seek::Refuse
        }
    }

    /// Playback, casting and the artwork worker can all reuse the browser's image.
    pub fn cover_path(&self, item: &str) -> Option<PathBuf> {
        self.stream_cover(item).or_else(|| {
            let (key, _) = reborn_core::audiobookshelf_play::cover_address(&format!("item:{item}"));
            let path = self.browse_dir.join(format!("{key:016x}.img"));
            path.is_file().then_some(path)
        })
    }

    /// A late stream download can satisfy a browse request too.
    pub fn stream_cover(&self, item: &str) -> Option<PathBuf> {
        let path = self.cover_file(item);
        path.is_file().then_some(path)
    }

    fn cover_file(&self, item: &str) -> PathBuf {
        self.cache_dir
            .join(format!("{}.cover", stream::file_stem(item)))
    }

    /// Delete cache files until the cache fits its cap; never the files playing or arriving.
    pub fn trim(&self) -> u64 {
        stream::evict(&self.cache_dir, self.cap_bytes)
    }

    fn attach(&self, file: &File) -> stream::Lease {
        let client = self.client.clone();
        let address = file.address.clone();
        let fetch: Fetch = Arc::new(move |dest, cancel, progress| {
            match client.download_file(&address, dest, cancel, progress) {
                Ok(_) => Ok(()),
                Err(Error::Cancelled) => Err(Fetched::Cancelled),
                Err(error) => Err(Fetched::Failed(error.to_string())),
            }
        });
        Attach {
            id: file.address.clone(),
            dest: self.cache_path(file),
            cacheable: true,
            resumable: true,
            fetch,
            cache_dir: self.cache_dir.clone(),
            cap_bytes: self.cap_bytes,
            thread: "audiobookshelf-fetch",
        }
        .run()
    }

    /// Called on the relay thread when casting bypasses the local decoder.
    pub fn cast_cover(&self, item: &str) -> Option<PathBuf> {
        if let Some(path) = self.cover_path(item) {
            return Some(path);
        }
        let dest = self.cover_file(item);
        let bytes = self
            .client
            .fetch_image(&Client::cover_path(item, Some(COVER_SIZE)))
            .ok()?;
        fs::create_dir_all(dest.parent()?).ok()?;
        static COVER_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let part = dest.with_extension(format!(
            "cover.{}.part",
            std::sync::atomic::AtomicU64::fetch_add(
                &COVER_ID,
                1,
                std::sync::atomic::Ordering::Relaxed
            )
        ));
        if fs::write(&part, bytes)
            .and_then(|_| fs::rename(&part, &dest))
            .is_err()
        {
            let _ = fs::remove_file(part);
            return None;
        }
        Some(dest)
    }

    /// Fetch the cover in the background; the book's own tags are used until it is there.
    fn fetch_cover(&self, item: &str) {
        if self.cover_path(item).is_some() {
            return;
        }
        let dest = self.cover_file(item);
        let client = self.client.clone();
        let path = Client::cover_path(item, Some(COVER_SIZE));
        let _ = thread::Builder::new()
            .name("audiobookshelf-cover".into())
            .spawn(move || {
                let Ok(bytes) = client.fetch_image(&path) else {
                    return;
                };
                if let Some(parent) = dest.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                let mut part = dest.clone().into_os_string();
                part.push(".tmp");
                let part = PathBuf::from(part);
                if fs::write(&part, bytes).is_ok() && fs::rename(&part, &dest).is_err() {
                    let _ = fs::remove_file(&part);
                }
            });
    }

    /// Open `file` of the book `item` to play from `position_ms`. `cancelled` says the start was
    /// replaced. Try ranges before starting a transfer that would compete with the decoder.
    pub fn open(
        &self,
        item: Option<&str>,
        file: &File,
        position_ms: u64,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Opened, OpenError> {
        let keep = Protect::new(&file.address);
        if self.is_cached(file) {
            let path = self.cache_path(file);
            stream::touch(&path);
            return Ok(Opened::File {
                path,
                keep,
                disposable: true,
            });
        }
        stream::await_network(cancelled)?;
        if let Some(item) = item {
            self.fetch_cover(item);
        }
        if position_ms > 0 || file.needs_whole() {
            if let Some(reader) = RangeReader::open(self.client.clone(), file.address.clone())? {
                return Ok(Opened::Seekable {
                    hint: format!("book.{}", file.extension()),
                    reader: Box::new(reader),
                    keep,
                });
            }
            return stream::whole(self.cache_path(file), &self.attach(file), keep, cancelled);
        }
        let stream =
            stream::Stream::start(self.attach(file)).map_err(|e| OpenError(e.to_string()))?;
        Ok(Opened::Pipe { stream, base_ms: 0 })
    }

    /// Start filling the cache with a file that plays soon. `None` when it is there already or
    /// the network is not. Dropping the handle cancels the fetch (when no stream needs it).
    pub fn prefetch(&self, file: &File) -> Option<Prefetch> {
        if self.is_cached(file) || stream::network() != stream::Network::Online {
            return None;
        }
        Some(Prefetch::new(file.address.clone(), self.attach(file)))
    }
}

const RANGE_CHUNK_BYTES: u64 = 256 * 1024;
const RANGE_MAX_CHUNKS: usize = 16;

struct RangeReader {
    client: Client,
    address: String,
    total_len: u64,
    pos: u64,
    chunks: Vec<(u64, Vec<u8>)>,
}

impl RangeReader {
    fn open(client: Client, address: String) -> Result<Option<Self>, OpenError> {
        let first_end = RANGE_CHUNK_BYTES - 1;
        let Some((bytes, total_len)) =
            Self::range(&client, &address, 0, first_end).map_err(|e| match e {
                Error::TooLarge => {
                    OpenError("Server ignored audio range. Download the book first".into())
                }
                other => OpenError(other.to_string()),
            })?
        else {
            return Ok(None);
        };
        client.mark_seekable(&address);
        Ok(Some(Self {
            client,
            address,
            total_len,
            pos: 0,
            chunks: vec![(0, bytes)],
        }))
    }

    fn range(
        client: &Client,
        address: &str,
        start: u64,
        end: u64,
    ) -> Result<Option<(Vec<u8>, u64)>, Error> {
        // A range is idempotent. Retry a dropped connection at exactly the
        // same byte before giving up the decoder's current position.
        let range = || client.fetch_range(address, start, end);
        range().or_else(|error| {
            if !matches!(error, Error::Unreachable { .. } | Error::Timeout { .. }) {
                return Err(error);
            }
            thread::sleep(std::time::Duration::from_millis(250));
            range()
        })
    }

    fn chunk_at(&mut self, start: u64) -> std::io::Result<&[u8]> {
        if let Some(idx) = self.chunks.iter().position(|(s, _)| *s == start) {
            let entry = self.chunks.remove(idx);
            self.chunks.push(entry);
            return Ok(&self.chunks.last().expect("just pushed").1);
        }
        let end = (start + RANGE_CHUNK_BYTES - 1).min(self.total_len - 1);
        let (bytes, _) = Self::range(&self.client, &self.address, start, end)
            .map_err(|e| std::io::Error::other(e.to_string()))?
            .ok_or_else(|| std::io::Error::other("range request unsupported"))?;
        if self.chunks.len() >= RANGE_MAX_CHUNKS {
            self.chunks.remove(0);
        }
        self.chunks.push((start, bytes));
        Ok(&self.chunks.last().expect("just pushed").1)
    }
}

impl std::io::Read for RangeReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() || self.pos >= self.total_len {
            return Ok(0);
        }
        let chunk_start = (self.pos / RANGE_CHUNK_BYTES) * RANGE_CHUNK_BYTES;
        let offset = (self.pos - chunk_start) as usize;
        let chunk = self.chunk_at(chunk_start)?;
        if offset >= chunk.len() {
            return Ok(0);
        }
        let n = buf.len().min(chunk.len() - offset);
        buf[..n].copy_from_slice(&chunk[offset..offset + n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl std::io::Seek for RangeReader {
    fn seek(&mut self, from: std::io::SeekFrom) -> std::io::Result<u64> {
        let next = match from {
            std::io::SeekFrom::Start(p) => i128::from(p),
            std::io::SeekFrom::Current(d) => i128::from(self.pos) + i128::from(d),
            std::io::SeekFrom::End(d) => i128::from(self.total_len) + i128::from(d),
        };
        if next < 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "seek before start",
            ));
        }
        self.pos = u64::try_from(next).unwrap_or(self.total_len);
        Ok(self.pos)
    }
}

#[cfg(test)]
mod tests;
