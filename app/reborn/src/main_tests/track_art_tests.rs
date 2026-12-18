use super::*;
use reborn_core::RADIO_SOURCE;

fn restored() -> AppModel {
    // What `AppModel::restore` leaves after a restart: a song queued, paused, no session yet.
    AppModel {
        queue: vec![Track {
            id: 7,
            size: 100,
            album: "Album".into(),
            artist: "Artist".into(),
            ..Default::default()
        }],
        queue_entry_ids: vec![QueueEntryId(1)],
        playback: PlaybackState::Paused,
        ..Default::default()
    }
}

fn ask(model: &AppModel, art: bool, asked: &mut Option<u64>) -> Option<artwork::Job> {
    restored_job(model, art, asked, Path::new("/cache"))
}

#[test]
fn a_downloaded_book_waits_for_its_library_record_before_loading_art() {
    let mut model = restored();
    let mut asked = None;
    model.queue[0] = Track {
        id: 7,
        source_id: "internal".into(),
        path: "/data/Audiobooks/Underlord/01.m4b".into(),
        ..Default::default()
    };
    assert!(ask(&model, false, &mut asked).is_none());
    assert_eq!(asked, None);
    model.library.tracks = vec![Track {
        size: 12345,
        mtime: 6789,
        album: "Underlord".into(),
        artwork: true,
        ..model.queue[0].clone()
    }];
    model.rehydrate_queue();
    let job = ask(&model, false, &mut asked).unwrap();
    let (_, owner) = restored_picture(&model, false, job.thumb, Some(vec![1; 4])).unwrap();
    assert_eq!(Some(owner), art_owner_of(&model));
    assert!(ask(&model, false, &mut asked).is_none());
}

#[test]
fn streamed_covers_restore_before_play_and_keep_the_right_owner() {
    for (source, path) in [
        (reborn_core::NAVIDROME_SOURCE, "song-123"),
        (
            reborn_core::audiobookshelf_play::ABS_SOURCE,
            "/api/items/book/file/1",
        ),
    ] {
        let mut model = restored();
        let track = &mut model.queue[0];
        track.source_id = source.into();
        track.path = path.into();
        track.navidrome_cover = Some("cover-id".into());
        let mut asked = None;
        let job = ask(&model, false, &mut asked).unwrap();
        assert!(matches!(job.art, artwork::Art::Stream(_)));
        assert!(ask(&model, false, &mut asked).is_none());
        let (_, owner) = restored_picture(&model, false, job.thumb, Some(vec![42])).unwrap();
        assert_eq!(Some(owner), art_owner_of(&model));
        // Identical album text must not cause another track to accept this reply.
        model.queue[0].path = "other".into();
        assert!(restored_picture(&model, false, job.thumb, Some(vec![42])).is_none());
    }
}

#[test]
fn stream_cache_miss_waits_for_browse_art_and_checks_the_current_song() {
    let mut model = restored();
    model.queue[0].source_id = reborn_core::NAVIDROME_SOURCE.into();
    model.queue[0].path = "song".into();
    model.queue[0].navidrome_cover = Some("album".into());
    let mut asked = None;
    let job = ask(&model, false, &mut asked).unwrap();
    let mut state = StreamFallback::default();
    state.started(&job);
    state.finished(true);
    let cache = Path::new("/cache");
    assert!(state.next(&model, asked, cache, false, |_| None).is_none());
    assert!(state
        .next(&model, asked, cache, false, |_| panic!(
            "retried each frame"
        ))
        .is_none());
    let fallback = state
        .next(&model, asked, cache, true, |t| {
            assert_eq!(t.navidrome_cover.as_deref(), Some("album"));
            Some(cache.join("cover"))
        })
        .unwrap();
    assert_eq!(fallback.thumb, job.thumb);
    state.finished(true);
    assert!(matches!(state, StreamFallback::Idle));
    state.started(&job);
    state.finished(true);
    model.generation = 1;
    model.queue[0].path = "different".into();
    assert!(state
        .next(&model, asked, cache, true, |_| panic!("different song"))
        .is_none());
}

#[test]
fn the_restored_song_asks_for_its_picture_once() {
    let model = restored();
    let mut asked = None;

    let job = ask(&model, false, &mut asked).expect("a restored song needs its picture");
    assert_eq!(job.thumb, restored_key(&model.queue[0]));
    assert_eq!(asked, Some(job.thumb));
    // A song without a cover, or a decode that failed, is not asked for again.
    assert!(ask(&model, false, &mut asked).is_none());
}

#[test]
fn the_restored_song_waits_for_the_library_before_asking() {
    // Y2Linux #181: the session keeps the queue by reference (source, path, id), size and time
    // empty until the library fills them in. Asked then, the file never matched and the cover
    // stayed away until Play, on every start.
    let mut model = restored();
    model.queue[0].path = "/media/sd/Album/01 Song.flac".into();
    model.queue[0].size = 0;
    let mut asked = None;
    assert!(model.current_is_stub());
    assert!(ask(&model, false, &mut asked).is_none());
    assert_eq!(asked, None, "not counted as asked");
    // Rehydrated from the library: asked now, once.
    model.queue[0].size = 27_195;
    model.queue[0].mtime = 1_791_908_532_000_000_000;
    assert!(ask(&model, false, &mut asked).is_some());
    assert!(ask(&model, false, &mut asked).is_none());
}

#[test]
fn the_restored_song_is_asked_again_when_the_sd_card_mounts_after_the_first_request() {
    let model = restored();
    let mut asked = None;
    // Cold start: asked before the card is there, the reply is empty and nothing is shown.
    assert!(ask(&model, false, &mut asked).is_some());
    assert!(ask(&model, false, &mut asked).is_none());
    // The card mounts: the same song is asked for again, once.
    sources_changed(&mut asked);
    assert!(ask(&model, false, &mut asked).is_some());
    assert!(ask(&model, false, &mut asked).is_none());
    // A cover that is on screen is not asked for again after a source change.
    sources_changed(&mut asked);
    assert!(ask(&model, true, &mut asked).is_none());
}

#[test]
fn the_picture_is_not_asked_for_when_something_else_shows_or_will_show_it() {
    let mut asked = None;
    assert!(
        ask(&restored(), true, &mut asked).is_none(),
        "already shown"
    );

    for state in [
        PlaybackState::Playing,
        PlaybackState::Buffering,
        PlaybackState::Stopped,
        PlaybackState::Error,
    ] {
        let model = AppModel {
            playback: state,
            ..restored()
        };
        assert!(ask(&model, false, &mut asked).is_none(), "{state:?}");
    }
    let started = AppModel {
        generation: 1,
        ..restored()
    };
    assert!(
        ask(&started, false, &mut asked).is_none(),
        "playback has begun"
    );

    let empty = AppModel::default();
    assert!(ask(&empty, false, &mut asked).is_none(), "no song");

    let mut station = restored();
    station.queue[0].source_id = RADIO_SOURCE.into();
    assert!(
        ask(&station, false, &mut asked).is_none(),
        "a station has its logo"
    );
    assert_eq!(asked, None, "nothing was asked for");
}

#[test]
fn the_restored_key_is_not_cover_flows() {
    let track = &restored().queue[0];
    assert_ne!(restored_key(track), reborn_ui::art_key(track));
    assert_eq!(restored_key(track), restored_key(&track.clone()));
}

#[test]
fn the_restored_cover_survives_play() {
    let model = restored();
    let key = restored_key(&model.queue[0]);
    let (_, owner) = restored_picture(&model, false, key, Some(vec![1, 2, 3, 4])).unwrap();
    // Play opens the same song: `load` keeps a cover whose owner is the song it opens.
    let playing = AppModel {
        generation: 1,
        playback: PlaybackState::Buffering,
        ..restored()
    };
    assert!(crate::runtime::keeps_art(
        Some(owner),
        art_owner_of(&playing)
    ));
    // Another song in its place does not inherit it.
    let mut next = restored();
    next.queue[0].id = 8;
    assert!(!crate::runtime::keeps_art(Some(owner), art_owner_of(&next)));
}

/// The cover's life from boot to Next, with the real decisions in the order `Runtime` takes them:
/// `show_art` sets the flag and the owner, `load` does `art &= keeps_art(owner, art_owner_of(model))`,
/// the decoder's artwork is accepted by `artwork_matches_current`.
#[test]
fn the_cover_stays_from_boot_through_play_and_seeks_and_goes_with_next() {
    use crate::runtime::keeps_art;
    let load = |art: &mut bool, owner: Option<crate::runtime::ArtOwner>, model: &AppModel| {
        *art &= keeps_art(owner, art_owner_of(model));
    };

    // Boot: the restored song, paused; its cover arrives from the thumbnail worker.
    let mut model = restored();
    model.queue.push(Track {
        id: 9,
        ..Default::default()
    });
    model.queue_entry_ids.push(QueueEntryId(2));
    let key = restored_key(&model.queue[0]);
    let (_, shown) = restored_picture(&model, false, key, Some(vec![1, 2, 3, 4])).unwrap();
    let mut art = true; // `show_art` sets the flag
    let mut owner = Some(shown); // and the owner

    // Play: the same song opens (generation 1), then the decoder publishes its picture.
    model.generation = 1;
    model.playback = PlaybackState::Buffering;
    load(&mut art, owner, &model);
    assert!(art, "Play must not put the restored cover away");
    assert!(crate::artwork_matches_current(
        &model,
        1,
        QueueEntryId(1),
        7
    ));
    owner = Some((QueueEntryId(1), 7)); // what `show_art` records for that event
    assert_eq!(
        owner,
        art_owner_of(&model),
        "the decoder's owner is the restored song's"
    );

    // Seeks restart the same song again and again.
    for generation in 2..5 {
        model.generation = generation;
        load(&mut art, owner, &model);
        assert!(art, "seek {generation}");
    }

    // Next opens another song: its cover is not this one's.
    model.queue_position = 1;
    model.generation = 5;
    load(&mut art, owner, &model);
    assert!(!art);
}

#[test]
fn a_late_picture_is_shown_only_for_the_song_still_waiting_for_it() {
    let model = restored();
    let key = restored_key(&model.queue[0]);
    let picture = || Some(vec![1, 2, 3, 4]);

    // It comes with its song as the owner, so that Play keeps it on screen.
    assert_eq!(
        restored_picture(&model, false, key, picture()),
        Some((vec![1, 2, 3, 4], (QueueEntryId(1), 7)))
    );
    // A song without a cover shows the placeholder.
    assert_eq!(restored_picture(&model, false, key, None), None);
    // Play was pressed meanwhile: the decoder publishes the picture itself.
    let started = AppModel {
        generation: 1,
        ..restored()
    };
    assert_eq!(restored_picture(&started, false, key, picture()), None);
    // A picture was shown already.
    assert_eq!(restored_picture(&model, true, key, picture()), None);
    // The queue moved to another song.
    let mut other = restored();
    other.queue[0].album = "Other".into();
    assert_eq!(restored_picture(&other, false, key, picture()), None);
}

#[test]
fn playing_song_accepts_a_late_album_picture_only_until_skip() {
    use reborn_ui::navidrome_browse::{Delivered, NdBrowse, NdSongs};
    let mut model = restored();
    model.generation = 1;
    model.playback = PlaybackState::Playing;
    let track = &mut model.queue[0];
    track.source_id = reborn_core::NAVIDROME_SOURCE.into();
    track.path = "one".into();
    track.navidrome_links = Some(Box::new(reborn_core::NavidromeLinks {
        album: Some("album".into()),
        ..Default::default()
    }));
    let mut nd = NdBrowse::default();
    nd.apply(Delivered::Album {
        id: "album".into(),
        page: NdSongs {
            cover: Some("album-art".into()),
            ..Default::default()
        },
    });
    assert_eq!(album_cover(track, &nd), Some("album-art"));
    let mut art = NowPlayingArt::default();
    let mut asked = None;
    art.follow(&model, &mut asked);
    let key = asked.unwrap();
    art.fallback.finished(true); // A late boot-time miss must not cancel this wait.
    let StreamFallback::Waiting { due, .. } = &mut art.fallback else {
        panic!("missing fallback")
    };
    *due = Instant::now();
    let job = art
        .fallback
        .next(&model, asked, Path::new("cache"), true, |track| {
            album_cover(track, &nd).map(PathBuf::from)
        })
        .unwrap();
    assert_eq!(job.thumb, key);
    let picture = || Some(vec![1, 2, 3, 4]);
    assert!(restored_picture(&model, false, key, picture()).is_some());
    assert!(restored_picture(&model, true, key, picture()).is_none());
    art.follow(&model, &mut asked);
    assert!(matches!(art.fallback, StreamFallback::Idle));
    model.queue[0].path = "two".into();
    model.queue_entry_ids[0] = QueueEntryId(2);
    art.follow(&model, &mut asked);
    assert_ne!(asked, Some(key));
    assert!(restored_picture(&model, false, key, picture()).is_none());
}
