use super::*;

fn credentials(url: &str, user: &str) -> Credentials {
    Credentials {
        url: url.into(),
        user: user.into(),
        salt: "secret-salt".into(),
        token: "secret-token".into(),
        net: Default::default(),
    }
}

fn albums(offset: u32) -> Browse {
    Browse::AlbumList { kind: AZ, offset }
}

fn page(offset: u32, id: &str, more: bool) -> Delivered {
    Delivered::AlbumList {
        kind: AZ,
        offset,
        more,
        albums: vec![NdAlbum {
            starred: false,
            artist_id: None,
            id: id.into(),
            title: id.into(),
            artist: "Group".into(),
            year: None,
            songs: 1,
            cover: None,
        }],
    }
}

#[test]
fn cached_artist_order_matches_the_wheel_and_skips_only_the() {
    let mut db = open(Path::new(":memory:")).unwrap();
    let names = [
        "The Beatles",
        "Blondie",
        "Queen",
        "Radiohead",
        "Sade",
        "La Sera",
        "A Setting Sun",
        "Tennis",
        "the bird and the bee",
        "Theodore Shapiro",
        "U2",
        "Van Halen",
    ];
    let artists = names
        .iter()
        .enumerate()
        .map(|(i, name)| NdArtist {
            starred: false,
            id: i.to_string(),
            name: (*name).into(),
            albums: 1,
            cover: None,
        })
        .collect::<Vec<_>>();
    // Simulate a catalog saved in the original server order.
    store(
        &mut db,
        "u",
        &Browse::Artists,
        &Delivered::Artists(artists.clone()),
    )
    .unwrap();
    let (cached, _) = lookup(&db, "u", &Browse::Artists).unwrap();
    assert_eq!(cached, artist_list(artists));
    let Delivered::Artists(rows) = cached else {
        panic!()
    };
    let ordered: Vec<_> = rows.iter().map(|a| a.name.as_str()).collect();
    assert_eq!(
        ordered,
        [
            "A Setting Sun",
            "The Beatles",
            "the bird and the bee",
            "Blondie",
            "La Sera",
            "Queen",
            "Radiohead",
            "Sade",
            "Tennis",
            "Theodore Shapiro",
            "U2",
            "Van Halen",
        ]
    );
}

#[test]
fn combined_catalog_is_distinct_from_each_folder_user_and_server() {
    let mut db = open(Path::new(":memory:")).unwrap();
    let mut account = credentials("https://host/nav/", "user");
    let owner = scope(&account, None);
    assert!(!owner.contains("secret"));
    store(&mut db, &owner, &albums(0), &page(0, "only", false)).unwrap();
    account.url.pop();
    account.token = "new".into();
    assert_eq!(owner, scope(&account, None));
    let a = scope(&account, Some("1"));
    let b = scope(&account, Some("2"));
    assert_ne!(a, b);
    for other in [
        a,
        b,
        scope(&credentials("https://host/nav", "other"), None),
        scope(&credentials("https://host/other", "user"), None),
    ] {
        assert!(lookup(&db, &other, &albums(0)).is_none());
    }
    assert_eq!(
        lookup(&db, &owner, &albums(0)),
        Some((page(0, "only", false), false))
    );
}

#[test]
fn refresh_is_atomic_and_drops_the_old_tail() {
    let mut db = open(Path::new(":memory:")).unwrap();
    let first = page(0, "old", true);
    store(&mut db, "u", &albums(0), &first).unwrap();
    assert_eq!(lookup(&db, "u", &albums(0)), Some((first.clone(), true)));
    store(&mut db, "u", &albums(100), &page(100, "tail", false)).unwrap();
    store(&mut db, "u", &albums(0), &page(0, "partial", true)).unwrap();
    assert_eq!(lookup(&db, "u", &albums(0)).unwrap().0, first);
    let Delivered::AlbumList { albums: rows, .. } = prefix(&db, "u", 100).unwrap() else {
        panic!()
    };
    assert_eq!(rows[1].id, "tail");
    store(&mut db, "u", &albums(0), &page(0, "short", false)).unwrap();
    assert!(lookup(&db, "u", &albums(100)).is_none());
    assert_eq!(prefix(&db, "u", 100), Some(page(0, "short", false)));
}

#[test]
fn cached_album_survives_restart_and_favorite_edits_are_scoped() {
    let dir = std::env::temp_dir().join(format!("nd-cache-test-{}", std::process::id()));
    let path = dir.join("test.sqlite");
    let account = credentials("https://host", "alice");
    let other = credentials("https://host", "bob");
    let browse = Browse::Album("shared-id".into());
    let album = Delivered::Album {
        id: "shared-id".into(),
        page: NdSongs {
            songs: vec![NdSong {
                id: "song".into(),
                ..Default::default()
            }],
            ..Default::default()
        },
    };
    {
        let mut db = open(&path).unwrap();
        for c in [&account, &other] {
            store(&mut db, &scope(c, None), &browse, &album).unwrap();
        }
    }
    let mut cache = Catalog::new(path.clone());
    cache.favorite_changed(&account, "song", true).unwrap();
    for (c, expected) in [(account, true), (other, false)] {
        let job = Job {
            sequence: 1,
            credentials: c,
            call: Call::Browse(browse.clone()),
        };
        let Ok(Answer::Browsed(Delivered::Album { page, .. })) = cache.browse(&job, &browse, false)
        else {
            panic!()
        };
        assert_eq!(page.songs[0].links.starred, expected);
    }
    cache.reset(true);
    assert!(!path.exists());
    let _ = std::fs::remove_dir(dir);
}

#[test]
fn dynamic_lists_are_always_live() {
    for b in [
        Browse::Favorites,
        Browse::Search("query".into()),
        Browse::Playlists,
        Browse::Playlist("id".into()),
        Browse::AlbumList {
            kind: AlbumKind::Newest,
            offset: 0,
        },
        Browse::AlbumList {
            kind: AlbumKind::Frequent,
            offset: 0,
        },
        Browse::AlbumList {
            kind: AlbumKind::Random,
            offset: 0,
        },
    ] {
        assert!(!supported(&b));
        assert!(resource(&b).is_none());
    }
}

#[test]
fn stale_pages_return_first_and_publish_only_after_the_final_batch() {
    let account = credentials("https://host", "alice");
    let owner = scope(&account, None);
    let mut cache = Catalog::new(PathBuf::from(":memory:"));
    let mut db = open(&cache.path).unwrap();
    let old = page(0, "old", false);
    store(&mut db, &owner, &albums(0), &old).unwrap();
    db.execute("UPDATE catalog SET saved=0", []).unwrap();
    cache.db = Some(db);
    let job = Job {
        sequence: 41,
        credentials: account,
        call: Call::Browse(albums(0)),
    };
    assert!(matches!(cache.browse(&job,&albums(0),false),Ok(Answer::Browsed(data)) if data==old));
    cache.check(&job, 0);
    assert_eq!(cache.queue.len(), 1);
    let scan = cache.queue.pop_front().unwrap();
    let fresh = page(0, "new", true);
    assert!(cache.record(scan, &fresh).is_none());
    assert_eq!(
        lookup(cache.db.as_ref().unwrap(), &owner, &albums(0))
            .unwrap()
            .0,
        old
    );
    let next = cache.queue.pop_front().unwrap();
    let reply = cache.record(next, &page(100, "last", false)).unwrap();
    assert_eq!(reply.key, Key::Refresh);
    assert_eq!(reply.sequence, 41);
    assert!(
        matches!(reply.result,Ok(Answer::Browsed(Delivered::AlbumList{albums,offset:0,more:false,..})) if albums.len()==2 && albums[0].id=="new" && albums[1].id=="last")
    );
    assert!(
        matches!(cache.browse(&job,&albums(0),false),Ok(Answer::Browsed(Delivered::AlbumList{albums,offset:0,more:false,..})) if albums.len()==2)
    );
    assert!(!cache.busy());
}

#[test]
fn a_server_repeating_the_first_page_stops_the_scan() {
    let mut cache = Catalog::new(PathBuf::from(":memory:"));
    cache.db = open(&cache.path);
    let job = Job {
        sequence: 1,
        credentials: credentials("https://host", "alice"),
        call: Call::Browse(albums(0)),
    };
    cache.queue_refresh(&job, &albums(0), "u".into(), 0);
    for offset in [0, 100] {
        let scan = cache.queue.pop_front().unwrap();
        assert!(cache.record(scan, &page(offset, "again", true)).is_none());
    }
    assert!(!cache.busy());
}

#[test]
fn menu_checks_unopened_database_and_skips_fresh_lists() {
    let dir = std::env::temp_dir().join(format!("nd-menu-test-{}", std::process::id()));
    let path = dir.join("catalog.sqlite");
    let account = credentials("https://host", "alice");
    let owner = scope(&account, None);
    let mut cache = Catalog::new(path.clone());
    let check_home = |cache: &mut Catalog| {
        for browse in home_lists() {
            let job = Job {
                sequence: 1,
                credentials: account.clone(),
                call: Call::Browse(browse),
            };
            cache.check(&job, 0);
        }
    };
    cache.reset(true);
    check_home(&mut cache);
    check_home(&mut cache);
    assert_eq!(cache.queue.len(), 2);
    assert_eq!(cache.queue[0].next, Browse::Artists);
    assert_eq!(cache.queue[1].next, albums(0));
    let db = cache.db.as_mut().unwrap();
    store(db, &owner, &Browse::Artists, &Delivered::Artists(vec![])).unwrap();
    store(db, &owner, &albums(0), &page(0, "ready", false)).unwrap();
    drop(cache);
    let mut cache = Catalog::new(path);
    check_home(&mut cache);
    assert!(!cache.busy());
    let db = cache.db.as_ref().unwrap();
    db.execute("UPDATE catalog SET saved=0 WHERE list='az'", [])
        .unwrap();
    check_home(&mut cache);
    assert_eq!(cache.queue.len(), 1);
    assert_eq!(cache.queue[0].next, albums(0));
    let job = Job {
        sequence: 2,
        credentials: account,
        call: Call::Browse(albums(0)),
    };
    assert!(
        matches!(cache.browse(&job,&albums(0),true),Ok(Answer::Browsed(data)) if data==page(0,"ready",false))
    );
    assert_eq!(cache.queue.len(), 1);
    cache.reset(true);
    let _ = std::fs::remove_dir(dir);
}

#[test]
fn cold_scan_exposes_a_prefix_before_completion() {
    let mut cache = Catalog::new(PathBuf::from(":memory:"));
    cache.db = open(&cache.path);
    let job = Job {
        sequence: 3,
        credentials: credentials("https://host", "alice"),
        call: Call::Browse(albums(0)),
    };
    cache.queue_refresh(&job, &albums(0), "u".into(), 0);
    let first = cache.queue.pop_front().unwrap();
    assert!(cache.record(first, &page(0, "one", true)).is_none());
    let second = cache.queue.pop_front().unwrap();
    let reply = cache.record(second, &page(100, "two", true)).unwrap();
    assert!(
        matches!(reply.result,Ok(Answer::Browsed(Delivered::AlbumList{albums,more:true,offset:0,..})) if albums.len()==2)
    );
    assert!(cache.busy());
}
