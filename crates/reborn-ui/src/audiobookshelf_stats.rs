//! Audiobookshelf listening stats: one page of numbers and text bars, from what the server
//! counted for the signed-in user. The application turns the server's answer into an
//! [`AbsStats`]; here it becomes rows.
use crate::*;

/// The most bar characters of a day's row (the busiest of the week fills it).
pub const BAR_WIDTH: u32 = 12;

/// One day of the last week.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AbsStatDay {
    /// "Mon".
    pub label: String,
    /// Seconds listened that day.
    pub seconds: u32,
}

/// One book of the top list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AbsStatBook {
    pub title: String,
    /// Seconds listened to it, all time.
    pub seconds: u32,
}

/// What the stats page shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AbsStats {
    /// Seconds listened, all time.
    pub total: u32,
    /// Days with any listening.
    pub days_listened: u32,
    /// Seconds listened in the current year.
    pub year: u32,
    pub today: u32,
    /// The last seven days, oldest first, ending today.
    pub week: Vec<AbsStatDay>,
    /// The most listened books, longest first.
    pub top: Vec<AbsStatBook>,
}

impl AbsStats {
    /// Nothing was ever listened to.
    pub fn is_empty(&self) -> bool {
        self.total == 0 && self.days_listened == 0 && self.top.is_empty()
    }
}

/// "2 h 5 min", "45 min", "0 min": a length of listening.
pub fn duration(seconds: u32) -> String {
    let minutes = seconds / 60;
    if minutes >= 60 {
        format!("{} h {} min", minutes / 60, minutes % 60)
    } else {
        format!("{minutes} min")
    }
}

/// A bar of `#` as long as `seconds` is of the `most`, at least one when anything was listened.
pub fn bar(seconds: u32, most: u32) -> String {
    if seconds == 0 || most == 0 {
        return String::new();
    }
    let length = (u64::from(seconds) * u64::from(BAR_WIDTH)).div_ceil(u64::from(most));
    "#".repeat(length.clamp(1, u64::from(BAR_WIDTH)) as usize)
}

/// A row of the page; `id` keeps its key the same while the numbers change.
fn line(id: &str, label: impl Into<String>, secondary: impl Into<String>) -> Item {
    Item::new(label, format!("abs_stat:{id}")).with_secondary(secondary)
}

fn header(label: &str) -> Item {
    let mut head = Item::new(label, format!("abs_head:{label}"));
    head.enabled = false;
    head
}

/// The rows of the stats page; none when nothing was listened to.
pub(crate) fn rows(stats: &AbsStats) -> Vec<Item> {
    if stats.is_empty() {
        return Vec::new();
    }
    let mut rows = vec![
        line("total", "Total Time", duration(stats.total)),
        line("days", "Days Listened", stats.days_listened.to_string()),
        line("year", "This Year", duration(stats.year)),
        line("today", "Today", duration(stats.today)),
    ];
    if !stats.week.is_empty() {
        rows.push(header("Last 7 Days"));
        let most = stats.week.iter().map(|d| d.seconds).max().unwrap_or(0);
        rows.extend(stats.week.iter().enumerate().map(|(i, d)| {
            let label = format!("{} {}", d.label, bar(d.seconds, most));
            line(&format!("day:{i}"), label.trim_end(), duration(d.seconds))
        }));
    }
    if !stats.top.is_empty() {
        rows.push(header("Top Books"));
        rows.extend(
            stats
                .top
                .iter()
                .enumerate()
                .map(|(i, b)| line(&format!("top:{i}"), &b.title, duration(b.seconds))),
        );
    }
    rows
}
