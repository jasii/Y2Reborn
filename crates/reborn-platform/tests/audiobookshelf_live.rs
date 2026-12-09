//! Talks to a real Audiobookshelf server. Ignored by default.
//!
//! Read-only tests (status, sign in, authorize/me, libraries, personalized shelves, items, series,
//! authors, narrators, collections, playlists, search, recent episodes, item detail, listening
//! stats, cover fetch) need only `ABS_URL`, `ABS_USER` and `ABS_PASS` and are safe against a
//! personal server; signing in is the only thing they leave behind (a login on the server).
//!
//! Tests that write anything (play sessions, session sync and close, progress update, reset and
//! hide, bookmarks) are skipped unless `ABS_WRITE=1` is also set. Set it only against a scratch
//! server: the progress test resets the progress of the first book it finds.
//!
//! A local scratch server (OrbStack or Docker), with a CC-licensed LibriVox book in one library
//! and a podcast in another, added in the web UI at http://127.0.0.1:13378:
//!
//! ```text
//! docker run -d --name abs -p 13378:80 \
//!   -v abs-config:/config -v abs-metadata:/metadata \
//!   -v "$PWD/audiobooks":/audiobooks -v "$PWD/podcasts":/podcasts \
//!   ghcr.io/advplyr/audiobookshelf:latest
//! ```
//!
//! Read-only run:
//! `ABS_URL=http://127.0.0.1:13378 ABS_USER=u ABS_PASS=p \
//!  cargo test -p reborn-platform --test audiobookshelf_live -- --ignored --test-threads=1`.
//! Add `ABS_WRITE=1` to run the writing tests too.

use reborn_platform::audiobookshelf::{
    AuthorSort, Client, DeviceInfo, Error, ItemSort, ItemsQuery, MediaType, Paging, ProgressUpdate,
    Shelf, SyncPoint,
};
use std::sync::atomic::AtomicBool;

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("set {name} to run this test"))
}

/// True when the writing tests may run; otherwise says so and the test returns early.
fn write_enabled() -> bool {
    let on = std::env::var("ABS_WRITE").is_ok_and(|v| v == "1");
    if !on {
        eprintln!("skipped: this test writes to the server; set ABS_WRITE=1 to run it");
    }
    on
}

fn first_book_library(client: &Client) -> reborn_platform::audiobookshelf::Library {
    client
        .libraries()
        .expect("libraries")
        .into_iter()
        .find(|l| l.media_type == MediaType::Book)
        .expect("a book library")
}

fn device() -> DeviceInfo {
    DeviceInfo {
        device_id: "reborn-live-test".into(),
        client_name: "Reborn Y2".into(),
        client_version: "test".into(),
        manufacturer: "Reborn".into(),
        model: "Y2".into(),
    }
}

fn signed_in() -> Client {
    let (client, authorized) =
        Client::sign_in(&env("ABS_URL"), None, &env("ABS_USER"), &env("ABS_PASS"))
            .expect("sign in");
    assert!(!authorized.user.id.is_empty());
    client
}

#[test]
#[ignore = "needs an Audiobookshelf server (ABS_URL, ABS_USER, ABS_PASS)"]
fn wrong_password_and_status() {
    let client = Client::new(&env("ABS_URL"), None).expect("client");
    let status = client.status().expect("status");
    status.check_supported().expect("a supported server");
    assert_eq!(
        client
            .login(&env("ABS_USER"), "definitely-not-the-password")
            .err(),
        Some(Error::WrongCredentials)
    );
}

#[test]
#[ignore = "needs an Audiobookshelf server (ABS_URL, ABS_USER, ABS_PASS)"]
fn browse_a_book_library() {
    let client = signed_in();
    client.authorize().expect("authorize");
    let books = first_book_library(&client);

    client.personalized(&books.id).expect("personalized");
    let page = client
        .items(
            &books.id,
            &ItemsQuery {
                paging: Paging {
                    limit: Some(20),
                    ..Paging::default()
                },
                sort: Some(ItemSort::Title),
                ..ItemsQuery::default()
            },
        )
        .expect("items");
    let first = page.results.first().expect("a book");
    client
        .series(&books.id, Paging::default(), None, None)
        .expect("series");
    client
        .authors(&books.id, Paging::default(), Some(AuthorSort::Name))
        .expect("authors");
    client.narrators(&books.id).expect("narrators");
    client
        .collections(&books.id, Paging::default())
        .expect("collections");
    client.playlists(&books.id).expect("playlists");
    client.search(&books.id, first.title(), 10).expect("search");
    client.listening_stats().expect("stats");
    client.me().expect("me");

    let book = client.item(&first.id).expect("item");
    assert!(!book.media.tracks.is_empty() || !book.media.audio_files.is_empty());
    let author = book.media.metadata.authors.first().map(|a| a.id.clone());
    if let Some(author) = author {
        client.author(&author).expect("author");
    }

    let cover = client
        .fetch_image(&Client::cover_path(&book.id, Some(240)))
        .expect("cover");
    assert!(cover.starts_with(&[0xff, 0xd8]), "a JPEG");
}

#[test]
#[ignore = "writes to the server: needs ABS_WRITE=1 and a scratch Audiobookshelf server"]
fn play_sync_and_bookmark_a_book() {
    if !write_enabled() {
        return;
    }
    let client = signed_in();
    let books = first_book_library(&client);
    let page = client
        .items(&books.id, &ItemsQuery::default())
        .expect("items");
    let first = page.results.first().expect("a book");
    let book = client.item(&first.id).expect("item");

    let session = client.play(&book.id, None, &device()).expect("play");
    assert!(!session.audio_tracks.is_empty());
    let track = &session.audio_tracks[0];
    let url = track.content_url.as_deref().expect("a track address");
    let dest = std::env::temp_dir().join(format!("abs-live-{}.bin", std::process::id()));
    let cancel = AtomicBool::new(false);
    let size = client
        .download_file(url, &dest, &cancel, &mut |_| {})
        .or_else(|_| {
            // Some servers refuse the whole file for this user; the stream address is the same.
            client.download_file(
                &Client::file_download_path(&book.id, &book.media.audio_files[0].ino),
                &dest,
                &cancel,
                &mut |_| {},
            )
        })
        .expect("download");
    assert!(size > 0);
    let _ = std::fs::remove_file(&dest);

    client
        .sync_session(
            &session.id,
            SyncPoint {
                time_listened: 5.,
                current_time: session.current_time + 5.,
            },
        )
        .expect("sync");
    client
        .close_session(
            &session.id,
            Some(SyncPoint {
                time_listened: 1.,
                current_time: session.current_time + 6.,
            }),
        )
        .expect("close");

    client
        .update_progress(
            &book.id,
            None,
            &ProgressUpdate::at(60., book.duration().max(61.)),
        )
        .expect("progress");
    let progress = client.progress(&book.id, None).expect("get").expect("some");
    assert!((progress.current_time - 60.).abs() < 1.);
    client
        .hide_from_continue_listening(&progress.id)
        .expect("hide");

    let bookmark = client
        .add_bookmark(&book.id, 61, "live test")
        .expect("bookmark");
    assert_eq!(bookmark.time, 61.);
    client
        .rename_bookmark(&book.id, 61, "live test renamed")
        .expect("rename");
    client.delete_bookmark(&book.id, 61).expect("delete");
    client.reset_progress(&progress.id).expect("reset");
}

fn podcast_episode(client: &Client) -> (String, String) {
    let libraries = client.libraries().expect("libraries");
    let Some(podcasts) = libraries
        .iter()
        .find(|l| l.media_type == MediaType::Podcast)
    else {
        panic!("a podcast library");
    };
    let shelves = client.personalized(&podcasts.id).expect("personalized");
    assert!(shelves.is_empty() || shelves.iter().any(|s| s.shelf != Shelf::Unknown));
    let recent = client.recent_episodes(&podcasts.id, 10, 0).expect("recent");
    let page = client
        .items(
            &podcasts.id,
            &ItemsQuery {
                episode_counts: true,
                ..ItemsQuery::default()
            },
        )
        .expect("podcasts");
    let show = page.results.first().expect("a podcast");
    let show = client.item(&show.id).expect("podcast");
    let episode = show
        .media
        .episodes
        .first()
        .or_else(|| recent.episodes.first().map(|r| &r.episode));
    let episode = episode.expect("an episode");
    let item = episode.library_item_id.clone().unwrap_or(show.id.clone());
    (item, episode.id.clone())
}

#[test]
#[ignore = "needs an Audiobookshelf server with a podcast library"]
fn podcasts_and_their_episodes() {
    let client = signed_in();
    podcast_episode(&client);
}

#[test]
#[ignore = "writes to the server: needs ABS_WRITE=1 and a scratch Audiobookshelf server"]
fn play_a_podcast_episode() {
    if !write_enabled() {
        return;
    }
    let client = signed_in();
    let (item, episode) = podcast_episode(&client);
    let session = client.play(&item, Some(&episode), &device()).expect("play");
    assert!(!session.audio_tracks.is_empty());
    client.close_session(&session.id, None).expect("close");
}
