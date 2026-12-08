//! Talks to a real Navidrome. Ignored by default; run with
//! `NAVIDROME_URL=http://127.0.0.1:4533 NAVIDROME_USER=u NAVIDROME_PASS=p \
//!  cargo test -p reborn-platform --test navidrome_live -- --ignored`.

use reborn_platform::subsonic::{AlbumList, Client, Credentials, Error, SearchLimits};
use std::sync::atomic::AtomicBool;

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("set {name} to run this test"))
}

fn account() -> Client {
    let credentials = Credentials::from_password(
        &env("NAVIDROME_URL"),
        &env("NAVIDROME_USER"),
        &env("NAVIDROME_PASS"),
    )
    .expect("credentials");
    Client::from_credentials(&credentials).expect("client")
}

#[test]
#[ignore = "needs a Navidrome server (NAVIDROME_URL, NAVIDROME_USER, NAVIDROME_PASS)"]
fn browse_search_download_and_scrobble() {
    let client = account();
    let info = client.ping().expect("ping");
    assert!(!info.version.is_empty());

    let artists = client.artists().expect("artists");
    let first = artists
        .index
        .iter()
        .flat_map(|i| i.artist.iter())
        .next()
        .expect("an artist");
    let detail = client.artist(&first.id).expect("artist");
    let album = detail.album.first().expect("an album");
    let album = client.album(&album.id).expect("album");
    let song = album.song.first().expect("a song");

    assert!(!client
        .album_list(AlbumList::Newest, 5, 0)
        .expect("albums")
        .is_empty());
    client.playlists().expect("playlists");
    let found = client
        .search(&first.name, SearchLimits::default())
        .expect("search");
    assert!(!found.artist.is_empty());

    let dest = std::env::temp_dir().join(format!("navidrome-live-{}.audio", std::process::id()));
    let cancel = AtomicBool::new(false);
    let size = client
        .download_file(&client.download_url(&song.id), &dest, &cancel, &mut |_| {})
        .expect("download");
    assert!(size > 0);
    let _ = std::fs::remove_file(&dest);
    client.scrobble(&song.id, None, false).expect("now playing");
}

#[test]
#[ignore = "needs a Navidrome server (NAVIDROME_URL)"]
fn a_wrong_password_is_code_40() {
    let credentials =
        Credentials::from_password(&env("NAVIDROME_URL"), "nobody", "wrong").expect("c");
    let client = Client::from_credentials(&credentials).expect("client");
    assert_eq!(client.ping().err(), Some(Error::WrongCredentials));
}
