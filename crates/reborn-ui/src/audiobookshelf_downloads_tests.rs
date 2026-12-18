//! Downloads on the Audiobookshelf pages: the Downloaded list, the book page's Download row in
//! each state, the status line and playing a downloaded book without Wi-Fi.
use crate::audiobookshelf_browse::*;
use crate::*;
use reborn_core::{AudiobookshelfRequest as Request, BookStart};

fn at(screen: Screen, filter: &str) -> AppModel {
    let mut m = AppModel {
        screen,
        ..Default::default()
    };
    m.navigation.filter = filter.into();
    m
}

/// The row that opens the Downloaded list.
const DOWNLOADED: &str = "abs_list:downloaded\u{1f}Downloaded";

fn keys(ui: &Ui, m: &AppModel) -> Vec<String> {
    ui.rows(m, &[]).into_iter().map(|r| r.key).collect()
}

fn select(ui: &mut Ui, m: &mut AppModel, key: &str) -> Effect {
    let at = keys(ui, m)
        .iter()
        .position(|k| k == key)
        .unwrap_or_else(|| panic!("{key} is not on the page: {:?}", keys(ui, m)));
    m.navigation.focus = at;
    ui.model_action(m, Action::Select)
}

fn signed_in() -> Ui {
    let mut ui = Ui::default();
    ui.audiobookshelf.signed_in = true;
    ui.abs.set_libraries(vec![AbsLibrary {
        id: "l1".into(),
        name: "Books".into(),
        podcasts: false,
    }]);
    ui
}

fn downloads(done: &[&str], queue: &[&str], running: Option<(&str, u8)>) -> AbsDownloads {
    AbsDownloads {
        ids: done.iter().map(|s| (*s).to_owned()).collect(),
        queue: queue.iter().map(|s| (*s).to_owned()).collect(),
        running: running.map(|(id, p)| (id.to_owned(), p)),
        line: (!queue.is_empty()).then(|| "Downloading Dune \u{b7} 45 %".to_owned()),
    }
}

/// A page of book `b1` (the server answered, so the page is there).
fn book_page(ui: &mut Ui) -> AppModel {
    let read = AbsRead::Book("b1".into());
    let page = AbsBookPage {
        book: AbsBook {
            id: "b1".into(),
            title: "Dune".into(),
            seconds: 3600,
            ..AbsBook::default()
        },
        ..AbsBookPage::default()
    };
    ui.abs.apply(AbsDelivered {
        read: read.clone(),
        data: AbsData::Book(Box::new(page)),
        more: false,
        next: 0,
    });
    at(Screen::AudiobookshelfBook, &named(&read.key(), "Dune"))
}

fn labels_of(ui: &Ui, m: &AppModel, key: &str) -> (String, String) {
    let row = ui
        .rows(m, &[])
        .into_iter()
        .find(|r| r.key == key)
        .unwrap_or_else(|| panic!("{key} is not on the page"));
    (row.label, row.secondary)
}

#[test]
fn the_root_lists_downloaded_with_a_count_and_stops_with_a_status_line() {
    let mut ui = signed_in();
    let m = at(Screen::AudiobookshelfRoot, "");
    assert_eq!(
        labels_of(&ui, &m, DOWNLOADED),
        ("Downloaded".to_owned(), String::new())
    );
    assert!(!keys(&ui, &m).contains(&"abs_download_status".to_owned()));
    ui.abs
        .set_downloads(downloads(&["b2", "b3"], &["b1"], Some(("b1", 45))));
    assert_eq!(
        labels_of(&ui, &m, DOWNLOADED).1,
        "Downloading Dune \u{b7} 45 %"
    );
    let m = at(Screen::AudiobookshelfList, "downloaded");
    assert_eq!(
        labels_of(&ui, &m, "abs_download_status").0,
        "Downloading Dune \u{b7} 45 %"
    );
    assert!(keys(&ui, &m).contains(&"abs_cancel_downloads".to_owned()));
}

#[test]
fn a_books_page_offers_download_cancel_or_remove_by_its_state() {
    let mut ui = signed_in();
    let m = book_page(&mut ui);
    assert_eq!(labels_of(&ui, &m, "abs_download").0, "Download");
    ui.abs
        .set_downloads(downloads(&[], &["b1"], Some(("b1", 45))));
    assert_eq!(
        labels_of(&ui, &m, "abs_undownload"),
        ("Cancel Download".to_owned(), "45 %".to_owned())
    );
    ui.abs
        .set_downloads(downloads(&[], &["b2", "b1"], Some(("b2", 5))));
    assert_eq!(labels_of(&ui, &m, "abs_undownload").1, "Waiting");
    ui.abs.set_downloads(downloads(&["b1"], &[], None));
    assert_eq!(labels_of(&ui, &m, "abs_undownload").0, "Remove Download");
}

#[test]
fn selecting_download_and_remove_ask_the_application() {
    let mut ui = signed_in();
    let mut m = book_page(&mut ui);
    assert!(matches!(
        select(&mut ui, &mut m, "abs_download"),
        Effect::Audiobookshelf(Request::Download { ref item, ref title })
            if item == "b1" && title == "Dune"
    ));
    ui.abs.set_downloads(downloads(&["b1"], &[], None));
    assert!(matches!(
        select(&mut ui, &mut m, "abs_undownload"),
        Effect::Audiobookshelf(Request::RemoveDownload { ref item }) if item == "b1"
    ));
    ui.abs
        .set_downloads(downloads(&[], &["b1"], Some(("b1", 1))));
    assert!(matches!(
        select(
            &mut ui,
            &mut at(Screen::AudiobookshelfList, "downloaded"),
            "abs_cancel_downloads"
        ),
        Effect::Audiobookshelf(Request::CancelDownloads)
    ));
}

#[test]
fn pages_mark_the_downloaded_books_as_they_arrive() {
    let mut ui = signed_in();
    ui.abs.set_downloads(downloads(&["b1"], &[], None));
    let m = book_page(&mut ui);
    assert!(ui.abs.book_page("b1").is_some_and(|p| p.book.downloaded));
    ui.abs.set_downloads(downloads(&[], &[], None));
    assert!(ui.abs.book_page("b1").is_some_and(|p| !p.book.downloaded));
    assert!(!keys(&ui, &m).is_empty());
}

#[test]
fn a_downloaded_book_plays_without_wi_fi_and_another_one_says_so() {
    let mut ui = signed_in();
    ui.wifi.status = WifiStatus::Disconnected;
    let mut m = book_page(&mut ui);
    assert_eq!(select(&mut ui, &mut m, "abs_play"), Effect::None);
    assert_eq!(ui.notice, OFFLINE);
    ui.abs.set_downloads(downloads(&["b1"], &[], None));
    let mut m = book_page(&mut ui);
    assert!(matches!(
        select(&mut ui, &mut m, "abs_play"),
        Effect::PlayBook(ref key, BookStart::Resume) if key == "abs:b1"
    ));
}

#[test]
fn the_downloaded_list_opens_from_the_player_and_says_when_it_is_empty() {
    let mut ui = signed_in();
    let mut m = at(Screen::AudiobookshelfRoot, "");
    let effect = select(&mut ui, &mut m, DOWNLOADED);
    assert!(matches!(
        effect,
        Effect::Audiobookshelf(Request::Browse {
            read: AbsRead::Downloaded,
            ..
        })
    ));
    ui.abs.apply(AbsDelivered {
        read: AbsRead::Downloaded,
        data: AbsData::Books(Vec::new()),
        more: false,
        next: 0,
    });
    let page = crate::pages::page(&ui, &m, &[]);
    assert_eq!(page.hero.expect("empty").title, "Nothing Downloaded");
}
