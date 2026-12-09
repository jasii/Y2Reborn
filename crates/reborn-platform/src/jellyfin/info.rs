//! Jellyfin item details for the Info screen: `/Users/{uid}/Items/{id}` with the fields that
//! describe a movie, show or episode.

use super::{encode_component, Client, Error};
use reborn_core::media_info::{resolution_badge, tenths, MediaDetails, MAX_CAST};
use reborn_core::video_cast::MediaKind;
use serde::Deserialize;

const TICKS_PER_MS: u64 = 10_000;
const FIELDS: &str = "Overview,Genres,People,Studios,MediaStreams,OfficialRating,\
CommunityRating,CriticRating,ProductionYear,RunTimeTicks,ChildCount,RecursiveItemCount,\
PremiereDate";

impl Client {
    /// The details of a movie, show or episode.
    pub fn media_details(&self, item_id: &str) -> Result<MediaDetails, Error> {
        let raw = self.send_raw("GET", &info_path(&self.user_id, item_id), None)?;
        parse_info(&raw)
    }
}

fn info_path(user_id: &str, item_id: &str) -> String {
    format!(
        "/Users/{user_id}/Items/{}?Fields={FIELDS}",
        encode_component(item_id)
    )
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct Record {
    id: String,
    name: String,
    #[serde(rename = "Type")]
    kind: String,
    production_year: Option<u32>,
    official_rating: String,
    run_time_ticks: Option<u64>,
    community_rating: Option<f64>,
    critic_rating: Option<f64>,
    genres: Vec<String>,
    overview: String,
    people: Vec<Person>,
    studios: Vec<Named>,
    media_streams: Vec<Stream>,
    child_count: Option<u32>,
    recursive_item_count: Option<u32>,
    series_name: String,
    parent_index_number: Option<u32>,
    index_number: Option<u32>,
    premiere_date: String,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct Person {
    name: String,
    #[serde(rename = "Type")]
    kind: String,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct Named {
    name: String,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct Stream {
    #[serde(rename = "Type")]
    kind: String,
    width: u32,
    height: u32,
    video_range: String,
    video_range_type: String,
}

/// "DV", "HDR10", "HDR10+", "HLG" from a video stream's range type.
fn range_badges(stream: &Stream) -> Vec<String> {
    let kind = stream.video_range_type.to_ascii_uppercase();
    let mut out = Vec::new();
    if kind.contains("DOVI") {
        out.push("DV".to_owned());
    }
    if kind.contains("HDR10PLUS") {
        out.push("HDR10+".to_owned());
    } else if kind.contains("HDR10") {
        out.push("HDR10".to_owned());
    } else if kind.contains("HLG") {
        out.push("HLG".to_owned());
    }
    if out.is_empty() && stream.video_range.eq_ignore_ascii_case("HDR") {
        out.push("HDR".to_owned());
    }
    out
}

fn kind_of(kind: &str) -> Option<MediaKind> {
    Some(match kind {
        "Movie" => MediaKind::Movie,
        "Series" => MediaKind::Series,
        "Season" => MediaKind::Season,
        "Episode" => MediaKind::Episode,
        _ => MediaKind::Other,
    })
}

fn parse_info(raw: &[u8]) -> Result<MediaDetails, Error> {
    let r: Record = serde_json::from_slice(raw).map_err(|e| Error::BadResponse(e.to_string()))?;
    let mut badges = Vec::new();
    if let Some(video) = r.media_streams.iter().find(|s| s.kind == "Video") {
        badges.extend(resolution_badge(video.width, video.height).map(str::to_owned));
        badges.extend(range_badges(video));
    }
    let mut ratings = Vec::new();
    if let Some(c) = r.community_rating.filter(|c| *c > 0.0) {
        ratings.push(format!("★ {}", tenths(c)));
    }
    if let Some(c) = r.critic_rating.filter(|c| *c > 0.0) {
        ratings.push(format!("RT {}%", c.round() as u32));
    }
    let named = |kind: &str| -> Vec<String> {
        r.people
            .iter()
            .filter(|p| p.kind == kind && !p.name.is_empty())
            .map(|p| p.name.clone())
            .collect()
    };
    let mut cast = named("Actor");
    cast.truncate(MAX_CAST);
    let kind = kind_of(&r.kind);
    let series = kind == Some(MediaKind::Series);
    let episode = kind == Some(MediaKind::Episode);
    Ok(MediaDetails {
        id: r.id,
        kind,
        title: r.name,
        year: r.production_year,
        content_rating: r.official_rating,
        runtime_ms: r.run_time_ticks.unwrap_or(0) / TICKS_PER_MS,
        badges,
        ratings,
        genres: r.genres,
        overview: r.overview,
        directors: named("Director"),
        studio: r
            .studios
            .into_iter()
            .next()
            .map(|s| s.name)
            .unwrap_or_default(),
        cast,
        seasons: r.child_count.filter(|_| series),
        episodes: r.recursive_item_count.filter(|_| series),
        show: if episode {
            r.series_name
        } else {
            String::new()
        },
        season_number: r.parent_index_number.filter(|_| episode),
        episode_number: r.index_number.filter(|_| episode),
        air_date: if episode {
            r.premiere_date.chars().take(10).collect()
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
        let json = r#"{"Id":"m1","Name":"Arrival","Type":"Movie","ProductionYear":2016,
            "OfficialRating":"PG-13","RunTimeTicks":69600000000,"CommunityRating":7.94,
            "CriticRating":94,"Genres":["Drama","Sci-Fi"],"Overview":"Linguist meets aliens.",
            "People":[{"Name":"Amy Adams","Type":"Actor"},{"Name":"Denis Villeneuve",
            "Type":"Director"},{"Name":"Jeremy Renner","Type":"Actor"}],
            "Studios":[{"Name":"Paramount"}],
            "MediaStreams":[{"Type":"Video","Width":3840,"Height":2160,"VideoRange":"HDR",
            "VideoRangeType":"DOVIWithHDR10"},{"Type":"Audio"}]}"#;
        let d = parse_info(json.as_bytes()).expect("parsed");
        assert_eq!(d.kind, Some(MediaKind::Movie));
        assert_eq!(d.facts_line(), "2016 · PG-13 · 1h 56m");
        assert_eq!(d.badges, ["4K", "DV", "HDR10"]);
        assert_eq!(d.ratings, ["★ 7.9", "RT 94%"]);
        assert_eq!(d.genres, ["Drama", "Sci-Fi"]);
        assert_eq!(d.directors, ["Denis Villeneuve"]);
        assert_eq!(d.cast, ["Amy Adams", "Jeremy Renner"]);
        assert_eq!(d.studio, "Paramount");
        assert!(d.seasons.is_none() && d.show.is_empty());
    }

    #[test]
    fn shows_count_seasons_and_episodes_tell_their_place() {
        let show = br#"{"Id":"s1","Name":"Severance","Type":"Series","ChildCount":2,
            "RecursiveItemCount":19,"OfficialRating":"TV-MA"}"#;
        let d = parse_info(show).expect("show");
        assert_eq!((d.seasons, d.episodes), (Some(2), Some(19)));
        let ep = br#"{"Id":"e1","Name":"Good News About Hell","Type":"Episode",
            "SeriesName":"Severance","ParentIndexNumber":1,"IndexNumber":1,
            "PremiereDate":"2022-02-18T00:00:00.0000000Z"}"#;
        let d = parse_info(ep).expect("episode");
        assert_eq!(d.show, "Severance");
        assert_eq!(d.episode_label(), "S01E01");
        assert_eq!(d.air_date, "2022-02-18");
    }

    #[test]
    fn the_path_asks_for_the_info_fields() {
        let path = info_path("u1", "m 1");
        assert!(path.starts_with("/Users/u1/Items/m%201?Fields=Overview,Genres,People"));
        for f in [
            "OfficialRating",
            "CriticRating",
            "ChildCount",
            "MediaStreams",
        ] {
            assert!(path.contains(f), "{f}");
        }
    }
}
