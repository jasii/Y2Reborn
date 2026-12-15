//! Listening done without the server: a downloaded book played with no Wi-Fi (or with it, but
//! from the card). Each stretch of listening becomes a local session, kept in
//! `<root>/state/audiobookshelf-local.json` (mode 0600) until the server has them
//! (`POST /api/session/local-all`, see `Client::sync_local_sessions`).
//!
//! The session being listened to is written along with the finished ones, so a power cut loses
//! at most the last minute; a session found open at start is closed as it was.

use crate::audiobookshelf::{DeviceInfo, LocalSession, LocalSessionResult};
use crate::audiobookshelf_sync::load_or_set_aside;
use serde::{Deserialize, Serialize};
use std::io::{self, Read};
use std::path::Path;

/// File name under the player's root.
pub const FILE: &str = "state/audiobookshelf-local.json";

/// More waiting sessions than this and the oldest are dropped.
const KEEP: usize = 200;

/// `LocalSession::play_method` of a book played from the player's own files.
const LOCAL_PLAY: u8 = 3;

/// The server stores playback session ids as UUIDs. Generate once, then reuse on retry.
pub fn session_id() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = crate::lastfm::hex(&bytes);
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}

/// A listening session as the player recorded it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Saved {
    pub id: String,
    pub item: String,
    pub title: String,
    pub author: String,
    /// Seconds in the whole book.
    pub duration: f64,
    /// Where the listening began and where it is, seconds into the book.
    pub start: f64,
    pub current: f64,
    /// Seconds actually listened.
    pub listened: f64,
    /// Milliseconds since the Unix epoch.
    pub started_ms: i64,
    pub updated_ms: i64,
}

impl Saved {
    /// What `local-all` takes.
    pub fn to_session(&self, device: &DeviceInfo) -> LocalSession {
        let (item, episode) = reborn_core::audiobookshelf_episode::split_item(&self.item);
        LocalSession {
            id: self.id.clone(),
            library_item_id: item.to_owned(),
            episode_id: episode.map(str::to_owned),
            media_type: if episode.is_some() { "podcast" } else { "book" }.into(),
            duration: self.duration,
            start_time: self.start,
            current_time: self.current,
            time_listening: self.listened,
            play_method: LOCAL_PLAY,
            media_player: "Reborn".into(),
            device_info: device.clone(),
            started_at: self.started_ms,
            updated_at: self.updated_ms,
            display_title: Some(self.title.clone()).filter(|t| !t.is_empty()),
            display_author: Some(self.author.clone()).filter(|a| !a.is_empty()),
        }
    }
}

/// The sessions waiting for the server and the one being listened to.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Local {
    #[serde(default)]
    pending: Vec<Saved>,
    #[serde(default)]
    open: Option<Saved>,
    /// Sessions pushed out by [`KEEP`] since the last [`Local::take_dropped`].
    #[serde(skip)]
    dropped: usize,
}

impl Local {
    /// The saved sessions; a missing or unreadable file is an empty record. A session left open
    /// by a stop that was not clean is closed.
    pub fn load(path: &Path) -> Local {
        Local::load_checked(path).0
    }

    /// The saved sessions, and whether a damaged file was set aside as `.bad` (kept, so the
    /// sessions in it are not lost to the next save).
    pub fn load_checked(path: &Path) -> (Local, bool) {
        let (mut local, damaged): (Local, bool) = load_or_set_aside(path);
        local.close();
        (local, damaged)
    }

    /// How many waiting sessions were dropped (the oldest first) for want of room since the
    /// last call.
    pub fn take_dropped(&mut self) -> usize {
        std::mem::take(&mut self.dropped)
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        let bytes = serde_json::to_vec(self).map_err(io::Error::other)?;
        reborn_core::atomic_write(path, &bytes)
    }

    pub fn pending(&self) -> &[Saved] {
        &self.pending
    }

    /// The active session stays local until it closes. A position update
    /// must not consume the listening time or reuse the session ID.
    pub fn active(&self) -> Option<&Saved> {
        self.open.as_ref()
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_empty() && self.open.is_none()
    }

    /// The item the open session is of.
    pub fn open_item(&self) -> Option<&str> {
        self.open.as_ref().map(|s| s.item.as_str())
    }

    /// Start a session in `item` at `at` seconds (the one open before is closed). `id` must be
    /// unique to this player.
    pub fn begin(&mut self, id: String, item: &str, book: (&str, &str, f64), at: f64, now_ms: i64) {
        self.close();
        let (title, author, duration) = book;
        self.open = Some(Saved {
            id,
            item: item.to_owned(),
            title: title.to_owned(),
            author: author.to_owned(),
            duration,
            start: at,
            current: at,
            listened: 0.,
            started_ms: now_ms,
            updated_ms: now_ms,
        });
    }

    /// The listener is at `at` seconds after `heard` more seconds of listening. Whether
    /// anything changed.
    pub fn heard(&mut self, heard: f64, at: f64, now_ms: i64) -> bool {
        let Some(open) = self.open.as_mut() else {
            return false;
        };
        if heard <= 0. && at == open.current {
            return false;
        }
        open.listened += heard.max(0.);
        open.current = at;
        open.updated_ms = now_ms;
        true
    }

    /// End the open session. One of less than a second is not worth sending. Whether the
    /// record changed.
    pub fn close(&mut self) -> bool {
        let Some(open) = self.open.take() else {
            return false;
        };
        if open.listened >= 1. {
            self.pending.push(open);
            while self.pending.len() > KEEP {
                self.pending.remove(0);
                self.dropped += 1;
            }
        }
        true
    }

    /// Discard only confirmed uploads from this batch. A missing or rejected id needs backoff.
    pub fn acknowledge(&mut self, ids: &[String], results: &[LocalSessionResult]) -> bool {
        let accepted: Vec<_> = ids
            .iter()
            .filter(|id| results.iter().any(|r| r.success && r.id == **id))
            .cloned()
            .collect();
        self.sent(&accepted);
        accepted.len() == ids.len()
    }

    /// Forget sessions the server accepted.
    pub fn sent(&mut self, ids: &[String]) {
        self.pending.retain(|s| !ids.contains(&s.id));
    }

    /// The open session moved to the end of the book.
    pub fn finish_open(&mut self) {
        if let Some(open) = self.open.as_mut() {
            open.current = open.duration;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device() -> DeviceInfo {
        DeviceInfo {
            device_id: "d".into(),
            client_name: "Reborn Y2".into(),
            client_version: "1".into(),
            manufacturer: "m".into(),
            model: "y2".into(),
        }
    }

    fn open(local: &mut Local, id: &str) {
        local.begin(id.into(), "li_1", ("Title", "Author", 3600.), 100., 1_000);
    }

    #[test]
    fn listening_becomes_a_session_that_waits_to_be_sent() {
        let mut local = Local::default();
        open(&mut local, "s1");
        assert!(local.heard(30., 130., 31_000));
        assert!(local.heard(30., 160., 61_000));
        assert!(local.close());
        let [saved] = local.pending() else {
            panic!("one session waits");
        };
        let session = saved.to_session(&device());
        assert_eq!(session.library_item_id, "li_1");
        assert_eq!(
            (
                session.start_time,
                session.current_time,
                session.time_listening
            ),
            (100., 160., 60.)
        );
        assert_eq!(session.play_method, 3);
        local.sent(&["s1".to_owned()]);
        assert!(local.is_empty());
    }

    #[test]
    fn listening_to_an_episode_is_a_podcast_session_of_the_show() {
        let mut local = Local::default();
        local.begin(
            "s2".into(),
            "li_1~ep_5",
            ("Pilot", "The Show", 1800.),
            0.,
            1_000,
        );
        assert!(local.heard(60., 60., 61_000));
        assert!(local.close());
        let session = local.pending()[0].to_session(&device());
        assert_eq!(session.library_item_id, "li_1");
        assert_eq!(session.episode_id.as_deref(), Some("ep_5"));
        assert_eq!(session.media_type, "podcast");
    }

    #[test]
    fn paused_ticks_do_not_make_an_old_position_newer() {
        let mut local = Local::default();
        open(&mut local, "one");
        local.heard(5., 105., 6000);
        assert!(!local.heard(0., 105., 99999));
        local.close();
        assert_eq!(local.pending()[0].updated_ms, 6000);
    }

    #[test]
    fn partial_upload_keeps_rejected_and_missing_sessions() {
        let mut local = Local::default();
        for id in ["one", "two", "three", "later"] {
            open(&mut local, id);
            local.heard(5., 105., 6000);
            local.close();
        }
        let results = [("one", true), ("two", false), ("later", true)].map(|(id, success)| {
            LocalSessionResult {
                id: id.into(),
                success,
                ..Default::default()
            }
        });
        assert!(!local.acknowledge(&["one".into(), "two".into(), "three".into()], &results));
        assert_eq!(
            local
                .pending()
                .iter()
                .map(|s| s.id.as_str())
                .collect::<Vec<_>>(),
            ["two", "three", "later"]
        );
    }

    #[test]
    fn a_blink_of_listening_is_not_kept() {
        let mut local = Local::default();
        open(&mut local, "s1");
        local.heard(0.4, 100.4, 1_400);
        local.close();
        assert!(local.pending().is_empty());
    }

    #[test]
    fn a_session_left_open_is_closed_when_the_file_is_read_again() {
        let dir = std::env::temp_dir().join(format!("abs-local-{}", std::process::id()));
        let path = dir.join(FILE);
        let mut local = Local::default();
        open(&mut local, "s1");
        local.heard(45., 145., 46_000);
        local.save(&path).expect("saved");
        let back = Local::load(&path);
        assert_eq!(back.pending().len(), 1);
        assert_eq!(back.open_item(), None);
        assert_eq!(Local::load(&dir.join("none.json")), Local::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_new_session_closes_the_one_before_and_the_oldest_waiting_go_first() {
        let mut local = Local::default();
        for n in 0..(KEEP + 3) {
            open(&mut local, &format!("s{n}"));
            local.heard(5., 105., 6_000);
        }
        local.close();
        assert_eq!(local.pending().len(), KEEP);
        assert_eq!(local.pending()[0].id, "s3");
    }

    #[test]
    fn finishing_moves_the_session_to_the_end_of_the_book() {
        let mut local = Local::default();
        open(&mut local, "s1");
        local.heard(10., 110., 11_000);
        local.finish_open();
        local.close();
        assert_eq!(local.pending()[0].current, 3600.);
    }

    #[test]
    fn a_damaged_file_is_kept_as_bad_and_the_oldest_dropped_are_counted() {
        let dir = std::env::temp_dir().join(format!("abs-local-bad-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("local.json");
        std::fs::write(&path, b"[broken").expect("file");
        let (local, damaged) = Local::load_checked(&path);
        assert!(damaged && local.is_empty());
        assert_eq!(
            std::fs::read(dir.join("local.json.bad")).expect("kept"),
            b"[broken"
        );
        let mut local = Local::default();
        for n in 0..(KEEP + 2) {
            open(&mut local, &format!("s{n}"));
            local.heard(5., 105., 6_000);
        }
        local.close();
        assert_eq!((local.take_dropped(), local.take_dropped()), (2, 0));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
