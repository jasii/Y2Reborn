//! Plays reported to the Navidrome server (`scrobble`): the queue of plays that counted while the
//! player was offline, and the mapping from a queue entry to the server's song id.
//!
//! A play counts by the same rule as Last.fm (`reborn_core::scrobble`): half the song or four
//! minutes. The queue is a small JSON file (`<root>/state/navidrome-scrobbles.json`) rewritten
//! atomically, bounded to `QUEUE_MAX` (the oldest go first). Nothing here touches the network
//! on its own or wakes Wi-Fi: the app sends only while the player is online anyway.
use crate::{navidrome_stream, navidrome_sync};
use reborn_core::Track;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

pub const QUEUE_FILE: &str = "state/navidrome-scrobbles.json";
/// At most this many plays wait; the oldest go first beyond it.
pub const QUEUE_MAX: usize = 1000;

/// A play that counted: the song and when it started (Unix milliseconds).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Play {
    pub id: String,
    pub time_ms: u64,
}

/// The server's id for what a queue entry plays: a Navidrome stream, or a synced file on the
/// player. Anything else is not the server's and is never reported to it.
pub fn id_of(track: &Track) -> Option<String> {
    id_with(track, navidrome_sync::id_of_path)
}

/// `id_of` with the synced-file lookup given (path to song id).
pub fn id_with(track: &Track, synced: impl Fn(&Path) -> Option<String>) -> Option<String> {
    if let Some(song) = navidrome_stream::Song::of(track) {
        return Some(song.id);
    }
    if track.is_radio() {
        return None;
    }
    synced(&track.path)
}

#[derive(Debug, Clone)]
pub struct Queue {
    path: PathBuf,
    max: usize,
}

#[derive(Serialize, Deserialize, Default)]
struct File {
    plays: Vec<Play>,
}

impl Queue {
    pub fn new(root: &Path) -> Queue {
        Queue {
            path: root.join(QUEUE_FILE),
            max: QUEUE_MAX,
        }
    }
    /// A queue with another cap (tests).
    pub fn with_max(root: &Path, max: usize) -> Queue {
        Queue {
            path: root.join(QUEUE_FILE),
            max: max.max(1),
        }
    }
    /// Every waiting play, oldest first; a missing or damaged file is an empty queue.
    pub fn load(&self) -> Vec<Play> {
        fs::read(&self.path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<File>(&bytes).ok())
            .map(|file| file.plays)
            .unwrap_or_default()
    }
    pub fn len(&self) -> usize {
        self.load().len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    fn save(&self, plays: Vec<Play>) -> std::io::Result<()> {
        let bytes = serde_json::to_vec(&File { plays }).map_err(std::io::Error::other)?;
        reborn_core::atomic_write(&self.path, &bytes)
    }
    pub fn push(&self, play: Play) -> std::io::Result<()> {
        let mut plays = self.load();
        plays.push(play);
        if plays.len() > self.max {
            let extra = plays.len() - self.max;
            plays.drain(..extra);
        }
        self.save(plays)
    }
    /// Forget the first `n` plays (sent, or refused for good).
    pub fn drop_first(&self, n: usize) -> std::io::Result<()> {
        let mut plays = self.load();
        plays.drain(..n.min(plays.len()));
        if plays.is_empty() {
            return match fs::remove_file(&self.path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            };
        }
        self.save(plays)
    }
}

/// Whether the server will never take this play: the song is gone from it or the account may
/// not. Such a play is dropped; anything else (network, server down) is tried again later.
pub fn refused_for_good(error: &crate::subsonic::Error) -> bool {
    use crate::subsonic::Error;
    matches!(error, Error::NotFound | Error::NotAuthorized)
}

/// Send waiting plays in order through `send(id, time_ms)`. A play that goes (or is refused for
/// good) leaves the queue; the first failure that may pass stops the run so nothing is skipped.
/// Returns how many left the queue.
pub fn flush(
    queue: &Queue,
    mut send: impl FnMut(&str, u64) -> Result<(), crate::subsonic::Error>,
) -> usize {
    let mut done = 0;
    for play in queue.load() {
        match send(&play.id, play.time_ms) {
            Ok(()) => done += 1,
            Err(e) if refused_for_good(&e) => done += 1,
            Err(_) => break,
        }
    }
    if done > 0 && queue.drop_first(done).is_err() {
        return 0;
    }
    done
}

/// A play that counted before the clock was known: stamped once it is.
#[derive(Debug)]
struct Unstamped {
    id: String,
    started_mono_ms: u64,
}

/// What one look at the player says to do about the server.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// A play of this song started: tell the server what is playing (`submission=false`).
    pub now_playing: Option<String>,
    /// Plays that counted (`submission=true`), to queue.
    pub counted: Vec<Play>,
}

/// Follows what plays and says when to tell the server. Pure: no clock, no network.
#[derive(Debug, Default)]
pub struct Reporter {
    tracker: reborn_core::scrobble::Tracker,
    announced: Option<u64>,
    unstamped: Vec<Unstamped>,
}

/// What the player is doing at this look.
#[derive(Clone, Copy, Debug)]
pub struct Seen {
    pub playing: bool,
    pub position_ms: u64,
    /// A monotonic clock, in milliseconds.
    pub mono_ms: u64,
    /// The wall clock, when it can be trusted.
    pub unix: Option<i64>,
}

impl Reporter {
    /// One observation (see `reborn_core::scrobble::Tracker::observe`). `enabled` is the "Send plays
    /// to Navidrome" setting: off, nothing is followed and nothing waits. `id_of` says which songs
    /// are the server's.
    pub fn observe(
        &mut self,
        enabled: bool,
        now: Option<(u64, &Track)>,
        seen: Seen,
        id_of: impl Fn(&Track) -> Option<String>,
    ) -> Report {
        let Seen {
            playing,
            position_ms,
            mono_ms,
            unix,
        } = seen;
        let mut report = Report::default();
        let now = now.filter(|_| enabled);
        let ours = now.and_then(|(_, track)| id_of(track));
        // Only the server's songs are followed; anything else is no play of ours.
        let followed = now.filter(|_| ours.is_some());
        if followed.is_none() && now.is_none() {
            self.unstamped.clear();
            self.announced = None;
        }
        let counted = self
            .tracker
            .observe(followed, playing, position_ms, mono_ms, unix);
        if let (Some(id), true) = (&ours, playing) {
            let number = self.tracker.play_number();
            if self.announced != Some(number) {
                self.announced = Some(number);
                report.now_playing = Some(id.clone());
            }
        }
        if let (Some(counted), Some(id)) = (counted, ours) {
            match counted.started_unix {
                Some(t) => report.counted.push(Play {
                    id,
                    time_ms: t.max(0) as u64 * 1000,
                }),
                None => self.unstamped.push(Unstamped {
                    id,
                    started_mono_ms: counted.started_mono_ms,
                }),
            }
        }
        if let Some(unix) = unix {
            for waiting in std::mem::take(&mut self.unstamped) {
                let ago = mono_ms.saturating_sub(waiting.started_mono_ms) / 1000;
                report.counted.push(Play {
                    id: waiting.id,
                    time_ms: (unix - ago as i64).max(0) as u64 * 1000,
                });
            }
        }
        report
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subsonic::Error;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn scratch() -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "reborn-ndscrobble-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("dir");
        dir
    }
    fn play(id: &str, time_ms: u64) -> Play {
        Play {
            id: id.into(),
            time_ms,
        }
    }

    #[test]
    fn a_stream_and_a_synced_file_map_to_the_servers_id() {
        let song = reborn_core::NavidromeSong {
            links: Default::default(),
            cover_art: None,
            id: "s-1".into(),
            title: "T".into(),
            artist: "A".into(),
            album: "B".into(),
            album_artist: "A".into(),
            track: Some(1),
            disc: None,
            year: None,
            genre: String::new(),
            suffix: "flac".into(),
            size: 1,
            bit_rate: 900,
            seconds: 200,
        };
        let none = |_: &Path| None;
        assert_eq!(
            id_with(&Track::navidrome(&song), none).as_deref(),
            Some("s-1")
        );
        let local = Track {
            path: PathBuf::from("/media/internal/Navidrome/A/B/01 T.flac"),
            ..Default::default()
        };
        assert_eq!(id_with(&local, none), None);
        let synced = |p: &Path| (p == local.path).then(|| "s-1".to_owned());
        assert_eq!(id_with(&local, synced).as_deref(), Some("s-1"));
        let other = Track {
            path: PathBuf::from("/media/internal/Music/x.flac"),
            ..Default::default()
        };
        assert_eq!(id_with(&other, synced), None);
    }

    #[test]
    fn the_queue_survives_a_restart() {
        let root = scratch();
        let queue = Queue::new(&root);
        assert!(queue.is_empty());
        queue.push(play("a", 1_000)).expect("push");
        queue.push(play("b", 2_000)).expect("push");
        let again = Queue::new(&root);
        assert_eq!(again.load(), vec![play("a", 1_000), play("b", 2_000)]);
        fs::write(root.join(QUEUE_FILE), "not json").expect("corrupt");
        assert!(again.is_empty());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn the_queue_is_bounded_and_the_oldest_go_first() {
        let root = scratch();
        let queue = Queue::with_max(&root, 3);
        for n in 0..5u64 {
            queue.push(play("s", n)).expect("push");
        }
        let times: Vec<u64> = queue.load().iter().map(|p| p.time_ms).collect();
        assert_eq!(times, [2, 3, 4]);
        assert_eq!(QUEUE_MAX, 1000);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_flush_sends_in_order_and_empties_the_file() {
        let root = scratch();
        let queue = Queue::new(&root);
        queue.push(play("a", 1)).expect("push");
        queue.push(play("b", 2)).expect("push");
        let mut sent = Vec::new();
        let n = flush(&queue, |id, t| {
            sent.push((id.to_owned(), t));
            Ok(())
        });
        assert_eq!(n, 2);
        assert_eq!(sent, [("a".to_owned(), 1), ("b".to_owned(), 2)]);
        assert!(queue.is_empty());
        assert!(!root.join(QUEUE_FILE).exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_failed_send_keeps_the_rest_and_a_refused_play_is_dropped() {
        let root = scratch();
        let queue = Queue::new(&root);
        for (id, t) in [("a", 1), ("gone", 2), ("c", 3), ("d", 4)] {
            queue.push(play(id, t)).expect("push");
        }
        let n = flush(&queue, |id, _| match id {
            "gone" => Err(Error::NotFound),
            "c" => Err(Error::Connect),
            _ => Ok(()),
        });
        assert_eq!(n, 2);
        assert_eq!(queue.load(), vec![play("c", 3), play("d", 4)]);
        let _ = fs::remove_dir_all(root);
    }

    fn nd_track(id: &str, seconds: u32) -> Track {
        Track::navidrome(&reborn_core::NavidromeSong {
            links: Default::default(),
            cover_art: None,
            id: id.into(),
            title: "T".into(),
            artist: "A".into(),
            album: "B".into(),
            album_artist: "A".into(),
            track: Some(1),
            disc: None,
            year: None,
            genre: String::new(),
            suffix: "flac".into(),
            size: 1,
            bit_rate: 900,
            seconds,
        })
    }
    fn at(playing: bool, position_ms: u64, mono_ms: u64, unix: Option<i64>) -> Seen {
        Seen {
            playing,
            position_ms,
            mono_ms,
            unix,
        }
    }
    fn ids(track: &Track) -> Option<String> {
        id_with(track, |_| None)
    }

    #[test]
    fn a_play_is_announced_at_its_start_and_sent_at_half_the_song() {
        let t = nd_track("s-1", 200);
        let mut r = Reporter::default();
        let mut mono = 10_000u64;
        // First look: the play starts at position 0, Unix 1_700_000_000.
        let first = r.observe(
            true,
            Some((1, &t)),
            at(true, 0, mono, Some(1_700_000_000)),
            ids,
        );
        assert_eq!(first.now_playing.as_deref(), Some("s-1"));
        assert!(first.counted.is_empty());
        // Played to just under half (100 s): nothing yet, and no second announcement.
        let mut position = 0;
        let mut seen = Vec::new();
        while position < 99_000 {
            position += 1_000;
            mono += 1_000;
            let rep = r.observe(
                true,
                Some((1, &t)),
                at(
                    true,
                    position,
                    mono,
                    Some(1_700_000_000 + position as i64 / 1000),
                ),
                ids,
            );
            assert_eq!(rep.now_playing, None);
            seen.extend(rep.counted);
        }
        assert!(seen.is_empty());
        for _ in 0..3 {
            position += 1_000;
            mono += 1_000;
            let rep = r.observe(
                true,
                Some((1, &t)),
                at(
                    true,
                    position,
                    mono,
                    Some(1_700_000_000 + position as i64 / 1000),
                ),
                ids,
            );
            seen.extend(rep.counted);
        }
        assert_eq!(
            seen,
            vec![Play {
                id: "s-1".into(),
                time_ms: 1_700_000_000_000
            }]
        );
    }

    #[test]
    fn a_long_song_counts_after_four_minutes() {
        use reborn_core::scrobble::threshold_ms;
        assert_eq!(threshold_ms(200_000), 100_000);
        assert_eq!(threshold_ms(3_600_000), 240_000);
    }

    #[test]
    fn a_play_before_the_clock_is_stamped_when_it_is_known() {
        let t = nd_track("s-2", 60);
        let mut r = Reporter::default();
        let mut mono = 0u64;
        let mut got = Vec::new();
        for position in (0..=31_000).step_by(1_000) {
            let rep = r.observe(true, Some((1, &t)), at(true, position, mono, None), ids);
            assert!(rep.counted.is_empty());
            mono += 1_000;
        }
        // The clock arrives 32 s after the start.
        let rep = r.observe(
            true,
            Some((1, &t)),
            at(true, 32_000, mono, Some(1_800_000_032)),
            ids,
        );
        got.extend(rep.counted);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].time_ms, 1_800_000_000_000);
    }

    #[test]
    fn the_setting_off_follows_and_sends_nothing() {
        let t = nd_track("s-3", 60);
        let mut r = Reporter::default();
        let mut sent = 0;
        for n in 0..60u64 {
            let rep = r.observe(
                false,
                Some((1, &t)),
                at(true, n * 1000, n * 1000, Some(1_700_000_000)),
                ids,
            );
            sent += usize::from(rep.now_playing.is_some()) + rep.counted.len();
        }
        assert_eq!(sent, 0);
    }

    #[test]
    fn songs_that_are_not_the_servers_are_never_reported() {
        let local = Track {
            path: PathBuf::from("/media/internal/Music/x.flac"),
            title: "T".into(),
            artist: "A".into(),
            duration_ms: 60_000,
            ..Default::default()
        };
        let mut r = Reporter::default();
        let mut sent = 0;
        for n in 0..60u64 {
            let rep = r.observe(
                true,
                Some((1, &local)),
                at(true, n * 1000, n * 1000, Some(1_700_000_000)),
                ids,
            );
            sent += usize::from(rep.now_playing.is_some()) + rep.counted.len();
        }
        assert_eq!(sent, 0);
    }

    #[test]
    fn a_synced_file_is_reported_by_its_id() {
        let local = Track {
            path: PathBuf::from("/media/internal/Navidrome/A/B/01 T.flac"),
            title: "T".into(),
            artist: "A".into(),
            duration_ms: 60_000,
            ..Default::default()
        };
        let lookup = |t: &Track| id_with(t, |p| p.ends_with("01 T.flac").then(|| "s-9".to_owned()));
        let mut r = Reporter::default();
        let first = r.observe(
            true,
            Some((1, &local)),
            at(true, 0, 0, Some(1_700_000_000)),
            lookup,
        );
        assert_eq!(first.now_playing.as_deref(), Some("s-9"));
    }
}
