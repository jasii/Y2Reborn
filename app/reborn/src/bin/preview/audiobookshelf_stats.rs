//! Audiobookshelf stats fixtures of the preview renderer: the root's Stats row and the stats
//! page with a week of listening, and the page of a listener with none.
use super::preview_audiobookshelf::library;
use super::Setup;
use reborn_core::{AbsRead, AppModel, Screen};
use reborn_ui::audiobookshelf_browse::{
    named, AbsData, AbsDelivered, AbsStatBook, AbsStatDay, AbsStats,
};
use reborn_ui::Ui;

fn stats() -> AbsStats {
    let day = |label: &str, minutes: u32| AbsStatDay {
        label: label.into(),
        seconds: minutes * 60,
    };
    let book = |title: &str, hours: u32| AbsStatBook {
        title: title.into(),
        seconds: hours * 3600,
    };
    AbsStats {
        total: 101 * 3600 + 600,
        days_listened: 41,
        year: 60 * 3600,
        today: 25 * 60,
        week: vec![
            day("Wed", 0),
            day("Thu", 35),
            day("Fri", 80),
            day("Sat", 140),
            day("Sun", 95),
            day("Mon", 0),
            day("Tue", 25),
        ],
        top: vec![
            book("The Hobbit", 11),
            book("Dune", 9),
            book("The Fellowship of the Ring", 7),
        ],
    }
}

/// The library with the stats of a listener who listened (`Some`) or never did.
fn on_with(ui: &mut Ui, stats: AbsStats) {
    ui.audiobookshelf.signed_in = true;
    ui.abs = library();
    ui.abs.apply(AbsDelivered {
        read: AbsRead::Stats,
        data: AbsData::Stats(stats),
        more: false,
        next: 0,
    });
}

fn case(
    name: &'static str,
    m: AppModel,
    setup: impl Fn(&mut Ui, &mut AppModel) + 'static,
) -> (&'static str, AppModel, Setup) {
    (name, m, Box::new(setup))
}

/// The root with its Stats row in view, and the stats page full and empty.
pub fn cases(at: fn(Screen, &str) -> AppModel) -> Vec<(&'static str, AppModel, Setup)> {
    let filter = named(&AbsRead::Stats.key(), "Stats");
    vec![
        case(
            "96t-audiobookshelf-root-stats",
            at(Screen::AudiobookshelfRoot, ""),
            |ui, m| {
                on_with(ui, stats());
                m.navigation.focus = 11;
            },
        ),
        case(
            "96u-audiobookshelf-stats",
            at(Screen::AudiobookshelfList, &filter),
            |ui, _| on_with(ui, stats()),
        ),
        case(
            "96v-audiobookshelf-stats-empty",
            at(Screen::AudiobookshelfList, &filter),
            |ui, _| on_with(ui, AbsStats::default()),
        ),
    ]
}
