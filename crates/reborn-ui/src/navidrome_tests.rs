//! The Navidrome library pages: opening them, drilling down and back, loading and error
//! states, paging, and Home's entry.
use crate::navidrome_browse::{
    named, Delivered, Load, NdAlbum, NdArtist, NdPlaylist, NdSong, NdSongs, SyncedItem, OFFLINE,
    TRACK_BATCH,
};
use crate::*;
use reborn_core::{
    AlbumKind, Browse, NavidromeRequest, NavidromeSyncItem, NavidromeWhat, QueueHow,
    NAVIDROME_BATCH, NAVIDROME_PLACE,
};

fn signed_in() -> Ui {
    let mut ui = Ui::default();
    ui.navidrome.signed_in = true;
    ui
}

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

fn select(ui: &mut Ui, m: &mut AppModel, key: &str) -> Effect {
    let at = rows(ui, m)
        .iter()
        .position(|r| r.key == key)
        .unwrap_or_else(|| panic!("{key} is not on {:?}: {:?}", m.screen, keys(ui, m)));
    m.navigation.focus = at;
    ui.model_action(m, Action::Select)
}

fn browse(effect: Effect) -> Browse {
    match effect {
        Effect::Navidrome(NavidromeRequest::Browse(browse)) => browse,
        other => panic!("not a browse request: {other:?}"),
    }
}

fn album(n: u32) -> NdAlbum {
    NdAlbum {
        starred: false,
        artist_id: None,
        id: format!("al{n}"),
        title: format!("Album {n}"),
        artist: "Northark".into(),
        year: Some(2020),
        songs: 10,
        cover: Some(format!("cv{n}")),
    }
}

fn song(n: u32) -> NdSong {
    NdSong {
        id: format!("s{n}"),
        title: format!("Song {n}"),
        artist: "Northark".into(),
        track: Some(n),
        seconds: 200,
        ..NdSong::default()
    }
}

fn hero(ui: &Ui, m: &AppModel) -> Option<String> {
    pages::page(ui, m, &[]).hero.map(|h| h.title)
}

#[test]
fn home_shows_navidrome_only_with_an_account_and_not_when_hidden() {
    let mut settings = reborn_core::Settings::default();
    let keys = |settings: &reborn_core::Settings, account| -> Vec<String> {
        pages::home_rows(settings, (false, false), account)
            .into_iter()
            .map(|r| r.key)
            .collect()
    };
    assert!(!keys(&settings, false).contains(&NAVIDROME_PLACE.to_owned()));
    let with = keys(&settings, true);
    let at = with.iter().position(|k| k == NAVIDROME_PLACE).unwrap();
    assert_eq!(with[at - 1], "radio", "after Radio in the standard order");
    settings.show_on_home(NAVIDROME_PLACE, false);
    assert!(!keys(&settings, true).contains(&NAVIDROME_PLACE.to_owned()));
}

#[test]
fn a_saved_home_order_keeps_its_order_when_navidrome_arrives() {
    // The order saved before Navidrome existed: radio first, search before music.
    let settings = reborn_core::Settings {
        home_order: [
            "radio",
            "search",
            "music",
            "audiobooks",
            "videos",
            "artists",
            "albums",
            "tracks",
            "genres",
            "folders",
            "playlists",
        ]
        .map(str::to_owned)
        .to_vec(),
        ..Default::default()
    };
    let before: Vec<String> = pages::home_rows(&settings, (false, false), false)
        .into_iter()
        .map(|r| r.key)
        .collect();
    let after: Vec<String> = pages::home_rows(&settings, (false, false), true)
        .into_iter()
        .map(|r| r.key)
        .collect();
    let without: Vec<String> = after
        .iter()
        .filter(|k| *k != NAVIDROME_PLACE)
        .cloned()
        .collect();
    assert_eq!(without, before, "every other place stays where it was");
    assert_eq!(
        after[after.len() - 3],
        NAVIDROME_PLACE,
        "after saved places, in HOME_PLACES order before Settings"
    );
    assert!(settings.home_hidden.is_empty(), "nothing is hidden by it");
}

#[test]
fn the_home_menu_says_navidrome_waits_for_an_account() {
    let mut ui = Ui::default();
    let m = at(Screen::HomeMenu, "");
    let row = |ui: &Ui| {
        rows(ui, &m)
            .into_iter()
            .find(|r| r.key == format!("home_show:{NAVIDROME_PLACE}"))
            .expect("a switch for Navidrome")
    };
    assert_eq!(row(&ui).secondary, "Not signed in");
    ui.navidrome.signed_in = true;
    assert_eq!(row(&ui).secondary, "");
}

#[test]
fn home_opens_navidrome_and_the_root_leads_on_when_signed_in() {
    let mut ui = signed_in();
    let mut m = at(Screen::Home, "");
    assert_eq!(select(&mut ui, &mut m, NAVIDROME_PLACE), Effect::None);
    assert_eq!(m.screen, Screen::NavidromeRoot);
    assert_eq!(keys(&ui, &m)[m.navigation.focus], "nd_synced");
    ui.wifi.status = WifiStatus::Connected("home".into());
    assert_eq!(
        keys(&ui, &m),
        [
            "nd_artists",
            "nd_albums",
            "nd_songs",
            "nd_playlists",
            "nd_favorites",
            "nd_genres",
            "nd_list:newest",
            "nd_list:recent",
            "nd_search",
            "nd_shuffle_all",
            "nd_synced",
            "menu:customize"
        ]
    );
    // Without an account the root says so and leads to the settings.
    let ui = Ui::default();
    assert_eq!(hero(&ui, &m).as_deref(), Some("Not Signed In"));
    assert_eq!(keys(&ui, &m), ["nd_settings"]);
}

#[test]
fn drilling_from_an_artist_to_an_album_and_back() {
    let mut ui = signed_in();
    let mut m = at(Screen::NavidromeRoot, "");
    let effect = select(&mut ui, &mut m, "nd_artists");
    assert_eq!(browse(effect), Browse::Artists);
    assert_eq!(m.screen, Screen::NavidromeArtists);
    assert_eq!(
        hero(&ui, &m).as_deref(),
        Some("Loading…"),
        "until the server answers"
    );

    ui.nd.apply(Delivered::Artists(vec![
        NdArtist {
            starred: false,
            cover: None,
            id: "ar1".into(),
            name: "Northark".into(),
            albums: 2,
        },
        NdArtist {
            starred: false,
            cover: None,
            id: "ar2".into(),
            name: "Verdant".into(),
            albums: 1,
        },
    ]));
    assert_eq!(keys(&ui, &m), ["nd_artist:ar1", "nd_artist:ar2"]);
    assert_eq!(rows(&ui, &m)[0].secondary, "2 albums");

    let effect = select(&mut ui, &mut m, "nd_artist:ar1");
    assert_eq!(browse(effect), Browse::Artist("ar1".into()));
    assert_eq!(m.screen, Screen::NavidromeArtist);
    assert_eq!(screens::screen_title(&m), "Northark");
    ui.nd.apply(Delivered::Artist {
        id: "ar1".into(),
        albums: vec![album(1), album(2)],
    });
    assert_eq!(keys(&ui, &m), ["nd_album:al1", "nd_album:al2"]);

    let effect = select(&mut ui, &mut m, "nd_album:al2");
    assert_eq!(browse(effect), Browse::Album("al2".into()));
    assert_eq!(m.screen, Screen::NavidromeAlbum);
    assert_eq!(screens::screen_title(&m), "Album 2");
    ui.nd.apply(Delivered::Album {
        id: "al2".into(),
        page: NdSongs {
            artist: "Northark".into(),
            year: Some(2020),
            cover: Some("cv2".into()),
            songs: vec![song(1), song(2)],
        },
    });
    assert_eq!(keys(&ui, &m), ["nd_song:s1", "nd_song:s2"]);
    assert_eq!(rows(&ui, &m)[1].secondary, "3:20");
    // A song plays the album from that song.
    let Effect::Navidrome(NavidromeRequest::Play(play)) = select(&mut ui, &mut m, "nd_song:s2")
    else {
        unreachable!("a song plays");
    };
    assert_eq!(play.how, QueueHow::Replace);
    assert_eq!(play.label, "Album 2");
    let NavidromeWhat::Songs { songs, start } = play.what else {
        unreachable!("the page's songs");
    };
    assert_eq!((songs.len(), start), (2, 1));
    assert_eq!(m.screen, Screen::NavidromeAlbum);

    for expected in [
        Screen::NavidromeArtist,
        Screen::NavidromeArtists,
        Screen::NavidromeRoot,
    ] {
        assert_eq!(ui.model_action(&mut m, Action::Back), Effect::None);
        assert_eq!(m.screen, expected);
    }
    // The artists are still there, and opening them again reads them again.
    let effect = select(&mut ui, &mut m, "nd_artists");
    assert_eq!(browse(effect), Browse::Artists);
    assert_eq!(
        keys(&ui, &m),
        ["nd_artist:ar1", "nd_artist:ar2"],
        "kept while it is read again"
    );
}

#[test]
fn a_failed_page_says_why_and_tries_again() {
    let mut ui = signed_in();
    let mut m = at(Screen::NavidromePlaylists, "");
    assert_eq!(hero(&ui, &m).as_deref(), Some("Loading…"));
    ui.nd.fail(
        &Browse::Playlists,
        "The server did not answer in time.".into(),
    );
    let page = pages::page(&ui, &m, &[]);
    assert_eq!(
        page.hero.as_ref().map(|h| h.title.as_str()),
        Some("Couldn't Load")
    );
    assert_eq!(
        page.hero.as_ref().map(|h| h.body.as_str()),
        Some("The server did not answer in time.")
    );
    let effect = select(&mut ui, &mut m, "nd_retry");
    assert_eq!(browse(effect), Browse::Playlists);
    assert_eq!(hero(&ui, &m).as_deref(), Some("Loading…"));

    ui.nd.fail(&Browse::Playlists, OFFLINE.into());
    assert_eq!(keys(&ui, &m), ["nd_retry", "nd_wifi"]);
    select(&mut ui, &mut m, "nd_wifi");
    assert_eq!(m.screen, Screen::Wifi);
}

#[test]
fn the_albums_page_offers_five_lists_and_opens_each() {
    let mut ui = signed_in();
    let mut m = at(Screen::NavidromeAlbums, "");
    assert_eq!(rows(&ui, &m).len(), 1);
    ui.wifi.status = WifiStatus::Connected("home".into());
    assert_eq!(
        rows(&ui, &m)
            .iter()
            .map(|r| r.label.as_str())
            .collect::<Vec<_>>(),
        [
            "Recently Played",
            "Recently Added",
            "Most Played",
            "Random",
            "A\u{2013}Z"
        ]
    );
    let effect = select(&mut ui, &mut m, "nd_list:frequent");
    assert_eq!(
        browse(effect),
        Browse::AlbumList {
            kind: AlbumKind::Frequent,
            offset: 0
        }
    );
    assert_eq!(m.screen, Screen::NavidromeAlbumList);
    assert_eq!(screens::screen_title(&m), "Most Played");
}

#[test]
fn an_album_list_asks_for_the_next_batch_near_its_end_and_only_once() {
    let mut ui = signed_in();
    ui.wifi.status = WifiStatus::Connected("home".into());
    let mut m = at(Screen::NavidromeAlbums, "");
    select(&mut ui, &mut m, "nd_list:newest");
    ui.nd.apply(Delivered::AlbumList {
        kind: AlbumKind::Newest,
        offset: 0,
        albums: (0..NAVIDROME_BATCH).map(album).collect(),
        more: true,
    });
    assert_eq!(rows(&ui, &m).len(), NAVIDROME_BATCH as usize);
    m.navigation.focus = 50;
    assert_eq!(ui.navidrome_paging(&m), None, "far from the end");
    m.navigation.focus = 91;
    let effect = ui.navidrome_paging(&m).expect("near the end");
    assert_eq!(
        browse(effect),
        Browse::AlbumList {
            kind: AlbumKind::Newest,
            offset: NAVIDROME_BATCH
        }
    );
    assert_eq!(ui.navidrome_paging(&m), None, "one batch at a time");
    let last = rows(&ui, &m).pop().expect("a last row");
    assert_eq!((last.key.as_str(), last.enabled), ("nd_more", false));
    assert_eq!(rows(&ui, &m).len(), NAVIDROME_BATCH as usize + 1);

    ui.nd.apply(Delivered::AlbumList {
        kind: AlbumKind::Newest,
        offset: NAVIDROME_BATCH,
        albums: (NAVIDROME_BATCH - 5..NAVIDROME_BATCH + 40)
            .map(album)
            .collect(),
        more: false,
    });
    // The five albums the server sent twice are listed once; the end is reached.
    assert_eq!(rows(&ui, &m).len(), NAVIDROME_BATCH as usize + 40);
    m.navigation.focus = 130;
    assert_eq!(ui.navidrome_paging(&m), None, "the server has no more");
}

#[test]
fn a_failed_batch_keeps_the_list_and_offers_to_try_again() {
    let mut ui = signed_in();
    let mut m = at(Screen::NavidromeAlbumList, "random");
    ui.nd.apply(Delivered::AlbumList {
        kind: AlbumKind::Random,
        offset: 0,
        albums: (0..NAVIDROME_BATCH).map(album).collect(),
        more: true,
    });
    m.navigation.focus = 95;
    let next = Browse::AlbumList {
        kind: AlbumKind::Random,
        offset: NAVIDROME_BATCH,
    };
    assert_eq!(browse(ui.navidrome_paging(&m).unwrap()), next);
    ui.nd.fail(&next, "No network".into());
    assert_eq!(ui.navidrome_paging(&m), None, "no asking again by itself");
    let last = rows(&ui, &m).pop().unwrap();
    assert_eq!(last.key, "nd_more_retry");
    assert_eq!(browse(select(&mut ui, &mut m, "nd_more_retry")), next);
}

#[test]
fn search_groups_artists_albums_and_songs() {
    let mut ui = signed_in();
    let mut m = at(Screen::NavidromeRoot, "");
    assert_eq!(select(&mut ui, &mut m, "nd_search"), Effect::None);
    assert_eq!(
        ui.keyboard.as_ref().map(|k| k.purpose.clone()),
        Some(keyboard::Purpose::NavidromeSearch)
    );
    let effect = ui.navidrome_search(&mut m, "north".into());
    assert!(ui.keyboard.is_none());
    assert_eq!(browse(effect), Browse::Search("north".into()));
    assert_eq!(m.screen, Screen::NavidromeSearch);
    assert_eq!(hero(&ui, &m).as_deref(), Some("Loading…"));
    ui.nd.apply(Delivered::Search {
        query: "north".into(),
        found: crate::navidrome_browse::NdFound {
            artists: vec![NdArtist {
                starred: false,
                cover: None,
                id: "ar1".into(),
                name: "Northark".into(),
                albums: 2,
            }],
            albums: vec![album(1)],
            songs: vec![song(1), song(2)],
        },
    });
    assert_eq!(
        keys(&ui, &m),
        [
            "nd_search_again",
            "nd_head:Artists",
            "nd_artist:ar1",
            "nd_head:Albums",
            "nd_album:al1",
            "nd_head:Songs",
            "nd_song:s1",
            "nd_song:s2"
        ]
    );
    // The section names only label; the focus passes over them.
    assert!(!rows(&ui, &m)[1].enabled);
    // A result opens like it does anywhere.
    assert_eq!(
        browse(select(&mut ui, &mut m, "nd_album:al1")),
        Browse::Album("al1".into())
    );
    // Nothing found says so and offers another search.
    ui.model_action(&mut m, Action::Back);
    ui.nd.apply(Delivered::Search {
        query: "north".into(),
        found: Default::default(),
    });
    assert_eq!(hero(&ui, &m).as_deref(), Some("Nothing Found"));
    assert_eq!(keys(&ui, &m), ["nd_search_again"]);
}

#[test]
fn a_page_that_is_here_stays_while_it_is_read_again_and_an_account_change_forgets_all() {
    let mut ui = signed_in();
    let id = "al1";
    ui.nd.apply(Delivered::Album {
        id: id.into(),
        page: NdSongs::default(),
    });
    ui.nd.asking(&Browse::Album(id.into()));
    assert!(matches!(ui.nd.album(id), Some(Load::Ready(_))));
    ui.nd.clear();
    assert!(ui.nd.album(id).is_none());
    assert_eq!(named("al1", "Night Drive"), "al1\u{1f}Night Drive");
}

#[test]
fn covers_are_asked_for_by_their_own_address() {
    let (key, address) = crate::navidrome_browse::cover_address("cv9");
    assert_eq!(address, "navidrome:cv9");
    assert_eq!(
        key >> 63,
        1,
        "a logo key, so an undecodable cover is settled"
    );
    assert_eq!(key, crate::navidrome_browse::cover_address("cv9").0);
}

#[test]
fn the_pages_draw_in_the_native_look() {
    let mut ui = signed_in();
    ui.nd.apply(Delivered::Album {
        id: "al1".into(),
        page: NdSongs {
            artist: "Northark".into(),
            year: Some(2021),
            cover: Some("cv1".into()),
            songs: vec![song(1), song(2)],
        },
    });
    ui.nd.apply(Delivered::Artist {
        id: "ar1".into(),
        albums: vec![album(1)],
    });
    for (screen, filter) in [
        (Screen::NavidromeRoot, String::new()),
        (Screen::NavidromeAlbums, String::new()),
        (Screen::NavidromeAlbum, named("al1", "Album 1")),
        (Screen::NavidromeArtist, named("ar1", "Northark")),
        (Screen::NavidromeArtists, String::new()),
    ] {
        let m = at(screen, &filter);
        assert!(!ui.draw(&m, &[], false).is_empty(), "{screen:?}");
    }
    // The cover of an album it has no thumbnail for is asked for.
    let wanted = ui.take_wanted_logos();
    assert!(
        wanted.iter().any(|(_, url)| url == "navidrome:cv1"),
        "{wanted:?}"
    );
}

/// The labels of the menu a hold on `key` opens.
fn menu(ui: &mut Ui, m: &mut AppModel, key: &str) -> Vec<String> {
    let at = rows(ui, m)
        .iter()
        .position(|r| r.key == key)
        .unwrap_or_else(|| panic!("{key} is not on {:?}", m.screen));
    m.navigation.focus = at;
    ui.model_action(m, Action::ContextMenu);
    ui.context_rows(m, &[])
        .iter()
        .map(|r| r.label.clone())
        .collect()
}

/// Choose `key` in the menu that is open.
fn choose(ui: &mut Ui, m: &mut AppModel, key: &str) -> Effect {
    let at = ui
        .context_rows(m, &[])
        .iter()
        .position(|r| r.key == key)
        .unwrap_or_else(|| panic!("{key} is not in the menu"));
    m.navigation.modal_focus = at;
    ui.model_action(m, Action::Select)
}

fn album_page(ui: &mut Ui) -> AppModel {
    let m = at(Screen::NavidromeAlbum, &named("al2", "Album 2"));
    ui.nd.apply(Delivered::Album {
        id: "al2".into(),
        page: NdSongs {
            artist: "Northark".into(),
            year: Some(2020),
            cover: None,
            songs: vec![song(1), song(2), song(3)],
        },
    });
    m
}

#[test]
fn a_songs_menu_plays_or_queues_it_and_an_album_page_adds_shuffle() {
    let mut ui = signed_in();
    ui.wifi.status = WifiStatus::Connected("home".into());
    let mut m = album_page(&mut ui);
    assert_eq!(
        menu(&mut ui, &mut m, "nd_song:s2"),
        [
            "Play",
            "Shuffle",
            "Play Next",
            "Add to Queue",
            "Sync to Player",
            "Add to Favorites",
            "Add to Playlist…"
        ]
    );
    let Effect::Navidrome(NavidromeRequest::Play(play)) = choose(&mut ui, &mut m, "nd_next") else {
        unreachable!("Play Next asks the player");
    };
    assert_eq!(play.how, QueueHow::Next);
    let NavidromeWhat::Songs { songs, start } = play.what else {
        unreachable!("one song");
    };
    assert_eq!(
        (
            songs.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            start
        ),
        (vec!["s2"], 0)
    );
    assert!(m.navigation.modal.is_none(), "the menu closed");

    menu(&mut ui, &mut m, "nd_song:s3");
    let Effect::Navidrome(NavidromeRequest::Play(play)) = choose(&mut ui, &mut m, "nd_queue")
    else {
        unreachable!("Add to Queue asks the player");
    };
    assert_eq!(play.how, QueueHow::Last);
    menu(&mut ui, &mut m, "nd_song:s1");
    let Effect::Navidrome(NavidromeRequest::Play(play)) = choose(&mut ui, &mut m, "nd_shuffle")
    else {
        unreachable!("Shuffle asks the player");
    };
    assert!(play.shuffle);
    let NavidromeWhat::Songs { songs, .. } = play.what else {
        unreachable!("the page");
    };
    assert_eq!(songs.len(), 3, "Shuffle mixes the whole album");
}

#[test]
fn an_album_and_a_playlist_play_whole_from_their_rows() {
    let mut ui = signed_in();
    ui.wifi.status = WifiStatus::Connected("home".into());
    let mut m = at(Screen::NavidromeAlbumList, "newest");
    ui.nd.apply(Delivered::AlbumList {
        kind: AlbumKind::Newest,
        offset: 0,
        albums: vec![album(1)],
        more: false,
    });
    let key = format!("nd_album:{}", album(1).id);
    assert_eq!(
        menu(&mut ui, &mut m, &key),
        [
            "Play",
            "Shuffle",
            "Play Next",
            "Add to Queue",
            "Add to Favorites",
            "Sync to Player"
        ]
    );
    let Effect::Navidrome(NavidromeRequest::Play(play)) = choose(&mut ui, &mut m, "nd_shuffle")
    else {
        unreachable!("Shuffle asks the player");
    };
    assert_eq!(play.what, NavidromeWhat::Album(album(1).id));
    assert_eq!(play.label, album(1).title);
    assert!(play.shuffle);

    ui.nd.apply(Delivered::Album {
        id: album(1).id,
        page: NdSongs {
            songs: vec![song(1), song(2)],
            ..Default::default()
        },
    });
    menu(&mut ui, &mut m, &key);
    let Effect::Navidrome(NavidromeRequest::Play(play)) = choose(&mut ui, &mut m, "nd_play") else {
        unreachable!("Play uses the cached album")
    };
    assert_eq!(
        play.what,
        NavidromeWhat::Songs {
            songs: vec![song(1), song(2)],
            start: 0
        }
    );
}

fn on_player(playlist: bool, id: &str, name: &str, artist: &str, complete: bool) -> SyncedItem {
    SyncedItem {
        key: format!("{}:{id}", if playlist { "playlist" } else { "album" }),
        playlist,
        id: id.into(),
        name: name.into(),
        artist: artist.into(),
        songs: 10,
        complete,
        synced_at: 0,
    }
}

#[test]
fn sync_to_player_is_on_album_and_playlist_menus_and_remove_replaces_it_once_synced() {
    let mut ui = signed_in();
    ui.wifi.status = WifiStatus::Connected("home".into());
    let mut m = at(Screen::NavidromeAlbumList, "newest");
    ui.nd.apply(Delivered::AlbumList {
        kind: AlbumKind::Newest,
        offset: 0,
        albums: vec![album(1), album(2)],
        more: false,
    });
    let first = format!("nd_album:{}", album(1).id);
    menu(&mut ui, &mut m, &first);
    let Effect::Navidrome(NavidromeRequest::Sync(items)) = choose(&mut ui, &mut m, "nd_sync")
    else {
        unreachable!("Sync asks the player");
    };
    assert_eq!(
        items,
        vec![NavidromeSyncItem {
            playlist: false,
            id: "al1".into(),
            name: "Album 1".into(),
        }]
    );
    assert!(m.navigation.modal.is_none(), "the menu closed");

    ui.nd
        .sync
        .set_items(vec![on_player(false, "al1", "Album 1", "Northark", true)]);
    let labels = menu(&mut ui, &mut m, &first);
    assert_eq!(
        labels.last().map(String::as_str),
        Some("Remove from Player")
    );
    let Effect::Navidrome(NavidromeRequest::Unsync(keys)) = choose(&mut ui, &mut m, "nd_unsync")
    else {
        unreachable!("Remove asks the player");
    };
    assert_eq!(keys, ["album:al1"]);
    let second = format!("nd_album:{}", album(2).id);
    let labels = menu(&mut ui, &mut m, &second);
    assert_eq!(labels.last().map(String::as_str), Some("Sync to Player"));
}

#[test]
fn a_playlist_and_an_album_pages_song_menu_syncs_the_whole_page() {
    let mut ui = signed_in();
    ui.wifi.status = WifiStatus::Connected("home".into());
    let mut m = album_page(&mut ui);
    menu(&mut ui, &mut m, "nd_song:s1");
    let Effect::Navidrome(NavidromeRequest::Sync(items)) = choose(&mut ui, &mut m, "nd_sync")
    else {
        unreachable!("Sync asks the player");
    };
    assert_eq!(
        (items[0].id.as_str(), items[0].name.as_str()),
        ("al2", "Album 2")
    );
    let mut m = at(Screen::NavidromePlaylists, "");
    ui.nd.apply(Delivered::Playlists(vec![NdPlaylist {
        id: "pl1".into(),
        name: "Morning Run".into(),
        songs: 12,
        seconds: 2400,
    }]));
    menu(&mut ui, &mut m, "nd_playlist:pl1");
    let Effect::Navidrome(NavidromeRequest::Sync(items)) = choose(&mut ui, &mut m, "nd_sync")
    else {
        unreachable!("Sync asks the player");
    };
    assert_eq!(items[0].key(), "playlist:pl1");
}

#[test]
fn an_artists_menu_syncs_every_album_and_removes_the_synced_ones() {
    let mut ui = signed_in();
    ui.wifi.status = WifiStatus::Connected("home".into());
    let mut m = at(Screen::NavidromeArtists, "");
    ui.nd.apply(Delivered::Artists(vec![NdArtist {
        starred: false,
        cover: None,
        id: "ar1".into(),
        name: "Northark".into(),
        albums: 2,
    }]));
    assert_eq!(
        menu(&mut ui, &mut m, "nd_artist:ar1"),
        [
            "Play",
            "Shuffle",
            "Play Next",
            "Add to Queue",
            "Add to Favorites",
            "Sync to Player"
        ]
    );
    assert_eq!(
        choose(&mut ui, &mut m, "nd_sync"),
        Effect::Navidrome(NavidromeRequest::SyncArtist {
            id: "ar1".into(),
            name: "Northark".into(),
        })
    );
    ui.nd.sync.set_items(vec![
        on_player(false, "al1", "Album 1", "Northark", true),
        on_player(false, "al9", "Other", "Vela", true),
    ]);
    assert_eq!(
        menu(&mut ui, &mut m, "nd_artist:ar1"),
        [
            "Play",
            "Shuffle",
            "Play Next",
            "Add to Queue",
            "Add to Favorites",
            "Sync to Player",
            "Remove from Player"
        ]
    );
    assert_eq!(
        choose(&mut ui, &mut m, "nd_unsync"),
        Effect::Navidrome(NavidromeRequest::Unsync(vec!["album:al1".into()]))
    );
}

#[test]
fn the_root_shows_what_is_on_the_player_and_the_sync_progress() {
    let mut ui = signed_in();
    let mut m = at(Screen::NavidromeRoot, "");
    ui.wifi.status = WifiStatus::Connected("home".into());
    let on_player_row = |ui: &Ui| rows(ui, &m).into_iter().find(|r| r.key == "nd_synced");
    assert_eq!(on_player_row(&ui).map(|r| r.secondary), Some(String::new()));
    ui.nd.sync.set_items(vec![
        on_player(false, "al1", "Album 1", "Northark", true),
        on_player(false, "al2", "Album 2", "Northark", true),
        on_player(true, "pl1", "Morning Run", "", true),
    ]);
    assert_eq!(
        on_player_row(&ui).map(|r| (r.label, r.secondary)),
        Some(("Downloaded".into(), "2 albums, 1 playlist".into()))
    );
    ui.nd.sync.line = Some("Syncing 3 of 12 \u{b7} Night Drive".into());
    ui.nd.sync.active = true;
    assert_eq!(
        on_player_row(&ui).unwrap().secondary,
        "Syncing 3 of 12 \u{b7} Night Drive"
    );
    select(&mut ui, &mut m, "nd_synced");
    assert_eq!(
        select(&mut ui, &mut m, "nd_cancel_sync"),
        Effect::Navidrome(NavidromeRequest::CancelSync)
    );
}

#[test]
fn on_this_player_lists_synced_items_removes_them_and_marks_the_browse_lists() {
    let mut ui = signed_in();
    let mut m = at(Screen::NavidromeSynced, "");
    assert_eq!(hero(&ui, &m).as_deref(), Some("Nothing Synced"));
    ui.nd.sync.set_items(vec![
        on_player(false, "al1", "Album 1", "Northark", true),
        on_player(true, "pl1", "Morning Run", "", false),
    ]);
    let all = rows(&ui, &m);
    assert_eq!(all[0].secondary, "Northark \u{b7} 10 songs");
    assert_eq!(
        all[1].secondary,
        "Playlist \u{b7} 10 songs \u{b7} Incomplete"
    );
    assert_eq!(screens::screen_title(&m), "Downloaded");
    assert_eq!(
        menu(&mut ui, &mut m, "nd_synced:album:al1"),
        [
            "Play",
            "Shuffle",
            "Play Next",
            "Add to Queue",
            "Remove from Player"
        ]
    );
    assert_eq!(
        choose(&mut ui, &mut m, "nd_unsync"),
        Effect::Navidrome(NavidromeRequest::Unsync(vec!["album:al1".into()]))
    );
    // Select opens the album page.
    let effect = select(&mut ui, &mut m, "nd_synced:album:al1");
    assert_eq!(browse(effect), Browse::Album("saved:al1".into()));
    assert_eq!(m.screen, Screen::NavidromeAlbum);

    // A synced album says so in the lists, and a synced playlist too.
    let mut m = at(Screen::NavidromeAlbumList, "newest");
    ui.nd.apply(Delivered::AlbumList {
        kind: AlbumKind::Newest,
        offset: 0,
        albums: vec![album(1), album(2)],
        more: false,
    });
    let secondary: Vec<String> = rows(&ui, &m).into_iter().map(|r| r.secondary).collect();
    assert_eq!(secondary[0], "Northark \u{b7} 2020 \u{b7} On this player");
    assert_eq!(secondary[1], "Northark \u{b7} 2020");
    m.screen = Screen::NavidromePlaylists;
    ui.nd.apply(Delivered::Playlists(vec![NdPlaylist {
        id: "pl1".into(),
        name: "Morning Run".into(),
        songs: 12,
        seconds: 2400,
    }]));
    assert!(rows(&ui, &m)[0].secondary.ends_with("On this player"));
}

#[test]
fn what_is_on_the_player_survives_clearing_the_pages() {
    let mut ui = signed_in();
    ui.nd
        .sync
        .set_items(vec![on_player(false, "al1", "Album 1", "Northark", true)]);
    ui.nd.clear();
    assert_eq!(ui.nd.sync.items.len(), 1);
}

#[test]
fn now_playing_uses_server_ids_and_up_next_uses_the_selected_entry() {
    let mut ui = signed_in();
    let mut m = at(Screen::NowPlaying, "");
    let mut first = song(1);
    first.album = "Shared name".into();
    first.links.album = Some("album-one".into());
    first.links.artist = Some("artist-one".into());
    let mut next = first.clone();
    next.id = "s2".into();
    next.links.album = Some("album-two".into());
    m.replace_queue(vec![Track::navidrome(&first), Track::navidrome(&next)], 0)
        .unwrap();
    for (key, screen, read) in [
        (
            "go_album",
            Screen::NavidromeAlbum,
            Browse::Album("album-one".into()),
        ),
        (
            "go_artist",
            Screen::NavidromeArtist,
            Browse::Artist("artist-one".into()),
        ),
    ] {
        ui.model_action(&mut m, Action::ContextMenu);
        let rows = ui.context_rows(&m, &[]);
        assert!(rows.iter().any(|row| row.key == key));
        assert!(!rows
            .iter()
            .any(|row| matches!(row.key.as_str(), "fav_toggle" | "add_playlist")));
        assert_eq!(
            ui.context_action(&mut m, &[], key),
            Effect::Navidrome(NavidromeRequest::Browse(read))
        );
        assert_eq!(m.screen, screen);
        ui.model_action(&mut m, Action::Back);
        assert_eq!(m.screen, Screen::NowPlaying);
    }
    m.screen = Screen::Queue;
    m.navigation.context_key = Some(format!("queue:{}", m.queue_entry_ids[1].0));
    assert_eq!(
        ui.context_action(&mut m, &[], "go_album"),
        Effect::Navidrome(NavidromeRequest::Browse(Browse::Album("album-two".into())))
    );
    assert_eq!(m.queue_position, 0);
}

#[test]
fn restored_songs_without_links_search_the_server() {
    let mut ui = signed_in();
    let mut m = at(Screen::NowPlaying, "");
    let mut track = Track::navidrome(&song(1));
    track.navidrome_links = None;
    m.replace_queue(vec![track], 0).unwrap();
    assert_eq!(
        ui.context_action(&mut m, &[], "go_artist"),
        Effect::Navidrome(NavidromeRequest::Browse(Browse::Search("Northark".into())))
    );
}

#[test]
fn streamed_song_actions_keep_the_selected_id_and_return_to_the_song() {
    use reborn_core::NavidromeEdit;
    let mut ui = signed_in();
    ui.wifi.status = WifiStatus::Connected("home".into());
    let mut m = at(Screen::NowPlaying, "");
    m.replace_queue(
        vec![Track::navidrome(&song(4)), Track::navidrome(&song(5))],
        0,
    )
    .unwrap();
    ui.model_action(&mut m, Action::ContextMenu);
    assert_eq!(
        choose(&mut ui, &mut m, "nd_favorite"),
        Effect::Navidrome(NavidromeRequest::Edit(NavidromeEdit::Favorite {
            song: "s4".into(),
            starred: true
        }))
    );
    ui.model_action(&mut m, Action::ContextMenu);
    assert_eq!(
        choose(&mut ui, &mut m, "nd_add"),
        Effect::Navidrome(NavidromeRequest::Browse(Browse::Playlists))
    );
    m.queue_position = 1;
    ui.nd.apply(Delivered::Playlists(vec![NdPlaylist {
        id: "p1".into(),
        name: "Trips".into(),
        songs: 2,
        seconds: 320,
    }]));
    assert_eq!(keys(&ui, &m), ["nd_create", "nd_add_to:p1"]);
    assert_eq!(
        select(&mut ui, &mut m, "nd_add_to:p1"),
        Effect::Navidrome(NavidromeRequest::Edit(NavidromeEdit::Add {
            playlist: "p1".into(),
            song: "s4".into()
        }))
    );
    assert_eq!(m.screen, Screen::NowPlaying);
    ui.model_action(&mut m, Action::ContextMenu);
    choose(&mut ui, &mut m, "lyrics");
    assert_eq!(m.screen, Screen::Lyrics);
}

#[test]
fn duplicate_playlist_rows_remove_the_selected_occurrence() {
    let mut ui = signed_in();
    ui.wifi.status = WifiStatus::Connected("home".into());
    let mut m = at(Screen::NavidromePlaylist, &named("p1", "Trips"));
    ui.nd.apply(Delivered::Playlist {
        id: "p1".into(),
        page: NdSongs {
            songs: vec![song(1), song(2), song(1)],
            ..Default::default()
        },
    });
    m.navigation.focus = 2;
    ui.model_action(&mut m, Action::ContextMenu);
    assert_eq!(
        choose(&mut ui, &mut m, "nd_remove"),
        Effect::Navidrome(NavidromeRequest::Edit(reborn_core::NavidromeEdit::Remove {
            playlist: "p1".into(),
            song: "s1".into(),
            index: 2
        }))
    );
}

#[test]
fn favorites_use_the_server_list_without_playlist_mutations() {
    let mut ui = signed_in();
    ui.wifi.status = WifiStatus::Connected("home".into());
    let mut m = at(Screen::NavidromeRoot, "");
    assert_eq!(
        select(&mut ui, &mut m, "nd_favorites"),
        Effect::Navidrome(NavidromeRequest::Browse(Browse::Favorites))
    );
    ui.nd.apply(Delivered::Playlist {
        id: String::new(),
        page: NdSongs {
            songs: vec![song(1)],
            ..Default::default()
        },
    });
    ui.nd.set_starred("s1", true);
    let labels = menu(&mut ui, &mut m, "nd_song:s1");
    assert!(labels.iter().any(|label| label == "Remove from Favorites"));
    assert!(!labels
        .iter()
        .any(|label| label == "Remove from Playlist" || label == "Sync to Player"));
    ui.nd.set_starred("s1", false);
    assert!(keys(&ui, &m).is_empty());
}

#[test]
fn create_and_rename_keep_the_server_ids() {
    use reborn_core::NavidromeEdit;
    let mut ui = signed_in();
    ui.wifi.status = WifiStatus::Connected("home".into());
    let mut m = album_page(&mut ui);
    menu(&mut ui, &mut m, "nd_song:s2");
    choose(&mut ui, &mut m, "nd_add");
    ui.nd.apply(Delivered::Playlists(vec![]));
    select(&mut ui, &mut m, "nd_create");
    ui.keyboard.as_mut().unwrap().text = "  Jazz  ".into();
    assert_eq!(
        ui.model_action(&mut m, Action::ContextMenu),
        Effect::Navidrome(NavidromeRequest::Edit(NavidromeEdit::Create {
            song: "s2".into(),
            name: "Jazz".into()
        }))
    );
    assert_eq!(m.screen, Screen::NavidromeAlbum);
    let mut m = at(Screen::NavidromePlaylists, "");
    ui.nd.apply(Delivered::Playlists(vec![NdPlaylist {
        id: "pl1".into(),
        name: "Jazz".into(),
        songs: 1,
        seconds: 120,
    }]));
    menu(&mut ui, &mut m, "nd_playlist:pl1");
    choose(&mut ui, &mut m, "nd_rename");
    assert_eq!(ui.keyboard.as_ref().unwrap().text, "Jazz");
    ui.keyboard.as_mut().unwrap().text = "Night".into();
    assert_eq!(
        ui.model_action(&mut m, Action::ContextMenu),
        Effect::Navidrome(NavidromeRequest::Edit(NavidromeEdit::Rename {
            playlist: "pl1".into(),
            name: "Night".into()
        }))
    );
}

#[test]
fn navidrome_artist_letters_skip_only_the() {
    let mut ui = signed_in();
    let m = at(Screen::NavidromeArtists, "");
    let artists = [
        "A Setting Sun",
        "An Artist",
        "the bird and the bee",
        "La Sera",
        "The Smiths",
    ]
    .into_iter()
    .map(|name| NdArtist {
        starred: false,
        id: name.into(),
        name: name.into(),
        cover: None,
        albums: 1,
    })
    .collect();
    ui.nd.apply(Delivered::Artists(artists));
    for (index, letter) in "AABLS".chars().enumerate() {
        assert_eq!(ui.row_letter(&m, &[], index), Some(letter));
    }
}

#[test]
fn fast_artist_scroll_jumps_both_ways_and_ignores_the_article() {
    let mut ui = signed_in();
    let mut m = at(Screen::NavidromeArtists, "");
    let artists = (0..60)
        .map(|n| NdArtist {
            starred: false,
            cover: None,
            id: n.to_string(),
            name: format!("The {} {n}", ["Alpha", "Bravo", "Charlie"][n / 20]),
            albums: 1,
        })
        .collect();
    ui.nd.apply(Delivered::Artists(artists));
    ui.model_action(&mut m, Action::WheelClockwise(1));
    assert_eq!(m.navigation.focus, 1);
    assert!(ui.fast_scroll_until.is_none());
    ui.model_action(&mut m, Action::WheelClockwise(3));
    assert!(ui.fast_scroll_until.is_some());
    assert_eq!(ui.row_letter(&m, &[], m.navigation.focus), Some('A'));
    ui.model_action(&mut m, Action::WheelClockwise(1));
    assert_eq!(m.navigation.focus, 20);
    assert_eq!(ui.row_letter(&m, &[], 20), Some('B'));
    ui.model_action(&mut m, Action::WheelCounterClockwise(1));
    assert_eq!(m.navigation.focus, 0);
}

#[test]
fn alphabetical_album_spin_prefetches_once_and_crosses_a_batch() {
    let mut ui = signed_in();
    let kind = AlbumKind::AlphabeticalByName;
    let mut m = at(Screen::NavidromeAlbumList, kind.key());
    ui.nd.apply(Delivered::AlbumList {
        kind,
        offset: 0,
        albums: (0..100).map(album).collect(),
        more: true,
    });
    let effect = ui.model_action(&mut m, Action::WheelClockwise(3));
    assert_eq!(browse(effect), Browse::AlbumList { kind, offset: 100 });
    assert!(ui.navidrome_paging(&m).is_none());
    assert_eq!(ui.row_letter(&m, &[], 100), None);
    assert_eq!(ui.letter_step(&m, &[], true), Some(99));
    let mut b = album(101);
    b.title = "Bravo".into();
    ui.nd.apply(Delivered::AlbumList {
        kind,
        offset: 100,
        albums: vec![album(100), b],
        more: false,
    });
    ui.model_action(&mut m, Action::WheelClockwise(1));
    assert_eq!(m.navigation.focus, 101);
    assert_eq!(ui.row_letter(&m, &[], 101), Some('B'));
    m.settings.fast_scroll.album_views = false;
    assert!(!Ui::lettered(&m));
    m.settings.fast_scroll.album_views = true;
    for kind in [AlbumKind::Newest, AlbumKind::Frequent, AlbumKind::Random] {
        m.navigation.filter = kind.key().into();
        assert!(!Ui::lettered(&m));
    }
}

#[test]
fn refreshed_catalog_keeps_selection_by_id_and_clamps_after_removal() {
    let mut ui = signed_in();
    let kind = AlbumKind::AlphabeticalByName;
    let mut m = at(Screen::NavidromeAlbumList, kind.key());
    let page = |ids: Vec<u32>| Delivered::AlbumList {
        kind,
        offset: 0,
        more: false,
        albums: ids.into_iter().map(album).collect(),
    };
    ui.nd.apply(page(vec![1, 2, 3]));
    m.navigation.focus = 1;
    ui.nd_deliver(&mut m, page(vec![0, 1, 2, 3]));
    assert_eq!(m.navigation.focus, 2);
    ui.nd_deliver(&mut m, page(vec![1]));
    assert_eq!(m.navigation.focus, 0);
    assert_eq!(keys(&ui, &m), ["nd_album:al1"]);
    m.screen = Screen::NavidromeArtists;
    m.navigation.focus = 3;
    ui.nd_deliver(&mut m, page(vec![]));
    assert_eq!(m.navigation.focus, 3);
}

#[test]
fn reconnect_retries_the_missing_catalog_batch_only_once() {
    let mut ui = signed_in();
    let kind = AlbumKind::AlphabeticalByName;
    let m = at(Screen::NavidromeAlbumList, kind.key());
    ui.nd.apply(Delivered::AlbumList {
        kind,
        offset: 0,
        albums: vec![album(1)],
        more: true,
    });
    let next = Browse::AlbumList { kind, offset: 1 };
    ui.nd.fail(&next, OFFLINE.into());
    assert!(ui.nd_resume_online(&m).is_none());
    ui.wifi.status = WifiStatus::NoInternet("LAN".into());
    assert_eq!(ui.nd_resume_online(&m), Some(next.clone()));
    assert!(ui.nd_resume_online(&m).is_none());
    ui.nd.fail(&next, "Not authorized".into());
    assert!(ui.nd_resume_online(&m).is_none());
}

#[test]
fn resetting_the_catalog_reopens_a_visible_page_once() {
    let mut ui = signed_in();
    let m = at(Screen::NavidromeArtists, "");
    ui.nd.apply(Delivered::Artists(vec![]));
    ui.nd.clear_catalog();
    assert_eq!(ui.nd_resume_online(&m), Some(Browse::Artists));
    assert!(ui.nd_resume_online(&m).is_none());
    ui.nd.clear_catalog();
    ui.navidrome.signed_in = false;
    assert!(ui.nd_resume_online(&m).is_none());
}

#[test]
fn artists_after_wake_offer_retry_and_reload_once_on_connection() {
    let mut ui = signed_in();
    let mut m = at(Screen::NavidromeArtists, "");
    ui.wifi.status = WifiStatus::Connecting("home".into());
    ui.nd.fail(&Browse::Artists, OFFLINE.into());
    assert_eq!(
        rows(&ui, &m)
            .into_iter()
            .map(|r| r.label)
            .collect::<Vec<_>>(),
        ["Try Again", "Connect to Wi-Fi"]
    );
    assert!(ui.nd_resume_online(&m).is_none());
    assert_eq!(browse(select(&mut ui, &mut m, "nd_retry")), Browse::Artists);
    ui.nd.fail(&Browse::Artists, OFFLINE.into());
    ui.wifi.status = WifiStatus::Connected("home".into());
    assert_eq!(ui.nd_resume_online(&m), Some(Browse::Artists));
    assert_eq!(hero(&ui, &m).as_deref(), Some("Loading…"));
    assert!(ui.nd_resume_online(&m).is_none());
    ui.nd_deliver(
        &mut m,
        Delivered::Artists(vec![NdArtist {
            starred: false,
            cover: None,
            id: "id".into(),
            name: "Artist".into(),
            albums: 1,
        }]),
    );
    assert_eq!(keys(&ui, &m), ["nd_artist:id"]);
    assert!(ui.nd_resume_online(&m).is_none());
}

#[test]
fn live_pages_retry_only_visible_offline_reads() {
    for (screen, filter, read) in [
        (Screen::NavidromePlaylists, String::new(), Browse::Playlists),
        (
            Screen::NavidromePlaylist,
            named("", "Favorites"),
            Browse::Favorites,
        ),
        (
            Screen::NavidromePlaylist,
            named("id", "My playlist"),
            Browse::Playlist("id".into()),
        ),
        (
            Screen::NavidromeSearch,
            "jazz".into(),
            Browse::Search("jazz".into()),
        ),
    ] {
        let mut ui = signed_in();
        let m = at(screen, &filter);
        ui.nd.fail(&read, OFFLINE.into());
        assert!(ui.nd_resume_online(&m).is_none());
        ui.wifi.status = WifiStatus::NoInternet("home".into());
        assert!(ui.nd_resume_online(&at(Screen::Wifi, "")).is_none());
        assert_eq!(ui.nd_resume_online(&m), Some(read.clone()));
        assert!(ui.nd_resume_online(&m).is_none());
        ui.nd.fail(&read, "Not authorized".into());
        assert!(ui.nd_resume_online(&m).is_none());
    }
}

#[test]
fn virtual_album_and_playlist_windows_match_the_menu_including_the_tail() {
    let mut ui = signed_in();
    let kind = AlbumKind::AlphabeticalByName;
    let m = at(Screen::NavidromeAlbumList, kind.key());
    ui.nd.apply(Delivered::AlbumList {
        kind,
        offset: 0,
        albums: (0..5000).map(album).collect(),
        more: true,
    });
    let next = Browse::AlbumList { kind, offset: 5000 };
    ui.nd.asking(&next);
    assert_eq!(ui.window(&m).unwrap().selectable(), 5000);
    assert_eq!(ui.visible_rows(&m, &[], 4997, 6), rows(&ui, &m)[4997..]);
    ui.nd.fail(&next, OFFLINE.into());
    assert_eq!(ui.window(&m).unwrap().selectable(), 5001);
    assert_eq!(ui.row_at(&m, &[], 5000).unwrap().key, "nd_more_retry");
    let songs: Vec<_> = (0..500).map(song).collect();
    let seconds = songs.iter().map(|s| s.seconds).sum::<u32>();
    ui.nd.apply(Delivered::Playlist {
        id: "p".into(),
        page: NdSongs {
            songs,
            ..Default::default()
        },
    });
    let m = at(Screen::NavidromePlaylist, &named("p", "Mix"));
    assert_eq!(ui.nd.seconds("p", true), seconds);
    assert_eq!(ui.visible_rows(&m, &[], 494, 6), rows(&ui, &m)[494..]);
}

#[test]
fn artist_tiles_prefer_portraits_and_fall_back_to_album_art_by_id() {
    use reborn_graphics::Tex;
    let mut ui = signed_in();
    let m = at(Screen::NavidromeArtists, "");
    let artist = |id: &str, albums| NdArtist {
        starred: false,
        id: id.into(),
        name: "Same name".into(),
        cover: Some(format!("portrait-{id}")),
        albums,
    };
    ui.nd
        .apply(Delivered::Artists(vec![artist("a", 1), artist("b", 2)]));
    let mut record = album(9);
    record.artist_id = Some("a".into());
    let page = |albums| Delivered::AlbumList {
        kind: AlbumKind::AlphabeticalByName,
        offset: 0,
        albums,
        more: false,
    };
    ui.nd.apply(page(vec![record.clone()]));
    ui.draw(&m, &[], false);
    let wanted = ui.take_wanted_logos();
    assert!(wanted.iter().any(|(_, url)| url == "navidrome:cv9"));
    assert!(wanted.iter().any(|(_, url)| url == "navidrome:portrait-a"));
    assert!(wanted.iter().any(|(_, url)| url == "navidrome:portrait-b"));
    let cover = crate::navidrome_browse::cover_address("cv9").0;
    let portrait = crate::navidrome_browse::cover_address("portrait-a").0;
    ui.set_resident_thumbs([cover]);
    let frame = ui.draw(&m, &[], false);
    assert!(frame.iter().any(|q| q.tex == Tex::Thumb(cover)));
    ui.set_resident_thumbs([cover, portrait]);
    let frame = ui.draw(&m, &[], false);
    assert!(frame.iter().any(|q| q.tex == Tex::Thumb(portrait)));
    // Both the portrait and the second artist's initials get Music's circular mask.
    for y in [45., 98.] {
        let mut expected = crate::canvas::Canvas::default();
        crate::components::round_cover(&mut expected, 20., y, 38., false);
        for corner in expected.draw {
            assert!(frame.iter().any(|q| q.tex == Tex::Mask
                && q.x == corner.x
                && q.y == corner.y
                && q.src == corner.src));
        }
    }
    assert!(!frame.iter().any(|q| q.tex == Tex::Thumb(cover)));
    ui.nd.apply(page(vec![]));
    assert_eq!(ui.nd.artist_cover(&artist("a", 1)), None);
    ui.nd.apply(Delivered::Artist {
        id: "a".into(),
        albums: vec![
            NdAlbum {
                starred: false,
                cover: None,
                ..album(8)
            },
            record,
        ],
    });
    assert_eq!(ui.nd.artist_cover(&artist("a", 1)), Some("cv9"));
}

#[test]
fn album_selection_survives_home_and_refresh_before_reentry() {
    let mut ui = signed_in();
    let kind = AlbumKind::AlphabeticalByName;
    let mut m = at(Screen::NavidromeAlbumList, kind.key());
    let page = |ids: Vec<u32>| Delivered::AlbumList {
        kind,
        offset: 0,
        more: false,
        albums: ids.into_iter().map(album).collect(),
    };
    ui.nd.apply(page(vec![1, 2, 3]));
    m.navigation.focus = 2;
    ui.normalize(&mut m, &[]);
    Ui::home(&mut m);
    ui.normalize(&mut m, &[]);
    ui.nd.apply(page(vec![2, 3]));
    Ui::go(&mut m, Screen::NavidromeAlbumList, kind.key());
    ui.normalize(&mut m, &[]);
    assert_eq!(m.navigation.focus, 1);
}

#[test]
fn empty_nav_search_clears_results_and_a_new_search_starts_blank() {
    let mut ui = signed_in();
    let mut m = at(Screen::NavidromeRoot, "");
    select(&mut ui, &mut m, "nd_search");
    ui.keyboard.as_mut().unwrap().text = " sf ".into();
    let effect = ui.model_action(&mut m, Action::ContextMenu);
    assert_eq!(browse(effect), Browse::Search("sf".into()));
    ui.nd.apply(Delivered::Search {
        query: "sf".into(),
        found: Default::default(),
    });
    select(&mut ui, &mut m, "nd_search_again");
    let field = &mut ui.keyboard.as_mut().unwrap().text;
    assert_eq!(field, "sf");
    field.clear();
    assert_eq!(ui.model_action(&mut m, Action::ContextMenu), Effect::None);
    assert!(ui.keyboard.is_none());
    assert_eq!(m.screen, Screen::NavidromeRoot);
    assert!(ui.nd.found("sf").is_none());
    ui.navidrome_search(&mut m, "other".into());
    ui.model_action(&mut m, Action::Back);
    select(&mut ui, &mut m, "nd_search");
    assert!(ui.keyboard.as_ref().unwrap().text.is_empty());
}

#[test]
fn offline_song_options_use_known_playlists_and_keep_server_only_edits_hidden() {
    let mut ui = signed_in();
    let mut m = at(Screen::NavidromePlaylist, &named("saved:p1", "Mix"));
    ui.nd.apply(Delivered::Playlist {
        id: "saved:p1".into(),
        page: NdSongs {
            songs: vec![song(2)],
            ..Default::default()
        },
    });
    let labels = menu(&mut ui, &mut m, "nd_song:s2");
    assert!(labels.iter().any(|label| label == "Add to Favorites"));
    assert!(!labels.iter().any(|label| label == "Remove from Playlist"));
    choose(&mut ui, &mut m, "nd_add");
    ui.nd.offline_targets = vec![NdPlaylist {
        id: "p2".into(),
        name: "Another".into(),
        songs: 0,
        seconds: 0,
    }];
    ui.nd.apply(Delivered::Playlists(Vec::new()));
    assert_eq!(keys(&ui, &m), ["nd_add_to:p2"]);
    assert_eq!(
        select(&mut ui, &mut m, "nd_add_to:p2"),
        Effect::Navidrome(NavidromeRequest::Edit(reborn_core::NavidromeEdit::Add {
            playlist: "p2".into(),
            song: "s2".into()
        }))
    );
}

#[test]
fn format_can_be_changed_without_losing_the_sync_subject() {
    let mut ui = signed_in();
    ui.wifi.status = WifiStatus::Connected("home".into());
    ui.navidrome.sync_format = "Original".into();
    let mut m = album_page(&mut ui);
    menu(&mut ui, &mut m, "nd_song:s2");
    assert_eq!(
        choose(&mut ui, &mut m, "nd_format"),
        Effect::Navidrome(NavidromeRequest::NextSyncFormat)
    );
    assert_eq!(m.navigation.modal, Some(Modal::ContextMenu));
    assert!(matches!(
        choose(&mut ui, &mut m, "nd_sync"),
        Effect::Navidrome(NavidromeRequest::Sync(_))
    ));
}

#[test]
fn search_preview_and_results_request_service_covers_and_round_portraits() {
    use reborn_graphics::Tex;
    let mut ui = signed_in();
    ui.wifi.status = crate::WifiStatus::NoInternet("LAN".into());
    let mut m = at(Screen::Search, "");
    ui.open_library_search(&mut m, &[]);
    let mut track = song(1);
    track.links.album = Some("al1".into());
    ui.nd.apply(Delivered::Search {
        query: "north".into(),
        found: crate::navidrome_browse::NdFound {
            artists: vec![NdArtist {
                starred: false,
                id: "ar1".into(),
                name: "Northark".into(),
                albums: 1,
                cover: Some("portrait".into()),
            }],
            albums: vec![album(1)],
            songs: vec![track],
        },
    });
    ui.keyboard.as_mut().unwrap().text = "north".into();
    ui.search_typed(&mut m, &[]);
    ui.draw(&m, &[], false);
    let wanted = ui.take_wanted_logos();
    let portrait = crate::navidrome_browse::cover_address("portrait");
    let cover = crate::navidrome_browse::cover_address("cv1");
    assert!(
        wanted.contains(&portrait) && wanted.contains(&cover),
        "{wanted:?}"
    );
    let artist = Item::new("Northark", "nd_artist:ar1");
    assert!(matches!(
        crate::search_art::resolve(&ui, &m, &artist),
        Some(crate::skin::service_art::Art::Portrait(None))
    ));
    ui.set_resident_thumbs([portrait.0, cover.0]);
    let preview = ui.draw(&m, &[], false);
    assert!(
        preview
            .iter()
            .filter(|q| q.tex == Tex::Thumb(portrait.0))
            .count()
            > 1
    );
    ui.fold_search(&mut m, &[]);
    let results = ui.draw(&m, &[], false);
    assert!(results.iter().any(|q| q.tex == Tex::Thumb(portrait.0)));
    assert!(results.iter().any(|q| q.tex == Tex::Thumb(cover.0)));
    let track = Item::new("Song 1", "nd_song:s1");
    assert!(
        matches!(crate::search_art::resolve(&ui,&m,&track),Some(crate::skin::service_art::Art::Image{address,..}) if address==cover)
    );
}

#[test]
fn genres_and_songs_are_paged_and_never_edit_a_virtual_playlist() {
    let mut ui = signed_in();
    ui.wifi.status = WifiStatus::Connected("home".into());
    let mut m = at(Screen::NavidromeRoot, "");
    assert_eq!(browse(select(&mut ui, &mut m, "nd_genres")), Browse::Genres);
    ui.nd.apply(Delivered::Genres(vec!["Jazz".into()]));
    assert_eq!(
        browse(select(&mut ui, &mut m, "nd_genre:Jazz")),
        Browse::Tracks {
            genre: "Jazz".into(),
            offset: 0
        }
    );
    ui.nd.apply(Delivered::Tracks {
        genre: "Jazz".into(),
        offset: 0,
        songs: (0..=TRACK_BATCH).map(song).collect(),
    });
    let list = keys(&ui, &m);
    assert_eq!(list.len(), TRACK_BATCH as usize + 1);
    assert_eq!(list.last().unwrap(), "nd_next_tracks");
    assert!(!ui
        .navidrome_context_rows(&m, &list[0])
        .iter()
        .any(|i| matches!(i.key.as_str(), "nd_remove" | "nd_sync")));
    assert_eq!(
        browse(select(&mut ui, &mut m, "nd_next_tracks")),
        Browse::Tracks {
            genre: "Jazz".into(),
            offset: TRACK_BATCH
        }
    );
}

#[test]
fn albums_open_directly_and_hold_changes_the_default() {
    let mut ui = signed_in();
    ui.wifi.status = WifiStatus::Connected("home".into());
    let mut m = at(Screen::NavidromeRoot, "");
    assert!(menu(&mut ui, &mut m, "nd_albums").contains(&"Most Played".to_string()));
    assert_eq!(ui.modal_copy(&m).0, "Sort Albums");
    assert!(matches!(
        ui.context_rows(&m, &[])[m.navigation.modal_focus].kind,
        RowKind::Check(true)
    ));
    choose(&mut ui, &mut m, "album_sort:frequent");
    assert_eq!(m.screen, Screen::NavidromeAlbumList);
    assert_eq!(m.navigation.filter, "frequent");
    assert_eq!(m.settings.music_album_sort, "frequent");
}

#[test]
fn track_pages_prefetch_in_place_and_retry_without_losing_the_first_page() {
    let mut ui = signed_in();
    ui.wifi.status = WifiStatus::Connected("home".into());
    let mut m = at(Screen::NavidromeRoot, "");
    select(&mut ui, &mut m, "nd_songs");
    ui.nd.apply(Delivered::Tracks {
        genre: String::new(),
        offset: 0,
        songs: (0..=TRACK_BATCH).map(song).collect(),
    });
    m.navigation.focus = 245;
    let request = browse(ui.navidrome_paging(&m).unwrap());
    assert!(ui.navidrome_paging(&m).is_none());
    ui.nd.fail(&request, "timeout".into());
    assert_eq!(keys(&ui, &m)[245], "nd_song:s245");
    assert!(ui.navidrome_paging(&m).is_none());
    assert_eq!(browse(select(&mut ui, &mut m, "nd_next_tracks")), request);
    ui.nd_deliver(
        &mut m,
        Delivered::Tracks {
            genre: String::new(),
            offset: TRACK_BATCH,
            songs: vec![song(250)],
        },
    );
    assert_eq!(keys(&ui, &m)[m.navigation.focus], "nd_song:s250");
    assert!(Ui::lettered(&m));
    assert_eq!(ui.nd_letter(&m, 250), Some('S'));
    ui.model_action(&mut m, Action::Back);
    assert_eq!(m.screen, Screen::NavidromeRoot);
}

#[test]
fn favorites_include_groups_without_songs() {
    let mut ui = signed_in();
    let m = at(Screen::NavidromePlaylist, &named("", "Favorites"));
    ui.nd.apply(Delivered::Favorites(navidrome_browse::NdFound {
        artists: vec![NdArtist {
            id: "a".into(),
            name: "Artist".into(),
            starred: false,
            albums: 1,
            cover: None,
        }],
        albums: vec![album(1)],
        songs: vec![],
    }));
    assert_eq!(keys(&ui, &m), ["nd_artist:a", "nd_album:al1"]);
    assert!(ui.nd.find_artist("a").unwrap().starred);
}

#[test]
fn downloads_hold_exposes_cancel() {
    let mut ui = signed_in();
    let mut m = at(Screen::NavidromeRoot, "");
    ui.nd.sync.active = true;
    assert!(menu(&mut ui, &mut m, "nd_synced").contains(&"Cancel Sync".into()));
    assert_eq!(
        choose(&mut ui, &mut m, "transfer:nd_cancel_sync"),
        Effect::Navidrome(NavidromeRequest::CancelSync)
    );
}
