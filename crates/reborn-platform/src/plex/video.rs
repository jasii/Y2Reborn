//! Plex video casting: the stream address by quality and subtitle burn-in, a video's audio and
//! subtitle streams, chapters and neighbouring episodes, saving the stream choice, the poster.

use super::{encode_component, new_session_id, Client, Error, Reach, CLIENT_ID};
use reborn_core::video_player::{neighbours, CastOptions, Chapter, VideoDetails, VideoStream};
use serde::Deserialize;

/// The receiver URLs contain a temporary credential. Keep them out of logs.
pub struct CastStream {
    pub media: (String, String, String),
    pub session: String,
}

fn check_decision(raw: &[u8]) -> Result<(), Error> {
    let data: serde_json::Value = serde_json::from_slice(raw)
        .map_err(|_| Error::BadResponse("invalid transcode decision".into()))?;
    let container = data
        .get("MediaContainer")
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| Error::BadResponse("missing transcode decision".into()))?;
    for field in [
        "generalDecisionCode",
        "transcodeDecisionCode",
        "mdeDecisionCode",
    ] {
        let Some(value) = container.get(field) else {
            continue;
        };
        let code = value
            .as_u64()
            .or_else(|| value.as_str()?.parse().ok())
            .ok_or_else(|| Error::BadResponse("invalid decision code".into()))?;
        if code >= 2000 {
            return Err(Error::BadResponse(format!(
                "Plex declined the stream (code {code})"
            )));
        }
    }
    Ok(())
}

const STREAM_AUDIO: u32 = 2;
const STREAM_SUBTITLE: u32 = 3;

/// Cast profile extra (URL-encoded): H.264 + AAC in MPEG-TS no larger than `width`×`height`,
/// which the Default Media Receiver decodes; without it the server sends 4K H.264 the receiver
/// fails on.
fn profile_extra(width: u32, height: u32) -> String {
    format!(
        "add-transcode-target%28type%3DvideoProfile%26context%3Dstreaming\
%26protocol%3Dhls%26container%3Dmpegts%26videoCodec%3Dh264%26audioCodec%3Daac%29\
%2Badd-limitation%28scope%3DvideoCodec%26scopeName%3Dh264%26type%3DupperBound\
%26name%3Dvideo.height%26value%3D{height}%29\
%2Badd-limitation%28scope%3DvideoCodec%26scopeName%3Dh264%26type%3DupperBound\
%26name%3Dvideo.width%26value%3D{width}%29"
    )
}

/// The quality and burn-in parameters of a transcode address.
fn quality_params(options: &CastOptions) -> String {
    let mut out = String::new();
    if let Some(kbps) = options.quality.max_kbps() {
        let (w, h) = options.quality.max_size();
        out.push_str(&format!("&maxVideoBitrate={kbps}&videoResolution={w}x{h}"));
    }
    if let Some(id) = &options.audio {
        out.push_str(&format!("&audioStreamID={}", encode_component(id)));
    }
    if options.subtitle.is_some() {
        out.push_str("&subtitles=burn");
    } else {
        out.push_str("&subtitles=none");
    }
    out
}

impl Client {
    /// The HLS address (and poster address) of a video for a Chromecast or AirPlay receiver,
    /// at `options`' quality, burning in the subtitle saved on the part when one is chosen.
    #[cfg(test)]
    pub(super) fn cast_urls_with(
        &self,
        rating_key: &str,
        options: &CastOptions,
    ) -> (String, String, String) {
        self.receiver_stream(&self.bases[0], &self.token, rating_key, options)
            .media
    }

    /// Prepare exactly the session the receiver will open. A decision can fail inside HTTP 200.
    pub fn prepare_video(
        &self,
        rating_key: &str,
        options: &CastOptions,
        part_id: Option<&str>,
    ) -> Result<CastStream, Error> {
        if options.subtitle.is_some() || options.audio.is_some() {
            let part = part_id.filter(|p| !p.is_empty()).ok_or_else(|| {
                Error::BadResponse("missing media part for stream selection".into())
            })?;
            self.select_streams(part, options.audio.as_deref(), options.subtitle.as_deref())?;
        }
        let (base, token) = self.receiver_token()?;
        let stream = self.receiver_stream(base, &token, rating_key, options);
        let decision = stream.media.0.replacen("/start.m3u8?", "/decision?", 1);
        let raw = self.send_url("GET", &decision, None, &self.net.headers(), false)?;
        check_decision(&raw)?;
        Ok(stream)
    }

    fn receiver_stream(
        &self,
        base: &str,
        token: &str,
        rating_key: &str,
        options: &CastOptions,
    ) -> CastStream {
        // The receiver always opens HLS. Allow remuxing only when neither a cap nor
        // subtitle burn-in requires the server to encode the video.
        let copy = u8::from(options.quality.max_kbps().is_none() && options.subtitle.is_none());
        let key = encode_component(rating_key);
        let tok = encode_component(token);
        let id = encode_component(CLIENT_ID);
        let session = new_session_id();
        let (width, height) = options.quality.max_size();
        let extra = profile_extra(width, height);
        let quality = quality_params(options);
        // A receiver away from the server's LAN (a friend's TV) is told it streams over the
        // internet, so the server applies its remote quality rules.
        let location = match self.reach {
            Reach::Remote | Reach::Relay => "wan",
            Reach::Local | Reach::Unknown => "lan",
        };
        let stream = format!(
            "{base}/video/:/transcode/universal/start.m3u8?path=%2Flibrary%2Fmetadata%2F{key}\
&mediaIndex=0&partIndex=0&protocol=hls&hasMDE=1&fastSeek=1&directPlay=0\
&directStream={copy}&location={location}\
{quality}&session={session}&X-Plex-Session-Identifier={session}&X-Plex-Client-Identifier={id}\
&X-Plex-Platform=Chromecast&X-Plex-Device=Chromecast&X-Plex-Product=Plex%20Cast\
&X-Plex-Version={version}&X-Plex-Client-Profile-Extra={extra}&X-Plex-Token={tok}",
            version = env!("CARGO_PKG_VERSION"),
        );
        let thumb = format!(
            "{base}/photo/:/transcode?width=480&height=720\
&url=%2Flibrary%2Fmetadata%2F{key}%2Fthumb&X-Plex-Token={tok}"
        );
        CastStream {
            media: (stream, "application/x-mpegURL".to_owned(), thumb),
            session,
        }
    }

    /// A video's streams, chapters and neighbouring episodes.
    pub fn video_details(&self, rating_key: &str) -> Result<VideoDetails, Error> {
        let path = format!(
            "/library/metadata/{}?includeChapters=1",
            encode_component(rating_key)
        );
        let raw = self.send_server("GET", &path)?;
        let (mut details, show) = parse_details(&raw)?;
        if let Some(show) = show {
            let path = format!("/library/metadata/{}/allLeaves", encode_component(&show));
            if let Ok(raw) = self.send_server("GET", &path) {
                let ids = parse_keys(&raw)?;
                (details.previous, details.next) = neighbours(&ids, &details.item_id);
            }
        }
        Ok(details)
    }

    /// Save the audio and subtitle streams on the part (`subtitle` none: off), which the next
    /// transcode session uses.
    pub fn select_streams(
        &self,
        part_id: &str,
        audio: Option<&str>,
        subtitle: Option<&str>,
    ) -> Result<(), Error> {
        self.send_server("PUT", &select_path(part_id, audio, subtitle))
            .map(|_| ())
    }

    /// The video's poster picture; an episode's is its show's (an episode's own picture is
    /// a 16:9 still, not a poster).
    pub fn fetch_poster(&self, rating_key: &str) -> Result<Vec<u8>, Error> {
        let key = self
            .show_of_episode(rating_key)
            .unwrap_or_else(|| rating_key.to_owned());
        self.fetch_poster_sized(&key, 320, 480)
    }

    /// The show's rating key when `rating_key` is an episode.
    fn show_of_episode(&self, rating_key: &str) -> Option<String> {
        let path = format!("/library/metadata/{}", encode_component(rating_key));
        let raw = self.send_server("GET", &path).ok()?;
        show_key(&raw)
    }

    /// The item's poster scaled by the server to at most `width` x `height`.
    pub fn fetch_poster_sized(
        &self,
        rating_key: &str,
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>, Error> {
        let path = format!(
            "/photo/:/transcode?width={width}&height={height}&minSize=1\
&url=%2Flibrary%2Fmetadata%2F{}%2Fthumb",
            encode_component(rating_key)
        );
        self.send_server("GET", &path)
    }
}

/// An episode's `grandparentRatingKey` from a `/library/metadata/{id}` reply.
fn show_key(raw: &[u8]) -> Option<String> {
    let value: serde_json::Value = serde_json::from_slice(raw).ok()?;
    let item = value.get("MediaContainer")?.get("Metadata")?.get(0)?;
    if item.get("type")?.as_str()? != "episode" {
        return None;
    }
    item.get("grandparentRatingKey")?
        .as_str()
        .map(str::to_owned)
}

/// `PUT /library/parts/{id}`: the audio stream when chosen, the subtitle (0: none).
fn select_path(part_id: &str, audio: Option<&str>, subtitle: Option<&str>) -> String {
    let mut path = format!("/library/parts/{}?allParts=1", encode_component(part_id));
    if let Some(audio) = audio {
        path.push_str(&format!("&audioStreamID={}", encode_component(audio)));
    }
    let subtitle = subtitle.map_or_else(|| "0".to_owned(), encode_component);
    path.push_str(&format!("&subtitleStreamID={subtitle}"));
    path
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Wrap {
    media_container: Container,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Container {
    #[serde(default)]
    metadata: Vec<Record>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    rating_key: String,
    #[serde(default)]
    title: String,
    #[serde(default, rename = "type")]
    kind: String,
    #[serde(default)]
    grandparent_title: String,
    #[serde(default)]
    grandparent_rating_key: Option<String>,
    #[serde(default)]
    parent_index: Option<u32>,
    #[serde(default)]
    index: Option<u32>,
    #[serde(default)]
    year: Option<u32>,
    #[serde(default)]
    duration: Option<u64>,
    #[serde(default, rename = "Media")]
    media: Vec<MediaRecord>,
    #[serde(default, rename = "Chapter")]
    chapters: Vec<ChapterRecord>,
}

#[derive(Deserialize)]
struct MediaRecord {
    #[serde(default, rename = "Part")]
    parts: Vec<PartRecord>,
}

#[derive(Deserialize)]
struct PartRecord {
    id: u64,
    #[serde(default, rename = "Stream")]
    streams: Vec<StreamRecord>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StreamRecord {
    id: u64,
    #[serde(default)]
    stream_type: u32,
    #[serde(default)]
    display_title: String,
    #[serde(default)]
    extended_display_title: String,
    #[serde(default)]
    selected: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChapterRecord {
    #[serde(default)]
    tag: String,
    #[serde(default)]
    start_time_offset: u64,
}

impl StreamRecord {
    fn into_stream(self) -> VideoStream {
        let label = if self.extended_display_title.is_empty() {
            self.display_title
        } else {
            self.extended_display_title
        };
        VideoStream {
            id: self.id.to_string(),
            label,
            selected: self.selected,
        }
    }
}

/// A video's details and, for an episode, its show's key.
fn parse_details(raw: &[u8]) -> Result<(VideoDetails, Option<String>), Error> {
    let wrap: Wrap = serde_json::from_slice(raw).map_err(|e| Error::BadResponse(e.to_string()))?;
    let record = wrap
        .media_container
        .metadata
        .into_iter()
        .next()
        .ok_or_else(|| Error::BadResponse("no metadata".into()))?;
    let episode = record.kind == "episode";
    let subtitle = if episode {
        let s = record.parent_index.unwrap_or(0);
        let e = record.index.unwrap_or(0);
        format!("{} · S{s:02}E{e:02}", record.grandparent_title)
    } else {
        record.year.map(|y| y.to_string()).unwrap_or_default()
    };
    let part = record.media.into_iter().flat_map(|m| m.parts).next();
    let part_id = part.as_ref().map_or_else(String::new, |p| p.id.to_string());
    let (mut audio, mut subtitles) = (Vec::new(), Vec::new());
    for stream in part.into_iter().flat_map(|p| p.streams) {
        match stream.stream_type {
            STREAM_AUDIO => audio.push(stream.into_stream()),
            STREAM_SUBTITLE => subtitles.push(stream.into_stream()),
            _ => {}
        }
    }
    let chapters = record
        .chapters
        .into_iter()
        .enumerate()
        .map(|(i, c)| Chapter {
            title: if c.tag.is_empty() {
                format!("Chapter {}", i + 1)
            } else {
                c.tag
            },
            start_ms: c.start_time_offset,
        })
        .collect();
    let show = record.grandparent_rating_key.filter(|_| episode);
    let details = VideoDetails {
        item_id: record.rating_key,
        title: record.title,
        subtitle,
        duration_ms: record.duration.unwrap_or(0),
        part_id,
        audio,
        subtitles,
        chapters,
        previous: None,
        next: None,
    };
    Ok((details, show))
}

/// The rating keys of a list (`allLeaves`), in its order.
fn parse_keys(raw: &[u8]) -> Result<Vec<String>, Error> {
    let wrap: Wrap = serde_json::from_slice(raw).map_err(|e| Error::BadResponse(e.to_string()))?;
    Ok(wrap
        .media_container
        .metadata
        .into_iter()
        .map(|r| r.rating_key)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::endpoints::Net;
    use reborn_core::video_player::Quality;

    fn client() -> Client {
        Client {
            bases: vec!["http://pms:32400".into()],
            net: Net::fixed("http://pms:32400"),
            token: "tok".into(),
            machine_id: String::new(),
            curl: String::new(),
            reach: Reach::Unknown,
        }
    }

    #[test]
    fn original_quality_keeps_the_1080p_profile_and_no_cap() {
        let (url, _, _) = client().cast_urls_with("42", &CastOptions::default());
        assert!(url.contains("video.height%26value%3D1080%29"), "{url}");
        assert!(url.contains("video.width%26value%3D1920%29"), "{url}");
        assert!(url.contains("X-Plex-Platform=Chromecast"));
        assert!(!url.contains("maxVideoBitrate"));
        assert!(url.contains("&subtitles=none"));
        assert!(url.contains("&directPlay=0&directStream=1"));
    }

    #[test]
    fn quality_and_burn_in_shape_the_transcode() {
        let options = CastOptions {
            quality: Quality::Mbps4,
            audio: Some("7".into()),
            subtitle: Some("9".into()),
        };
        let (url, _, _) = client().cast_urls_with("42", &options);
        assert!(
            url.contains("&maxVideoBitrate=4000&videoResolution=1280x720"),
            "{url}"
        );
        assert!(url.contains("&audioStreamID=7&subtitles=burn"), "{url}");
        assert!(url.contains("&directPlay=0&directStream=0"));
        assert!(url.contains("video.height%26value%3D720%29"), "{url}");
        assert!(url.contains("video.width%26value%3D1280%29"), "{url}");
    }

    #[test]
    fn decisions_check_the_body_even_on_success() {
        assert!(check_decision(br#"{"MediaContainer":{"generalDecisionCode":1001}}"#).is_ok());
        for raw in [
            r#"{"MediaContainer":{"generalDecisionCode":2000}}"#,
            r#"{"MediaContainer":{"transcodeDecisionCode":"4005"}}"#,
            r#"{"MediaContainer":{"mdeDecisionCode":3000}}"#,
            "{}",
            "not json",
        ] {
            assert!(check_decision(raw.as_bytes()).is_err());
        }
    }

    #[test]
    fn receiver_urls_share_the_delegated_token_and_session() {
        let stream =
            client().receiver_stream("https://other", "short token", "8", &CastOptions::default());
        let (url, _, thumb) = stream.media;
        for address in [&url, &thumb] {
            assert!(address.starts_with("https://other/"));
            assert!(address.contains("X-Plex-Token=short%20token"));
        }
        assert!(url.contains(&format!(
            "&session={}&X-Plex-Session-Identifier={}",
            stream.session, stream.session
        )));
    }

    #[test]
    fn prepared_session_uses_the_same_decision_and_timeline_identity() {
        use crate::curl_exchange::test_support::{fake_curl, sandbox};
        use crate::plex::{PlaybackReport, PlaybackState};
        let dir = sandbox("plex-video-session");
        let script = format!(
            r#"cfg=$(cat)
while [ "$#" -gt 0 ] && [ "$1" != "-X" ]; do shift; done
printf '%s %s\n' "$2" "$cfg" >> '{d}/sent'
case "$cfg" in
  *security/token*) printf '%s' '{{"MediaContainer":{{"token":"temporary"}}}}' ;;
  */decision*) printf '%s' '{{"MediaContainer":{{"generalDecisionCode":1001}}}}' ;;
esac
printf '\n200'"#,
            d = dir.display()
        );
        let client = client().with_curl(&fake_curl(&dir, &script));
        let stream = client
            .prepare_video("42", &CastOptions::default(), None)
            .unwrap();
        let mut report = PlaybackReport {
            session: stream.session,
            time_ms: 880,
            duration_ms: 1000,
            state: PlaybackState::Paused,
        };
        client.report_playback("42", &report).unwrap();
        report.state = PlaybackState::Stopped;
        client.report_playback("42", &report).unwrap();
        let log = std::fs::read_to_string(dir.join("sent")).unwrap();
        assert!(log.contains(&stream.media.0.replace("/start.m3u8?", "/decision?")));
        assert!(stream.media.0.contains("X-Plex-Token=temporary"));
        assert!(log.contains(&format!("X-Plex-Session-Identifier: {}", report.session)));
        assert_eq!(
            log.matches("POST url = \"http://pms:32400/:/timeline")
                .count(),
            2
        );
        assert_eq!(log.matches("/ping?session=").count(), 1);
        assert!(log.contains("&state=stopped&time=880"));
    }

    #[test]
    fn stream_choice_is_saved_on_the_part() {
        assert_eq!(
            select_path("55", Some("2"), Some("3")),
            "/library/parts/55?allParts=1&audioStreamID=2&subtitleStreamID=3"
        );
        assert_eq!(
            select_path("55", None, None),
            "/library/parts/55?allParts=1&subtitleStreamID=0"
        );
    }

    #[test]
    fn parses_streams_chapters_and_the_show() {
        let json = br#"{"MediaContainer":{"Metadata":[{"ratingKey":"101","type":"episode",
            "title":"Pilot","grandparentTitle":"Show","grandparentRatingKey":"100",
            "parentIndex":1,"index":2,"duration":2700000,
            "Media":[{"Part":[{"id":55,"Stream":[
                {"id":1,"streamType":1,"displayTitle":"1080p"},
                {"id":2,"streamType":2,"displayTitle":"English","selected":true},
                {"id":3,"streamType":2,"displayTitle":"French",
                 "extendedDisplayTitle":"French (AC3 5.1)"},
                {"id":4,"streamType":3,"displayTitle":"English SRT"}]}]}],
            "Chapter":[{"tag":"Intro","startTimeOffset":0},
                {"tag":"","startTimeOffset":300000}]}]}}"#;
        let (d, show) = parse_details(json).unwrap();
        assert_eq!(show.as_deref(), Some("100"));
        assert_eq!(d.item_id, "101");
        assert_eq!(d.subtitle, "Show · S01E02");
        assert_eq!(d.duration_ms, 2_700_000);
        assert_eq!(d.part_id, "55");
        assert_eq!(d.audio.len(), 2);
        assert!(d.audio[0].selected);
        assert_eq!(d.audio[1].label, "French (AC3 5.1)");
        assert_eq!(d.subtitles[0].id, "4");
        assert_eq!(d.chapters[1].title, "Chapter 2");
        assert_eq!(d.chapters[1].start_ms, 300_000);
    }

    #[test]
    fn a_movie_has_no_show_and_the_list_keeps_its_order() {
        let json = br#"{"MediaContainer":{"Metadata":[{"ratingKey":"7","type":"movie",
            "title":"Film","year":1999}]}}"#;
        let (d, show) = parse_details(json).unwrap();
        assert!(show.is_none());
        assert_eq!(d.subtitle, "1999");
        let leaves = br#"{"MediaContainer":{"Metadata":[{"ratingKey":"1"},{"ratingKey":"2"},
            {"ratingKey":"3"}]}}"#;
        let ids = parse_keys(leaves).unwrap();
        assert_eq!(neighbours(&ids, "2"), (Some("1".into()), Some("3".into())));
    }
}

#[cfg(test)]
mod show_key_tests {
    use super::show_key;

    #[test]
    fn an_episode_names_its_show_and_a_movie_does_not() {
        let ep =
            br#"{"MediaContainer":{"Metadata":[{"type":"episode","grandparentRatingKey":"42"}]}}"#;
        assert_eq!(show_key(ep).as_deref(), Some("42"));
        let movie = br#"{"MediaContainer":{"Metadata":[{"type":"movie"}]}}"#;
        assert_eq!(show_key(movie), None);
    }
}
