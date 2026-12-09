//! A movie's, show's or episode's details for the Info screen (hold Select on a Plex or
//! Jellyfin item), as the servers describe them.

use crate::video_cast::MediaKind;

/// Everything the Info screen shows of an item. Empty fields are left out.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MediaDetails {
    pub id: String,
    pub kind: Option<MediaKind>,
    pub title: String,
    pub year: Option<u32>,
    /// "PG-13", "TV-MA".
    pub content_rating: String,
    pub runtime_ms: u64,
    /// "4K", "1080p", "DV", "HDR10".
    pub badges: Vec<String>,
    /// "IMDb 7.8", "RT 93%", "Audience 85%".
    pub ratings: Vec<String>,
    pub genres: Vec<String>,
    pub overview: String,
    pub directors: Vec<String>,
    pub studio: String,
    pub cast: Vec<String>,
    /// A show's seasons and episodes.
    pub seasons: Option<u32>,
    pub episodes: Option<u32>,
    /// An episode's show, season and episode numbers and air date ("2019-04-14").
    pub show: String,
    pub season_number: Option<u32>,
    pub episode_number: Option<u32>,
    pub air_date: String,
}

/// Cast names the Info screen lists at most.
pub const MAX_CAST: usize = 6;

impl MediaDetails {
    /// "2h 12m", "48m"; empty without a runtime.
    pub fn runtime_label(&self) -> String {
        let minutes = (self.runtime_ms + 30_000) / 60_000;
        match (minutes / 60, minutes % 60) {
            (0, 0) => String::new(),
            (0, m) => format!("{m}m"),
            (h, 0) => format!("{h}h"),
            (h, m) => format!("{h}h {m}m"),
        }
    }

    /// "S01E02".
    pub fn episode_label(&self) -> String {
        match (self.season_number, self.episode_number) {
            (Some(s), Some(e)) => format!("S{s:02}E{e:02}"),
            (None, Some(e)) => format!("E{e:02}"),
            _ => String::new(),
        }
    }

    /// The line under the title: year, content rating and runtime ("2019 · PG-13 · 2h 12m").
    pub fn facts_line(&self) -> String {
        let year = self.year.map(|y| y.to_string()).unwrap_or_default();
        let parts = [year, self.content_rating.clone(), self.runtime_label()];
        join_present(&parts)
    }
}

/// The non-empty parts joined by " · ".
pub fn join_present(parts: &[String]) -> String {
    parts
        .iter()
        .filter(|p| !p.is_empty())
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(" · ")
}

/// A resolution badge from a picture's width and height ("4K", "1080p", "720p", "SD").
pub fn resolution_badge(width: u32, height: u32) -> Option<&'static str> {
    match (width, height) {
        (0, 0) => None,
        (w, h) if w >= 3200 || h >= 2000 => Some("4K"),
        (w, h) if w >= 1800 || h >= 1000 => Some("1080p"),
        (w, h) if w >= 1200 || h >= 700 => Some("720p"),
        _ => Some("SD"),
    }
}

/// A rating out of ten to one decimal ("7.8").
pub fn tenths(value: f64) -> String {
    format!("{:.1}", value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn facts_join_what_is_known() {
        let d = MediaDetails {
            year: Some(2019),
            content_rating: "PG-13".into(),
            runtime_ms: 7_920_000,
            ..MediaDetails::default()
        };
        assert_eq!(d.facts_line(), "2019 · PG-13 · 2h 12m");
        let short = MediaDetails {
            runtime_ms: 2_880_000,
            ..MediaDetails::default()
        };
        assert_eq!(short.facts_line(), "48m");
        assert_eq!(MediaDetails::default().facts_line(), "");
    }

    #[test]
    fn badges_and_episode_labels() {
        assert_eq!(resolution_badge(3840, 1600), Some("4K"));
        assert_eq!(resolution_badge(1920, 800), Some("1080p"));
        assert_eq!(resolution_badge(720, 480), Some("SD"));
        assert_eq!(resolution_badge(0, 0), None);
        let e = MediaDetails {
            season_number: Some(1),
            episode_number: Some(2),
            ..MediaDetails::default()
        };
        assert_eq!(e.episode_label(), "S01E02");
        assert_eq!(tenths(7.84), "7.8");
    }
}
