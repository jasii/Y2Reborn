//! Audiobookshelf library fixtures of the preview renderer: a small library of audiobooks with
//! covers painted from their ids, and the pages, loading and error states that show it.
use super::Setup;
use reborn_core::{AbsRead, AbsSort, AppModel, Screen};
use reborn_ui::audiobookshelf_browse::{
    cover_address, named, AbsAuthor, AbsAuthorPage, AbsBook, AbsBookPage, AbsBrowse, AbsChapter,
    AbsData, AbsDelivered, AbsEpisode, AbsFound, AbsGroup, AbsLibrary, AbsName, AbsProgress,
    AbsSeries, CONTINUE_LISTENING, OFFLINE,
};
use reborn_ui::Ui;

const BOOKS: [(&str, &str, &str, &str, u32, u8); 6] = [
    (
        "b1",
        "The Hobbit",
        "J. R. R. Tolkien",
        "Rob Inglis",
        11 * 3600,
        45,
    ),
    (
        "b2",
        "Dune",
        "Frank Herbert",
        "Scott Brick",
        21 * 3600 + 1800,
        0,
    ),
    ("b3", "Momo", "Michael Ende", "Anja Taube", 9 * 3600, 100),
    (
        "b4",
        "A Wizard of Earthsea",
        "Ursula K. Le Guin",
        "Rob Inglis",
        7 * 3600,
        12,
    ),
    (
        "b5",
        "The Fellowship of the Ring",
        "J. R. R. Tolkien",
        "Rob Inglis",
        19 * 3600,
        70,
    ),
    (
        "b6",
        "Piranesi",
        "Susanna Clarke",
        "Chiwetel Ejiofor",
        10 * 3600 + 900,
        0,
    ),
];

fn book(n: usize) -> AbsBook {
    let (id, title, author, narrator, seconds, percent) = BOOKS[n];
    AbsBook {
        id: id.into(),
        title: title.into(),
        author: author.into(),
        narrator: narrator.into(),
        seconds,
        progress: (percent > 0).then(|| AbsProgress {
            id: format!("mp-{id}"),
            percent,
            seconds: seconds / 100 * u32::from(percent),
            finished: percent == 100,
            hidden: false,
            updated_ms: 0,
        }),
        ..AbsBook::default()
    }
}

fn shelf(ids: &[usize]) -> AbsData {
    AbsData::Books(ids.iter().map(|n| book(*n)).collect())
}

fn all_books() -> Vec<AbsBook> {
    let mut books: Vec<AbsBook> = (0..BOOKS.len()).map(book).collect();
    books.sort_by_key(|b| b.title.to_lowercase());
    books
}

/// The pages the fixtures show, as the server would have answered them.
pub fn library() -> AbsBrowse {
    let mut abs = AbsBrowse::default();
    abs.set_libraries(vec![
        AbsLibrary {
            id: "l1".into(),
            name: "Audiobooks".into(),
            podcasts: false,
        },
        AbsLibrary {
            id: "l2".into(),
            name: "Podcasts".into(),
            podcasts: true,
        },
    ]);
    let mut put = |read: AbsRead, data: AbsData| {
        abs.apply(AbsDelivered {
            read,
            data,
            more: false,
            next: 0,
        })
    };
    put(AbsRead::Shelf(CONTINUE_LISTENING.into()), shelf(&[0, 4, 3]));
    put(AbsRead::Shelf("recently-added".into()), shelf(&[5, 1, 2]));
    put(
        AbsRead::Books {
            collapse_series: false,
            sort: AbsSort::Title,
            offset: 0,
        },
        AbsData::Books(all_books()),
    );
    put(
        AbsRead::Authors,
        AbsData::Authors(
            [
                ("a1", "J. R. R. Tolkien", 2),
                ("a2", "Frank Herbert", 1),
                ("a3", "Michael Ende", 1),
            ]
            .map(|(id, name, books)| AbsAuthor {
                id: id.into(),
                name: name.into(),
                books,
            })
            .to_vec(),
        ),
    );
    put(
        AbsRead::Narrators,
        AbsData::Narrators(vec![
            AbsName {
                name: "Rob Inglis".into(),
                books: 3,
            },
            AbsName {
                name: "Scott Brick".into(),
                books: 1,
            },
        ]),
    );
    put(
        AbsRead::SeriesList,
        AbsData::Series(vec![AbsSeries {
            first_book: Some("b1".into()),
            id: "s1".into(),
            name: "The Lord of the Rings".into(),
            books: 3,
            seconds: 55 * 3600,
        }]),
    );
    put(
        AbsRead::Collections,
        AbsData::Groups(vec![AbsGroup {
            id: "c1".into(),
            name: "Road Trip".into(),
            books: 4,
            seconds: 40 * 3600,
            members: Vec::new(),
        }]),
    );
    let mut ring = book(4);
    ring.series = "The Lord of the Rings".into();
    ring.sequence = "1".into();
    let mut hobbit = book(0);
    hobbit.series = "The Lord of the Rings".into();
    hobbit.sequence = "0.5".into();
    put(
        AbsRead::Series("s1".into()),
        AbsData::Books(vec![hobbit, ring]),
    );
    put(
        AbsRead::Author("a1".into()),
        AbsData::Author(AbsAuthorPage {
            series: vec![AbsSeries {
                first_book: Some("b1".into()),
                id: "s1".into(),
                name: "The Lord of the Rings".into(),
                books: 3,
                seconds: 55 * 3600,
            }],
            books: vec![book(0), book(4)],
        }),
    );
    let mut page = book(0);
    page.series = "The Lord of the Rings".into();
    page.sequence = "0.5".into();
    put(
        AbsRead::Book("b1".into()),
        AbsData::Book(Box::new(AbsBookPage {
            book: page,
            subtitle: "There and Back Again".into(),
            author_id: None,
            series_id: None,
            chapters: (0..12)
                .map(|n| AbsChapter {
                    title: format!("Chapter {}: {}", n + 1, CHAPTERS[n as usize]),
                    start: n * 3300,
                    end: (n + 1) * 3300,
                })
                .collect(),
        })),
    );
    put(
        AbsRead::Search("tolkien".into()),
        AbsData::Found(AbsFound {
            books: vec![book(0), book(4)],
            authors: vec![AbsAuthor {
                id: "a1".into(),
                name: "J. R. R. Tolkien".into(),
                books: 2,
            }],
            series: vec![AbsSeries {
                first_book: Some("b1".into()),
                id: "s1".into(),
                name: "The Lord of the Rings".into(),
                books: 3,
                seconds: 55 * 3600,
            }],
            ..AbsFound::default()
        }),
    );
    put(
        AbsRead::Episodes,
        AbsData::Episodes(vec![AbsEpisode {
            id: "e1".into(),
            show_id: "p1".into(),
            title: "The Long Way Round".into(),
            show: "Slow Radio".into(),
            seconds: 2700,
            published: Some(1_796_000_000),
            progress: None,
        }]),
    );
    abs.fail(
        &AbsRead::Author("failed".into()),
        "The server did not answer in time.".into(),
    );
    abs.fail(&AbsRead::Author("offline".into()), OFFLINE.into());
    abs.asking(&AbsRead::Author("loading".into()));
    abs
}

const CHAPTERS: [&str; 12] = [
    "An Unexpected Party",
    "Roast Mutton",
    "A Short Rest",
    "Over Hill and Under Hill",
    "Riddles in the Dark",
    "Out of the Frying-Pan",
    "Queer Lodgings",
    "Flies and Spiders",
    "Barrels Out of Bond",
    "A Warm Welcome",
    "On the Doorstep",
    "Inside Information",
];

/// The cover thumbnails the fixtures show.
pub fn cover_keys() -> Vec<u64> {
    (1..=BOOKS.len())
        .map(|n| cover_address(&format!("item:b{n}")).0)
        .chain((1..=3).map(|n| cover_address(&format!("author:a{n}")).0))
        .collect()
}

fn on(ui: &mut Ui, _: &mut AppModel) {
    ui.audiobookshelf.signed_in = true;
    ui.abs = library();
}

fn case(
    name: &'static str,
    m: AppModel,
    setup: impl Fn(&mut Ui, &mut AppModel) + 'static,
) -> (&'static str, AppModel, Setup) {
    (name, m, Box::new(setup))
}

/// Home's entry, each page, and the loading, error and offline states.
pub fn cases(
    at: fn(Screen, &str) -> AppModel,
    home_focus: fn(&Ui, &mut AppModel, &str),
) -> Vec<(&'static str, AppModel, Setup)> {
    let list = |read: &AbsRead, name: &str| named(&read.key(), name);
    let by_title = AbsRead::Books {
        collapse_series: false,
        sort: AbsSort::Title,
        offset: 0,
    };
    vec![
        case(
            "96a-audiobookshelf-home",
            at(Screen::Home, ""),
            move |ui, m| {
                on(ui, m);
                home_focus(ui, m, reborn_core::AUDIOBOOKSHELF_PLACE);
            },
        ),
        case(
            "96b-audiobookshelf-root",
            at(Screen::AudiobookshelfRoot, ""),
            on,
        ),
        case(
            "96c-audiobookshelf-not-signed-in",
            at(Screen::AudiobookshelfRoot, ""),
            |_, _| {},
        ),
        case(
            "96d-audiobookshelf-continue",
            at(
                Screen::AudiobookshelfList,
                &list(
                    &AbsRead::Shelf(CONTINUE_LISTENING.into()),
                    "Continue Listening",
                ),
            ),
            on,
        ),
        case(
            "96e-audiobookshelf-books",
            at(
                Screen::AudiobookshelfList,
                &list(&by_title, "Books by Title"),
            ),
            |ui, m| {
                on(ui, m);
                m.navigation.focus = 2;
            },
        ),
        case(
            "96f-audiobookshelf-book",
            at(
                Screen::AudiobookshelfBook,
                &list(&AbsRead::Book("b1".into()), "The Hobbit"),
            ),
            on,
        ),
        case(
            "96g-audiobookshelf-chapters",
            at(
                Screen::AudiobookshelfChapters,
                &list(&AbsRead::Book("b1".into()), "The Hobbit"),
            ),
            |ui, m| {
                on(ui, m);
                m.navigation.focus = 4;
            },
        ),
        case(
            "96h-audiobookshelf-authors",
            at(
                Screen::AudiobookshelfList,
                &list(&AbsRead::Authors, "Authors"),
            ),
            on,
        ),
        case(
            "96i-audiobookshelf-author",
            at(
                Screen::AudiobookshelfList,
                &list(&AbsRead::Author("a1".into()), "J. R. R. Tolkien"),
            ),
            on,
        ),
        case(
            "96j-audiobookshelf-series",
            at(
                Screen::AudiobookshelfList,
                &list(&AbsRead::Series("s1".into()), "The Lord of the Rings"),
            ),
            on,
        ),
        case(
            "96k-audiobookshelf-search",
            at(Screen::AudiobookshelfSearch, "tolkien"),
            |ui, m| {
                on(ui, m);
                m.navigation.focus = 2;
            },
        ),
        case(
            "96l-audiobookshelf-loading",
            at(
                Screen::AudiobookshelfList,
                &list(&AbsRead::Author("loading".into()), "Someone"),
            ),
            on,
        ),
        case(
            "96m-audiobookshelf-error",
            at(
                Screen::AudiobookshelfList,
                &list(&AbsRead::Author("failed".into()), "Someone"),
            ),
            on,
        ),
        case(
            "96n-audiobookshelf-offline",
            at(
                Screen::AudiobookshelfList,
                &list(&AbsRead::Author("offline".into()), "Someone"),
            ),
            on,
        ),
        case(
            "96o-audiobookshelf-libraries",
            at(Screen::AudiobookshelfList, "libraries"),
            on,
        ),
        case(
            "96p-audiobookshelf-book-menu",
            at(
                Screen::AudiobookshelfList,
                &list(
                    &AbsRead::Shelf(CONTINUE_LISTENING.into()),
                    "Continue Listening",
                ),
            ),
            |ui, m| {
                on(ui, m);
                ui.model_action(m, reborn_core::Action::ContextMenu);
            },
        ),
    ]
}
