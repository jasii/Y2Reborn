//! Ask Jellyfin for a receiver-compatible HLS stream before opening the receiver.
use super::{encode_component, CastOptions, Client, Error};
use serde::Deserialize;
use serde_json::{json, Value};

pub struct CastStream {
    pub url: String,
    pub thumb: String,
    pub media_source_id: String,
    pub play_session: String,
    pub duration_ms: u64,
}

fn request(options: &CastOptions, start_ms: u64) -> Value {
    let (width, height) = options.quality.max_size();
    let bitrate = options.quality.max_kbps().unwrap_or(20_000) * 1000;
    let limit = |property: &str, value: u32| {
        json!({
            "Condition": "LessThanEqual", "Property": property, "Value": value.to_string(),
            "IsRequired": false
        })
    };
    let mut body = json!({
        "MaxStreamingBitrate": bitrate, "MaxAudioChannels": 2,
        "StartTimeTicks": start_ms.saturating_mul(10_000),
        "EnableDirectPlay": false, "EnableDirectStream": false, "EnableTranscoding": true,
        "DeviceProfile": {
            "Name": "Y2Reborn HLS", "MaxStreamingBitrate": bitrate,
            "DirectPlayProfiles": [],
            "TranscodingProfiles": [{
                "Type": "Video", "Context": "Streaming", "Protocol": "hls",
                "Container": "ts", "VideoCodec": "h264", "AudioCodec": "aac",
                "MaxAudioChannels": "2", "MinSegments": 1, "BreakOnNonKeyFrames": false
            }],
            "CodecProfiles": [{
                "Type": "Video", "Codec": "h264",
                "Conditions": [limit("Width", width), limit("Height", height),
                               limit("VideoBitDepth", 8), limit("VideoLevel", 41)]
            }],
            "SubtitleProfiles": [{"Format": "", "Method": "Encode"}]
        }
    });
    if let Some(map) = body.as_object_mut() {
        let index = |id: &str| id.parse::<i32>().ok();
        if let Some(audio) = options.audio.as_deref().and_then(index) {
            map.insert("AudioStreamIndex".into(), json!(audio));
        }
        let subtitle = options.subtitle.as_deref().and_then(index).unwrap_or(-1);
        map.insert("SubtitleStreamIndex".into(), json!(subtitle));
    }
    body
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct PlaybackInfo {
    play_session_id: Option<String>,
    media_sources: Option<Vec<Source>>,
    error_code: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Source {
    id: Option<String>,
    transcoding_url: Option<String>,
    run_time_ticks: Option<u64>,
}

fn resolve(raw: &[u8], base: &str, item: &str, token: &str) -> Result<CastStream, Error> {
    let info: PlaybackInfo = serde_json::from_slice(raw)
        .map_err(|_| Error::BadResponse("invalid playback information".into()))?;
    let unavailable = || Error::BadResponse("no compatible HLS stream".into());
    if info.error_code.is_some() {
        return Err(unavailable());
    }
    let play_session = info
        .play_session_id
        .filter(|s| !s.is_empty())
        .ok_or_else(unavailable)?;
    for source in info.media_sources.unwrap_or_default() {
        let (Some(id), Some(path)) = (source.id, source.transcoding_url) else {
            continue;
        };
        // Only attach credentials to the configured Jellyfin server.
        let resource = path.split('?').next().unwrap_or_default();
        if id.is_empty()
            || !resource.starts_with('/')
            || resource.starts_with("//")
            || !resource.ends_with(".m3u8")
            || path.contains(['\\', '\r', '\n', '#'])
        {
            continue;
        }
        let base = base.trim_end_matches('/');
        let mut url = format!("{base}{path}");
        let query = path.split_once('?').map_or("", |(_, query)| query);
        if !query.split('&').any(|p| {
            p.split_once('=')
                .is_some_and(|(k, _)| k.eq_ignore_ascii_case("api_key"))
        }) {
            url.push(if path.contains('?') { '&' } else { '?' });
            url.push_str("api_key=");
            url.push_str(&encode_component(token));
        }
        return Ok(CastStream {
            url,
            thumb: format!("{base}/Items/{item}/Images/Primary?maxWidth=480&quality=80"),
            media_source_id: id,
            play_session,
            duration_ms: source.run_time_ticks.unwrap_or_default() / 10_000,
        });
    }
    Err(unavailable())
}

impl Client {
    pub fn prepare_cast(
        &self,
        item: &str,
        options: &CastOptions,
        start_ms: u64,
    ) -> Result<CastStream, Error> {
        let id = encode_component(item);
        let path = format!("/Items/{id}/PlaybackInfo");
        let mut body = request(options, start_ms);
        if let (Some(map), false) = (body.as_object_mut(), self.user_id.is_empty()) {
            map.insert("UserId".into(), json!(self.user_id));
        }
        let body = body.to_string();
        let raw = self.send_raw("POST", &path, Some(&body))?;
        let base = self.net.current().unwrap_or_else(|| self.net.first());
        resolve(&raw, &base, &id, &self.token)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reborn_core::video_player::Quality;

    #[test]
    fn asks_for_stereo_hls_with_selected_tracks_and_quality() {
        let options = CastOptions {
            quality: Quality::Mbps4,
            audio: Some("2".into()),
            subtitle: Some("5".into()),
        };
        let body = request(&options, 90_000);
        assert_eq!(body["StartTimeTicks"], 900_000_000);
        assert_eq!(body["AudioStreamIndex"], 2);
        assert_eq!(body["SubtitleStreamIndex"], 5);
        assert_eq!(body["MaxStreamingBitrate"], 4_000_000);
        let profile = &body["DeviceProfile"];
        assert_eq!(
            profile["CodecProfiles"][0]["Conditions"][0]["Value"],
            "1280"
        );
        assert_eq!(profile["TranscodingProfiles"][0]["Container"], "ts");
        assert_eq!(
            request(&CastOptions::default(), 0)["SubtitleStreamIndex"],
            -1
        );
    }

    #[test]
    fn uses_the_servers_source_session_and_signed_url_under_the_base_path() {
        let raw = br#"{"PlaySessionId":"session","MediaSources":[{"Id":"skip"},
            {"Id":"version","RunTimeTicks":900000000,
             "TranscodingUrl":"/videos/item/master.m3u8?MediaSourceId=version&api_key=existing"}
        ]}"#;
        let stream = resolve(raw, "https://host/jellyfin/", "item", "secret").expect("stream");
        assert_eq!(stream.media_source_id, "version");
        assert_eq!(stream.play_session, "session");
        assert_eq!(stream.duration_ms, 90_000);
        assert_eq!(
            stream.url,
            "https://host/jellyfin/videos/item/master.m3u8?MediaSourceId=version&api_key=existing"
        );
    }

    #[test]
    fn only_adds_a_missing_key_to_a_local_playlist() {
        let stream = |path: &str| {
            let raw =
                json!({"PlaySessionId":"s","MediaSources":[{"Id":"i","TranscodingUrl":path}]});
            resolve(raw.to_string().as_bytes(), "http://jf", "i", "a b")
        };
        assert_eq!(
            stream("/master.m3u8?x=1").expect("stream").url,
            "http://jf/master.m3u8?x=1&api_key=a%20b"
        );
        assert!(stream("//other/master.m3u8").is_err());
        assert!(stream("https://other/master.m3u8").is_err());
        assert!(resolve(
            br#"{"ErrorCode":"NoCompatibleStream"}"#,
            "http://jf",
            "i",
            "key"
        )
        .is_err());
    }
}
