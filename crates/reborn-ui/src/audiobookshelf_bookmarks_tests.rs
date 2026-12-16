//! Audiobookshelf bookmarks: Now Playing's Add Bookmark, the book page's Bookmarks row and the
//! Bookmarks page (sort, jump, rename, delete).
use crate::audiobookshelf_browse::*;
use crate::keyboard::Purpose;
use crate::*;
use reborn_core::books::{Listening, Span};
use reborn_core::{AudiobookshelfRequest as Request, BookStart};
use std::path::PathBuf;

fn at(screen: Screen, filter: &str) -> AppModel {
    let mut m = AppModel {
        screen,
        ..Default::default()
    };
    m.navigation.filter = filter.into();
    m
}

fn ui() -> Ui {
    let mut ui = Ui::default();
    ui.audiobookshelf.signed_in = true;
    ui.abs.set_libraries(vec![AbsLibrary {
        id: "l1".into(),
        name: "Books".into(),
        podcasts: false,
    }]);
    ui
}

/// A book of the server playing, 100 s into its second file (which starts at 600 s).
fn playing(key: &str) -> AppModel {
    let mut m = at(Screen::NowPlaying, "");
    let part = |name: &str| PathBuf::from(name);
    let track = |name: &str| Track {
        path: part(name),
        ..Track::default()
    };
    m.replace_queue(vec![track("a.m4b"), track("b.m4b")], 1)
        .expect("queue");
    m.book = Some(Listening {
        key: key.into(),
        parts: vec![part("a.m4b"), part("b.m4b")],
        part_ms: vec![600_000, 600_000],
        chapters: vec![
            Span {
                part: 0,
                start_ms: 0,
                end_ms: 0,
                title: "Prologue".into(),
            },
            Span {
                part: 1,
                start_ms: 0,
                end_ms: 0,
                title: "Chapter One".into(),
            },
        ],
        speed: 1.0,
        ..Listening::default()
    });
    m.position_ms = 100_000;
    m
}

fn bookmark(time: u32, title: &str, created: i64) -> AbsBookmark {
    AbsBookmark {
        time,
        title: title.into(),
        created,
        waiting: false,
    }
}

fn the_request(effect: Effect) -> Request {
    match effect {
        Effect::Audiobookshelf(request) => request,
        other => panic!("expected an Audiobookshelf request, got {other:?}"),
    }
}

/// The Bookmarks page of book `b1`, read with `list`.
fn page_of(list: Vec<AbsBookmark>) -> (Ui, AppModel) {
    let mut ui = ui();
    let read = AbsRead::Bookmarks("b1".into());
    ui.abs.apply(AbsDelivered {
        read: read.clone(),
        data: AbsData::Bookmarks(list),
        more: false,
        next: 0,
    });
    let mut m = at(Screen::AudiobookshelfRoot, "");
    Ui::go(
        &mut m,
        Screen::AudiobookshelfList,
        named(&read.key(), "Bookmarks"),
    );
    (ui, m)
}

fn keys(ui: &Ui, m: &AppModel) -> Vec<String> {
    ui.rows(m, &[]).into_iter().map(|r| r.key).collect()
}

fn labels(ui: &Ui, m: &AppModel) -> Vec<String> {
    ui.rows(m, &[]).into_iter().map(|r| r.label).collect()
}

#[test]
fn a_book_of_the_server_has_add_bookmark_in_its_menu_and_a_book_on_the_card_has_not() {
    let ui = ui();
    let m = playing("abs:b1");
    let keys_now: Vec<String> = ui
        .context_rows(&m, &[])
        .into_iter()
        .map(|r| r.key)
        .collect();
    assert_eq!(
        keys_now.last().map(String::as_str),
        Some("abs_add_bookmark")
    );
    let m = playing("/music/Books/dune");
    let keys_now: Vec<String> = ui
        .context_rows(&m, &[])
        .into_iter()
        .map(|r| r.key)
        .collect();
    assert!(!keys_now.contains(&"abs_add_bookmark".to_owned()));
}

#[test]
fn add_bookmark_asks_for_a_title_that_starts_as_chapter_and_time() {
    let mut ui = ui();
    ui.wifi.status = WifiStatus::Connected("Home".into());
    let mut m = playing("abs:b1");
    let effect = ui.context_action(&mut m, &[], "abs_add_bookmark");
    assert_eq!(effect, Effect::None);
    let keyboard = ui.keyboard.as_ref().expect("keyboard");
    assert_eq!(
        keyboard.purpose,
        Purpose::AudiobookshelfBookmark {
            item: "b1".into(),
            time: 700
        }
    );
    // 100 s into the second file of 600 s each: 11:40 into the book.
    assert_eq!(keyboard.text, "Chapter One 11:40");

    ui.keyboard.as_mut().expect("keyboard").text = "The riddle".into();
    let effect = ui.model_action(&mut m, Action::ContextMenu);
    assert_eq!(
        the_request(effect),
        Request::AddBookmark {
            item: "b1".into(),
            time: 700,
            title: "The riddle".into()
        }
    );
    assert!(ui.keyboard.is_none());
}

#[test]
fn an_empty_title_is_not_saved() {
    let mut ui = ui();
    let mut m = playing("abs:b1");
    ui.context_action(&mut m, &[], "abs_add_bookmark");
    ui.keyboard.as_mut().expect("keyboard").text.clear();
    assert_eq!(ui.model_action(&mut m, Action::ContextMenu), Effect::None);
    assert!(ui.keyboard.is_some());
}

#[test]
fn a_long_chapter_name_is_cut_to_what_the_title_takes() {
    let title = crate::audiobookshelf_bookmarks::default_title(&"x".repeat(90), 5);
    assert_eq!(
        title.chars().count(),
        crate::audiobookshelf_bookmarks::TITLE_MAX
    );
    assert_eq!(
        crate::audiobookshelf_bookmarks::default_title("", 65),
        "1:05"
    );
}

#[test]
fn the_book_page_links_to_its_bookmarks_with_their_count() {
    let mut ui = ui();
    let read = AbsRead::Book("b1".into());
    ui.abs.apply(AbsDelivered {
        read: read.clone(),
        data: AbsData::Book(Box::new(AbsBookPage {
            book: AbsBook {
                id: "b1".into(),
                title: "Dune".into(),
                ..AbsBook::default()
            },
            subtitle: String::new(),
            author_id: None,
            series_id: None,
            chapters: Vec::new(),
        })),
        more: false,
        next: 0,
    });
    let mut m = at(Screen::AudiobookshelfRoot, "");
    Ui::go(
        &mut m,
        Screen::AudiobookshelfBook,
        named(&read.key(), "Dune"),
    );
    let row = ui
        .rows(&m, &[])
        .into_iter()
        .find(|r| r.label == "Bookmarks")
        .expect("Bookmarks row");
    assert_eq!(row.secondary, "");
    ui.abs.apply(AbsDelivered {
        read: AbsRead::Bookmarks("b1".into()),
        data: AbsData::Bookmarks(vec![bookmark(5, "a", 1), bookmark(9, "b", 2)]),
        more: false,
        next: 0,
    });
    let row = ui
        .rows(&m, &[])
        .into_iter()
        .find(|r| r.label == "Bookmarks")
        .expect("Bookmarks row");
    assert_eq!(row.secondary, "2 bookmarks");
    // Select reads them.
    let at = ui
        .rows(&m, &[])
        .iter()
        .position(|r| r.key == row.key)
        .expect("at");
    m.navigation.focus = at;
    let effect = ui.model_action(&mut m, Action::Select);
    assert_eq!(m.screen, Screen::AudiobookshelfList);
    assert_eq!(
        the_request(effect),
        Request::Browse {
            library: "l1".into(),
            read: AbsRead::Bookmarks("b1".into())
        }
    );
}

#[test]
fn bookmarks_list_by_time_or_by_date_added() {
    let list = vec![
        bookmark(900, "Late", 10),
        bookmark(60, "Early", 30),
        bookmark(300, "Middle", 20),
    ];
    let (mut ui, mut m) = page_of(list);
    assert_eq!(labels(&ui, &m), ["Sort", "Early", "Middle", "Late"]);
    let at = keys(&ui, &m)
        .iter()
        .position(|k| k == "abs_bookmark_sort")
        .expect("sort");
    m.navigation.focus = at;
    ui.model_action(&mut m, Action::Select);
    assert_eq!(labels(&ui, &m), ["Sort", "Early", "Middle", "Late"]);
    // Newest first: Early (30), Middle (20), Late (10) - make Late the newest.
    ui.abs.bookmarks_mut("b1").expect("list")[0].created = 99;
    assert_eq!(labels(&ui, &m), ["Sort", "Late", "Early", "Middle"]);
}

#[test]
fn no_bookmarks_says_how_to_make_one() {
    let (ui, m) = page_of(Vec::new());
    assert!(keys(&ui, &m).is_empty());
}

#[test]
fn a_waiting_bookmark_says_so() {
    let mut waiting = bookmark(61, "Offline", 5);
    waiting.waiting = true;
    let (ui, m) = page_of(vec![waiting]);
    let row = ui.rows(&m, &[]).into_iter().nth(1).expect("row");
    assert_eq!(row.secondary, "1:01 \u{b7} Waiting to sync");
}

#[test]
fn selecting_a_bookmark_plays_the_book_from_there() {
    let (mut ui, mut m) = page_of(vec![bookmark(125, "Here", 1)]);
    m.navigation.focus = 1;
    ui.model_action(&mut m, Action::Select);
    assert_eq!(m.screen, Screen::AudiobookshelfList, "offline stays");
    assert_eq!(ui.notice, OFFLINE);

    ui.wifi.status = WifiStatus::Connected("Home".into());
    m.navigation.focus = 1;
    let effect = ui.model_action(&mut m, Action::Select);
    assert_eq!(
        effect,
        Effect::PlayBook("abs:b1".into(), BookStart::At(125))
    );
    assert_eq!(m.screen, Screen::NowPlaying);
}

#[test]
fn the_row_menu_renames_and_deletes() {
    let (mut ui, mut m) = page_of(vec![bookmark(125, "Here", 1), bookmark(300, "There", 2)]);
    ui.wifi.status = WifiStatus::Connected("Home".into());
    let menu: Vec<String> = ui
        .abs_context_rows("abs_bookmark:125")
        .into_iter()
        .map(|r| r.label)
        .collect();
    assert_eq!(menu, ["Play from Here", "Rename", "Delete"]);

    ui.abs_context_action(&mut m, "abs_bookmark:125", "abs_bookmark_rename");
    let keyboard = ui.keyboard.as_ref().expect("keyboard");
    assert_eq!(
        keyboard.purpose,
        Purpose::AudiobookshelfBookmarkRename {
            item: "b1".into(),
            time: 125
        }
    );
    assert_eq!(keyboard.text, "Here");
    ui.keyboard.as_mut().expect("keyboard").text = "Renamed".into();
    let effect = ui.model_action(&mut m, Action::ContextMenu);
    assert_eq!(
        the_request(effect),
        Request::RenameBookmark {
            item: "b1".into(),
            time: 125,
            title: "Renamed".into()
        }
    );
    assert_eq!(labels(&ui, &m)[1], "Renamed");

    let effect = ui.abs_context_action(&mut m, "abs_bookmark:125", "abs_bookmark_delete");
    assert_eq!(
        the_request(effect),
        Request::DeleteBookmark {
            item: "b1".into(),
            time: 125
        }
    );
    assert_eq!(labels(&ui, &m), ["Sort", "There"]);
}

#[test]
fn deletion_is_queued_offline_for_server_and_waiting_bookmarks() {
    let mut waiting = bookmark(300, "Queued", 2);
    waiting.waiting = true;
    let (mut ui, mut m) = page_of(vec![bookmark(125, "Here", 1), waiting]);
    let effect = ui.abs_context_action(&mut m, "abs_bookmark:125", "abs_bookmark_delete");
    assert!(matches!(
        the_request(effect),
        Request::DeleteBookmark { time: 125, .. }
    ));
    assert_eq!(ui.abs.bookmarks_mut("b1").expect("list").len(), 1);

    let effect = ui.abs_context_action(&mut m, "abs_bookmark:300", "abs_bookmark_delete");
    assert!(matches!(
        the_request(effect),
        Request::DeleteBookmark { time: 300, .. }
    ));
}

#[test]
fn a_bookmark_added_while_its_page_is_known_appears_there_waiting_offline() {
    let (mut ui, mut m) = page_of(vec![bookmark(60, "Early", 1)]);
    ui.keyboard = Some(crate::keyboard::Keyboard::new(
        Purpose::AudiobookshelfBookmark {
            item: "b1".into(),
            time: 500,
        },
        "New one",
    ));
    ui.model_action(&mut m, Action::ContextMenu);
    let row = ui.rows(&m, &[]).into_iter().nth(2).expect("row");
    assert_eq!(row.label, "New one");
    assert!(
        row.secondary.contains("Waiting to sync"),
        "{}",
        row.secondary
    );
    ui.abs.set_bookmark_waiting("b1", 500, false);
    let row = ui.rows(&m, &[]).into_iter().nth(2).expect("row");
    assert_eq!(row.secondary, "8:20");
}

#[test]
fn now_playing_opens_the_audiobookshelf_item() {
    let mut ui = ui();
    let mut m = playing("abs:b1");
    assert!(ui
        .context_rows(&m, &[])
        .iter()
        .any(|row| row.key == "abs_go_book"));
    assert!(
        matches!(the_request(ui.context_action(&mut m,&[],"abs_go_book")), Request::Browse {read: AbsRead::Book(id), ..} if id=="b1")
    );
    assert_eq!(m.screen, Screen::AudiobookshelfBook);
    assert_eq!(m.position_ms, 100000);
}
