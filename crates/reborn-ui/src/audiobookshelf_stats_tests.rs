//! The Audiobookshelf stats page: its numbers, the week's bars and the empty page.
use super::audiobookshelf_stats::*;

fn day(label: &str, seconds: u32) -> AbsStatDay {
    AbsStatDay {
        label: label.into(),
        seconds,
    }
}

#[test]
fn durations_read_in_hours_and_minutes() {
    assert_eq!(duration(0), "0 min");
    assert_eq!(duration(59), "0 min");
    assert_eq!(duration(2700), "45 min");
    assert_eq!(duration(7500), "2 h 5 min");
}

#[test]
fn the_busiest_day_fills_the_bar_and_a_short_day_keeps_one_mark() {
    assert_eq!(bar(0, 100), "");
    assert_eq!(bar(100, 100).len(), BAR_WIDTH as usize);
    assert_eq!(bar(1, 100), "#");
    assert_eq!(bar(50, 100).len(), (BAR_WIDTH / 2) as usize);
}

#[test]
fn the_page_lists_totals_the_week_and_the_top_books() {
    let stats = AbsStats {
        total: 363_600,
        days_listened: 41,
        year: 120_000,
        today: 60,
        week: vec![day("Sun", 0), day("Mon", 3600), day("Tue", 1800)],
        top: vec![AbsStatBook {
            title: "The Hobbit".into(),
            seconds: 7200,
        }],
    };
    let rows = rows(&stats);
    let text: Vec<(String, String)> = rows
        .iter()
        .map(|r| (r.label.clone(), r.secondary.clone()))
        .collect();
    assert_eq!(text[0], ("Total Time".into(), "101 h 0 min".into()));
    assert_eq!(text[1], ("Days Listened".into(), "41".into()));
    assert_eq!(text[2], ("This Year".into(), "33 h 20 min".into()));
    assert_eq!(text[3], ("Today".into(), "1 min".into()));
    assert_eq!(text[4].0, "Last 7 Days");
    assert!(!rows[4].enabled);
    assert_eq!(text[5], ("Sun".into(), "0 min".into()));
    assert_eq!(text[6].0, format!("Mon {}", "#".repeat(12)));
    assert_eq!(text[7].0, format!("Tue {}", "#".repeat(6)));
    assert_eq!(text[8].0, "Top Books");
    assert_eq!(text[9], ("The Hobbit".into(), "2 h 0 min".into()));
}

#[test]
fn row_keys_are_stable_and_unique_for_same_titles() {
    let book = |t: &str, s| AbsStatBook {
        title: t.into(),
        seconds: s,
    };
    let mut stats = AbsStats {
        total: 100,
        week: vec![day("Mon", 60), day("Tue", 60)],
        top: vec![book("Same", 90), book("Same", 80)],
        ..AbsStats::default()
    };
    let keys = |s: &AbsStats| rows(s).into_iter().map(|r| r.key).collect::<Vec<_>>();
    let before = keys(&stats);
    let mut sorted = before.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted.len(), before.len());
    stats.week[0].seconds = 3600;
    assert_eq!(keys(&stats), before);
}

#[test]
fn nothing_listened_has_no_rows() {
    assert!(AbsStats::default().is_empty());
    assert!(rows(&AbsStats::default()).is_empty());
}
