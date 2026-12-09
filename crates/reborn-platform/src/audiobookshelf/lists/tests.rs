use super::*;
use crate::audiobookshelf::tests::{sandbox, serving, stdin};

#[test]
fn playlists_are_created_added_to_and_removed_from_with_the_servers_bodies() {
    let dir = sandbox("playlists");
    let c = serving(
        &dir,
        200,
        include_str!("../../../tests/fixtures/audiobookshelf/playlist.json"),
    );
    let made = c
        .create_playlist("L", "Road trip", &[PlaylistEntry::book("li_a")])
        .expect("create");
    assert_eq!(made.name, "Road trip");
    c.add_to_playlist(
        "pl/1",
        &[
            PlaylistEntry::book("li_b"),
            PlaylistEntry::episode("li_p", "ep_1"),
        ],
    )
    .expect("add");
    c.remove_from_playlist("pl_1", &[PlaylistEntry::book("li_b")])
        .expect("remove");
    c.delete_playlist("pl_1").expect("delete");

    let create = stdin(&dir, 1);
    assert!(create.contains("url = \"https://abs.example/api/playlists\"\n"));
    assert!(create.contains("request = \"POST\"\n"));
    assert!(create.contains(concat!(
        "data-raw = \"{\\\"items\\\":[{\\\"libraryItemId\\\":\\\"li_a\\\"}],",
        "\\\"libraryId\\\":\\\"L\\\",\\\"name\\\":\\\"Road trip\\\"}\""
    )));
    let add = stdin(&dir, 2);
    assert!(add.contains("/api/playlists/pl%2F1/batch/add\"\n"));
    assert!(add.contains("\\\"libraryItemId\\\":\\\"li_b\\\""));
    assert!(add.contains("\\\"episodeId\\\":\\\"ep_1\\\""));
    let remove = stdin(&dir, 3);
    assert!(remove.contains("/api/playlists/pl_1/batch/remove\"\n"));
    assert!(remove.contains("request = \"POST\"\n"));
    let delete = stdin(&dir, 4);
    assert!(delete.contains("request = \"DELETE\"\n"));
    assert!(delete.contains("/api/playlists/pl_1\"\n") && !delete.contains("data-raw"));
}

#[test]
fn collections_are_created_added_to_and_removed_from_with_book_ids() {
    let dir = sandbox("collections");
    let c = serving(
        &dir,
        200,
        include_str!("../../../tests/fixtures/audiobookshelf/collection.json"),
    );
    let made = c
        .create_collection("L", "Favorites", &["li_a".to_owned()])
        .expect("create");
    assert_eq!(made.books.len(), 2);
    c.add_to_collection("col_1", &["li_b".to_owned()])
        .expect("add");
    c.remove_from_collection("col_1", &["li_b".to_owned()])
        .expect("remove");
    c.delete_collection("col_1").expect("delete");

    let create = stdin(&dir, 1);
    assert!(create.contains("url = \"https://abs.example/api/collections\"\n"));
    assert!(create.contains(concat!(
        "data-raw = \"{\\\"books\\\":[\\\"li_a\\\"],",
        "\\\"libraryId\\\":\\\"L\\\",\\\"name\\\":\\\"Favorites\\\"}\""
    )));
    let add = stdin(&dir, 2);
    assert!(add.contains("/api/collections/col_1/batch/add\"\n"));
    assert!(add.contains("data-raw = \"{\\\"books\\\":[\\\"li_b\\\"]}\""));
    let remove = stdin(&dir, 3);
    assert!(remove.contains("/api/collections/col_1/batch/remove\"\n"));
    assert!(stdin(&dir, 4).contains("request = \"DELETE\"\n"));
}

#[test]
fn a_missing_playlist_is_not_found() {
    let dir = sandbox("playlist-missing");
    let c = serving(&dir, 404, "Not Found");
    assert_eq!(
        c.add_to_playlist("gone", &[PlaylistEntry::book("li_a")])
            .err(),
        Some(Error::NotFound)
    );
}
