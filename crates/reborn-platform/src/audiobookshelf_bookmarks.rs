//! Bookmarks made on the player that the Audiobookshelf server has not heard of yet
//! (`<root>/state/audiobookshelf-bookmarks.json`, mode 0600 by the atomic write).
//!
//! A bookmark is written here the moment the listener makes it and leaves the file once the
//! server has it, so one made without Wi-Fi is sent on the next connection and one made with
//! Wi-Fi that failed on the way is not lost.

use serde::{Deserialize, Serialize};
use std::io;
use std::path::Path;

/// File name under the player's root.
pub const FILE: &str = "state/audiobookshelf-bookmarks.json";

/// More bookmarks than this waiting and the oldest are dropped.
const KEEP: usize = 200;

/// One bookmark waiting to be sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Waiting {
    /// The server's id of the book.
    pub item: String,
    /// Whole seconds into the book.
    pub time: u32,
    pub title: String,
    /// Milliseconds since the Unix epoch when the listener made it.
    pub created_ms: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Queue {
    #[serde(default)]
    waiting: Vec<Waiting>,
}

impl Queue {
    /// The bookmarks waiting; a missing or unreadable file is an empty queue.
    pub fn load(path: &Path) -> Queue {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        let bytes = serde_json::to_vec(self).map_err(io::Error::other)?;
        reborn_core::atomic_write(path, &bytes)
    }

    pub fn is_empty(&self) -> bool {
        self.waiting.is_empty()
    }

    pub fn all(&self) -> &[Waiting] {
        &self.waiting
    }

    /// The bookmarks of one book.
    pub fn of<'a>(&'a self, item: &'a str) -> impl Iterator<Item = &'a Waiting> {
        self.waiting.iter().filter(move |w| w.item == item)
    }

    /// The one to send next.
    pub fn first(&self) -> Option<&Waiting> {
        self.waiting.first()
    }

    /// Add a bookmark; one at the same place of the same book is replaced (the server keeps
    /// one per second, too). Whether the oldest had to be dropped to make room.
    pub fn push(&mut self, waiting: Waiting) -> bool {
        self.remove(&waiting.item, waiting.time);
        self.waiting.push(waiting);
        let full = self.waiting.len() > KEEP;
        if full {
            self.waiting.remove(0);
        }
        full
    }

    /// The server has it (or refused it): it no longer waits. Whether it was there.
    pub fn remove(&mut self, item: &str, time: u32) -> bool {
        let before = self.waiting.len();
        self.waiting.retain(|w| !(w.item == item && w.time == time));
        self.waiting.len() != before
    }

    /// Give a waiting bookmark another title. Whether it was there.
    pub fn rename(&mut self, item: &str, time: u32, title: &str) -> bool {
        match self
            .waiting
            .iter_mut()
            .find(|w| w.item == item && w.time == time)
        {
            Some(w) => {
                w.title = title.to_owned();
                true
            }
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn waiting(item: &str, time: u32) -> Waiting {
        Waiting {
            item: item.into(),
            time,
            title: format!("At {time}"),
            created_ms: i64::from(time),
        }
    }

    #[test]
    fn a_queue_is_written_and_read_back() {
        let dir = std::env::temp_dir().join(format!("abs-bookmarks-{}", std::process::id()));
        let path = dir.join(FILE);
        let mut queue = Queue::default();
        assert!(!queue.push(waiting("li_1", 61)));
        queue.save(&path).expect("saved");
        assert_eq!(Queue::load(&path), queue);
        assert!(Queue::load(&dir.join("none.json")).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_same_place_replaces_and_a_sent_bookmark_leaves() {
        let mut queue = Queue::default();
        queue.push(waiting("li_1", 61));
        queue.push(waiting("li_2", 61));
        let mut again = waiting("li_1", 61);
        again.title = "Again".into();
        queue.push(again);
        assert_eq!(queue.all().len(), 2);
        assert_eq!(
            queue.of("li_1").next().map(|w| w.title.as_str()),
            Some("Again")
        );
        assert!(queue.rename("li_2", 61, "New"));
        assert!(!queue.rename("li_2", 62, "None"));
        assert!(queue.remove("li_1", 61));
        assert!(!queue.remove("li_1", 61));
        assert_eq!(queue.first().map(|w| w.item.as_str()), Some("li_2"));
    }

    #[test]
    fn the_oldest_are_dropped_past_the_limit() {
        let mut queue = Queue::default();
        for n in 0..(KEEP as u32 + 3) {
            assert_eq!(queue.push(waiting("li_1", n)), n >= KEEP as u32);
        }
        assert_eq!(queue.all().len(), KEEP);
        assert_eq!(queue.first().map(|w| w.time), Some(3));
    }
}
