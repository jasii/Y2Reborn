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
    let mut rows = vec![row("Try Again", "nd_retry", "")];
    if why == OFFLINE {
        rows.push(row("Connect to Wi-Fi", "nd_wifi", ""));
    }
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

use super::window::Window;

fn playlist_row(ui: &Ui, p: &crate::navidrome_browse::NdPlaylist, adding: bool) -> Item {
    let count = crate::components::count(p.songs as usize, "song", "songs");
    if adding {
        return row(&p.name, &format!("nd_add_to:{}", p.id), count);
    }
    let mut detail = format!("{} · {}", count, clock(p.seconds));
    if ui.nd.sync.playlist(&p.id) {
        detail.push_str(" · ");
        detail.push_str(ON_PLAYER);
    }
    row(&p.name, &format!("nd_playlist:{}", p.id), detail)
}

fn ready<T>(state: Option<&Load<T>>) -> Option<&T> {
    match state? {
        Load::Ready(data) => Some(data),
        _ => None,
    }
}

pub(super) fn window<'a>(ui: &'a Ui, m: &AppModel) -> Option<Window<'a>> {
    let filter = &m.navigation.filter;
    match m.screen {
        Screen::NavidromeSynced => Window::new(ui.nd.sync.items.len(), move |i| {
            synced_row(&ui.nd.sync.items[i])
        })
        .map(|w| w.with_tail(sync_control(ui))),
        Screen::NavidromeArtists => {
            let artists = ready(ui.nd.artists())?;
            Window::new(artists.len(), move |i| {
                let a = &artists[i];
                row(
                    &a.name,
                    &format!("nd_artist:{}", a.id),
                    albums_word(a.albums),
                )
            })
        }
        Screen::NavidromeArtist => {
            let albums = ready(ui.nd.artist_albums(id_and_name(filter).0))?;
            Window::new(albums.len(), move |i| album_row(ui, &albums[i]))
        }
        Screen::NavidromeAlbumList => {
            let list = ui.nd.list(AlbumKind::from_key(filter)?)?;
            if !list.loaded {
                return None;
            }
            let rows = Window::new(list.albums.len(), move |i| album_row(ui, &list.albums[i]))?;
            Some(rows.with_tail(album_tail(list)))
        }
        Screen::NavidromePlaylists => {
            let lists = ready(ui.nd.playlists())?;
            let add = filter.starts_with("add:");
            let create = add && ui.nd_online();
            let lists = if add && !create {
                &ui.nd.offline_targets
            } else {
                lists
            };
            Window::new(lists.len() + usize::from(create), move |i| {
                if create && i == 0 {
                    return row("New Playlist…", "nd_create", "");
                }
                playlist_row(ui, &lists[i - usize::from(create)], add)
            })
        }
        Screen::NavidromeAlbum | Screen::NavidromePlaylist => {
            let id = id_and_name(filter).0;
            let playlist = m.screen == Screen::NavidromePlaylist;
            let songs = ready(if playlist {
                ui.nd.playlist(id)
            } else {
                ui.nd.album(id)
            })?;
            if playlist && id.is_empty() {
                let artists = &ui.nd.favorite_artists;
                let albums = &ui.nd.favorite_albums;
                let count = songs.songs.len();
                return Window::new(count + artists.len() + albums.len(), move |i| {
                    if i < count {
                        return song_row(&songs.songs[i], true);
                    }
                    if let Some(a) = artists.get(i - count) {
                        return row(&a.name, &format!("nd_artist:{}", a.id), "Artist");
                    }
                    album_row(ui, &albums[i - count - artists.len()])
                });
            }
            Window::new(songs.songs.len(), move |i| {
                song_row(&songs.songs[i], playlist)
            })
            .map(|w| w.with_tail(ui.tracks_tail(id)))
        }
        _ => None,
    }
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
        Screen::NavidromeRoot if m.navigation.filter == "menu:genres" => {
            loaded(ui.nd.genres.as_ref(), |genres| {
                if genres.is_empty() {
                    return Page::hero("No Genres", "No songs with a genre here.");
                }
                Page::rows(
                    genres
                        .iter()
                        .map(|g| row(g, &format!("nd_genre:{g}"), ""))
                        .collect(),
                )
            })
        }
        Screen::NavidromeRoot => root(ui),
        Screen::NavidromeAlbums => Page::rows(
            AlbumKind::ALL
                .iter()
                .filter(|kind| ui.nd_online() || **kind == AlbumKind::AlphabeticalByName)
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
            let add = m.navigation.filter.starts_with("add:");
            let lists = if add && !ui.nd_online() {
                &ui.nd.offline_targets
            } else {
                lists
            };
            if lists.is_empty() && !ui.nd_online() {
                return Page::hero(
                    "No saved playlists",
                    "Open Playlists on Wi-Fi to remember where to add songs.",
                );
            }
            if lists.is_empty() && !add {
                return Page::hero("No Playlists", "This account has no playlists.");
            }
            let mut rows = Vec::new();
            if add && ui.nd_online() {
                rows.push(row("New Playlist…", "nd_create", ""));
            }
            rows.extend(lists.iter().map(|p| playlist_row(ui, p, add)));
            Page::rows(rows)
        }),
        Screen::NavidromePlaylist => loaded(ui.nd.playlist(id), |list| {
            if id.is_empty() {
                if let Some(rows) = window(ui, m) {
                    return Page::rows(rows.range(0, rows.len()).map(|(_, r)| r).collect());
                }
                return Page::hero(
                    "No Favorites",
                    "Hold Select on a song, album or artist to add it.",
                );
            }
            let mut page = songs(list, true);
            if let Some(tail) = ui.tracks_tail(id) {
                page.rows.push(tail);
            }
            page
        }),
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
    let mut rows = vec![
        row("Artists", "nd_artists", ""),
        row("Albums", "nd_albums", ""),
        row("Songs", "nd_songs", ""),
        row("Playlists", "nd_playlists", ""),
        row("Favorites", "nd_favorites", ""),
        row("Genres", "nd_genres", ""),
        row("Recently Added", "nd_list:newest", ""),
        row("Recently Played", "nd_list:recent", ""),
        row("Search", "nd_search", ""),
        row(
            if ui.nd_online() {
                "Shuffle Mix"
            } else {
                "Shuffle All"
            },
            "nd_shuffle_all",
            "",
        ),
        row("Downloaded", "nd_synced", on_player_count(ui)),
    ];
    for r in &mut rows {
        if r.key != "nd_shuffle_all" {
            r.kind = RowKind::Chevron;
        }
        if !ui.nd_online() && matches!(r.key.as_str(), "nd_list:newest" | "nd_list:recent") {
            r.enabled = false;
            r.secondary = "Needs Wi-Fi".into();
        }
    }
    let Some(saved) = rows.last_mut() else {
        return Page::default();
    };
    if let Some(line) = &ui.nd.sync.line {
        saved.secondary = line.clone();
    } else if !ui.nd_online() {
        let status = if ui.navidrome.downloaded_only {
            "Downloaded Only"
        } else {
            ui.navidrome.unavailable.unwrap_or("Offline")
        };
        saved.secondary = if saved.secondary.is_empty() {
            status.into()
        } else {
            format!("{status} · {}", saved.secondary)
        };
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

fn sync_control(ui: &Ui) -> Option<Item> {
    if ui.nd.sync.active {
        Some(row("Cancel Sync", "nd_cancel_sync", ""))
    } else if ui.nd_online() && !ui.nd.sync.items.is_empty() {
        Some(row("Sync All", "nd_sync_all", ""))
    } else {
        None
    }
}

/// The albums and playlists on the player; hold Select on one for Remove from Player.
fn synced(ui: &Ui) -> Page {
    let items = &ui.nd.sync.items;
    if items.is_empty() {
        return Page::hero(
            "Nothing Synced",
            "Hold Select on an album or playlist, then choose Sync to Player.",
        )
        .with_rows(sync_control(ui).into_iter().collect());
    }
    Page::rows(
        items
            .iter()
            .map(synced_row)
            .chain(sync_control(ui))
            .collect(),
    )
}

fn synced_row(i: &crate::navidrome_browse::SyncedItem) -> Item {
    let mut detail = Vec::new();
    if i.playlist {
        detail.push("Playlist".to_owned());
    } else if !i.artist.is_empty() {
        detail.push(i.artist.clone());
    }
    detail.push(crate::components::count(i.songs, "song", "songs"));
    if !i.complete {
        detail.push("Incomplete".to_owned());
    } else if i.synced_at != 0 {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        if let Some(age) = now.checked_sub(i.synced_at) {
            detail.push(match age / 3600 {
                0 => "Updated <1h ago".to_owned(),
                hours @ 1..=23 => format!("Updated {hours}h ago"),
                hours => format!("Updated {}d ago", hours / 24),
            });
        }
    }
    row(
        &i.name,
        &format!("nd_synced:{}", i.key),
        detail.join(" \u{b7} "),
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
    rows.extend(album_tail(list));
    Page::rows(rows)
}

fn album_tail(list: &crate::navidrome_browse::NdAlbumList) -> Option<Item> {
    if let Some(why) = &list.error {
        Some(row("Couldn't load more. Try Again", "nd_more_retry", why))
    } else if list.asking {
        let mut waiting = row("Loading more…", "nd_more", "");
        waiting.enabled = false;
        Some(waiting)
    } else {
        None
    }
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
        None | Some(Load::Loading) => loading().with_rows(vec![again]),
        Some(Load::Failed(why)) => {
            let mut page = failed(why);
            page.rows.push(again);
            page
        }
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
