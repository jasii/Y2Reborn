//! Audiobookshelf listening stats, the application's side: the server's counts turned into
//! the numbers the stats page shows. Days are the server's (`YYYY-MM-DD` of its clock, read
//! here as UTC dates), so "this year" and the last seven days follow those keys.
use crate::audiobookshelf_browse::whole;
use reborn_platform::audiobookshelf::{Client, Error, ListeningStats};
use reborn_ui::audiobookshelf_browse::{date_text, AbsData, AbsStatBook, AbsStatDay, AbsStats};
use std::time::{SystemTime, UNIX_EPOCH};

/// The books of the top list.
const TOP_BOOKS: usize = 5;

const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

/// The user's stats from the server.
pub(crate) fn stats_page(client: &Client) -> Result<AbsData, Error> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0));
    Ok(AbsData::Stats(summarize(&client.listening_stats()?, now)))
}

/// What the page shows for the server's counts at `now` (seconds since the Unix epoch).
pub(crate) fn summarize(stats: &ListeningStats, now: i64) -> AbsStats {
    let today = now.div_euclid(86_400);
    let year = &date_text(now)[..4];
    let seconds_of = |date: &str| stats.days.get(date).copied().unwrap_or(0.);
    let week = (0..7)
        .rev()
        .map(|back| {
            let day = today - back;
            AbsStatDay {
                label: WEEKDAYS[(day + 4).rem_euclid(7) as usize].to_owned(),
                seconds: whole(seconds_of(&date_text(day * 86_400))),
            }
        })
        .collect();
    let mut books: Vec<_> = stats
        .items
        .values()
        .filter(|i| i.time_listening > 0. && !i.media_metadata.title.is_empty())
        .collect();
    books.sort_by(|a, b| {
        b.time_listening
            .total_cmp(&a.time_listening)
            .then_with(|| a.media_metadata.title.cmp(&b.media_metadata.title))
    });
    AbsStats {
        total: whole(stats.total_time),
        days_listened: stats.days.values().filter(|s| **s > 0.).count() as u32,
        year: whole(
            stats
                .days
                .iter()
                .filter(|(date, _)| date.starts_with(year))
                .map(|(_, s)| s)
                .sum(),
        ),
        today: whole(stats.today),
        week,
        top: books
            .into_iter()
            .take(TOP_BOOKS)
            .map(|i| AbsStatBook {
                title: i.media_metadata.title.clone(),
                seconds: whole(i.time_listening),
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reborn_platform::audiobookshelf::{ListenedItem, Metadata};

    fn item(title: &str, seconds: f64) -> ListenedItem {
        ListenedItem {
            id: title.into(),
            time_listening: seconds,
            media_metadata: Metadata {
                title: title.into(),
                ..Metadata::default()
            },
        }
    }

    /// 2026-12-08 12:00 UTC, a Tuesday.
    const NOW: i64 = 1_796_731_200;

    #[test]
    fn the_numbers_follow_the_servers_days() {
        let stats = ListeningStats {
            total_time: 36_000.4,
            today: 600.,
            days: [
                ("2026-12-08", 600.),
                ("2026-12-07", 3600.),
                ("2026-12-01", 60.),
                ("2026-01-02", 1800.),
                ("2025-12-31", 9000.),
                ("2026-06-01", 0.),
            ]
            .into_iter()
            .map(|(d, s)| (d.to_owned(), s))
            .collect(),
            items: [item("Small", 100.), item("Big", 5000.), item("None", 0.)]
                .into_iter()
                .map(|i| (i.id.clone(), i))
                .collect(),
            ..ListeningStats::default()
        };
        let page = summarize(&stats, NOW);
        assert_eq!(date_text(NOW), "2026-12-08");
        assert_eq!(page.total, 36_000);
        assert_eq!(page.days_listened, 5);
        assert_eq!(page.year, 600 + 3600 + 60 + 1800);
        assert_eq!(page.today, 600);
        let week: Vec<(&str, u32)> = page
            .week
            .iter()
            .map(|d| (d.label.as_str(), d.seconds))
            .collect();
        assert_eq!(
            week,
            [
                ("Wed", 0),
                ("Thu", 0),
                ("Fri", 0),
                ("Sat", 0),
                ("Sun", 0),
                ("Mon", 3600),
                ("Tue", 600),
            ]
        );
        let top: Vec<&str> = page.top.iter().map(|b| b.title.as_str()).collect();
        assert_eq!(top, ["Big", "Small"]);
    }
}
