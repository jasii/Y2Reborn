use crate::{Action, Effect, Screen, Ui};
use reborn_core::video_cast::{JellyfinRead, JellyfinRequest, MediaItem, MediaKind, RecentList};
use reborn_core::{AppModel, VideoView};

fn signed_in() -> (Ui, AppModel) {
    let mut ui = Ui::default();
    ui.jf.signed_in = true;
    let m = AppModel {
        screen: Screen::JellyfinRoot,
        ..AppModel::default()
    };
    (ui, m)
}

fn keys(ui: &Ui, m: &AppModel) -> Vec<String> {
    ui.rows(m, &[]).into_iter().map(|r| r.key).collect()
}

fn select(ui: &mut Ui, m: &mut AppModel, key: &str) -> Effect {
    let rows = ui.rows(m, &[]);
    m.navigation.focus = rows
        .iter()
        .position(|r| r.key == key)
        .unwrap_or_else(|| panic!("{key} not on {:?}: {rows:?}", m.screen));
    ui.model_action(m, Action::Select)
}

#[test]
fn refreshing_devices_does_not_claim_or_replace_playback() {
    use reborn_core::video_cast::{CastTarget, CastTargetKind};
    let (mut ui, _) = signed_in();
    let list = vec![CastTarget {
        id: "other".into(),
        name: "Other TV".into(),
        client: "Jellyfin".into(),
        kind: CastTargetKind::JellyfinSession,
        supports_volume: true,
    }];
    ui.jf.apply_sessions(Ok(list.clone()));
    assert!(!ui.jf.remote.active);
    ui.jf.remote.target_id = "mine".into();
    ui.jf.remote.active = true;
    ui.jf.apply_sessions(Ok(list));
    assert_eq!(ui.jf.remote.target_id, "mine");
    assert!(ui.jf.remote.active);
}

#[test]
fn the_main_screen_lists_recent_rows_and_customize() {
    let (ui, mut m) = signed_in();
    let shown = keys(&ui, &m);
    for list in RecentList::ALL {
        let key = format!("jf_recent:{}", list.key());
        m.navigation.filter = if key.ends_with("added") {
            "menu:added"
        } else {
            "menu:released"
        }
        .into();
        let shown = keys(&ui, &m);
        assert!(shown.contains(&key), "{key} in {shown:?}");
    }
    assert_eq!(shown.last().map(String::as_str), Some("jf_customize"));
    m.navigation.filter = "menu:added".into();
    m.settings.show_jellyfin_row("recent_movies_added", false);
    let shown = keys(&ui, &m);
    assert!(!shown.iter().any(|k| k == "jf_recent:recent_movies_added"));
    assert!(shown.iter().any(|k| k == "jf_recent:recent_tv_added"));
    m.settings.show_plex_row("recent_tv_added", false);
    assert!(
        keys(&ui, &m)
            .iter()
            .any(|k| k == "jf_recent:recent_tv_added"),
        "Plex's switches leave Jellyfin alone"
    );
}

#[test]
fn customize_switches_each_row() {
    let (mut ui, mut m) = signed_in();
    select(&mut ui, &mut m, "jf_customize");
    assert_eq!(m.screen, Screen::JellyfinList);
    assert_eq!(keys(&ui, &m).len(), 7);
    assert_eq!(
        select(&mut ui, &mut m, "jf_view"),
        Effect::SetJellyfinView(VideoView::Cover)
    );
    m.settings.jellyfin_cover_view = true;
    assert_eq!(
        select(&mut ui, &mut m, "jf_view"),
        Effect::SetJellyfinView(VideoView::GridSmall)
    );
    let key = "jf_show:recent_tv_added";
    let row = "recent_tv_added".to_owned();
    assert_eq!(
        select(&mut ui, &mut m, key),
        Effect::ShowJellyfinRow(row.clone(), false)
    );
    m.settings.show_jellyfin_row(&row, false);
    assert_eq!(
        select(&mut ui, &mut m, key),
        Effect::ShowJellyfinRow(row, true)
    );
}

#[test]
fn a_recent_row_asks_for_its_list_and_its_items_open() {
    let (mut ui, mut m) = signed_in();
    select(&mut ui, &mut m, "menu:added");
    let effect = select(&mut ui, &mut m, "jf_recent:recent_tv_added");
    let read = JellyfinRead::Recent(RecentList::TvAdded);
    assert_eq!(
        effect,
        Effect::Jellyfin(JellyfinRequest::Browse(read.clone()))
    );
    let episode = MediaItem {
        id: "e1".into(),
        title: "Pilot".into(),
        kind: Some(MediaKind::Episode),
        series_id: Some("s1".into()),
        ..MediaItem::default()
    };
    ui.jf.apply_list(&read, Ok(vec![episode]));
    assert_eq!(keys(&ui, &m), ["jf_item:e1\u{1f}Pilot"]);
    let effect = select(&mut ui, &mut m, "jf_item:e1\u{1f}Pilot");
    let ask = JellyfinRead::Item("e1".into());
    assert_eq!(effect, Effect::Jellyfin(JellyfinRequest::Browse(ask)));
}

fn movies(from: usize, count: usize) -> Vec<MediaItem> {
    (from..from + count)
        .map(|n| MediaItem {
            id: n.to_string(),
            title: format!("Film {n}"),
            kind: Some(MediaKind::Movie),
            ..MediaItem::default()
        })
        .collect()
}

fn in_library(m: &mut AppModel) {
    m.screen = Screen::JellyfinList;
    m.navigation.filter = "lib:1\u{1f}Movies".into();
}

#[test]
fn a_large_library_shows_its_first_page_and_pages_on_near_the_end() {
    let (mut ui, mut m) = signed_in();
    in_library(&mut m);
    let first = JellyfinRead::Library("1".into());
    ui.jf.apply_page(&first, Ok((movies(0, 100), Some(250))));
    let rows = ui.rows(&m, &[]);
    assert_eq!(rows.len(), 101);
    assert_eq!(rows[100].key, "jf_more");
    assert_eq!(rows[100].secondary, "100 of 250");
    assert_eq!(ui.jf.next_page(&m), None, "focus is far from the end");
    m.navigation.focus = 80;
    let next = JellyfinRead::LibraryPage {
        library: "1".into(),
        start: 100,
    };
    assert_eq!(ui.jf.next_page(&m), Some(next.clone()));
    assert_eq!(ui.jf.next_page(&m), None, "already on its way");
    ui.jf.apply_page(&next, Ok((movies(100, 100), Some(250))));
    ui.jf.apply_page(&next, Ok((movies(100, 100), Some(250))));
    m.navigation.focus = 190;
    let last = JellyfinRead::LibraryPage {
        library: "1".into(),
        start: 200,
    };
    assert_eq!(ui.jf.next_page(&m), Some(last.clone()));
    ui.jf.apply_page(&last, Ok((movies(200, 50), Some(250))));
    let rows = ui.rows(&m, &[]);
    assert_eq!(rows.len(), 250);
    assert_eq!(rows[249].key, "jf_item:249\u{1f}Film 249");
    assert_eq!(ui.jf.next_page(&m), None, "all loaded");
}

#[test]
fn a_failed_page_stops_paging_until_retried_and_keeps_the_list() {
    let (mut ui, mut m) = signed_in();
    in_library(&mut m);
    let first = JellyfinRead::Library("1".into());
    ui.jf.apply_page(&first, Ok((movies(0, 100), Some(300))));
    m.navigation.focus = 99;
    let next = ui.jf.next_page(&m).expect("next page");
    ui.jf.apply_page(&next, Err("timed out".into()));
    assert_eq!(ui.jf.next_page(&m), None);
    let rows = ui.rows(&m, &[]);
    assert_eq!(rows.len(), 101);
    assert_eq!(rows[100].label, "Couldn't Load More");
    select(&mut ui, &mut m, "jf_more");
    assert_eq!(ui.jf.next_page(&m), Some(next));
}

#[test]
fn a_loaded_library_opens_again_without_asking() {
    let (mut ui, mut m) = signed_in();
    let first = JellyfinRead::Library("1".into());
    ui.jf.apply_page(&first, Ok((movies(0, 3), Some(3))));
    assert_eq!(ui.jellyfin_ask(first), Effect::None);
    in_library(&mut m);
    assert_eq!(keys(&ui, &m).len(), 3, "no paging row once all are loaded");
}

#[test]
fn cover_view_asks_for_posters_of_drawn_rows_only() {
    let (mut ui, mut m) = signed_in();
    in_library(&mut m);
    m.settings.jellyfin_cover_view = true;
    let first = JellyfinRead::Library("1".into());
    ui.jf.apply_page(&first, Ok((movies(0, 100), Some(100))));
    let frame = ui.draw(&m, &[], true);
    let text = crate::tests::drawn_text(&frame);
    assert!(text.contains("Film 0"), "{text}");
    let wanted = ui.take_wanted_logos();
    let (first, address) = crate::views_jellyfin::thumb_address("0", false);
    assert!(address.ends_with("jfs:0"), "{address}");
    let (far, _) = crate::views_jellyfin::thumb_address("50", false);
    assert!(wanted.iter().any(|(k, _)| *k == first), "{wanted:?}");
    assert!(!wanted.iter().any(|(k, _)| *k == far));
    assert!(wanted.len() <= 8, "{wanted:?}");
}

#[test]
fn cover_view_draws_episodes_as_stills() {
    let (mut ui, mut m) = signed_in();
    m.settings.jellyfin_cover_view = true;
    let read = JellyfinRead::Recent(RecentList::TvAdded);
    m.screen = Screen::JellyfinList;
    m.navigation.filter = format!("{}\u{1f}TV", RecentList::TvAdded.key());
    let episode = MediaItem {
        id: "e1".into(),
        title: "Pilot".into(),
        kind: Some(MediaKind::Episode),
        ..MediaItem::default()
    };
    ui.jf.apply_list(&read, Ok(vec![episode]));
    assert!(crate::views_jellyfin::is_covers(&ui, &m));
    ui.draw(&m, &[], true);
    let wanted = ui.take_wanted_logos();
    let (still, address) = crate::views_jellyfin::thumb_address("e1", true);
    assert!(address.ends_with("jfw:e1"), "{address}");
    assert!(wanted.iter().any(|(k, _)| *k == still), "{wanted:?}");
}

#[test]
fn cover_view_is_off_for_plain_lists() {
    let (mut ui, mut m) = signed_in();
    m.settings.jellyfin_cover_view = true;
    m.screen = Screen::JellyfinList;
    m.navigation.filter = "libraries\u{1f}Libraries".into();
    let lib = MediaItem {
        id: "1".into(),
        title: "Movies".into(),
        kind: Some(MediaKind::Library),
        ..MediaItem::default()
    };
    ui.jf.apply_list(&JellyfinRead::Libraries, Ok(vec![lib]));
    assert!(!crate::views_jellyfin::is_covers(&ui, &m));
    in_library(&mut m);
    let first = JellyfinRead::Library("1".into());
    ui.jf.apply_page(&first, Ok((movies(0, 2), None)));
    assert!(crate::views_jellyfin::is_covers(&ui, &m));
    m.settings.jellyfin_cover_view = false;
    assert!(!crate::views_jellyfin::is_covers(&ui, &m));
    m.settings.plex_cover_view = true;
    assert!(
        !crate::views_jellyfin::is_covers(&ui, &m),
        "Plex's switch is its own"
    );
}

#[test]
fn virtual_library_preserves_selection_letters_and_page_boundaries() {
    let (mut ui, mut m) = signed_in();
    in_library(&mut m);
    let first = JellyfinRead::Library("1".into());
    let mut page = movies(0, 100);
    page[99].title = "Jazz".into();
    ui.jf.apply_page(&first, Ok((page, Some(200))));
    assert_eq!(ui.letter_step(&m, &[], true), Some(99));
    assert_eq!(ui.row_letter(&m, &[], 100), None);
    assert_eq!(ui.visible_rows(&m, &[], 97, 8), ui.rows(&m, &[])[97..]);
    let _ = ui.model_action(&mut m, Action::WheelClockwise(3));
    let next = ui.jf.next_page(&m).expect("fast spin reads ahead");
    assert!(ui.jf.next_page(&m).is_none());
    let mut tail = movies(100, 100);
    for row in &mut tail {
        row.title = "Zulu".into();
    }
    ui.jf.apply_page(&next, Ok((tail, Some(200))));
    m.navigation.focus = 99;
    assert_eq!(ui.letter_step(&m, &[], true), Some(100));
    m.navigation.focus = 150;
    assert_eq!(ui.letter_step(&m, &[], false), Some(100));
    assert_eq!(ui.row_at(&m, &[], 150), Some(ui.rows(&m, &[])[150].clone()));
    ui.jf.apply_page(&first, Ok((movies(0, 1), Some(1))));
    assert_eq!(ui.row_letter(&m, &[], 100), None);
}

#[test]
fn different_servers_can_share_an_item_id_without_sharing_posters() {
    let (mut ui, _) = signed_in();
    let thumb = crate::views_jellyfin::thumb_address("42", false);
    ui.jf.poster_scope = 10;
    let a = ui.scoped_poster(thumb.clone());
    ui.jf.poster_scope = 20;
    let b = ui.scoped_poster(thumb);
    assert_ne!(a.0, b.0);
    assert_eq!(a.1, b.1);
}

#[test]
fn season_selection_keeps_both_series_and_season_ids() {
    let mut ui = Ui::default();
    let mut m = AppModel {
        screen: Screen::JellyfinList,
        ..Default::default()
    };
    let mut rows = movies(0, 4);
    for item in &mut rows {
        item.kind = Some(reborn_core::video_cast::MediaKind::Season);
    }
    m.navigation.filter = "series:show".into();
    ui.jf.entries.insert(
        "series:show".into(),
        crate::navidrome_browse::Load::Ready(rows.clone()),
    );
    m.navigation.focus = 2;
    ui.normalize(&mut m, &[]);
    rows.swap(1, 2);
    ui.jf.entries.insert(
        "series:show".into(),
        crate::navidrome_browse::Load::Ready(rows),
    );
    ui.normalize(&mut m, &[]);
    assert_eq!(m.navigation.focus, 1);
}
