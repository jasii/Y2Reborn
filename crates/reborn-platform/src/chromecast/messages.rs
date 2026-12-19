//! The JSON of the Cast namespaces: what is sent, and what is read from the receiver.
//!
//! Built messages are `serde_json::json!` values. Received ones are read through typed
//! records in which every field is optional and unknown fields are ignored, so a receiver
//! that adds or omits something does not break the player.
use serde::Deserialize;
use serde_json::{json, Value};

pub const NS_CONNECTION: &str = "urn:x-cast:com.google.cast.tp.connection";
pub const NS_HEARTBEAT: &str = "urn:x-cast:com.google.cast.tp.heartbeat";
pub const NS_RECEIVER: &str = "urn:x-cast:com.google.cast.receiver";
pub const NS_MEDIA: &str = "urn:x-cast:com.google.cast.media";

/// The Default Media Receiver: plays a URL, nothing else on screen.
pub const DEFAULT_MEDIA_RECEIVER: &str = "CC1AD845";
pub const SENDER: &str = "sender-0";
pub const RECEIVER: &str = "receiver-0";

/// How a song is described to the receiver.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Media {
    pub url: String,
    pub content_type: String,
    /// A station: a stream with no end.
    pub live: bool,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_artist: String,
    pub track_number: u32,
    pub disc_number: u32,
    pub duration_ms: u64,
    pub images: Vec<String>,
}

impl Media {
    pub(super) fn is_video(&self) -> bool {
        self.content_type.starts_with("video/")
            || self
                .content_type
                .eq_ignore_ascii_case("application/x-mpegurl")
            || self
                .content_type
                .eq_ignore_ascii_case("application/vnd.apple.mpegurl")
    }

    /// The `media` object of LOAD and of a queue item: `GenericMediaMetadata` (type 0) for video,
    /// `MusicTrackMediaMetadata` (type 3) for audio, `PhotoMediaMetadata` (type 4) for a picture.
    pub fn json(&self) -> Value {
        if self.content_type.starts_with("image/") {
            // A picture: shown, not played (no stream, no length, no progress bar).
            return json!({
                "contentId": self.url,
                "contentType": self.content_type,
                "streamType": "NONE",
                "metadata": {
                    "metadataType": 4,
                    "title": self.title,
                    "images": [{"url": self.url}],
                },
            });
        }
        let mut metadata = if !self.live && self.is_video() {
            json!({
                "metadataType": 0,
                "title": self.title,
                "subtitle": self.artist,
            })
        } else {
            json!({
                "metadataType": 3,
                "title": self.title,
                "artist": self.artist,
                "albumName": self.album,
                "albumArtist": self.album_artist,
            })
        };
        if let Some(map) = metadata.as_object_mut() {
            if self.track_number > 0 {
                map.insert("trackNumber".into(), json!(self.track_number));
            }
            if self.disc_number > 0 {
                map.insert("discNumber".into(), json!(self.disc_number));
            }
            if !self.images.is_empty() {
                let images: Vec<Value> = self.images.iter().map(|u| json!({"url": u})).collect();
                map.insert("images".into(), Value::Array(images));
            }
        }
        let mut media = json!({
            "contentId": self.url,
            "contentType": self.content_type,
            "streamType": if self.live { "LIVE" } else { "BUFFERED" },
            "metadata": metadata,
        });
        // A playlist alone doesn't tell Cast whether AAC is packed in MPEG-TS.
        if (self
            .content_type
            .eq_ignore_ascii_case("application/x-mpegurl")
            || self
                .content_type
                .eq_ignore_ascii_case("application/vnd.apple.mpegurl"))
            && self.url.split_once('?').is_some_and(|(_, query)| {
                query
                    .split('&')
                    .any(|p| p.eq_ignore_ascii_case("SegmentContainer=ts"))
            })
        {
            if let Some(map) = media.as_object_mut() {
                map.insert("hlsSegmentFormat".into(), json!("ts"));
                map.insert("hlsVideoSegmentFormat".into(), json!("mpeg2_ts"));
            }
        }
        if let (Some(map), false) = (media.as_object_mut(), self.live || self.duration_ms == 0) {
            map.insert("duration".into(), json!(self.duration_ms as f64 / 1000.0));
        }
        media
    }
}

pub fn seconds(ms: u64) -> f64 {
    ms as f64 / 1000.0
}

pub fn connect() -> String {
    json!({"type": "CONNECT", "origin": {}}).to_string()
}

pub fn close() -> String {
    json!({"type": "CLOSE"}).to_string()
}

pub fn ping() -> String {
    json!({"type": "PING"}).to_string()
}

pub fn pong() -> String {
    json!({"type": "PONG"}).to_string()
}

pub fn get_status(request: u64) -> String {
    json!({"type": "GET_STATUS", "requestId": request}).to_string()
}

pub fn launch(request: u64, app: &str) -> String {
    json!({"type": "LAUNCH", "appId": app, "requestId": request}).to_string()
}

pub fn stop_app(request: u64, session: &str) -> String {
    json!({"type": "STOP", "sessionId": session, "requestId": request}).to_string()
}

pub fn set_volume(request: u64, level: f64) -> String {
    json!({
        "type": "SET_VOLUME",
        "volume": {"level": level.clamp(0.0, 1.0)},
        "requestId": request,
    })
    .to_string()
}

/// One item of a queue.
pub fn queue_item(media: &Media, start_ms: u64, autoplay: bool) -> Value {
    json!({
        "autoplay": autoplay,
        "preloadTime": 20,
        "startTime": seconds(start_ms),
        "media": media.json(),
    })
}

/// A single stream, or a song when no queue is wanted.
pub fn load(request: u64, session: &str, media: &Media, start_ms: u64, autoplay: bool) -> String {
    let mut message = json!({
        "type": "LOAD",
        "requestId": request,
        "sessionId": session,
        "media": media.json(),
        "autoplay": autoplay,
    });
    if !media.content_type.starts_with("image/") {
        if let Some(fields) = message.as_object_mut() {
            fields.insert("currentTime".into(), json!(seconds(start_ms)));
        }
    }
    message.to_string()
}

pub fn queue_load(request: u64, session: &str, items: Vec<Value>, start_ms: u64) -> String {
    json!({
        "type": "QUEUE_LOAD",
        "requestId": request,
        "sessionId": session,
        "items": items,
        "startIndex": 0,
        "currentTime":seconds(start_ms),
        "repeatMode": "REPEAT_OFF",
    })
    .to_string()
}

pub fn queue_insert(request: u64, media_session: i64, items: Vec<Value>) -> String {
    json!({
        "type": "QUEUE_INSERT",
        "requestId": request,
        "mediaSessionId": media_session,
        "items": items,
    })
    .to_string()
}

/// Drop these queue items (receiver item ids) from the media session's queue.
pub fn queue_remove(request: u64, media_session: i64, item_ids: &[i64]) -> String {
    json!({
        "type": "QUEUE_REMOVE",
        "requestId": request,
        "mediaSessionId": media_session,
        "itemIds": item_ids,
    })
    .to_string()
}

/// Ask for the receiver's queue item ids, in queue order (answered by `ITEM_IDS`).
pub fn queue_get_item_ids(request: u64, media_session: i64) -> String {
    json!({
        "type": "QUEUE_GET_ITEM_IDS",
        "requestId": request,
        "mediaSessionId": media_session,
    })
    .to_string()
}

/// The address of a song asking the player's own server to start `seconds` in (see
/// [`crate::cast_http::OFFSET_PARAM`]).
pub fn offset_url(url: &str, seconds: u64) -> String {
    format!("{url}?{}={seconds}", crate::cast_http::OFFSET_PARAM)
}

/// An address without the offset [`offset_url`] adds: the song it names.
pub fn base_url(url: &str) -> &str {
    let marker = format!("?{}=", crate::cast_http::OFFSET_PARAM);
    url.rsplit_once(marker.as_str())
        .map_or(url, |(base, _)| base)
}

/// PLAY, PAUSE or STOP of the media session.
pub fn transport(kind: &str, request: u64, media_session: i64) -> String {
    json!({"type": kind, "requestId": request, "mediaSessionId": media_session}).to_string()
}

/// The media session's playback speed (1.0 normal).
pub fn set_playback_rate(request: u64, media_session: i64, rate: f64) -> String {
    json!({
        "type": "SET_PLAYBACK_RATE",
        "requestId": request,
        "mediaSessionId": media_session,
        "playbackRate": rate,
    })
    .to_string()
}

pub fn seek(request: u64, media_session: i64, to_ms: u64) -> String {
    json!({
        "type": "SEEK",
        "requestId": request,
        "mediaSessionId": media_session,
        "currentTime": seconds(to_ms),
    })
    .to_string()
}

// ----------------------------------------------------------------- received

/// The type and request of any message.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Header {
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(default)]
    pub request_id: u64,
    #[serde(default)]
    pub reason: Option<String>,
    /// The receiver's detailed error code on a failed load (e.g. 311 for a network error).
    #[serde(default)]
    pub detailed_error_code: Option<i64>,
}

pub fn header(payload: &str) -> Header {
    serde_json::from_str(payload).unwrap_or_default()
}

#[derive(Debug, Default, Deserialize)]
pub struct ReceiverStatusBody {
    #[serde(default)]
    pub status: ReceiverStatus,
}

#[derive(Debug, Default, Deserialize)]
pub struct ReceiverStatus {
    #[serde(default)]
    pub applications: Vec<Application>,
    #[serde(default)]
    pub volume: Option<VolumeStatus>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Application {
    #[serde(default)]
    pub app_id: String,
    #[serde(default)]
    pub transport_id: String,
    #[serde(default)]
    pub session_id: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeStatus {
    #[serde(default)]
    pub level: Option<f64>,
    /// `master`, `attenuation` or `fixed` (a TV that keeps its own volume).
    #[serde(default)]
    pub control_type: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct MediaStatusBody {
    #[serde(default)]
    pub status: Vec<MediaStatus>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaStatus {
    #[serde(default)]
    pub media_session_id: i64,
    #[serde(default)]
    pub player_state: String,
    pub extended_status: Option<ExtendedStatus>,
    pub playback_rate: Option<f64>,
    pub active_track_ids: Option<Vec<i64>>,
    pub supported_media_commands: Option<u64>,
    #[serde(default)]
    pub idle_reason: Option<String>,
    #[serde(default)]
    pub current_time: Option<f64>,
    #[serde(default)]
    pub current_item_id: Option<i64>,
    #[serde(default)]
    pub media: Option<MediaInfo>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtendedStatus {
    #[serde(default)]
    pub player_state: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaInfo {
    #[serde(default)]
    pub content_id: String,
    pub tracks: Option<Vec<serde_json::Value>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ItemIdsBody {
    #[serde(default)]
    item_ids: Vec<i64>,
}

/// The ids of an `ITEM_IDS` reply, in queue order.
pub fn item_ids(payload: &str) -> Vec<i64> {
    serde_json::from_str::<ItemIdsBody>(payload)
        .map(|body| body.item_ids)
        .unwrap_or_default()
}

pub fn receiver_status(payload: &str) -> ReceiverStatus {
    serde_json::from_str::<ReceiverStatusBody>(payload)
        .map(|body| body.status)
        .unwrap_or_default()
}

pub fn media_statuses(payload: &str) -> Vec<MediaStatus> {
    serde_json::from_str::<MediaStatusBody>(payload)
        .map(|body| body.status)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_hls_uses_audio_metadata() {
        let radio = Media {
            live: true,
            content_type: "application/vnd.apple.mpegurl".into(),
            artist: "Station".into(),
            ..Default::default()
        };
        assert_eq!(radio.json()["metadata"]["metadataType"], 3);
        assert_eq!(radio.json()["metadata"]["artist"], "Station");
    }

    #[test]
    fn hls_load_identifies_transport_streams_and_seeks_in_seconds() {
        let mut media = Media {
            url: "http://jf/videos/1/master.m3u8?SegmentContainer=ts&VideoCodec=h264".into(),
            content_type: "application/x-mpegURL".into(),
            ..Media::default()
        };
        let payload = queue_load(1, "s", vec![queue_item(&media, 0, true)], 90_000);
        let message: Value = serde_json::from_str(&payload).expect("queue load");
        let item = &message["items"][0];
        assert_eq!(item["startTime"], 0.0);
        assert_eq!(message["currentTime"], 90.0);
        assert_eq!(item["media"]["hlsSegmentFormat"], "ts");
        assert_eq!(item["media"]["hlsVideoSegmentFormat"], "mpeg2_ts");
        media.url = "http://jf/master.m3u8?SegmentContainer=mp4".into();
        assert!(media.json().get("hlsSegmentFormat").is_none());
    }
}
