//! The Navidrome library pages: opening them, drilling down and back, loading and error
//! states, paging, and Home's entry.
use crate::navidrome_browse::{
    named, Delivered, Load, NdAlbum, NdArtist, NdPlaylist, NdSong, NdSongs, SyncedItem, OFFLINE,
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
    assert_eq!(
        keys(&ui, &m),
        [
            "nd_artists",
            "nd_albums",
            "nd_playlists",
            "nd_search",
            "nd_synced"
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
            id: "ar1".into(),
            name: "Northark".into(),
            albums: 2,
        },
        NdArtist {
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

    // Offline: the way on is Wi-Fi, not another try.
    ui.nd.fail(&Browse::Playlists, OFFLINE.into());
    assert_eq!(keys(&ui, &m), ["nd_wifi"]);
    select(&mut ui, &mut m, "nd_wifi");
    assert_eq!(m.screen, Screen::Wifi);
}

#[test]
fn the_albums_page_offers_four_lists_and_opens_each() {
    let mut ui = signed_in();
    let mut m = at(Screen::NavidromeAlbums, "");
    assert_eq!(
        rows(&ui, &m)
            .iter()
            .map(|r| r.label.as_str())
            .collect::<Vec<_>>(),
        ["Recently Added", "Most Played", "Random", "A\u{2013}Z"]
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
    let mut m = album_page(&mut ui);
    assert_eq!(
        menu(&mut ui, &mut m, "nd_song:s2"),
        [
            "Play",
            "Shuffle",
            "Play Next",
            "Add to Queue",
            "Sync to Player"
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
    }
}

#[test]
fn sync_to_player_is_on_album_and_playlist_menus_and_remove_replaces_it_once_synced() {
    let mut ui = signed_in();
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

    ui.nd.sync.items = vec![on_player(false, "al1", "Album 1", "Northark", true)];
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
    let mut m = at(Screen::NavidromeArtists, "");
    ui.nd.apply(Delivered::Artists(vec![NdArtist {
        id: "ar1".into(),
        name: "Northark".into(),
        albums: 2,
    }]));
    assert_eq!(menu(&mut ui, &mut m, "nd_artist:ar1"), ["Sync to Player"]);
    assert_eq!(
        choose(&mut ui, &mut m, "nd_sync"),
        Effect::Navidrome(NavidromeRequest::SyncArtist {
            id: "ar1".into(),
            name: "Northark".into(),
        })
    );
    ui.nd.sync.items = vec![
        on_player(false, "al1", "Album 1", "Northark", true),
        on_player(false, "al9", "Other", "Vela", true),
    ];
    assert_eq!(
        menu(&mut ui, &mut m, "nd_artist:ar1"),
        ["Sync to Player", "Remove from Player"]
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
    let on_player_row = |ui: &Ui| rows(ui, &m).into_iter().find(|r| r.key == "nd_synced");
    assert_eq!(on_player_row(&ui).map(|r| r.secondary), Some(String::new()));
    ui.nd.sync.items = vec![
        on_player(false, "al1", "Album 1", "Northark", true),
        on_player(false, "al2", "Album 2", "Northark", true),
        on_player(true, "pl1", "Morning Run", "", true),
    ];
    assert_eq!(
        on_player_row(&ui).map(|r| (r.label, r.secondary)),
        Some(("On This Player".into(), "2 albums, 1 playlist".into()))
    );
    ui.nd.sync.line = Some("Syncing 3 of 12 \u{b7} Night Drive".into());
    ui.nd.sync.active = true;
    let all = rows(&ui, &m);
    let line = all
        .iter()
        .find(|r| r.key == "nd_sync_line")
        .expect("progress row");
    assert_eq!(line.label, "Syncing 3 of 12 \u{b7} Night Drive");
    assert!(!line.enabled, "a line to read, not a row to press");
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
    ui.nd.sync.items = vec![
        on_player(false, "al1", "Album 1", "Northark", true),
        on_player(true, "pl1", "Morning Run", "", false),
    ];
    let all = rows(&ui, &m);
    assert_eq!(all[0].secondary, "Northark \u{b7} 10 songs");
    assert_eq!(
        all[1].secondary,
        "Playlist \u{b7} 10 songs \u{b7} Incomplete"
    );
    assert_eq!(screens::screen_title(&m), "On This Player");
    assert_eq!(
        menu(&mut ui, &mut m, "nd_synced:album:al1"),
        ["Remove from Player"]
    );
    assert_eq!(
        choose(&mut ui, &mut m, "nd_unsync"),
        Effect::Navidrome(NavidromeRequest::Unsync(vec!["album:al1".into()]))
    );
    // Select opens the album page.
    let effect = select(&mut ui, &mut m, "nd_synced:album:al1");
    assert_eq!(browse(effect), Browse::Album("al1".into()));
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
    ui.nd.sync.items = vec![on_player(false, "al1", "Album 1", "Northark", true)];
    ui.nd.clear();
    assert_eq!(ui.nd.sync.items.len(), 1);
}
