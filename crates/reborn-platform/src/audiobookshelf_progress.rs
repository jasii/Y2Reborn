//! Where the listener is in each Audiobookshelf book, as the player last knew it
//! (`<root>/state/audiobookshelf-progress.json`, mode 0600).
//!
//! Every progress report of a play session is written here too, so a place the server did not
//! hear of (Wi-Fi gone, the player powered off) is not lost. When a book starts, the newer of this
//! and the server's place wins (`reborn_core::audiobookshelf_play::resume_seconds`).

use reborn_core::Stamped;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io;
use std::path::Path;

/// File name under the player's root.
pub const FILE: &str = "state/audiobookshelf-progress.json";

/// More books than this and the least recently heard are forgotten.
const KEEP: usize = 500;

/// One book's place.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Place {
    /// Seconds into the book.
    pub seconds: f64,
    /// Milliseconds since the Unix epoch.
    pub updated_ms: i64,
    #[serde(default)]
    pub finished: bool,
    /// Playback speed of the book (1.0 normal).
    #[serde(default = "normal")]
    pub speed: f32,
}

fn normal() -> f32 {
    1.0
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Progress {
    #[serde(default)]
    books: BTreeMap<String, Place>,
}

impl Progress {
    /// The saved places; a missing or unreadable file is an empty record.
    pub fn load(path: &Path) -> Progress {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        let bytes = serde_json::to_vec(self).map_err(io::Error::other)?;
        reborn_core::atomic_write(path, &bytes)
    }

    pub fn get(&self, item: &str) -> Option<&Place> {
        self.books.get(item)
    }

    /// The place as a stamp for `resume_seconds`.
    pub fn stamped(&self, item: &str) -> Option<Stamped> {
        self.get(item).map(|p| Stamped {
            seconds: p.seconds,
            updated_ms: p.updated_ms,
        })
    }

    /// Note where the listener is. Whether anything changed (a place already known is not a
    /// reason to write the file again).
    pub fn record(&mut self, item: &str, seconds: f64, now_ms: i64, finished: bool) -> bool {
        let speed = self.get(item).map_or(1.0, |p| p.speed);
        let place = Place {
            seconds,
            updated_ms: now_ms,
            finished,
            speed,
        };
        let same = self
            .get(item)
            .is_some_and(|old| (old.seconds - seconds).abs() < 0.5 && old.finished == finished);
        if same {
            return false;
        }
        self.books.insert(item.to_owned(), place);
        self.trim();
        true
    }

    /// Keep the speed a book is listened at.
    pub fn set_speed(&mut self, item: &str, speed: f32) -> bool {
        match self.books.get_mut(item) {
            Some(place) if (place.speed - speed).abs() > f32::EPSILON => {
                place.speed = speed;
                true
            }
            _ => false,
        }
    }

    /// The server has the place this old or newer: nothing is waiting to be sent for it.
    pub fn forget(&mut self, item: &str) {
        self.books.remove(item);
    }

    fn trim(&mut self) {
        while self.books.len() > KEEP {
            let oldest = self
                .books
                .iter()
                .min_by_key(|(_, p)| p.updated_ms)
                .map(|(k, _)| k.clone());
            match oldest {
                Some(key) => self.books.remove(&key),
                None => break,
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_place_is_written_and_read_back() {
        let dir = std::env::temp_dir().join(format!("abs-progress-{}", std::process::id()));
        let path = dir.join(FILE);
        let mut progress = Progress::default();
        assert!(progress.record("li_1", 120.5, 1_000, false));
        progress.save(&path).expect("saved");
        let back = Progress::load(&path);
        assert_eq!(back, progress);
        assert_eq!(
            back.stamped("li_1"),
            Some(Stamped {
                seconds: 120.5,
                updated_ms: 1_000
            })
        );
        assert_eq!(Progress::load(&dir.join("none.json")), Progress::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_same_place_again_changes_nothing_and_a_move_does() {
        let mut progress = Progress::default();
        assert!(progress.record("li_1", 10., 1, false));
        assert!(!progress.record("li_1", 10.2, 2, false));
        assert_eq!(progress.get("li_1").map(|p| p.updated_ms), Some(1));
        assert!(progress.record("li_1", 40., 3, false));
        assert!(progress.record("li_1", 40., 4, true));
    }

    #[test]
    fn the_speed_survives_new_places() {
        let mut progress = Progress::default();
        assert!(!progress.set_speed("li_1", 1.5));
        progress.record("li_1", 10., 1, false);
        assert!(progress.set_speed("li_1", 1.5));
        progress.record("li_1", 90., 2, false);
        assert_eq!(progress.get("li_1").map(|p| p.speed), Some(1.5));
    }

    #[test]
    fn the_least_recent_books_are_forgotten_past_the_limit() {
        let mut progress = Progress::default();
        for n in 0..(KEEP as i64 + 3) {
            progress.record(&format!("li_{n}"), 5., n, false);
        }
        assert_eq!(progress.books.len(), KEEP);
        assert!(progress.get("li_0").is_none() && progress.get("li_502").is_some());
    }
}
