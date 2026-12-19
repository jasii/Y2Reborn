//! Receiver tracks are separate from the Plex and Jellyfin server stream IDs.
use super::{msg, Event, Loss, MediaStatus, Session};
use reborn_core::video_player::ReceiverTrack;
use serde::Deserialize;

pub(super) const RATE: u64 = 8192;
const EDIT_TRACKS: u64 = 4096;

#[derive(serde::Deserialize)]
struct Track<'a> {
    #[serde(rename = "trackId")]
    id: i64,
    #[serde(rename = "type")]
    kind: &'a str,
    name: Option<&'a str>,
    language: Option<&'a str>,
}

#[derive(Default)]
pub(super) struct Controls {
    pub(super) rate_request: Option<(u64, f64)>,
    pub(super) rate_denied: bool,
    track_request: Option<u64>,
    mask: Option<u64>,
    tracks: Vec<ReceiverTrack>,
    active: Vec<i64>,
}

impl Controls {
    pub(super) fn reject(&mut self, id: u64, events: &mut Vec<Event>) -> bool {
        let message = if self.rate_request.is_some_and(|(request, _)| request == id) {
            self.rate_request = None;
            "TV rejected speed"
        } else if self.track_request == Some(id) {
            self.track_request = None;
            "TV rejected track"
        } else {
            return false;
        };
        events.push(Event::ControlRefused(message));
        true
    }
    pub(super) fn observe(&mut self, status: &MediaStatus, request: u64, events: &mut Vec<Event>) {
        if let Some((_, wanted)) = self.rate_request.filter(|(id, _)| *id == request) {
            if status
                .playback_rate
                .is_some_and(|rate| rate > 0.0 && (rate - wanted).abs() > 0.01)
            {
                events.push(Event::ControlRefused("TV kept previous speed"));
            }
            self.rate_request = None;
        }
        if self.track_request == Some(request) {
            self.track_request = None;
        }
        let previous = self.mask;
        self.mask = status.supported_media_commands.or(self.mask);
        if previous != self.mask {
            events.push(Event::SpeedSupported(
                self.mask.is_none_or(|m| m & RATE != 0),
            ));
        }
        let raw = status.media.as_ref().and_then(|m| m.tracks.as_ref());
        if raw.is_none() && status.active_track_ids.is_none() && previous == self.mask {
            return;
        }
        if let Some(ids) = &status.active_track_ids {
            self.active.clone_from(ids);
        }
        let mut tracks = if let Some(list) = raw {
            list.iter()
                .filter_map(|item| {
                    let Track {
                        id,
                        kind,
                        name,
                        language,
                    } = Track::deserialize(item).ok()?;
                    let audio = match kind {
                        "AUDIO" => true,
                        "TEXT" => false,
                        _ => return None,
                    };
                    let label = [name, language]
                        .into_iter()
                        .flatten()
                        .find(|s| !s.trim().is_empty())
                        .map_or_else(|| format!("Track {id}"), |s| s.chars().take(80).collect());
                    Some(ReceiverTrack {
                        id,
                        audio,
                        label,
                        selected: false,
                    })
                })
                .take(128)
                .collect()
        } else {
            self.tracks.clone()
        };
        if self.mask.is_some_and(|m| m & EDIT_TRACKS == 0) {
            tracks.clear();
        }
        for t in &mut tracks {
            t.selected = self.active.contains(&t.id);
        }
        if tracks != self.tracks {
            self.tracks = tracks;
            events.push(Event::Tracks(self.tracks.clone()));
        }
    }
    fn selection(&self, audio: bool, id: Option<i64>) -> Option<Vec<i64>> {
        if !self
            .tracks
            .iter()
            .any(|t| t.audio == audio && id.map_or(!audio, |i| i == t.id))
        {
            return None;
        }
        let mut active = self.active.clone();
        active.retain(|i| !self.tracks.iter().any(|t| t.id == *i && t.audio == audio));
        active.extend(id);
        Some(active)
    }
}

impl Session {
    pub(crate) fn select_track(&mut self, audio: bool, id: Option<i64>) -> Result<(), Loss> {
        let (Some(session), Some(ids)) = (self.media_session, self.controls.selection(audio, id))
        else {
            return Ok(());
        };
        let request = self.next_request();
        self.controls.track_request = Some(request);
        let body = serde_json::json!({"type":"EDIT_TRACKS_INFO","requestId":request,
            "mediaSessionId":session,"activeTrackIds":ids});
        self.send_app(msg::NS_MEDIA, body.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn speed_replies_belong_to_the_matching_request() {
        let mut controls = Controls {
            rate_request: Some((4, 1.5)),
            ..Default::default()
        };
        let status: MediaStatus =
            serde_json::from_str(r#"{"mediaSessionId":3,"playbackRate":1}"#).unwrap();
        let mut events = Vec::new();
        controls.observe(&status, 3, &mut events);
        assert!(events.is_empty());
        controls.observe(&status, 4, &mut events);
        assert!(matches!(events.as_slice(), [Event::ControlRefused(_)]));
        assert!(!controls.reject(4, &mut events));
    }

    #[test]
    fn selecting_receiver_tracks_preserves_other_types() {
        let mut controls = Controls::default();
        let status: MediaStatus = serde_json::from_value(serde_json::json!({"mediaSessionId":4,
        "activeTrackIds":[1,2,8],"media":{"tracks":[{"trackId":1,"type":"AUDIO"},
        {"trackId":2,"type":"TEXT"},{"trackId":3,"type":"AUDIO"}]}}))
        .unwrap();
        controls.observe(&status, 1, &mut Vec::new());
        assert_eq!(controls.selection(true, Some(3)), Some(vec![2, 8, 3]));
        assert_eq!(controls.selection(false, None), Some(vec![1, 8]));
        assert_eq!(controls.selection(true, Some(2)), None);
    }
}
