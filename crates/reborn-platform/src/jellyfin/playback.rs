//! Jellyfin watch state for a cast video: the playback session reported as started, its
//! progress and its stop (`/Sessions/Playing`, `/Progress`, `/Stopped`) under one
//! `PlaySessionId`, so the server keeps the resume place and marks the video watched; marking
//! watched outright when the receiver reaches the end; and the Next Up episodes.

use super::{encode_component, Client, Error};
use reborn_core::video_cast::MediaItem;
use std::sync::atomic::{AtomicU64, Ordering};

/// Which playback report is sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaybackEvent {
    Started,
    Progress,
    Stopped,
}

impl PlaybackEvent {
    fn path(self) -> &'static str {
        match self {
            Self::Started => "/Sessions/Playing",
            Self::Progress => "/Sessions/Playing/Progress",
            Self::Stopped => "/Sessions/Playing/Stopped",
        }
    }
}

/// One playback report: the item, its play session and where it stands.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlaybackReport {
    pub item_id: String,
    pub media_source_id: String,
    pub play_session: String,
    pub position_ticks: u64,
    pub paused: bool,
}

/// A new play session id: one per stream loaded on a receiver.
pub fn new_play_session() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let mixed = nanos ^ n.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ u64::from(std::process::id());
    format!("{mixed:016x}")
}

/// The JSON body of a playback report.
fn report_body(event: PlaybackEvent, report: &PlaybackReport) -> String {
    let mut body = serde_json::json!({
        "ItemId": report.item_id,
        "MediaSourceId": report.media_source_id,
        "PositionTicks": report.position_ticks,
        "PlayMethod": "Transcode",
        "CanSeek": true,
    });
    if !report.play_session.is_empty() {
        body["PlaySessionId"] = report.play_session.clone().into();
    }
    if event != PlaybackEvent::Stopped {
        body["IsPaused"] = report.paused.into();
    }
    body.to_string()
}

impl Client {
    /// Report a cast video's playback: started, progress or stopped.
    pub fn report_playback(
        &self,
        event: PlaybackEvent,
        report: &PlaybackReport,
    ) -> Result<(), Error> {
        let body = report_body(event, report);
        self.send_raw("POST", event.path(), Some(&body))?;
        Ok(())
    }

    /// Mark an item watched (the receiver played it to the end).
    pub fn mark_played(&self, item_id: &str) -> Result<(), Error> {
        let path = format!(
            "/Users/{}/PlayedItems/{}",
            self.user_id,
            encode_component(item_id)
        );
        self.send_raw("POST", &path, None)?;
        Ok(())
    }

    /// The next episode to watch of each show in progress.
    pub fn next_up(&self) -> Result<Vec<MediaItem>, Error> {
        let path = format!(
            "/Shows/NextUp?UserId={}&Limit=24&Fields=PrimaryImageAspectRatio",
            self.user_id
        );
        self.fetch_items(&path)
    }
}

/// Continue Watching as Plex's hub has it: the videos in progress, then the next episode of
/// each show not already among them.
pub(crate) fn merge_next_up(mut resume: Vec<MediaItem>, next_up: Vec<MediaItem>) -> Vec<MediaItem> {
    for item in next_up {
        let same_item = resume.iter().any(|r| r.id == item.id);
        let same_show = item
            .series_id
            .as_ref()
            .is_some_and(|s| resume.iter().any(|r| r.series_id.as_ref() == Some(s)));
        if !same_item && !same_show {
            resume.push(item);
        }
    }
    resume
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::curl_exchange::test_support::{fake_curl, sandbox};
    use crate::endpoints::Net;

    fn report() -> PlaybackReport {
        PlaybackReport {
            item_id: "e1".into(),
            media_source_id: "version2".into(),
            play_session: "ps9".into(),
            position_ticks: 12_000_000_000,
            paused: true,
        }
    }

    #[test]
    fn reports_go_to_their_paths_under_one_play_session() {
        let dir = sandbox("jf-playback");
        let seen = dir.join("seen");
        let script = format!(
            "cfg=$(cat)\nprintf '%s\\n' \"$cfg\" >> '{}'\nprintf '\\n204'",
            seen.display()
        );
        let curl = fake_curl(&dir, &script);
        let client = Client {
            net: Net::fixed("http://jf:8096"),
            user_id: "u1".into(),
            token: "tok".into(),
            curl,
        };
        for event in [
            PlaybackEvent::Started,
            PlaybackEvent::Progress,
            PlaybackEvent::Stopped,
        ] {
            client.report_playback(event, &report()).expect("report");
        }
        client.mark_played("e1").expect("played");
        let seen = std::fs::read_to_string(&seen).expect("seen");
        for part in [
            "jf:8096/Sessions/Playing\"",
            "jf:8096/Sessions/Playing/Progress\"",
            "jf:8096/Sessions/Playing/Stopped\"",
            "jf:8096/Users/u1/PlayedItems/e1\"",
        ] {
            assert!(seen.contains(part), "{part} missing in {seen}");
        }
    }

    #[test]
    fn bodies_carry_the_session_and_place() {
        let progress = report_body(PlaybackEvent::Progress, &report());
        for part in [
            "\"PlaySessionId\":\"ps9\"",
            "\"MediaSourceId\":\"version2\"",
            "\"PositionTicks\":12000000000",
            "\"IsPaused\":true",
        ] {
            assert!(progress.contains(part), "{part} missing in {progress}");
        }
        let stopped = report_body(PlaybackEvent::Stopped, &report());
        assert!(!stopped.contains("IsPaused"), "{stopped}");
        assert!(stopped.contains("\"PlaySessionId\":\"ps9\""));
    }

    #[test]
    fn next_up_joins_continue_watching_once_per_show() {
        let item = |id: &str, series: Option<&str>| MediaItem {
            id: id.into(),
            series_id: series.map(str::to_owned),
            ..MediaItem::default()
        };
        let resume = vec![item("m1", None), item("e5", Some("s1"))];
        let next = vec![
            item("e6", Some("s1")),
            item("e9", Some("s2")),
            item("m1", None),
        ];
        let ids: Vec<String> = merge_next_up(resume, next)
            .into_iter()
            .map(|i| i.id)
            .collect();
        assert_eq!(ids, ["m1", "e5", "e9"]);
    }

    #[test]
    fn play_sessions_differ() {
        assert_ne!(new_play_session(), new_play_session());
    }
}
