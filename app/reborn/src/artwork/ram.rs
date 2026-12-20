//! Unshaped RGBA shared by all looks. Only the artwork worker reads source metadata.
use super::{Art, Job, THUMB_SIZE};
use hashlink::LinkedHashMap;
use std::hash::{DefaultHasher, Hash, Hasher};

const SLOT: usize = THUMB_SIZE * THUMB_SIZE * 4;
pub(super) const LIMIT: usize = 32 * 1024 * 1024 / SLOT;
const RESERVE_KIB: u64 = 96 * 1024;

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
pub(super) struct Id {
    thumb: u64,
    pub(super) revision: u64,
    full: bool,
    photo: bool,
}
impl Id {
    pub(super) fn new(job: &Job, full: bool, folder: u64) -> Option<Self> {
        let mut hash = DefaultHasher::new();
        job.cache.hash(&mut hash);
        std::mem::discriminant(&job.art).hash(&mut hash);
        match &job.art {
            Art::Track(key) => {
                key.hash(&mut hash);
                folder.hash(&mut hash);
            }
            // Restored streams may need fresh service credentials or a network lookup.
            Art::Stream(_) => return None,
            Art::Logo(path) | Art::Photo(path) | Art::Fill(path, _) => {
                path.hash(&mut hash);
                if let Art::Fill(_, aspect) = &job.art {
                    aspect.hash(&mut hash);
                }
                let meta = std::fs::metadata(path).ok()?;
                meta.len().hash(&mut hash);
                meta.modified().ok()?.hash(&mut hash);
            }
        }
        Some(Self {
            thumb: job.thumb,
            revision: hash.finish(),
            full,
            photo: matches!(job.art, Art::Photo(_)),
        })
    }
}

#[derive(Default)]
struct Pool {
    entries: LinkedHashMap<Id, Vec<u8>>,
    used: usize,
}
impl Pool {
    fn trim(&mut self, limit: usize) {
        while self.used > limit {
            let Some((_, pixels)) = self.entries.pop_front() else {
                break;
            };
            self.used -= pixels.len().div_ceil(SLOT);
        }
    }
}

#[derive(Default)]
pub(super) struct Covers {
    regular: Pool,
    photos: Pool,
    limit: usize,
}
impl Covers {
    pub(super) fn resize(&mut self, available: Option<u64>, video: bool) {
        // Credit only resident pixels. Shrink immediately, regrow by at most 2 MiB per tick.
        let used = self.regular.used + self.photos.used;
        let kib = available
            .unwrap_or_default()
            .saturating_add((used * SLOT / 1024) as u64);
        let slots = kib.saturating_sub(RESERVE_KIB) / (SLOT / 1024) as u64;
        self.limit = slots
            .min(if video { 64 } else { LIMIT as u64 })
            .min((self.limit + 32) as u64) as usize;
        self.photos.trim(self.limit / 4);
        self.regular.trim(self.limit - self.photos.used);
    }
    pub(super) fn room(&self) -> bool {
        self.regular.used + self.photos.used < self.limit
    }
    fn pool(&mut self, id: Id) -> &mut Pool {
        if id.photo {
            &mut self.photos
        } else {
            &mut self.regular
        }
    }
    /// Warm-up checks must not promote cold entries over visible covers.
    pub(super) fn contains(&mut self, id: Id) -> bool {
        self.pool(id).entries.contains_key(&id)
    }
    pub(super) fn get(&mut self, id: Id) -> Option<Vec<u8>> {
        self.pool(id).entries.to_back(&id).map(|v| v.clone())
    }
    pub(super) fn insert(&mut self, id: Id, pixels: &[u8]) {
        let slots = pixels.len().div_ceil(SLOT);
        if slots == 0 || slots > if id.photo { self.limit / 4 } else { self.limit } {
            return;
        }
        let pool = self.pool(id);
        if let Some(old) = pool.entries.insert(id, pixels.to_vec()) {
            pool.used -= old.len().div_ceil(SLOT);
        }
        pool.used += slots;
        self.photos.trim(if id.photo {
            self.limit / 4
        } else {
            self.limit.saturating_sub(self.regular.used)
        });
        self.regular.trim(self.limit - self.photos.used);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn key(thumb: u64, photo: bool) -> Id {
        Id {
            thumb,
            photo,
            full: false,
            revision: 0,
        }
    }
    #[test]
    fn scrolling_photos_preserves_recent_albums() {
        let mut cache = Covers {
            limit: 8,
            ..Default::default()
        };
        let cover = vec![0; SLOT];
        for i in 0..8 {
            cache.insert(key(i, false), &cover);
        }
        assert!(cache.get(key(0, false)).is_some());
        for i in 0..100 {
            cache.insert(key(i, true), &cover);
        }
        assert_eq!((cache.photos.used, cache.regular.used), (2, 6));
        assert!(cache.get(key(0, false)).is_some());
        assert!(cache.get(key(1, false)).is_none());
        assert!(cache.get(key(99, true)).is_some());
    }
    #[test]
    fn budget_charges_full_covers_and_releases_on_pressure() {
        let mut cache = Covers::default();
        let high = Some(512 * 1024);
        cache.resize(high, false);
        assert_eq!(cache.limit, 32);
        for _ in 0..20 {
            cache.resize(high, false);
        }
        assert_eq!(cache.limit, 512);
        for i in 0..300 {
            cache.insert(key(i, false), &vec![0; 2 * SLOT]);
        }
        assert_eq!(cache.regular.entries.len(), 256);
        cache.resize(high, true);
        assert_eq!(cache.regular.used, 64);
        cache.resize(Some(32 * 1024), false);
        assert_eq!(cache.regular.used, 0);
        assert!(!cache.room());
    }
}
