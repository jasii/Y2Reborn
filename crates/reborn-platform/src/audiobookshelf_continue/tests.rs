use super::*;
use crate::audiobookshelf::{Media, Metadata, PlaylistItem, SeriesRef};
use crate::audiobookshelf_sync::Book;

fn book(id: &str, title: &str, series: Option<(&str, &str)>) -> LibraryItem {
    LibraryItem {
        id: id.into(),
        library_id: "lib".into(),
        media: Media {
            metadata: Metadata {
                title: title.into(),
                series: series
                    .map(|(s, n)| {
                        vec![SeriesRef {
                            id: s.into(),
                            name: s.into(),
                            sequence: Some(n.into()),
                        }]
                    })
                    .unwrap_or_default(),
                ..Metadata::default()
            },
            ..Media::default()
        },
        ..LibraryItem::default()
    }
}

fn playlist(id: &str, books: &[&LibraryItem]) -> Playlist {
    Playlist {
        id: id.into(),
        items: books
            .iter()
            .map(|b| PlaylistItem {
                library_item_id: b.id.clone(),
                library_item: (*b).clone(),
                ..PlaylistItem::default()
            })
            .collect(),
        ..Playlist::default()
    }
}

#[derive(Default)]
struct Server {
    items: Vec<LibraryItem>,
    playlists: Vec<Playlist>,
    collections: Vec<Collection>,
}

impl Source for Server {
    fn item(&self, id: &str) -> Result<LibraryItem, Error> {
        self.items
            .iter()
            .find(|b| b.id == id)
            .cloned()
            .ok_or(Error::NotFound)
    }

    fn series_books(&self, _: &str, series: &str) -> Result<Vec<LibraryItem>, Error> {
        Ok(self
            .items
            .iter()
            .filter(|b| b.media.metadata.series.iter().any(|s| s.id == series))
            .cloned()
            .collect())
    }

    fn playlists(&self, _: &str) -> Result<Vec<Playlist>, Error> {
        Ok(self.playlists.clone())
    }

    fn collections(&self, _: &str) -> Result<Vec<Collection>, Error> {
        Ok(self.collections.clone())
    }
}

fn id_of(next: Result<Option<Next>, Error>) -> Option<String> {
    next.expect("answer").map(|n| n.item)
}

#[test]
fn a_series_goes_on_with_the_next_number_not_the_next_listed() {
    let server = Server {
        items: vec![
            book("b10", "Ten", Some(("s", "10"))),
            book("b2", "Two", Some(("s", "2"))),
            book("b1", "One", Some(("s", "1"))),
            book("b25", "Two and a half", Some(("s", "2.5"))),
        ],
        ..Server::default()
    };
    assert_eq!(
        id_of(next_book(&server, "b1", None, &[])).as_deref(),
        Some("b2")
    );
    assert_eq!(
        id_of(next_book(&server, "b2", None, &[])).as_deref(),
        Some("b25")
    );
    assert_eq!(
        id_of(next_book(&server, "b25", None, &[])).as_deref(),
        Some("b10")
    );
    assert_eq!(id_of(next_book(&server, "b10", None, &[])), None);
}

#[test]
fn the_end_of_a_series_falls_to_a_playlist_then_a_collection() {
    let last = book("b2", "Two", Some(("s", "2")));
    let other = book("x", "Other", None);
    let third = book("y", "Third", None);
    let server = Server {
        items: vec![book("b1", "One", Some(("s", "1"))), last.clone()],
        playlists: vec![playlist("p", &[&last, &other])],
        collections: vec![Collection {
            id: "c".into(),
            books: vec![last.clone(), third.clone()],
            ..Collection::default()
        }],
    };
    assert_eq!(
        id_of(next_book(&server, "b2", None, &[])).as_deref(),
        Some("x")
    );
    let no_playlist = Server {
        playlists: Vec::new(),
        ..server
    };
    assert_eq!(
        id_of(next_book(&no_playlist, "b2", None, &[])).as_deref(),
        Some("y")
    );
}

#[test]
fn a_book_played_from_a_list_goes_on_in_that_list_before_its_series() {
    let a = book("a", "A", Some(("s", "1")));
    let b = book("b", "B", Some(("s", "2")));
    let c = book("c", "C", None);
    let server = Server {
        items: vec![a.clone(), b.clone(), c.clone()],
        playlists: vec![playlist("p", &[&a, &c])],
        ..Server::default()
    };
    let list = AbsListRef {
        kind: AbsListKind::Playlist,
        id: "p".into(),
    };
    assert_eq!(
        id_of(next_book(&server, "a", Some(&list), &[])).as_deref(),
        Some("c")
    );
    // Without the list the series wins.
    assert_eq!(
        id_of(next_book(&server, "a", None, &[])).as_deref(),
        Some("b")
    );
    // A list that does not hold the book, or that ends there, leaves it to the series.
    let other = AbsListRef {
        kind: AbsListKind::Collection,
        id: "gone".into(),
    };
    assert_eq!(
        id_of(next_book(&server, "a", Some(&other), &[])).as_deref(),
        Some("b")
    );
    assert_eq!(id_of(next_book(&server, "c", Some(&list), &[])), None);
}

#[test]
fn episodes_of_a_playlist_are_not_books_to_go_on_with() {
    let a = book("a", "A", None);
    let mut list = playlist("p", &[&a]);
    list.items.push(PlaylistItem {
        library_item_id: "pod".into(),
        episode_id: Some("ep".into()),
        ..PlaylistItem::default()
    });
    let server = Server {
        items: vec![a],
        playlists: vec![list],
        ..Server::default()
    };
    assert_eq!(id_of(next_book(&server, "a", None, &[])), None);
}

#[test]
fn a_book_the_server_does_not_know_is_an_error() {
    let server = Server::default();
    assert_eq!(
        next_book(&server, "gone", None, &[]).err(),
        Some(Error::NotFound)
    );
}

fn downloaded(item: &str, series: &str, sequence: &str, complete: bool) -> Downloaded {
    Downloaded {
        item: item.into(),
        book: Book {
            title: item.into(),
            series: series.into(),
            sequence: sequence.into(),
            complete,
            ..Book::default()
        },
    }
}

#[test]
fn on_the_player_the_next_whole_book_of_the_series_follows() {
    let books = [
        downloaded("b3", "s", "3", true),
        downloaded("b1", "s", "1", true),
        downloaded("b2", "s", "2", false),
        downloaded("z", "other", "2", true),
        downloaded("loose", "", "", true),
    ];
    assert_eq!(next_on_player(&books, "b1").as_deref(), Some("b3"));
    assert_eq!(next_on_player(&books, "b3"), None);
    assert_eq!(next_on_player(&books, "loose"), None);
    assert_eq!(next_on_player(&books, "unknown"), None);
}

#[test]
fn a_playlist_that_holds_a_book_twice_does_not_bounce_between_two_books() {
    let a = book("a", "A", None);
    let b = book("b", "B", None);
    let c = book("c", "C", None);
    let server = Server {
        items: vec![a.clone(), b.clone(), c.clone()],
        playlists: vec![playlist("p", &[&a, &b, &a, &c])],
        ..Server::default()
    };
    let played = |ids: &[&str]| ids.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    assert_eq!(
        id_of(next_book(&server, "a", None, &played(&["a"]))).as_deref(),
        Some("b")
    );
    // B is followed by A again, which was played: the list goes on to C.
    assert_eq!(
        id_of(next_book(&server, "b", None, &played(&["a", "b"]))).as_deref(),
        Some("c")
    );
    // The same book twice in a row is not repeated either.
    let twice = Server {
        playlists: vec![playlist("p", &[&a, &a, &b])],
        ..server
    };
    assert_eq!(
        id_of(next_book(&twice, "a", None, &[])).as_deref(),
        Some("b")
    );
}
