//! The Navidrome library's pages: the root, the artist, album and playlist lists, and search.
//! A page that is still loading or could not load is a message with a way on.
use super::*;
use crate::navidrome_browse::{clock, id_and_name, Load, NdAlbum, NdSong, NdSongs, OFFLINE};
use reborn_core::AlbumKind;

/// A page waiting for the server.
fn loading() -> Page {
    Page::hero("Loading…", "Asking your Navidrome server.")
}

/// A page that could not be read: why, and how to try again (or get online).
fn failed(why: &str) -> Page {
    let rows = if why == OFFLINE {
        vec![row("Connect to Wi-Fi", "nd_wifi", "")]
    } else {
        vec![row("Try Again", "nd_retry", "")]
    };
    Page::hero("Couldn't Load", why).with_rows(rows)
}

fn albums_word(n: u32) -> String {
    crate::components::count(n as usize, "album", "albums")
}

/// Said under what is on the player already.
const ON_PLAYER: &str = "On this player";

fn album_row(ui: &Ui, a: &NdAlbum) -> Item {
    let mut detail = vec![a.artist.clone()];
    if let Some(year) = a.year.filter(|y| *y > 0) {
        detail.push(year.to_string());
    }
    if ui.nd.sync.album(&a.id) {
        detail.push(ON_PLAYER.to_owned());
    }
    row(&a.title, &format!("nd_album:{}", a.id), detail.join(" · "))
}

fn song_row(s: &NdSong, with_artist: bool) -> Item {
    let time = clock(s.seconds);
    let secondary = if with_artist && !s.artist.is_empty() {
        format!("{} · {time}", s.artist)
    } else {
        time
    };
    row(&s.title, &format!("nd_song:{}", s.id), secondary)
}

/// A state's rows, or the message that stands for it.
fn loaded<T>(state: Option<&Load<T>>, rows: impl FnOnce(&T) -> Page) -> Page {
    match state {
        None | Some(Load::Loading) => loading(),
        Some(Load::Failed(why)) => failed(why),
        Some(Load::Ready(data)) => rows(data),
    }
}

pub(super) fn page(ui: &Ui, m: &AppModel) -> Page {
    let (id, _) = id_and_name(&m.navigation.filter);
    match m.screen {
        Screen::NavidromeRoot => root(ui),
        Screen::NavidromeAlbums => Page::rows(
            AlbumKind::ALL
                .iter()
                .map(|k| {
                    row(k.label(), &format!("nd_list:{}", k.key()), "").with_kind(RowKind::Chevron)
                })
                .collect(),
        ),
        Screen::NavidromeArtists => loaded(ui.nd.artists(), |artists| {
            if artists.is_empty() {
                return Page::hero("No Artists", "This server has no music yet.");
            }
            Page::rows(
                artists
                    .iter()
                    .map(|a| {
                        row(
                            &a.name,
                            &format!("nd_artist:{}", a.id),
                            albums_word(a.albums),
                        )
                    })
                    .collect(),
            )
        }),
        Screen::NavidromeArtist => loaded(ui.nd.artist_albums(id), |albums| {
            if albums.is_empty() {
                return Page::hero("No Albums", "This artist has no albums here.");
            }
            Page::rows(albums.iter().map(|a| album_row(ui, a)).collect())
        }),
        Screen::NavidromeAlbumList => album_list(ui, &m.navigation.filter),
        Screen::NavidromeAlbum => loaded(ui.nd.album(id), |album| songs(album, false)),
        Screen::NavidromePlaylists => loaded(ui.nd.playlists(), |lists| {
            if lists.is_empty() {
                return Page::hero("No Playlists", "This account has no playlists.");
            }
            Page::rows(
                lists
                    .iter()
                    .map(|p| {
                        let mut detail = format!(
                            "{} · {}",
                            crate::components::count(p.songs as usize, "song", "songs"),
                            clock(p.seconds)
                        );
                        if ui.nd.sync.playlist(&p.id) {
                            detail.push_str(" · ");
                            detail.push_str(ON_PLAYER);
                        }
                        row(&p.name, &format!("nd_playlist:{}", p.id), detail)
                    })
                    .collect(),
            )
        }),
        Screen::NavidromePlaylist => loaded(ui.nd.playlist(id), |list| songs(list, true)),
        Screen::NavidromeSearch => search(ui, &m.navigation.filter),
        Screen::NavidromeSynced => synced(ui),
        _ => Page::default(),
    }
}

/// Artists, Albums, Playlists and Search; without an account, how to get one.
fn root(ui: &Ui) -> Page {
    if !ui.navidrome.signed_in {
        return Page::hero(
            "Not Signed In",
            "Add your server under Settings, Library, Navidrome.",
        )
        .with_rows(vec![row("Open Navidrome Settings", "nd_settings", "")]);
    }
    let sync = &ui.nd.sync;
    let mut rows = vec![
        row("Artists", "nd_artists", "").with_kind(RowKind::Chevron),
        row("Albums", "nd_albums", "").with_kind(RowKind::Chevron),
        row("Playlists", "nd_playlists", "").with_kind(RowKind::Chevron),
        row("Search", "nd_search", ui.nd.query.clone()).with_kind(RowKind::Chevron),
        row("On This Player", "nd_synced", on_player_count(ui)).with_kind(RowKind::Chevron),
    ];
    if let Some(line) = &sync.line {
        let mut progress = row(line, "nd_sync_line", "");
        progress.enabled = false;
        rows.push(progress);
    }
    if sync.active {
        rows.push(row("Cancel Sync", "nd_cancel_sync", ""));
    }
    Page::rows(rows)
}

/// "3 albums, 1 playlist" of what is on the player; nothing when nothing is.
fn on_player_count(ui: &Ui) -> String {
    let items = &ui.nd.sync.items;
    let playlists = items.iter().filter(|i| i.playlist).count();
    let albums = items.len() - playlists;
    let mut parts = Vec::new();
    if albums > 0 {
        parts.push(albums_word(albums as u32));
    }
    if playlists > 0 {
        parts.push(crate::components::count(playlists, "playlist", "playlists"));
    }
    parts.join(", ")
}

/// The albums and playlists on the player; hold Select on one for Remove from Player.
fn synced(ui: &Ui) -> Page {
    let items = &ui.nd.sync.items;
    if items.is_empty() {
        return Page::hero(
            "Nothing Synced",
            "Hold Select on an album or playlist, then choose Sync to Player.",
        );
    }
    Page::rows(
        items
            .iter()
            .map(|i| {
                let mut detail = Vec::new();
                if i.playlist {
                    detail.push("Playlist".to_owned());
                } else if !i.artist.is_empty() {
                    detail.push(i.artist.clone());
                }
                detail.push(crate::components::count(i.songs, "song", "songs"));
                if !i.complete {
                    detail.push("Incomplete".to_owned());
                }
                row(
                    &i.name,
                    &format!("nd_synced:{}", i.key),
                    detail.join(" \u{b7} "),
                )
            })
            .collect(),
    )
}

fn album_list(ui: &Ui, filter: &str) -> Page {
    let Some(kind) = AlbumKind::from_key(filter) else {
        return Page::default();
    };
    let Some(list) = ui.nd.list(kind) else {
        return loading();
    };
    if !list.loaded {
        return match &list.error {
            Some(why) => failed(why),
            None => loading(),
        };
    }
    if list.albums.is_empty() {
        return Page::hero("No Albums", "This server has no albums yet.");
    }
    let mut rows: Vec<Item> = list.albums.iter().map(|a| album_row(ui, a)).collect();
    if let Some(why) = &list.error {
        rows.push(row("Couldn't load more. Try Again", "nd_more_retry", why));
    } else if list.asking {
        let mut waiting = row("Loading more…", "nd_more", "");
        waiting.enabled = false;
        rows.push(waiting);
    }
    Page::rows(rows)
}

/// An album's or a playlist's songs.
fn songs(list: &NdSongs, with_artist: bool) -> Page {
    if list.songs.is_empty() {
        return Page::hero("No Songs", "There is nothing in here yet.");
    }
    Page::rows(
        list.songs
            .iter()
            .map(|s| song_row(s, with_artist))
            .collect(),
    )
}

fn search(ui: &Ui, query: &str) -> Page {
    let again = row("Search Again", "nd_search_again", query).with_kind(RowKind::Chevron);
    let header = |label: &str| {
        let mut head = row(label, &format!("nd_head:{label}"), "");
        head.enabled = false;
        head
    };
    match ui.nd.found(query) {
        None | Some(Load::Loading) => loading(),
        Some(Load::Failed(why)) => failed(why),
        Some(Load::Ready(found)) => {
            if found.artists.is_empty() && found.albums.is_empty() && found.songs.is_empty() {
                return Page::hero("Nothing Found", format!("No match for “{query}”."))
                    .with_rows(vec![again]);
            }
            let mut rows = vec![again];
            if !found.artists.is_empty() {
                rows.push(header("Artists"));
                rows.extend(found.artists.iter().map(|a| {
                    row(
                        &a.name,
                        &format!("nd_artist:{}", a.id),
                        albums_word(a.albums),
                    )
                }));
            }
            if !found.albums.is_empty() {
                rows.push(header("Albums"));
                rows.extend(found.albums.iter().map(|a| album_row(ui, a)));
            }
            if !found.songs.is_empty() {
                rows.push(header("Songs"));
                rows.extend(found.songs.iter().map(|s| song_row(s, true)));
            }
            Page::rows(rows)
        }
    }
}
