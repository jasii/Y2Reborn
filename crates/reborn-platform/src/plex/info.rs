//! Plex item details for the Info screen: `/library/metadata/{id}` with its genres, cast,
//! directors, media (resolution and HDR) and the critic and audience ratings.

use super::{encode_component, Client, Error};
use reborn_core::media_info::{tenths, MediaDetails, MAX_CAST};
use reborn_core::video_cast::MediaKind;
use serde::Deserialize;

/// Plex's video stream type.
const STREAM_VIDEO: u32 = 1;

impl Client {
    /// The details of a movie, show or episode.
    pub fn media_details(&self, rating_key: &str) -> Result<MediaDetails, Error> {
        let path = format!("/library/metadata/{}", encode_component(rating_key));
        parse_info(&self.send_server("GET", &path)?)
    }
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

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Record {
    rating_key: String,
    title: String,
    #[serde(rename = "type")]
    kind: String,
    year: Option<u32>,
    content_rating: String,
    duration: Option<u64>,
    rating: Option<f64>,
    rating_image: String,
    audience_rating: Option<f64>,
    audience_rating_image: String,
    summary: String,
    studio: String,
    child_count: Option<u32>,
    leaf_count: Option<u32>,
    grandparent_title: String,
    parent_index: Option<u32>,
    index: Option<u32>,
    originally_available_at: String,
    #[serde(rename = "Genre")]
    genre: Vec<Tag>,
    #[serde(rename = "Role")]
    role: Vec<Tag>,
    #[serde(rename = "Director")]
    director: Vec<Tag>,
    #[serde(rename = "Media")]
    media: Vec<Media>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Tag {
    tag: String,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Media {
    video_resolution: String,
    #[serde(rename = "Part")]
    part: Vec<Part>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Part {
    #[serde(rename = "Stream")]
    stream: Vec<Stream>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Stream {
    stream_type: u32,
    #[serde(rename = "DOVIPresent")]
    dovi_present: bool,
    color_trc: String,
    display_title: String,
}

/// "4K", "1080p", "720p", "SD" from Plex's `videoResolution`.
fn resolution(value: &str) -> Option<String> {
    let label = match value.to_ascii_lowercase().as_str() {
        "" => return None,
        "4k" => "4K",
        "1080" => "1080p",
        "720" => "720p",
        "480" | "576" | "sd" => "SD",
        other => return Some(format!("{other}p")),
    };
    Some(label.to_owned())
}

/// "DV" and "HDR10" / "HLG" from the video stream.
fn range_badges(stream: &Stream) -> Vec<String> {
    let title = stream.display_title.to_ascii_uppercase();
    let mut out = Vec::new();
    if stream.dovi_present || title.contains("DOVI") || title.contains("DOLBY VISION") {
        out.push("DV".to_owned());
    }
    if title.contains("HDR10+") {
        out.push("HDR10+".to_owned());
    } else if stream.color_trc == "smpte2084" || title.contains("HDR10") {
        out.push("HDR10".to_owned());
    } else if stream.color_trc == "arib-std-b67" || title.contains("HLG") {
        out.push("HLG".to_owned());
    }
    out
}

/// A rating with the source its image names: `imdb://image.rating` gives "IMDb 7.8",
/// `rottentomatoes://image.rating.ripe` "RT 93%" (audience: "Audience 85%"),
/// `themoviedb://image.rating` "TMDB 7.8"; without one, "★ 7.8".
fn rating_label(value: f64, image: &str, audience: bool) -> String {
    let source = image.split("://").next().unwrap_or("");
    match source {
        "imdb" => format!("IMDb {}", tenths(value)),
        "rottentomatoes" if audience => format!("Audience {}%", (value * 10.).round() as u32),
        "rottentomatoes" => format!("RT {}%", (value * 10.).round() as u32),
        "themoviedb" => format!("TMDB {}", tenths(value)),
        _ => format!("★ {}", tenths(value)),
    }
}

fn kind_of(kind: &str) -> Option<MediaKind> {
    Some(match kind {
        "movie" => MediaKind::Movie,
        "show" => MediaKind::Series,
        "season" => MediaKind::Season,
        "episode" => MediaKind::Episode,
        _ => MediaKind::Other,
    })
}

fn tags(list: Vec<Tag>) -> Vec<String> {
    list.into_iter()
        .map(|t| t.tag)
        .filter(|t| !t.is_empty())
        .collect()
}

fn parse_info(raw: &[u8]) -> Result<MediaDetails, Error> {
    let wrap: Wrap = serde_json::from_slice(raw).map_err(|e| Error::BadResponse(e.to_string()))?;
    let r = wrap
        .media_container
        .metadata
        .into_iter()
        .next()
        .ok_or_else(|| Error::BadResponse("no metadata".into()))?;
    let mut badges = Vec::new();
    if let Some(media) = r.media.first() {
        badges.extend(resolution(&media.video_resolution));
        let video = media
            .part
            .iter()
            .flat_map(|p| &p.stream)
            .find(|s| s.stream_type == STREAM_VIDEO);
        badges.extend(video.map(range_badges).unwrap_or_default());
    }
    let mut ratings = Vec::new();
    if let Some(v) = r.rating.filter(|v| *v > 0.0) {
        ratings.push(rating_label(v, &r.rating_image, false));
    }
    if let Some(v) = r.audience_rating.filter(|v| *v > 0.0) {
        ratings.push(rating_label(v, &r.audience_rating_image, true));
    }
    let mut cast = tags(r.role);
    cast.truncate(MAX_CAST);
    let kind = kind_of(&r.kind);
    let show = kind == Some(MediaKind::Series);
    let episode = kind == Some(MediaKind::Episode);
    Ok(MediaDetails {
        id: r.rating_key,
        kind,
        title: r.title,
        year: r.year,
        content_rating: r.content_rating,
        runtime_ms: r.duration.unwrap_or(0),
        badges,
        ratings,
        genres: tags(r.genre),
        overview: r.summary,
        directors: tags(r.director),
        studio: r.studio,
        cast,
        seasons: r.child_count.filter(|_| show),
        episodes: r.leaf_count.filter(|_| show),
        show: if episode {
            r.grandparent_title
        } else {
            String::new()
        },
        season_number: r.parent_index.filter(|_| episode),
        episode_number: r.index.filter(|_| episode),
        air_date: if episode {
            r.originally_available_at
        } else {
            String::new()
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_movie_reads_every_field() {
        let json = r#"{"MediaContainer":{"Metadata":[{"ratingKey":"7","title":"Arrival",
            "type":"movie","year":2016,"contentRating":"PG-13","duration":6960000,
            "rating":9.4,"ratingImage":"rottentomatoes://image.rating.ripe",
            "audienceRating":8.2,"audienceRatingImage":"rottentomatoes://image.rating.upright",
            "summary":"Linguist meets aliens.","studio":"Paramount",
            "Genre":[{"tag":"Drama"},{"tag":"Sci-Fi"}],
            "Director":[{"tag":"Denis Villeneuve"}],
            "Role":[{"tag":"A"},{"tag":"B"},{"tag":"C"},{"tag":"D"},{"tag":"E"},{"tag":"F"},
                {"tag":"G"}],
            "Media":[{"videoResolution":"4k","Part":[{"Stream":[{"streamType":1,
                "DOVIPresent":true,"colorTrc":"smpte2084"},{"streamType":2}]}]}]}]}}"#;
        let d = parse_info(json.as_bytes()).expect("parsed");
        assert_eq!(d.kind, Some(MediaKind::Movie));
        assert_eq!(d.facts_line(), "2016 · PG-13 · 1h 56m");
        assert_eq!(d.badges, ["4K", "DV", "HDR10"]);
        assert_eq!(d.ratings, ["RT 94%", "Audience 82%"]);
        assert_eq!(d.genres, ["Drama", "Sci-Fi"]);
        assert_eq!(d.directors, ["Denis Villeneuve"]);
        assert_eq!(d.cast.len(), MAX_CAST);
        assert_eq!(d.studio, "Paramount");
    }

    #[test]
    fn shows_and_episodes() {
        let show = br#"{"MediaContainer":{"Metadata":[{"ratingKey":"3","title":"Severance",
            "type":"show","childCount":2,"leafCount":19,"rating":8.7,
            "ratingImage":"imdb://image.rating"}]}}"#;
        let d = parse_info(show).expect("show");
        assert_eq!((d.seasons, d.episodes), (Some(2), Some(19)));
        assert_eq!(d.ratings, ["IMDb 8.7"]);
        let ep = br#"{"MediaContainer":{"Metadata":[{"ratingKey":"9","title":"Pilot",
            "type":"episode","grandparentTitle":"Severance","parentIndex":1,"index":1,
            "originallyAvailableAt":"2022-02-18","Media":[{"videoResolution":"1080"}]}]}}"#;
        let d = parse_info(ep).expect("episode");
        assert_eq!(d.show, "Severance");
        assert_eq!(d.episode_label(), "S01E01");
        assert_eq!(d.air_date, "2022-02-18");
        assert_eq!(d.badges, ["1080p"]);
        assert!(parse_info(br#"{"MediaContainer":{}}"#).is_err());
    }
}
