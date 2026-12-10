//! Jellyfin video casting: the stream address by quality, audio stream and burnt-in subtitle,
//! and a video's streams, chapters and neighbouring episodes.

use super::{encode_component, Client, Error};
use reborn_core::video_player::{neighbours, CastOptions, Chapter, VideoDetails, VideoStream};
use serde::Deserialize;

const TICKS_PER_MS: u64 = 10_000;
/// The bitrate cap of the original quality (as before quality could be chosen).
const ORIGINAL_BITRATE: u32 = 20_000_000;

/// The quality, audio and subtitle parameters of a `master.m3u8` address.
fn stream_params(options: &CastOptions) -> String {
    let mut out = match options.quality.max_kbps() {
        None => format!("&MaxStreamingBitrate={ORIGINAL_BITRATE}"),
        Some(kbps) => {
            let (w, h) = options.quality.max_size();
            format!(
                "&MaxStreamingBitrate={}&MaxWidth={w}&MaxHeight={h}",
                kbps * 1000
            )
        }
    };
    if let Some(audio) = &options.audio {
        out.push_str(&format!("&AudioStreamIndex={}", encode_component(audio)));
    }
    if let Some(subtitle) = &options.subtitle {
        out.push_str(&format!(
            "&SubtitleStreamIndex={}&SubtitleMethod=Encode",
            encode_component(subtitle)
        ));
    }
    out
}

impl Client {
    /// The HLS address (and poster address) of a video for a Chromecast or AirPlay receiver:
    /// H.264/AAC the Default Media Receiver plays, at `options`' quality and streams.
    pub fn cast_urls_with(&self, item_id: &str, options: &CastOptions) -> (String, String, String) {
        self.cast_stream(item_id, options, 0, "")
    }

    /// `cast_urls_with` starting the transcode at `start_ms` under `play_session` (the id the
    /// playback reports carry; none when empty).
    pub fn cast_stream(
        &self,
        item_id: &str,
        options: &CastOptions,
        start_ms: u64,
        play_session: &str,
    ) -> (String, String, String) {
        let base = self.net.current().unwrap_or_else(|| self.net.first());
        let id = encode_component(item_id);
        let tok = encode_component(&self.token);
        let mut params = stream_params(options);
        if start_ms > 0 {
            params.push_str(&format!("&StartTimeTicks={}", start_ms * TICKS_PER_MS));
        }
        if !play_session.is_empty() {
            params.push_str(&format!(
                "&PlaySessionId={}",
                encode_component(play_session)
            ));
        }
        // HLS that the server remuxes or transcodes to H.264/AAC: the Default Media Receiver
        // cannot play the original file when it is MKV, HEVC or carries DTS/AC3 audio.
        let stream = format!(
            "{base}/Videos/{id}/master.m3u8?MediaSourceId={id}&DeviceId=y2-cast\
&VideoCodec=h264&AudioCodec=aac,mp3&TranscodingMaxAudioChannels=2&SegmentContainer=ts\
{params}&api_key={tok}"
        );
        let thumb = format!("{base}/Items/{id}/Images/Primary?maxWidth=480&quality=80");
        (stream, "application/x-mpegURL".to_owned(), thumb)
    }

    /// A video's streams, chapters and neighbouring episodes.
    pub fn video_details(&self, item_id: &str) -> Result<VideoDetails, Error> {
        let path = format!(
            "/Users/{}/Items/{}?Fields=MediaStreams,Chapters",
            self.user_id,
            encode_component(item_id)
        );
        let raw = self.send_raw("GET", &path, None)?;
        let (mut details, series) = parse_details(&raw)?;
        if let Some(series) = series {
            let path = format!(
                "/Shows/{}/Episodes?userId={}&Fields=Id",
                encode_component(&series),
                self.user_id
            );
            if let Ok(raw) = self.send_raw("GET", &path, None) {
                let ids = parse_ids(&raw)?;
                (details.previous, details.next) = neighbours(&ids, &details.item_id);
            }
        }
        Ok(details)
    }

    /// The video's poster picture: an episode's is its series' poster, not its 16:9 still.
    pub fn fetch_poster(&self, item_id: &str) -> Result<Vec<u8>, Error> {
        let series = self.item(item_id).ok().and_then(|item| {
            let episode = item.kind == Some(reborn_core::video_cast::MediaKind::Episode);
            item.series_id.filter(|_| episode)
        });
        self.fetch_thumbnail(series.as_deref().unwrap_or(item_id), 320)
    }

    /// The item's own picture scaled by the server to fill `width` x `height` (Cover View).
    pub fn fetch_poster_sized(
        &self,
        item_id: &str,
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>, Error> {
        self.send_raw("GET", &poster_sized_path(item_id, width, height), None)
    }
}

fn poster_sized_path(item_id: &str, width: u32, height: u32) -> String {
    format!(
        "/Items/{}/Images/Primary?fillWidth={width}&fillHeight={height}&quality=80",
        encode_component(item_id)
    )
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Record {
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default, rename = "Type")]
    kind: String,
    #[serde(default)]
    series_name: String,
    #[serde(default)]
    series_id: Option<String>,
    #[serde(default)]
    production_year: Option<u32>,
    #[serde(default)]
    index_number: Option<u32>,
    #[serde(default)]
    parent_index_number: Option<u32>,
    #[serde(default)]
    run_time_ticks: Option<u64>,
    #[serde(default)]
    media_streams: Vec<StreamRecord>,
    #[serde(default)]
    chapters: Vec<ChapterRecord>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct StreamRecord {
    index: u32,
    #[serde(default, rename = "Type")]
    kind: String,
    #[serde(default)]
    display_title: String,
    #[serde(default)]
    language: String,
    #[serde(default)]
    is_default: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ChapterRecord {
    #[serde(default)]
    name: String,
    #[serde(default)]
    start_position_ticks: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct IdsPage {
    #[serde(default)]
    items: Vec<IdRecord>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct IdRecord {
    id: String,
}

impl StreamRecord {
    fn into_stream(self) -> VideoStream {
        let label = if self.display_title.is_empty() {
            self.language
        } else {
            self.display_title
        };
        VideoStream {
            id: self.index.to_string(),
            label,
            selected: self.is_default,
        }
    }
}

/// A video's details and, for an episode, its series id.
fn parse_details(raw: &[u8]) -> Result<(VideoDetails, Option<String>), Error> {
    let record: Record =
        serde_json::from_slice(raw).map_err(|e| Error::BadResponse(e.to_string()))?;
    let episode = record.kind == "Episode";
    let subtitle = if episode {
        let s = record.parent_index_number.unwrap_or(0);
        let e = record.index_number.unwrap_or(0);
        format!("{} · S{s:02}E{e:02}", record.series_name)
    } else {
        record
            .production_year
            .map(|y| y.to_string())
            .unwrap_or_default()
    };
    let (mut audio, mut subtitles) = (Vec::new(), Vec::new());
    for stream in record.media_streams {
        match stream.kind.as_str() {
            "Audio" => audio.push(stream.into_stream()),
            "Subtitle" => subtitles.push(stream.into_stream()),
            _ => {}
        }
    }
    // A subtitle marked default is not shown unless asked for: none starts selected.
    for s in &mut subtitles {
        s.selected = false;
    }
    let chapters = record
        .chapters
        .into_iter()
        .enumerate()
        .map(|(i, c)| Chapter {
            title: if c.name.is_empty() {
                format!("Chapter {}", i + 1)
            } else {
                c.name
            },
            start_ms: c.start_position_ticks / TICKS_PER_MS,
        })
        .collect();
    let series = record.series_id.filter(|_| episode);
    let details = VideoDetails {
        item_id: record.id,
        title: record.name,
        subtitle,
        duration_ms: record.run_time_ticks.unwrap_or(0) / TICKS_PER_MS,
        part_id: String::new(),
        audio,
        subtitles,
        chapters,
        previous: None,
        next: None,
    };
    Ok((details, series))
}

/// The ids of an items page, in its order.
fn parse_ids(raw: &[u8]) -> Result<Vec<String>, Error> {
    let page: IdsPage =
        serde_json::from_slice(raw).map_err(|e| Error::BadResponse(e.to_string()))?;
    Ok(page.items.into_iter().map(|i| i.id).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::endpoints::Net;
    use reborn_core::video_player::Quality;

    fn client() -> Client {
        Client {
            net: Net::fixed("http://jf:8096"),
            user_id: String::new(),
            token: "tok".into(),
            curl: String::new(),
        }
    }

    #[test]
    fn original_quality_is_the_stream_as_before() {
        let (url, _, _) = client().cast_urls_with("abc", &CastOptions::default());
        assert!(
            url.contains("&MaxStreamingBitrate=20000000&api_key=tok"),
            "{url}"
        );
        assert!(!url.contains("MaxHeight"));
        assert!(!url.contains("SubtitleMethod"));
    }

    #[test]
    fn quality_audio_and_burn_in_shape_the_stream() {
        let options = CastOptions {
            quality: Quality::Mbps2,
            audio: Some("2".into()),
            subtitle: Some("4".into()),
        };
        let (url, _, _) = client().cast_urls_with("abc", &options);
        for part in [
            "&MaxStreamingBitrate=2000000&MaxWidth=854&MaxHeight=480",
            "&AudioStreamIndex=2",
            "&SubtitleStreamIndex=4&SubtitleMethod=Encode",
        ] {
            assert!(url.contains(part), "{part} missing in {url}");
        }
        assert!(url.ends_with("&api_key=tok"));
    }

    #[test]
    fn a_resumed_stream_starts_at_its_place_in_its_play_session() {
        let options = CastOptions {
            quality: Quality::Mbps8,
            audio: Some("1".into()),
            subtitle: Some("3".into()),
        };
        let (url, kind, _) = client().cast_stream("abc", &options, 90_000, "ps 1");
        assert_eq!(kind, "application/x-mpegURL");
        for part in [
            "/Videos/abc/master.m3u8?MediaSourceId=abc&",
            "&MaxStreamingBitrate=8000000&MaxWidth=1920&MaxHeight=1080",
            "&AudioStreamIndex=1",
            "&SubtitleStreamIndex=3&SubtitleMethod=Encode",
            "&StartTimeTicks=900000000",
            "&PlaySessionId=ps%201",
        ] {
            assert!(url.contains(part), "{part} missing in {url}");
        }
        let (plain, _, _) = client().cast_stream("abc", &CastOptions::default(), 0, "");
        assert!(!plain.contains("StartTimeTicks") && !plain.contains("PlaySessionId"));
    }

    #[test]
    fn parses_streams_chapters_and_the_series() {
        let json = br#"{"Id":"e2","Name":"Pilot","Type":"Episode","SeriesName":"Show",
            "SeriesId":"s1","IndexNumber":2,"ParentIndexNumber":1,"RunTimeTicks":27000000000,
            "MediaStreams":[{"Index":0,"Type":"Video","DisplayTitle":"1080p"},
                {"Index":1,"Type":"Audio","DisplayTitle":"English - AAC","IsDefault":true},
                {"Index":2,"Type":"Audio","Language":"fre"},
                {"Index":3,"Type":"Subtitle","DisplayTitle":"English","IsDefault":true}],
            "Chapters":[{"Name":"Intro","StartPositionTicks":0},
                {"StartPositionTicks":3000000000}]}"#;
        let (d, series) = parse_details(json).unwrap();
        assert_eq!(series.as_deref(), Some("s1"));
        assert_eq!(d.subtitle, "Show · S01E02");
        assert_eq!(d.duration_ms, 2_700_000);
        assert_eq!(d.audio.len(), 2);
        assert!(d.audio[0].selected);
        assert_eq!(d.audio[1].label, "fre");
        assert_eq!(d.subtitles[0].id, "3");
        assert!(!d.subtitles[0].selected);
        assert_eq!(d.chapters[1].title, "Chapter 2");
        assert_eq!(d.chapters[1].start_ms, 300_000);
    }

    #[test]
    fn episodes_list_gives_the_neighbours() {
        let json = br#"{"Items":[{"Id":"e1"},{"Id":"e2"},{"Id":"e3"}],"TotalRecordCount":3}"#;
        let ids = parse_ids(json).unwrap();
        assert_eq!(neighbours(&ids, "e3"), (Some("e2".into()), None));
    }

    #[test]
    fn small_posters_fill_the_cover_box() {
        assert_eq!(
            poster_sized_path("e 1", 128, 72),
            "/Items/e%201/Images/Primary?fillWidth=128&fillHeight=72&quality=80"
        );
    }

    #[test]
    fn an_episode_poster_is_its_series_poster() {
        use crate::curl_exchange::test_support::{fake_curl, sandbox};
        let dir = sandbox("jf-poster");
        let seen = dir.join("seen");
        let script = format!(
            r#"cfg=$(cat)
case "$cfg" in
  *Images/Primary*) printf '%s\n' "$cfg" | grep -o 'Items/[a-z0-9]*/Images' >> '{seen}'
    printf 'jpg' ;;
  *Items/e1*) printf '%s' '{{"Id":"e1","Type":"Episode","SeriesId":"s1"}}' ;;
  *Items/m1*) printf '%s' '{{"Id":"m1","Type":"Movie"}}' ;;
esac
printf '\n200'"#,
            seen = seen.display()
        );
        let curl = fake_curl(&dir, &script);
        let client = Client {
            curl,
            user_id: "u1".into(),
            ..client()
        };
        assert_eq!(client.fetch_poster("e1").expect("poster"), b"jpg");
        client.fetch_poster("m1").expect("poster");
        let seen = std::fs::read_to_string(&seen).expect("seen");
        assert_eq!(seen, "Items/s1/Images\nItems/m1/Images\n");
    }
}
