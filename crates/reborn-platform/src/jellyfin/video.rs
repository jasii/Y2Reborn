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
        let base = &self.bases[0];
        let id = encode_component(item_id);
        let tok = encode_component(&self.token);
        let params = stream_params(options);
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

    /// The video's poster picture.
    pub fn fetch_poster(&self, item_id: &str) -> Result<Vec<u8>, Error> {
        self.fetch_thumbnail(item_id, 320)
    }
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
    use reborn_core::video_player::Quality;

    fn client() -> Client {
        Client {
            bases: vec!["http://jf:8096".into()],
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
}
