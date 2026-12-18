//! The Audiobookshelf browse pages: Home's entry, the root, lists, a book's page, search,
//! paging, finished marks and Continue Listening.
use crate::audiobookshelf_browse::*;
use crate::*;
use reborn_core::{
    AbsSort, Accounts, AudiobookshelfRequest as Request, BookStart, Settings, AUDIOBOOKSHELF_PLACE,
};

fn at(screen: Screen, filter: &str) -> AppModel {
    let mut m = AppModel {
        screen,
        ..Default::default()
    };
    m.navigation.filter = filter.into();
    m
}

fn rows(ui: &Ui, m: &AppModel) -> Vec<Item> {
    ui.rows(m, &[])
}

fn keys(ui: &Ui, m: &AppModel) -> Vec<String> {
    rows(ui, m).into_iter().map(|r| r.key).collect()
}

fn labels(ui: &Ui, m: &AppModel) -> Vec<String> {
    rows(ui, m).into_iter().map(|r| r.label).collect()
}

fn select(ui: &mut Ui, m: &mut AppModel, key: &str) -> Effect {
    let at = rows(ui, m)
        .iter()
        .position(|r| r.key == key)
        .unwrap_or_else(|| panic!("{key} is not on {:?}: {:?}", m.screen, keys(ui, m)));
    m.navigation.focus = at;
    ui.model_action(m, Action::Select)
}

fn library(id: &str, name: &str, podcasts: bool) -> AbsLibrary {
    AbsLibrary {
        id: id.into(),
        name: name.into(),
        podcasts,
    }
}

fn signed_in(libraries: Vec<AbsLibrary>) -> Ui {
    let mut ui = Ui::default();
    ui.audiobookshelf.signed_in = true;
    ui.abs.set_libraries(libraries);
    ui
}

fn book(id: &str, title: &str, percent: u8) -> AbsBook {
    AbsBook {
        id: id.into(),
        title: title.into(),
        author: "Ann Author".into(),
        seconds: 7200,
        progress: (percent > 0).then(|| AbsProgress {
            id: format!("mp-{id}"),
            percent,
            seconds: u32::from(percent) * 72,
            ..AbsProgress::default()
        }),
        ..AbsBook::default()
    }
}

fn deliver(ui: &mut Ui, read: AbsRead, data: AbsData, more: bool, next: u32) {
    ui.abs.apply(AbsDelivered {
        read,
        data,
        more,
        next,
    });
}

fn books_list(sort: AbsSort) -> AbsRead {
    AbsRead::Books {
        collapse_series: false,
        sort,
        offset: 0,
    }
}

fn the_request(effect: Effect) -> Request {
    match effect {
        Effect::Audiobookshelf(request) => request,
        other => panic!("expected an Audiobookshelf request, got {other:?}"),
    }
}

#[test]
fn home_lists_audiobookshelf_for_its_own_account_and_not_when_taken_off() {
    let mut settings = Settings::default();
    let with = |settings: &Settings, accounts: Accounts| -> Vec<String> {
        pages::home_rows(settings, (false, false), accounts)
            .into_iter()
            .map(|r| r.key)
            .collect()
    };
    let signed = Accounts {
        audiobookshelf: true,
        ..Accounts::default()
    };
    assert!(!with(&settings, Accounts::default()).contains(&AUDIOBOOKSHELF_PLACE.to_owned()));
    assert!(with(&settings, signed).contains(&AUDIOBOOKSHELF_PLACE.to_owned()));
    settings.home_hidden.push(AUDIOBOOKSHELF_PLACE.to_owned());
    assert!(!with(&settings, signed).contains(&AUDIOBOOKSHELF_PLACE.to_owned()));
}

#[test]
fn the_home_menu_says_audiobookshelf_waits_for_an_account() {
    let mut ui = Ui::default();
    let m = at(Screen::HomeMenu, "");
    let note = |ui: &Ui| {
        rows(ui, &m)
            .into_iter()
            .find(|r| r.key == format!("home_show:{AUDIOBOOKSHELF_PLACE}"))
            .expect("a switch for Audiobookshelf")
            .secondary
    };
    assert_eq!(note(&ui), "Not signed in");
    ui.audiobookshelf.signed_in = true;
    assert_eq!(note(&ui), "");
}

#[test]
fn selecting_the_home_entry_opens_the_root() {
    let mut ui = signed_in(vec![library("l1", "Books", false)]);
    let mut m = at(Screen::Home, "");
    m.settings.home_hidden.clear();
    select(&mut ui, &mut m, AUDIOBOOKSHELF_PLACE);
    assert_eq!(m.screen, Screen::AudiobookshelfRoot);
}

#[test]
fn a_book_library_root_lists_the_shelves_and_the_lists() {
    let mut ui = signed_in(vec![library("l1", "Books", false)]);
    let m = at(Screen::AudiobookshelfRoot, "");
    assert_eq!(labels(&ui, &m)[..2], ["Continue Listening", "Books"]);
    ui.wifi.status = WifiStatus::Connected("home".into());
    assert_eq!(
        labels(&ui, &m),
        [
            "Continue Listening",
            "Books",
            "Series",
            "Authors",
            "Downloaded",
            "Search",
            "Collections",
            "Playlists",
            "Discover",
            "Statistics",
            "Customize",
        ]
    );
}

#[test]
fn a_podcast_library_root_lists_podcasts_and_latest_episodes() {
    let mut ui = signed_in(vec![library("l2", "Shows", true)]);
    ui.wifi.status = WifiStatus::Connected("Home".into());
    let m = at(Screen::AudiobookshelfRoot, "");
    assert_eq!(
        labels(&ui, &m),
        [
            "Podcasts",
            "Latest Episodes",
            "Downloaded",
            "Statistics",
            "Search",
            "Customize"
        ]
    );
    ui.audiobookshelf.downloaded_only = true;
    assert_eq!(labels(&ui, &m), ["Downloaded"]);
    ui.audiobookshelf.downloaded_only = false;
    ui.wifi.status = WifiStatus::Disconnected;
    assert_eq!(labels(&ui, &m), ["Downloaded"]);
}

#[test]
fn a_second_library_adds_a_switcher_that_changes_the_pages() {
    let mut ui = signed_in(vec![
        library("l1", "Books", false),
        library("l2", "Shows", true),
    ]);
    let mut m = at(Screen::AudiobookshelfRoot, "");
    assert!(labels(&ui, &m).iter().any(|s| s == "Library"));
    select(&mut ui, &mut m, "abs_libraries");
    assert_eq!(m.screen, Screen::AudiobookshelfList);
    assert_eq!(keys(&ui, &m), ["abs_pick:l1", "abs_pick:l2"]);
    select(&mut ui, &mut m, "abs_pick:l2");
    assert_eq!(m.screen, Screen::AudiobookshelfRoot);
    assert_eq!(labels(&ui, &m)[0], "Downloaded");
    ui.wifi.status = WifiStatus::Connected("Home".into());
    assert_eq!(labels(&ui, &m)[0], "Podcasts");
}

#[test]
fn without_a_library_the_root_points_at_settings() {
    let mut ui = Ui::default();
    ui.audiobookshelf.signed_in = true;
    let m = at(Screen::AudiobookshelfRoot, "");
    assert_eq!(keys(&ui, &m), ["abs_settings"]);
    let ui = Ui::default();
    assert_eq!(keys(&ui, &m), ["abs_settings"]);
}

#[test]
fn opening_a_list_asks_the_server_and_shows_loading_then_the_rows() {
    let mut ui = signed_in(vec![library("l1", "Books", false)]);
    let mut m = at(Screen::AudiobookshelfRoot, "");
    let key = format!("abs_list:{}", continue_listening_filter_for_test());
    let request = the_request(select(&mut ui, &mut m, &key));
    let read = AbsRead::Shelf(CONTINUE_LISTENING.into());
    assert_eq!(
        request,
        Request::Browse {
            library: "l1".into(),
            read: read.clone()
        }
    );
    assert_eq!(m.screen, Screen::AudiobookshelfList);
    let page = crate::pages::page(&ui, &m, &[]);
    assert_eq!(page.hero.expect("loading").title, "Loading…");
    deliver(
        &mut ui,
        read,
        AbsData::Books(vec![book("b1", "The Hobbit", 45)]),
        false,
        1,
    );
    let items = rows(&ui, &m);
    assert_eq!(items[0].label, "The Hobbit");
    assert!(items[0].secondary.contains("Ann Author"), "{:?}", items[0]);
    assert!(
        items[0].secondary.contains("1 h 6 min left"),
        "{:?}",
        items[0]
    );
    assert!(items[0].secondary.contains("45%"), "{:?}", items[0]);
}

fn continue_listening_filter_for_test() -> String {
    crate::audiobookshelf_select::continue_listening_filter()
}

#[test]
fn a_failed_read_says_why_and_offers_a_retry_or_wi_fi() {
    let mut ui = signed_in(vec![library("l1", "Books", false)]);
    let mut m = at(Screen::AudiobookshelfRoot, "");
    let filter = continue_listening_filter_for_test();
    select(&mut ui, &mut m, &format!("abs_list:{filter}"));
    let read = AbsRead::Shelf(CONTINUE_LISTENING.into());
    ui.abs.fail(&read, "The server said no".into());
    let page = crate::pages::page(&ui, &m, &[]);
    assert_eq!(
        page.hero.as_ref().expect("failed").body,
        "The server said no"
    );
    assert_eq!(keys(&ui, &m), ["abs_retry"]);
    let again = the_request(select(&mut ui, &mut m, "abs_retry"));
    assert!(matches!(again, Request::Browse { .. }));
    ui.abs.fail(&read, OFFLINE.into());
    assert_eq!(keys(&ui, &m), ["abs_retry", "abs_wifi"]);
    assert!(ui.abs_resume_online(&m).is_none());
    let retry = the_request(select(&mut ui, &mut m, "abs_retry"));
    assert_eq!(retry, again);
}

#[test]
fn offline_listening_keeps_downloads_during_one_reconnect_refresh() {
    let mut ui = signed_in(vec![library("l1", "Books", false)]);
    let read = AbsRead::Shelf(CONTINUE_LISTENING.into());
    let m = at(
        Screen::AudiobookshelfList,
        &continue_listening_filter_for_test(),
    );
    deliver(
        &mut ui,
        read.clone(),
        AbsData::Books(vec![book("b1", "The Hobbit", 45)]),
        false,
        1,
    );
    ui.abs.refresh_on_connect(&read);
    assert!(ui.abs_resume_online(&m).is_none());
    ui.wifi.status = WifiStatus::Connected("home".into());
    assert_eq!(ui.abs_resume_online(&m), Some(("l1".into(), read)));
    assert!(ui.abs_resume_online(&m).is_none());
    assert_eq!(rows(&ui, &m)[0].label, "The Hobbit");
}

#[test]
fn offline_books_resume_once_when_visible_on_wifi() {
    for status in [
        WifiStatus::Connected("home".into()),
        WifiStatus::NoInternet("home".into()),
    ] {
        let mut ui = signed_in(vec![library("l1", "Books", false)]);
        let read = AbsRead::Books {
            collapse_series: false,
            sort: AbsSort::Title,
            offset: 0,
        };
        let m = at(Screen::AudiobookshelfList, &named(&read.key(), "Books"));
        ui.abs.fail(&read, OFFLINE.into());
        assert!(ui.abs_resume_online(&m).is_none());
        ui.wifi.status = status;
        assert!(ui.abs_resume_online(&at(Screen::Wifi, "")).is_none());
        assert_eq!(ui.abs_resume_online(&m), Some(("l1".into(), read.clone())));
        assert!(keys(&ui, &m).is_empty());
        assert!(ui.abs_resume_online(&m).is_none());
        ui.abs.fail(&read, "Invalid credentials".into());
        assert!(ui.abs_resume_online(&m).is_none());
    }
}

#[test]
fn a_book_list_has_sorts_and_reads_in_batches_as_the_listener_nears_the_end() {
    let mut ui = signed_in(vec![library("l1", "Books", false)]);
    let mut m = at(Screen::AudiobookshelfRoot, "");
    ui.wifi.status = WifiStatus::Connected("home".into());
    assert_eq!(
        ui.sort_menu(&m, "abs_sorts")
            .unwrap()
            .iter()
            .map(|r| r.label.as_str())
            .collect::<Vec<_>>(),
        [
            "Title",
            "Author",
            "Recently Added",
            "Longest First",
            "Collapse Series"
        ]
    );
    ui.audiobookshelf.collapse_series = false;
    select(&mut ui, &mut m, "abs_sorts");
    let by_title = AbsRead::Books {
        collapse_series: false,
        sort: AbsSort::Title,
        offset: 0,
    };
    assert_eq!(ui.abs_read(&m), Some(by_title.clone()));
    let books: Vec<AbsBook> = (0..30)
        .map(|n| book(&format!("b{n}"), &format!("Book {n:02}"), 0))
        .collect();
    deliver(&mut ui, by_title.clone(), AbsData::Books(books), true, 30);
    m.navigation.focus = 25;
    let more = ui.abs_paging(&m).expect("the next batch is asked for");
    assert_eq!(
        the_request(more),
        Request::Browse {
            library: "l1".into(),
            read: AbsRead::Books {
                collapse_series: false,
                sort: AbsSort::Title,
                offset: 30
            }
        }
    );
    assert!(ui.abs_paging(&m).is_none(), "one batch at a time");
    let next = by_title.at(30);
    ui.abs.fail(&next, OFFLINE.into());
    ui.wifi.status = WifiStatus::Connected("home".into());
    assert_eq!(ui.abs_resume_online(&m), Some(("l1".into(), next)));
    assert!(ui.abs_paging(&m).is_none());
    let rest: Vec<AbsBook> = (28..40)
        .map(|n| book(&format!("b{n}"), &format!("Book {n:02}"), 0))
        .collect();
    deliver(
        &mut ui,
        AbsRead::Books {
            collapse_series: false,
            sort: AbsSort::Title,
            offset: 30,
        },
        AbsData::Books(rest),
        false,
        42,
    );
    assert_eq!(rows(&ui, &m).len(), 40, "a book sent twice is listed once");
}

#[test]
fn a_book_page_shows_the_progress_line_chapters_and_the_finished_mark() {
    let mut ui = signed_in(vec![library("l1", "Books", false)]);
    let page = AbsBookPage {
        book: book("b1", "The Hobbit", 45),
        subtitle: String::new(),
        author_id: None,
        series_id: None,
        chapters: (0..12)
            .map(|n| AbsChapter {
                title: format!("Chapter {}", n + 1),
                start: n * 600,
                end: (n + 1) * 600,
            })
            .collect(),
    };
    assert_eq!(page.progress_line(), "Chapter 6 of 12 \u{b7} 45 %");
    let mut m = at(Screen::AudiobookshelfRoot, "");
    let read = AbsRead::Book("b1".into());
    let filter = named(&read.key(), "The Hobbit");
    ui.abs.asking(&read);
    deliver(
        &mut ui,
        read.clone(),
        AbsData::Book(Box::new(page)),
        false,
        0,
    );
    Ui::go(&mut m, Screen::AudiobookshelfBook, filter);
    let keys_now = keys(&ui, &m);
    assert!(
        keys_now.contains(&"abs_chapters".to_owned()),
        "{keys_now:?}"
    );
    assert!(keys_now.contains(&"abs_finish".to_owned()), "{keys_now:?}");
    assert!(keys_now.contains(&"abs_hide".to_owned()), "{keys_now:?}");

    let effect = select(&mut ui, &mut m, "abs_finish");
    assert_eq!(
        the_request(effect),
        Request::SetFinished {
            item: "b1".into(),
            finished: true
        }
    );
    let keys_now = keys(&ui, &m);
    assert!(
        keys_now.contains(&"abs_unfinish".to_owned()),
        "{keys_now:?}"
    );
    assert!(!keys_now.contains(&"abs_hide".to_owned()), "{keys_now:?}");
    assert_eq!(
        ui.abs.book_page("b1").map(AbsBookPage::progress_line),
        Some("Finished".to_owned())
    );

    let effect = select(&mut ui, &mut m, "abs_unfinish");
    assert_eq!(
        the_request(effect),
        Request::SetFinished {
            item: "b1".into(),
            finished: false
        }
    );
}

#[test]
fn the_chapter_list_marks_the_chapter_the_listener_is_in() {
    let mut ui = signed_in(vec![library("l1", "Books", false)]);
    let page = AbsBookPage {
        book: book("b1", "The Hobbit", 45),
        subtitle: String::new(),
        author_id: None,
        series_id: None,
        chapters: (0..4)
            .map(|n| AbsChapter {
                title: format!("Part {}", n + 1),
                start: n * 2000,
                end: (n + 1) * 2000,
            })
            .collect(),
    };
    let read = AbsRead::Book("b1".into());
    deliver(
        &mut ui,
        read.clone(),
        AbsData::Book(Box::new(page)),
        false,
        0,
    );
    let m = at(Screen::AudiobookshelfChapters, &read.key());
    let items = rows(&ui, &m);
    assert_eq!(items.len(), 4);
    let current: Vec<bool> = items
        .iter()
        .map(|r| matches!(r.kind, RowKind::Check(true)))
        .collect();
    assert_eq!(current, [false, true, false, false]);
}

#[test]
fn removing_a_book_from_continue_listening_drops_its_row_and_tells_the_server() {
    let mut ui = signed_in(vec![library("l1", "Books", false)]);
    let shelf = AbsRead::Shelf(CONTINUE_LISTENING.into());
    deliver(
        &mut ui,
        shelf.clone(),
        AbsData::Books(vec![book("b1", "One", 20), book("b2", "Two", 60)]),
        false,
        2,
    );
    let key = crate::audiobookshelf_select::book_key(&book("b1", "One", 20));
    assert!(ui
        .abs_context_rows(&key)
        .iter()
        .any(|r| r.key == "abs_hide"));
    let mut m = at(Screen::AudiobookshelfList, &shelf.key());
    let effect = ui.abs_context_action(&mut m, &key, "abs_hide");
    assert_eq!(
        the_request(effect),
        Request::HideFromContinue {
            progress: "mp-b1".into()
        }
    );
    assert_eq!(labels(&ui, &m), ["Two"]);
}

#[test]
fn the_row_menu_of_a_finished_book_offers_not_finished_and_no_removal() {
    let mut ui = signed_in(vec![library("l1", "Books", false)]);
    let mut done = book("b1", "One", 100);
    done.progress.as_mut().expect("progress").finished = true;
    deliver(
        &mut ui,
        books_list(AbsSort::Title),
        AbsData::Books(vec![done.clone()]),
        false,
        1,
    );
    let key = crate::audiobookshelf_select::book_key(&done);
    let menu: Vec<String> = ui
        .abs_context_rows(&key)
        .into_iter()
        .map(|r| r.key)
        .collect();
    assert_eq!(
        menu,
        [
            "abs_play",
            "abs_restart",
            "abs_chapters",
            "abs_sleep",
            "abs_download",
            "abs_unfinish"
        ]
    );
}

#[test]
fn search_types_on_the_keyboard_then_lists_what_was_found() {
    let mut ui = signed_in(vec![library("l1", "Books", false)]);
    let mut m = at(Screen::AudiobookshelfRoot, "");
    select(&mut ui, &mut m, "abs_search");
    assert!(ui.keyboard.is_some());
    ui.keyboard.as_mut().expect("keyboard").text = "hobbit".into();
    let effect = ui.model_action(&mut m, Action::ContextMenu);
    assert_eq!(m.screen, Screen::AudiobookshelfSearch);
    assert_eq!(
        the_request(effect),
        Request::Browse {
            library: "l1".into(),
            read: AbsRead::Search("hobbit".into())
        }
    );
    deliver(
        &mut ui,
        AbsRead::Search("hobbit".into()),
        AbsData::Found(AbsFound {
            books: vec![book("b1", "The Hobbit", 0)],
            authors: vec![AbsAuthor {
                id: "a1".into(),
                name: "J. R. R. Tolkien".into(),
                books: 3,
            }],
            ..AbsFound::default()
        }),
        false,
        0,
    );
    let all = labels(&ui, &m);
    assert!(all.contains(&"The Hobbit".to_owned()), "{all:?}");
    assert!(all.contains(&"J. R. R. Tolkien".to_owned()), "{all:?}");
}

#[test]
fn a_search_with_no_match_says_so() {
    let mut ui = signed_in(vec![library("l1", "Books", false)]);
    deliver(
        &mut ui,
        AbsRead::Search("zzz".into()),
        AbsData::Found(AbsFound::default()),
        false,
        0,
    );
    let m = at(Screen::AudiobookshelfSearch, "zzz");
    let page = crate::pages::page(&ui, &m, &[]);
    assert!(page.hero.is_some(), "an empty result has a message");
}

#[test]
fn a_series_page_lists_the_books_with_their_numbers() {
    let mut ui = signed_in(vec![library("l1", "Books", false)]);
    let read = AbsRead::Series("s1".into());
    let mut first = book("b1", "Fellowship", 0);
    first.sequence = "1".into();
    deliver(&mut ui, read.clone(), AbsData::Books(vec![first]), false, 1);
    let m = at(Screen::AudiobookshelfList, &named(&read.key(), "Rings"));
    assert!(rows(&ui, &m)[0].secondary.starts_with("#1"));
    assert_eq!(title_of(&m), "Rings");
}

fn title_of(m: &AppModel) -> String {
    crate::audiobookshelf_select::title(m)
}

#[test]
fn an_author_page_lists_series_then_books() {
    let mut ui = signed_in(vec![library("l1", "Books", false)]);
    let read = AbsRead::Author("a1".into());
    deliver(
        &mut ui,
        read.clone(),
        AbsData::Author(AbsAuthorPage {
            series: vec![AbsSeries {
                first_book: Some("b1".into()),
                id: "s1".into(),
                name: "Rings".into(),
                books: 3,
                seconds: 3600,
            }],
            books: vec![book("b1", "The Hobbit", 0)],
        }),
        false,
        0,
    );
    let m = at(Screen::AudiobookshelfList, &named(&read.key(), "Tolkien"));
    let all = labels(&ui, &m);
    assert_eq!(all, ["Series", "Rings", "Books", "The Hobbit"]);
}

#[test]
fn a_finished_book_reads_finished_and_a_downloaded_one_is_marked() {
    let mut ui = signed_in(vec![library("l1", "Books", false)]);
    let downloaded = book("b1", "On the Player", 0);
    ui.abs.set_downloads(AbsDownloads {
        ids: ["b1".to_owned()].into(),
        ..AbsDownloads::default()
    });
    let read = books_list(AbsSort::Added);
    deliver(
        &mut ui,
        read.clone(),
        AbsData::Books(vec![downloaded]),
        false,
        1,
    );
    let m = at(Screen::AudiobookshelfList, &read.key());
    assert!(matches!(rows(&ui, &m)[0].kind, RowKind::Check(true)));
}

#[test]
fn title_jumps_follow_displayed_titles_across_batches() {
    let read = books_list(AbsSort::Title);
    let mut ui = signed_in(vec![library("l1", "Books", false)]);
    let mut m = at(Screen::AudiobookshelfList, &read.key());
    let books = |titles: &[&str]| {
        AbsData::Books(titles.iter().map(|title| book(title, title, 0)).collect())
    };
    let first = ["Alpha", "The Andromeda Strain", "Apple", "The Art Spirit"];
    let rest = ["An Unfortunate Something", "Bravo", "A Wizard", "Underlord"];
    deliver(&mut ui, read.clone(), books(&first), true, 4);
    deliver(&mut ui, read.at(4), books(&rest), false, 8);
    for cached in [false, true] {
        if cached {
            deliver(
                &mut ui,
                read.clone(),
                books(&[&first[..], &rest[..]].concat()),
                false,
                8,
            );
        }
        assert_eq!(
            labels(&ui, &m),
            [
                "Alpha",
                "Andromeda Strain, The",
                "Apple",
                "Art Spirit, The",
                "Bravo",
                "Underlord",
                "Unfortunate Something, An",
                "Wizard, A",
            ]
        );
        assert_eq!(
            ui.abs_rows(&m).unwrap().get(1).unwrap().label,
            "Andromeda Strain, The"
        );
        m.navigation.focus = 0;
        assert_eq!(ui.abs_letter(&m, 2), Some('A'));
        assert_eq!(ui.abs_letter_step(&m, true), Some(4));
        m.navigation.focus = 4;
        assert_eq!(ui.abs_letter_step(&m, false), Some(0));
        assert_eq!(ui.abs_letter(&m, 4), Some('B'));
        assert_eq!(ui.abs_letter(&m, 5), Some('U'));
    }
}

#[test]
fn letters_step_through_a_long_title_list() {
    let mut ui = signed_in(vec![library("l1", "Books", false)]);
    let read = books_list(AbsSort::Title);
    let titles = ["Alpha", "Apple", "Bravo", "Brick", "Charlie"];
    deliver(
        &mut ui,
        read.clone(),
        AbsData::Books(
            titles
                .iter()
                .enumerate()
                .map(|(n, t)| book(&format!("b{n}"), t, 0))
                .collect(),
        ),
        false,
        5,
    );
    let mut m = at(Screen::AudiobookshelfList, &read.key());
    m.navigation.focus = 0;
    assert_eq!(ui.abs_letter(&m, 0), Some('A'));
    assert_eq!(ui.abs_letter_step(&m, true), Some(2));
    m.navigation.focus = 3;
    assert_eq!(ui.abs_letter_step(&m, false), Some(2));
    m.navigation.focus = 2;
    assert_eq!(ui.abs_letter_step(&m, true), Some(4));
}

#[test]
fn row_covers_are_asked_for_by_their_address() {
    let (key, address) = cover_address("item:b1");
    assert_eq!(address, "audiobookshelf:item:b1");
    assert_eq!(key, reborn_core::logo_key(&address));
    let row = crate::audiobookshelf_select::book_key(&book("b1", "One", 0));
    assert_eq!(
        crate::audiobookshelf_select::cover_of_key(&row).as_deref(),
        Some("item:b1")
    );
}

#[test]
fn a_changed_library_list_forgets_the_pages() {
    let mut ui = signed_in(vec![library("l1", "Books", false)]);
    let read = books_list(AbsSort::Title);
    deliver(&mut ui, read.clone(), AbsData::Books(Vec::new()), false, 0);
    assert!(ui.abs.entry(&read.key()).is_some());
    ui.abs.set_libraries(vec![library("l9", "Other", false)]);
    assert!(ui.abs.entry(&read.key()).is_none());
}

#[test]
fn the_oldest_pages_are_dropped_past_the_limit() {
    let mut ui = signed_in(vec![library("l1", "Books", false)]);
    for n in 0..40 {
        deliver(
            &mut ui,
            AbsRead::Author(format!("a{n}")),
            AbsData::Books(Vec::new()),
            false,
            0,
        );
    }
    assert!(ui.abs.entry(&AbsRead::Author("a0".into()).key()).is_none());
    assert!(ui.abs.entry(&AbsRead::Author("a39".into()).key()).is_some());
}

#[test]
fn lengths_and_dates_read_plainly() {
    assert_eq!(hours(0), "");
    assert_eq!(hours(30), "30 s");
    assert_eq!(hours(45 * 60), "45 min");
    assert_eq!(hours(12 * 3600 + 5 * 60), "12 h 5 min");
    assert_eq!(hours(9 * 3600), "9 h");
    assert_eq!(clock(75), "1:15");
    assert_eq!(clock(3_725), "1:02:05");
    assert_eq!(date_text(0), "1970-01-01");
    assert_eq!(date_text(1_796_688_000), "2026-12-08");
}

fn book_page_of(book: AbsBook) -> (Ui, AppModel) {
    let mut ui = signed_in(vec![library("l1", "Books", false)]);
    let read = AbsRead::Book(book.id.clone());
    let filter = named(&read.key(), &book.title);
    let chapters = (0..3)
        .map(|n| AbsChapter {
            title: format!("Part {}", n + 1),
            start: n * 2400,
            end: (n + 1) * 2400,
        })
        .collect();
    let page = AbsBookPage {
        book,
        subtitle: String::new(),
        author_id: None,
        series_id: None,
        chapters,
    };
    deliver(&mut ui, read, AbsData::Book(Box::new(page)), false, 0);
    let mut m = at(Screen::AudiobookshelfRoot, "");
    Ui::go(&mut m, Screen::AudiobookshelfBook, filter);
    (ui, m)
}

#[test]
fn a_book_not_begun_offers_play_and_a_begun_one_continue_and_start_over() {
    let (ui, m) = book_page_of(book("b1", "New", 0));
    let keys_now = keys(&ui, &m);
    assert_eq!(&keys_now[..1], ["abs_play"], "{keys_now:?}");
    assert!(!keys_now.contains(&"abs_restart".to_owned()));
    assert_eq!(labels(&ui, &m)[0], "Play");

    let (ui, m) = book_page_of(book("b2", "Begun", 30));
    assert_eq!(&keys(&ui, &m)[..2], ["abs_play", "abs_restart"]);
    assert_eq!(&labels(&ui, &m)[..2], ["Continue", "Start Over"]);

    let mut done = book("b3", "Done", 100);
    done.progress.as_mut().expect("progress").finished = true;
    let (ui, m) = book_page_of(done);
    assert_eq!(&labels(&ui, &m)[..2], ["Play", "Start Over"]);
}

#[test]
fn play_and_start_over_play_the_book_from_the_player_and_open_now_playing() {
    let (mut ui, mut m) = book_page_of(book("b1", "Begun", 30));
    ui.wifi.status = WifiStatus::Connected("Home".into());
    let effect = select(&mut ui, &mut m, "abs_play");
    assert!(matches!(
        effect,
        Effect::PlayBook(ref key, BookStart::Resume) if key == "abs:b1"
    ));
    assert_eq!(m.screen, Screen::NowPlaying);

    let (mut ui, mut m) = book_page_of(book("b1", "Begun", 30));
    ui.wifi.status = WifiStatus::Connected("Home".into());
    let effect = select(&mut ui, &mut m, "abs_restart");
    assert!(matches!(
        effect,
        Effect::PlayBook(ref key, BookStart::Beginning) if key == "abs:b1"
    ));
}

#[test]
fn a_chapter_of_the_list_starts_the_book_there() {
    let (mut ui, mut m) = book_page_of(book("b1", "Begun", 30));
    ui.wifi.status = WifiStatus::Connected("Home".into());
    select(&mut ui, &mut m, "abs_chapters");
    assert_eq!(m.screen, Screen::AudiobookshelfChapters);
    let effect = select(&mut ui, &mut m, "abs_chapter:2");
    assert!(matches!(
        effect,
        Effect::PlayBook(ref key, BookStart::Chapter(2)) if key == "abs:b1"
    ));
    assert_eq!(m.screen, Screen::NowPlaying);
}

#[test]
fn playing_a_book_without_wi_fi_says_so_and_stays_on_the_page() {
    let (mut ui, mut m) = book_page_of(book("b1", "Begun", 30));
    let effect = select(&mut ui, &mut m, "abs_play");
    assert!(matches!(effect, Effect::None));
    assert_eq!(m.screen, Screen::AudiobookshelfBook);
    assert_eq!(ui.notice, OFFLINE);
}

#[test]
fn the_row_menu_of_a_book_plays_it_too() {
    let mut ui = signed_in(vec![library("l1", "Books", false)]);
    ui.wifi.status = WifiStatus::Connected("Home".into());
    let begun = book("b1", "One", 20);
    deliver(
        &mut ui,
        books_list(AbsSort::Title),
        AbsData::Books(vec![begun.clone()]),
        false,
        1,
    );
    let key = crate::audiobookshelf_select::book_key(&begun);
    let menu: Vec<String> = ui
        .abs_context_rows(&key)
        .into_iter()
        .map(|r| r.label)
        .collect();
    assert_eq!(&menu[..2], ["Continue", "Start Over"]);
    let mut m = at(
        Screen::AudiobookshelfList,
        &books_list(AbsSort::Title).key(),
    );
    let effect = ui.abs_context_action(&mut m, &key, "abs_restart");
    assert!(matches!(
        effect,
        Effect::PlayBook(ref id, BookStart::Beginning) if id == "abs:b1"
    ));
}

#[test]
fn deep_window_and_letter_runs_follow_appends_retries_and_replacements() {
    let mut ui = signed_in(vec![library("l1", "Books", false)]);
    let read = books_list(AbsSort::Title);
    let mut m = at(Screen::AudiobookshelfList, &named(&read.key(), "Books"));
    let books = (0..5000)
        .map(|i| book(&i.to_string(), &format!("Alpha {i}"), 10))
        .collect();
    deliver(&mut ui, read.clone(), AbsData::Books(books), true, 5000);
    let next = read.at(5000);
    ui.abs.asking(&next);
    assert_eq!(ui.row_count(&m, &[]), 5001);
    m.navigation.focus = 4999;
    assert_eq!(ui.abs_letter_step(&m, true), Some(4999));
    assert_eq!(ui.abs_letter(&m, 5000), None);
    let _ = ui.model_action(&mut m, Action::NavigateDown);
    assert_eq!(m.navigation.focus, 4999);
    ui.abs.fail(&next, OFFLINE.into());
    assert_eq!(ui.row_at(&m, &[], 5000).unwrap().key, "abs_more_retry");
    assert_eq!(ui.abs_rows(&m).unwrap().selectable(), 5001);
    deliver(
        &mut ui,
        next,
        AbsData::Books(vec![book("4999", "Alpha 4999", 0), book("z", "Zulu", 0)]),
        false,
        5002,
    );
    assert_eq!(ui.abs_letter_step(&m, true), Some(5000));
    assert_eq!(ui.abs_letter(&m, 5000), Some('Z'));
    assert_eq!(ui.visible_rows(&m, &[], 4995, 10), rows(&ui, &m)[4995..]);
    assert!(ui.row_at(&m, &[], 5001).is_none());
    deliver(
        &mut ui,
        read,
        AbsData::Books(vec![book("b", "Bravo", 0)]),
        false,
        1,
    );
    assert_eq!(ui.abs_letter(&m, 0), Some('B'));
    assert_eq!(ui.abs_letter(&m, 1), None);
}

#[test]
fn series_menu_displays_series_and_opens_their_books() {
    let mut ui = signed_in(vec![library("l1", "Books", false)]);
    let mut m = at(Screen::AudiobookshelfRoot, "");
    let key = rows(&ui, &m)
        .into_iter()
        .find(|r| r.label == "Series")
        .unwrap()
        .key;
    assert_eq!(
        the_request(select(&mut ui, &mut m, &key)),
        Request::Browse {
            library: "l1".into(),
            read: AbsRead::SeriesList,
        }
    );
    deliver(
        &mut ui,
        AbsRead::SeriesList,
        AbsData::Series(vec![AbsSeries {
            first_book: Some("b1".into()),
            id: "s1".into(),
            name: "Cradle".into(),
            books: 12,
            seconds: 0,
        }]),
        false,
        0,
    );
    let frame = ui.draw(&m, &[], true);
    assert!(crate::tests::drawn_text(&frame).contains("Cradle"));
    assert!(ui.take_wanted_logos().contains(&cover_address("item:b1")));
    let read = AbsRead::Series("s1".into());
    assert_eq!(
        the_request(ui.model_action(&mut m, Action::Select)),
        Request::Browse {
            library: "l1".into(),
            read: read.clone(),
        }
    );
    deliver(
        &mut ui,
        read,
        AbsData::Books(vec![book("b6", "Underlord", 10)]),
        false,
        1,
    );
    assert_eq!(labels(&ui, &m), ["Underlord"]);
}

#[test]
fn collapsed_series_is_one_indexed_row_that_opens_the_series() {
    let mut ui = signed_in(vec![library("l1", "Books", false)]);
    ui.audiobookshelf.collapse_series = true;
    let mut m = at(Screen::AudiobookshelfList, "sorts");
    let read = AbsRead::Books {
        sort: AbsSort::Title,
        offset: 0,
        collapse_series: true,
    };
    let effect = ui.model_action(&mut m, Action::Select);
    assert_eq!(
        the_request(effect),
        Request::Browse {
            library: "l1".into(),
            read: read.clone()
        }
    );
    let group = AbsBook {
        series_count: Some(12),
        first_book: Some("b1".into()),
        ..book("s1", "The Cradle", 0)
    };
    deliver(
        &mut ui,
        read.clone(),
        AbsData::Books(vec![group.clone()]),
        true,
        1,
    );
    deliver(
        &mut ui,
        read.at(1),
        AbsData::Books(vec![group, book("b2", "Dune", 0)]),
        false,
        3,
    );
    assert_eq!(ui.row_count(&m, &[]), 2);
    assert_eq!(ui.abs_rows(&m).unwrap().series_count(0), Some(12));
    assert_eq!(ui.abs_rows(&m).unwrap().series_count(1), None);
    assert_eq!(labels(&ui, &m), ["Cradle, The", "Dune"]);
    assert_eq!(ui.abs_letter_step(&m, true), Some(1));
    assert!(ui.abs.find_book("s1").is_none());
    assert!(ui.abs.entry(&books_list(AbsSort::Title).key()).is_none());
    assert!(keys(&ui, &m)[1].starts_with("abs_book:"));
    let frame = ui.draw(&m, &[], true);
    assert!(crate::tests::drawn_text(&frame).contains("Cradle, The"));
    assert!(ui.take_wanted_logos().contains(&cover_address("item:b1")));
    let effect = ui.model_action(&mut m, Action::Select);
    assert_eq!(
        the_request(effect),
        Request::Browse {
            library: "l1".into(),
            read: AbsRead::Series("s1".into())
        }
    );
    assert_eq!(title_of(&m), "The Cradle");
}

#[test]
fn saved_book_tracks_insertions_and_is_scoped_to_library() {
    let mut ui = signed_in(vec![library("a", "A", false), library("b", "B", false)]);
    let read = books_list(AbsSort::Title);
    let mut m = at(Screen::AudiobookshelfList, &read.key());
    let books = || AbsData::Books(vec![book("2", "Bravo", 0), book("3", "Charlie", 0)]);
    deliver(&mut ui, read.clone(), books(), false, 2);
    m.navigation.focus = 1;
    ui.normalize(&mut m, &[]);
    deliver(
        &mut ui,
        read.clone(),
        AbsData::Books(vec![
            book("1", "Alpha", 0),
            book("2", "Bravo", 0),
            book("3", "Charlie", 0),
        ]),
        false,
        3,
    );
    ui.normalize(&mut m, &[]);
    assert_eq!(m.navigation.focus, 2);
    Ui::home(&mut m);
    ui.normalize(&mut m, &[]);
    ui.abs.choose("b");
    deliver(&mut ui, read.clone(), books(), false, 2);
    Ui::go(&mut m, Screen::AudiobookshelfList, read.key());
    ui.normalize(&mut m, &[]);
    assert_eq!(m.navigation.focus, 0);
}

#[test]
fn continue_listening_keeps_the_cached_selection_during_a_failed_refresh() {
    let mut ui = signed_in(vec![library("l1", "Books", false)]);
    let mut m = at(
        Screen::AudiobookshelfList,
        &continue_listening_filter_for_test(),
    );
    let read = AbsRead::Shelf(CONTINUE_LISTENING.into());
    deliver(
        &mut ui,
        read.clone(),
        AbsData::Books(vec![book("b1", "First", 25), book("b2", "Second", 45)]),
        false,
        2,
    );
    m.navigation.focus = 1;
    let before = keys(&ui, &m);
    assert_eq!(before.len(), 2);
    ui.abs.asking(&read);
    assert_eq!(keys(&ui, &m), before);
    ui.abs.fail(&read, "Timed out".into());
    assert_eq!(keys(&ui, &m), before);
    assert_eq!(rows(&ui, &m)[m.navigation.focus].label, "Second");
}

#[test]
fn empty_book_search_leaves_pending_results_and_starts_fresh() {
    let mut ui = signed_in(vec![library("l1", "Books", false)]);
    let mut m = at(Screen::AudiobookshelfRoot, "");
    ui.abs_search(&mut m, "sf".into());
    select(&mut ui, &mut m, "abs_search_again");
    let keyboard = ui.keyboard.as_mut().expect("edit query");
    assert_eq!(keyboard.text, "sf");
    keyboard.text.clear();
    assert!(matches!(
        ui.model_action(&mut m, Action::ContextMenu),
        Effect::None
    ));
    assert_eq!(m.screen, Screen::AudiobookshelfRoot);
    select(&mut ui, &mut m, "abs_search");
    assert!(ui.keyboard.as_ref().unwrap().text.is_empty());
}

#[test]
fn library_search_offline_only_asks_for_downloaded_books() {
    let mut ui = signed_in(vec![library("l1", "Books", false)]);
    ui.jf.signed_in = true;
    ui.plex.signed_in = true;
    assert!(matches!(ui.search_remote("sf", 2), Effect::None));
    ui.abs.downloads.ids.insert("one".into());
    assert_eq!(
        the_request(ui.search_remote("sf", 2)),
        Request::Browse {
            library: "l1".into(),
            read: AbsRead::Search("sf".into()),
        }
    );
}
