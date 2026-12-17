//! Audiobookshelf playlists and collections: the book page's Add to rows, the picker (add, take
//! out, new) and the Play row of a playlist or collection.
use crate::audiobookshelf_browse::*;
use crate::keyboard::Purpose;
use crate::*;
use reborn_core::{AbsListKind, AbsListRef, AudiobookshelfRequest as Request};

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
    ui.wifi.status = WifiStatus::Connected("Home".into());
    ui.abs.set_libraries(vec![AbsLibrary {
        id: "l1".into(),
        name: "Books".into(),
        podcasts: false,
    }]);
    ui
}

fn the_request(effect: Effect) -> Request {
    match effect {
        Effect::Audiobookshelf(request) => request,
        other => panic!("expected an Audiobookshelf request, got {other:?}"),
    }
}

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

fn deliver(ui: &mut Ui, read: AbsRead, data: AbsData) {
    ui.abs.apply(AbsDelivered {
        read,
        data,
        more: false,
        next: 0,
    });
}

fn group(id: &str, name: &str, members: &[&str]) -> AbsGroup {
    AbsGroup {
        id: id.into(),
        name: name.into(),
        books: members.len() as u32,
        seconds: 0,
        members: members.iter().map(|s| (*s).to_owned()).collect(),
    }
}

fn book_with(id: &str, finished: bool) -> AbsBook {
    AbsBook {
        id: id.into(),
        title: id.to_uppercase(),
        progress: finished.then(|| AbsProgress {
            finished: true,
            percent: 100,
            ..AbsProgress::default()
        }),
        ..AbsBook::default()
    }
}

/// The page of book `b1`, read, with the lists the server has.
fn book_page() -> (Ui, AppModel) {
    let mut ui = ui();
    let read = AbsRead::Book("b1".into());
    deliver(
        &mut ui,
        read.clone(),
        AbsData::Book(Box::new(AbsBookPage {
            book: book_with("b1", false),
            subtitle: String::new(),
            author_id: None,
            series_id: None,
            chapters: Vec::new(),
        })),
    );
    let mut m = at(Screen::AudiobookshelfRoot, "");
    Ui::go(&mut m, Screen::AudiobookshelfBook, named(&read.key(), "B1"));
    (ui, m)
}

fn lists() -> AbsData {
    AbsData::Groups(vec![
        group("pl_1", "Road trip", &["b1", "b2"]),
        group("pl_2", "Sleep", &["b3"]),
    ])
}

#[test]
fn a_book_page_has_add_to_playlist_and_add_to_collection() {
    let (mut ui, mut m) = book_page();
    let rows = ui.rows(&m, &[]);
    for label in ["Add to Playlist", "Add to Collection"] {
        let row = rows.iter().find(|r| r.label == label).expect(label);
        assert_eq!(row.kind, RowKind::Chevron);
    }
    let key = rows
        .iter()
        .find(|r| r.label == "Add to Playlist")
        .map(|r| r.key.clone())
        .expect("row");
    let effect = select(&mut ui, &mut m, &key);
    assert_eq!(m.screen, Screen::AudiobookshelfList);
    assert_eq!(
        the_request(effect),
        Request::Browse {
            library: "l1".into(),
            read: AbsRead::Playlists
        }
    );
    assert_eq!(crate::audiobookshelf_select::title(&m), "Add to Playlist");
}

#[test]
fn a_podcast_page_has_no_add_to_rows() {
    let book = AbsBook {
        podcast: true,
        ..book_with("p1", false)
    };
    assert!(crate::audiobookshelf_lists::page_rows(&book).is_empty());
}

#[test]
fn the_picker_lists_a_new_list_and_checks_those_that_hold_the_book() {
    let (ui, m) = picker();
    let rows = ui.rows(&m, &[]);
    let labels: Vec<&str> = rows.iter().map(|r| r.label.as_str()).collect();
    assert_eq!(labels, ["New Playlist", "Road trip", "Sleep"]);
    assert_eq!(rows[1].kind, RowKind::Check(true));
    assert_eq!(rows[2].kind, RowKind::Check(false));
    assert_eq!(rows[1].secondary, "2 books");
}

/// The picker of book `b1`, open on the playlists it holds.
fn picker() -> (Ui, AppModel) {
    let (mut ui, mut m) = book_page();
    let key = ui
        .rows(&m, &[])
        .into_iter()
        .find(|r| r.label == "Add to Playlist")
        .map(|r| r.key)
        .expect("row");
    select(&mut ui, &mut m, &key);
    deliver(&mut ui, AbsRead::Playlists, lists());
    (ui, m)
}

#[test]
fn select_on_a_list_adds_the_book_or_takes_it_out_and_the_check_follows() {
    let (mut ui, mut m) = picker();
    let effect = select(&mut ui, &mut m, "abs_toggle_list:pl_2");
    assert_eq!(
        the_request(effect),
        Request::AddToList {
            list: AbsListRef {
                kind: AbsListKind::Playlist,
                id: "pl_2".into()
            },
            item: "b1".into()
        }
    );
    let rows = ui.rows(&m, &[]);
    assert_eq!(rows[2].kind, RowKind::Check(true));
    assert_eq!(rows[2].secondary, "2 books");

    let effect = select(&mut ui, &mut m, "abs_toggle_list:pl_1");
    assert_eq!(
        the_request(effect),
        Request::RemoveFromList {
            list: AbsListRef {
                kind: AbsListKind::Playlist,
                id: "pl_1".into()
            },
            item: "b1".into()
        }
    );
    let rows = ui.rows(&m, &[]);
    assert_eq!(rows[1].kind, RowKind::Check(false));
    assert_eq!(rows[1].secondary, "1 book");
}

#[test]
fn a_change_of_a_list_makes_its_own_page_read_again() {
    let (mut ui, mut m) = picker();
    let page = AbsRead::Playlist("pl_2".into());
    deliver(&mut ui, page.clone(), AbsData::Books(Vec::new()));
    select(&mut ui, &mut m, "abs_toggle_list:pl_2");
    assert!(ui.abs.entry(&page.key()).is_none());
}

#[test]
fn without_wifi_a_list_is_not_changed() {
    let (mut ui, mut m) = picker();
    ui.wifi.status = WifiStatus::Disconnected;
    let effect = select(&mut ui, &mut m, "abs_toggle_list:pl_2");
    assert_eq!(effect, Effect::None);
    assert_eq!(ui.rows(&m, &[])[2].kind, RowKind::Check(false));
    let effect = select(&mut ui, &mut m, "abs_new_list");
    assert_eq!(effect, Effect::None);
    assert!(ui.keyboard.is_none());
}

#[test]
fn a_new_list_is_named_on_the_keyboard_and_made_with_the_book() {
    let (mut ui, mut m) = picker();
    select(&mut ui, &mut m, "abs_new_list");
    let keyboard = ui.keyboard.as_ref().expect("keyboard");
    assert_eq!(
        keyboard.purpose,
        Purpose::AudiobookshelfNewList {
            kind: AbsListKind::Playlist,
            item: "b1".into()
        }
    );
    // An empty name is not made.
    assert_eq!(ui.model_action(&mut m, Action::ContextMenu), Effect::None);
    assert!(ui.keyboard.is_some());

    ui.keyboard.as_mut().expect("keyboard").text = " Night drive ".into();
    let effect = ui.model_action(&mut m, Action::ContextMenu);
    assert_eq!(
        the_request(effect),
        Request::NewList {
            kind: AbsListKind::Playlist,
            library: "l1".into(),
            name: "Night drive".into(),
            item: "b1".into()
        }
    );
    assert!(ui.keyboard.is_none());
    // Back on the book's page.
    assert_eq!(m.screen, Screen::AudiobookshelfBook);
    assert!(ui.abs.entry(&AbsRead::Playlists.key()).is_none());
}

#[test]
fn the_collection_picker_asks_for_collections() {
    let (mut ui, mut m) = book_page();
    let key = ui
        .rows(&m, &[])
        .into_iter()
        .find(|r| r.label == "Add to Collection")
        .map(|r| r.key)
        .expect("row");
    let effect = select(&mut ui, &mut m, &key);
    assert_eq!(
        the_request(effect),
        Request::Browse {
            library: "l1".into(),
            read: AbsRead::Collections
        }
    );
    deliver(
        &mut ui,
        AbsRead::Collections,
        AbsData::Groups(vec![group("c1", "Favorites", &[])]),
    );
    let rows = ui.rows(&m, &[]);
    assert_eq!(rows[0].label, "New Collection");
    let effect = select(&mut ui, &mut m, "abs_toggle_list:c1");
    assert_eq!(
        the_request(effect),
        Request::AddToList {
            list: AbsListRef {
                kind: AbsListKind::Collection,
                id: "c1".into()
            },
            item: "b1".into()
        }
    );
}

fn list_page(read: AbsRead, books: Vec<AbsBook>) -> (Ui, AppModel) {
    let mut ui = ui();
    deliver(&mut ui, read.clone(), AbsData::Books(books));
    let mut m = at(Screen::AudiobookshelfRoot, "");
    Ui::go(
        &mut m,
        Screen::AudiobookshelfList,
        named(&read.key(), "Road trip"),
    );
    (ui, m)
}

#[test]
fn playing_from_book_details_preserves_playlist_order() {
    let (mut ui, mut m) = list_page(
        AbsRead::Playlist("pl_1".into()),
        vec![book_with("b1", false)],
    );
    Ui::go(
        &mut m,
        Screen::AudiobookshelfBook,
        named(&AbsRead::Book("b1".into()).key(), "One"),
    );
    assert!(matches!(
        ui.abs_play(&mut m, None, reborn_core::BookStart::Beginning),
        Effect::Audiobookshelf(Request::PlayFrom {
            start: reborn_core::BookStart::Beginning,
            ..
        })
    ));
}

#[test]
fn a_playlist_plays_from_its_first_book_not_finished() {
    let (mut ui, mut m) = list_page(
        AbsRead::Playlist("pl_1".into()),
        vec![
            book_with("b1", true),
            book_with("b2", false),
            book_with("b3", false),
        ],
    );
    let keys_now = keys(&ui, &m);
    assert_eq!(keys_now[0], "abs_play_list");
    assert_eq!(keys_now.len(), 4);
    let effect = select(&mut ui, &mut m, "abs_play_list");
    assert_eq!(m.screen, Screen::NowPlaying);
    assert_eq!(
        the_request(effect),
        Request::PlayFrom {
            start: reborn_core::BookStart::Resume,
            list: AbsListRef {
                kind: AbsListKind::Playlist,
                id: "pl_1".into()
            },
            item: "b2".into()
        }
    );
}

#[test]
fn a_collection_of_finished_books_plays_from_the_first() {
    let (mut ui, mut m) = list_page(
        AbsRead::Collection("c1".into()),
        vec![book_with("b1", true), book_with("b2", true)],
    );
    let effect = select(&mut ui, &mut m, "abs_play_list");
    assert_eq!(
        the_request(effect),
        Request::PlayFrom {
            start: reborn_core::BookStart::Resume,
            list: AbsListRef {
                kind: AbsListKind::Collection,
                id: "c1".into()
            },
            item: "b1".into()
        }
    );
}

#[test]
fn other_lists_of_books_have_no_play_row_and_a_list_needs_wifi_unless_downloaded() {
    let (ui, m) = list_page(AbsRead::Series("s1".into()), vec![book_with("b1", false)]);
    assert!(!keys(&ui, &m).contains(&"abs_play_list".to_owned()));

    let (mut ui, mut m) = list_page(
        AbsRead::Playlist("pl_1".into()),
        vec![book_with("b1", false)],
    );
    ui.wifi.status = WifiStatus::Disconnected;
    assert_eq!(select(&mut ui, &mut m, "abs_play_list"), Effect::None);
    assert_eq!(m.screen, Screen::AudiobookshelfList);
    ui.abs.set_downloads(AbsDownloads {
        ids: ["b1".to_owned()].into_iter().collect(),
        ..AbsDownloads::default()
    });
    assert!(matches!(
        select(&mut ui, &mut m, "abs_play_list"),
        Effect::Audiobookshelf(Request::PlayFrom { .. })
    ));
}

#[test]
fn a_pickers_filter_is_read_back_with_or_without_its_title() {
    let filter = "addto:collection:li_9\u{1f}Add to Collection";
    assert_eq!(
        crate::audiobookshelf_lists::addto(filter),
        Some((AbsListKind::Collection, "li_9".to_owned()))
    );
    assert_eq!(crate::audiobookshelf_lists::addto("playlist:pl_1"), None);
    assert_eq!(crate::audiobookshelf_lists::addto("addto:series:x"), None);
    assert_eq!(crate::audiobookshelf_lists::addto("addto:playlist:"), None);
}

#[test]
fn losing_wifi_while_naming_a_playlist_keeps_the_draft() {
    let (mut ui, mut m) = picker();
    select(&mut ui, &mut m, "abs_new_list");
    ui.keyboard.as_mut().unwrap().text = "History".into();
    ui.wifi.status = WifiStatus::Disconnected;
    assert_eq!(ui.model_action(&mut m, Action::ContextMenu), Effect::None);
    assert_eq!(ui.keyboard.as_ref().unwrap().text, "History");
}
