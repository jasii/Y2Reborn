use crate::navidrome_browse::Load;
use crate::{Action, Effect, Screen, Ui};
use reborn_core::video_cast::{MediaItem, MediaKind, PlexHomeUser, PlexRead, PlexRequest};
use reborn_core::{AppModel, VideoView};

fn signed_in() -> (Ui, AppModel) {
    let mut ui = Ui::default();
    ui.plex.signed_in = true;
    let m = AppModel {
        screen: Screen::PlexRoot,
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
fn the_main_screen_lists_recent_rows_servers_and_customize() {
    let (ui, mut m) = signed_in();
    let shown = keys(&ui, &m);
    for key in ["menu:added", "menu:released", "px_servers", "px_customize"] {
        assert!(shown.iter().any(|k| k == key), "{key} in {shown:?}");
    }
    assert_eq!(shown.last().map(String::as_str), Some("px_customize"));
    m.settings.show_plex_row("servers", false);
    m.settings.show_plex_row("recent_movies_added", false);
    let shown = keys(&ui, &m);
    assert!(!shown.iter().any(|k| k == "px_servers"));
    m.navigation.filter = "menu:added".into();
    let shown = keys(&ui, &m);
    assert!(!shown.iter().any(|k| k == "px_recent:recent_movies_added"));
    assert!(shown.iter().any(|k| k == "px_recent:recent_tv_added"));
}

#[test]
fn customize_switches_each_row() {
    let (mut ui, mut m) = signed_in();
    select(&mut ui, &mut m, "px_customize");
    assert_eq!(m.screen, Screen::PlexList);
    assert_eq!(keys(&ui, &m).len(), 8);
    m.settings.set_plex_view(VideoView::List);
    assert_eq!(
        select(&mut ui, &mut m, "px_view"),
        Effect::SetPlexView(VideoView::Cover)
    );
    m.settings.set_plex_view(VideoView::Cover);
    assert_eq!(
        select(&mut ui, &mut m, "px_view"),
        Effect::SetPlexView(VideoView::GridSmall)
    );
    assert_eq!(
        select(&mut ui, &mut m, "px_show:servers"),
        Effect::ShowPlexRow("servers".into(), false)
    );
    m.settings.show_plex_row("servers", false);
    assert_eq!(
        select(&mut ui, &mut m, "px_show:servers"),
        Effect::ShowPlexRow("servers".into(), true)
    );
}

#[test]
fn a_recent_row_asks_for_its_list_and_its_items_open() {
    let (mut ui, mut m) = signed_in();
    select(&mut ui, &mut m, "menu:added");
    let effect = select(&mut ui, &mut m, "px_recent:recent_movies_added");
    let read = PlexRead::Recent(reborn_core::video_cast::PlexRecent::MoviesAdded);
    assert_eq!(effect, Effect::Plex(PlexRequest::Browse(read.clone())));
    let movie = MediaItem {
        id: "@m1/7".into(),
        title: "Film".into(),
        kind: Some(MediaKind::Movie),
        ..MediaItem::default()
    };
    ui.plex.apply_list(&read, Ok(vec![movie]));
    assert_eq!(keys(&ui, &m), ["px_item:@m1/7\u{1f}Film"]);
    let effect = select(&mut ui, &mut m, "px_item:@m1/7\u{1f}Film");
    let ask = PlexRead::Item("@m1/7".into());
    assert_eq!(effect, Effect::Plex(PlexRequest::Browse(ask)));
}

#[test]
fn servers_open_their_libraries() {
    let (mut ui, mut m) = signed_in();
    let effect = select(&mut ui, &mut m, "px_servers");
    assert_eq!(effect, Effect::Plex(PlexRequest::Browse(PlexRead::Servers)));
    let server = MediaItem {
        id: "m2".into(),
        title: "Friend".into(),
        subtitle: "Shared".into(),
        ..MediaItem::default()
    };
    ui.plex.apply_list(&PlexRead::Servers, Ok(vec![server]));
    let effect = select(&mut ui, &mut m, "px_server:m2\u{1f}Friend");
    let read = PlexRead::ServerLibraries("m2".into());
    assert_eq!(effect, Effect::Plex(PlexRequest::Browse(read.clone())));
    let lib = MediaItem {
        id: "@m2/3".into(),
        title: "Music".into(),
        kind: Some(MediaKind::Library),
        ..MediaItem::default()
    };
    ui.plex.apply_list(&read, Ok(vec![lib]));
    let effect = select(&mut ui, &mut m, "px_lib:@m2/3\u{1f}Music");
    let read = PlexRead::Library("@m2/3".into());
    assert_eq!(effect, Effect::Plex(PlexRequest::Browse(read)));
}

#[test]
fn switch_user_draws_initials_until_the_avatar_arrives() {
    let (mut ui, mut m) = signed_in();
    m.screen = Screen::PlexList;
    m.navigation.filter = format!("{}\u{1f}Switch User", super::USERS_KEY);
    ui.plex.users = Some(Load::Ready(vec![PlexHomeUser {
        uuid: "a-1".into(),
        title: "Joseph".into(),
        thumb: "https://plex.tv/users/a1/avatar".into(),
        ..PlexHomeUser::default()
    }]));
    let frame = ui.draw(&m, &[], true);
    assert!(crate::tests::drawn_text(&frame).contains("Joseph"));
    let wanted = ui.take_wanted_logos();
    let (key, address) =
        crate::views_video_cast::picture_address("https://plex.tv/users/a1/avatar");
    assert!(
        wanted.iter().any(|(k, a)| *k == key && *a == address),
        "{wanted:?}"
    );
}

#[test]
fn home_shows_the_cast_video_beside_the_menu() {
    let (mut ui, mut m) = signed_in();
    m.screen = Screen::Home;
    ui.cast_video.active = true;
    ui.cast_video.title = "Blade Runner".into();
    ui.cast_video.duration_ms = 60_000;
    ui.video_began();
    let frame = ui.draw(&m, &[], true);
    let text = crate::tests::drawn_text(&frame);
    assert!(text.contains("Blade Runner"), "{text}");
    assert!(text.contains("Playing"), "{text}");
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
    m.screen = Screen::PlexList;
    m.navigation.filter = "lib:1\u{1f}Movies".into();
}

#[test]
fn a_large_library_shows_its_first_page_and_pages_on_near_the_end() {
    let (mut ui, mut m) = signed_in();
    in_library(&mut m);
    let first = PlexRead::Library("1".into());
    ui.plex.apply_page(&first, Ok((movies(0, 100), Some(250))));
    let rows = ui.rows(&m, &[]);
    assert_eq!(rows.len(), 101);
    assert_eq!(rows[100].key, "px_more");
    assert_eq!(rows[100].secondary, "100 of 250");
    assert_eq!(ui.plex.next_page(&m), None, "focus is far from the end");
    m.navigation.focus = 80;
    let next = PlexRead::LibraryPage {
        library: "1".into(),
        start: 100,
    };
    assert_eq!(ui.plex.next_page(&m), Some(next.clone()));
    assert_eq!(ui.plex.next_page(&m), None, "already on its way");
    ui.plex.apply_page(&next, Ok((movies(100, 100), Some(250))));
    // A page arriving twice (or late) is not appended again.
    ui.plex.apply_page(&next, Ok((movies(100, 100), Some(250))));
    m.navigation.focus = 190;
    let last = PlexRead::LibraryPage {
        library: "1".into(),
        start: 200,
    };
    assert_eq!(ui.plex.next_page(&m), Some(last.clone()));
    ui.plex.apply_page(&last, Ok((movies(200, 50), Some(250))));
    let rows = ui.rows(&m, &[]);
    assert_eq!(rows.len(), 250);
    assert_eq!(rows[249].key, "px_item:249\u{1f}Film 249");
    assert_eq!(ui.plex.next_page(&m), None, "all loaded");
}

#[test]
fn a_failed_page_stops_paging_until_retried_and_keeps_the_list() {
    let (mut ui, mut m) = signed_in();
    in_library(&mut m);
    ui.plex.apply_page(
        &PlexRead::Library("1".into()),
        Ok((movies(0, 100), Some(300))),
    );
    m.navigation.focus = 99;
    let next = ui.plex.next_page(&m).expect("next page");
    ui.plex.apply_page(&next, Err("timed out".into()));
    assert_eq!(ui.plex.next_page(&m), None);
    let rows = ui.rows(&m, &[]);
    assert_eq!(rows.len(), 101);
    assert_eq!(rows[100].label, "Couldn't Load More");
    select(&mut ui, &mut m, "px_more");
    assert_eq!(ui.plex.next_page(&m), Some(next));
}

#[test]
fn a_loaded_library_opens_again_without_asking() {
    let (mut ui, mut m) = signed_in();
    ui.plex
        .apply_page(&PlexRead::Library("1".into()), Ok((movies(0, 3), Some(3))));
    assert_eq!(ui.plex_ask(PlexRead::Library("1".into())), Effect::None);
    in_library(&mut m);
    assert_eq!(keys(&ui, &m).len(), 3, "no paging row once all are loaded");
}

#[test]
fn cover_view_asks_for_posters_of_drawn_rows_only() {
    let (mut ui, mut m) = signed_in();
    in_library(&mut m);
    m.navigation.focus = 4;
    ui.plex.apply_page(
        &PlexRead::Library("1".into()),
        Ok((movies(0, 100), Some(100))),
    );
    let frame = ui.draw(&m, &[], true);
    let text = crate::tests::drawn_text(&frame);
    assert!(text.contains("Film 0"), "{text}");
    let wanted = ui.take_wanted_logos();
    let (first, _) = crate::views_plex::thumb_address("0", false);
    let (far, _) = crate::views_plex::thumb_address("50", false);
    assert_eq!(
        wanted.first(),
        Some(&crate::views_plex::thumb_address("4", false))
    );
    assert!(wanted.iter().any(|(k, _)| *k == first), "{wanted:?}");
    assert!(!wanted.iter().any(|(k, _)| *k == far));
    assert!(wanted.len() <= 8, "{wanted:?}");
}

#[test]
fn movie_actions_reuse_the_browser_poster_before_playback() {
    let (mut ui, mut m) = signed_in();
    m.screen = Screen::PlexItem;
    m.navigation.filter = "0\u{1f}Film 0".into();
    ui.plex.apply_item("0", Ok(movies(0, 1).remove(0)));
    let frame = ui.draw(&m, &[], true);
    let text = crate::tests::drawn_text(&frame);
    assert!(text.contains("Play from Beginning"), "{text}");
    assert_eq!(
        ui.take_wanted_logos(),
        vec![crate::views_plex::thumb_address("0", false)]
    );
}

#[test]
fn cover_view_stays_on_the_screen() {
    for (x, y, w, h) in crate::views_plex::cover_layout() {
        assert!(x >= 0. && y >= 0., "{x},{y}");
        assert!(x + w <= 480. - 16., "{x}+{w} clears the scroll rail");
        assert!(y + h <= 360., "{y}+{h}");
    }
    let [list, _, big] = crate::views_plex::cover_layout();
    assert!(
        list.0 + list.2 <= big.0,
        "list and big poster do not overlap"
    );
}

#[test]
fn cover_view_is_off_for_plain_lists() {
    let (mut ui, mut m) = signed_in();
    m.settings.plex_cover_view = true;
    m.screen = Screen::PlexList;
    m.navigation.filter = "libraries\u{1f}Libraries".into();
    let lib = MediaItem {
        id: "1".into(),
        title: "Movies".into(),
        kind: Some(MediaKind::Library),
        ..MediaItem::default()
    };
    ui.plex.apply_list(&PlexRead::Libraries, Ok(vec![lib]));
    assert!(!crate::views_plex::is_covers(&ui, &m));
    in_library(&mut m);
    ui.plex
        .apply_page(&PlexRead::Library("1".into()), Ok((movies(0, 2), None)));
    assert!(crate::views_plex::is_covers(&ui, &m));
    m.settings.set_plex_view(VideoView::List);
    assert!(!crate::views_plex::is_covers(&ui, &m));
}

#[test]
fn grid_view_moves_one_poster_a_click_and_asks_for_visible_posters_only() {
    let (mut ui, mut m) = signed_in();
    in_library(&mut m);
    m.settings.set_plex_view(VideoView::GridSmall);
    let first = PlexRead::Library("1".into());
    ui.plex.apply_page(&first, Ok((movies(0, 100), Some(250))));
    assert!(crate::views_plex::is_covers(&ui, &m));
    let frame = ui.draw(&m, &[], true);
    assert!(
        crate::tests::drawn_text(&frame).contains("Film 0"),
        "caption"
    );
    let wanted = ui.take_wanted_logos();
    // Two rows of five drawn, one row of five ahead.
    assert_eq!(wanted.len(), 15, "{wanted:?}");
    let (ahead, _) = crate::views_plex::thumb_address("14", false);
    let (far, _) = crate::views_plex::thumb_address("15", false);
    assert!(wanted.iter().any(|(k, _)| *k == ahead));
    assert!(!wanted.iter().any(|(k, _)| *k == far));
    ui.model_action(&mut m, Action::WheelClockwise(1));
    assert_eq!(m.navigation.focus, 1, "the wheel moves one poster");
    m.navigation.focus = 42;
    let frame = ui.draw(&m, &[], true);
    assert!(crate::tests::drawn_text(&frame).contains("Film 42"));
    let wanted = ui.take_wanted_logos();
    let (shown, _) = crate::views_plex::thumb_address("42", false);
    let (top, _) = crate::views_plex::thumb_address("0", false);
    assert!(wanted.iter().any(|(k, _)| *k == shown));
    assert!(!wanted.iter().any(|(k, _)| *k == top), "scrolled off");
    assert_eq!(ui.plex.next_page(&m), None, "focus is far from the end");
    m.navigation.focus = 80;
    let next = PlexRead::LibraryPage {
        library: "1".into(),
        start: 100,
    };
    assert_eq!(ui.plex.next_page(&m), Some(next), "pages by item index");
}

#[test]
fn grid_view_selects_like_the_list() {
    let choose = |view: VideoView| {
        let (mut ui, mut m) = signed_in();
        in_library(&mut m);
        m.settings.set_plex_view(view);
        ui.plex
            .apply_page(&PlexRead::Library("1".into()), Ok((movies(0, 3), None)));
        let effect = select(&mut ui, &mut m, "px_item:1\u{1f}Film 1");
        (effect, m.screen, m.navigation.filter)
    };
    assert_eq!(choose(VideoView::List), choose(VideoView::GridLarge));
}

#[test]
fn plex_toggle_sends_the_intended_action_to_the_active_player() {
    use reborn_core::video_cast::TransportCommand;
    let (mut ui, _) = signed_in();
    ui.plex.remote.active = true;
    ui.plex.remote.target_id = "den".into();
    for expected in [TransportCommand::Pause, TransportCommand::Play] {
        assert_eq!(
            ui.px_cmd(TransportCommand::PlayPause),
            Effect::Plex(PlexRequest::Command {
                target_id: "den".into(),
                command: expected
            })
        );
    }
}

#[test]
fn virtual_library_preserves_selection_letters_and_page_boundaries() {
    let (mut ui, mut m) = signed_in();
    in_library(&mut m);
    let first = PlexRead::Library("1".into());
    let mut page = movies(0, 100);
    page[99].title = "Jazz".into();
    ui.plex.apply_page(&first, Ok((page, Some(200))));
    assert_eq!(ui.letter_step(&m, &[], true), Some(99));
    assert_eq!(ui.row_letter(&m, &[], 100), None);
    assert_eq!(ui.visible_rows(&m, &[], 97, 8), ui.rows(&m, &[])[97..]);
    let _ = ui.model_action(&mut m, Action::WheelClockwise(3));
    let next = ui.plex.next_page(&m).expect("fast spin reads ahead");
    assert!(ui.plex.next_page(&m).is_none());
    let mut tail = movies(100, 100);
    for row in &mut tail {
        row.title = "Zulu".into();
    }
    ui.plex.apply_page(&next, Ok((tail, Some(200))));
    m.navigation.focus = 99;
    assert_eq!(ui.letter_step(&m, &[], true), Some(100));
    m.navigation.focus = 150;
    assert_eq!(ui.letter_step(&m, &[], false), Some(100));
    assert_eq!(ui.row_at(&m, &[], 150), Some(ui.rows(&m, &[])[150].clone()));
    ui.plex.apply_page(&first, Ok((movies(0, 1), Some(1))));
    assert_eq!(ui.row_letter(&m, &[], 100), None);
}

#[test]
fn library_place_follows_movie_when_reopened_and_respects_server() {
    let (mut ui, mut m) = signed_in();
    in_library(&mut m);
    let first = PlexRead::Library("1".into());
    ui.plex.apply_page(&first, Ok((movies(0, 100), Some(100))));
    m.navigation.focus = 64;
    m.navigation.scroll = 61;
    ui.normalize(&mut m, &[]);
    Ui::home(&mut m);
    ui.normalize(&mut m, &[]);
    let mut rows = movies(0, 100);
    rows.swap(64, 80);
    ui.plex.apply_page(&first, Ok((rows, Some(100))));
    in_library(&mut m);
    ui.normalize(&mut m, &[]);
    assert_eq!((m.navigation.focus, m.navigation.scroll), (80, 77));
    ui.plex.poster_scope += 1;
    m.navigation.focus = 0;
    ui.normalize(&mut m, &[]);
    assert_eq!(m.navigation.focus, 0);
}

#[test]
fn server_sort_initial_wins_over_display_title() {
    let (mut ui, mut m) = signed_in();
    in_library(&mut m);
    let mut rows = movies(0, 2);
    rows[1].title = "1984".into();
    rows[1].sort_initial = Some('N');
    ui.plex
        .apply_page(&PlexRead::Library("1".into()), Ok((rows, Some(2))));
    assert_eq!(ui.row_letter(&m, &[], 1), Some('N'));
}

#[test]
fn continue_watching_keeps_the_last_good_page_during_a_refresh() {
    let (mut ui, _) = signed_in();
    let read = PlexRead::ContinueWatching;
    ui.plex.apply_list(&read, Ok(vec![]));
    assert!(matches!(
        ui.plex_ask(read.clone()),
        Effect::Plex(PlexRequest::Browse(_))
    ));
    assert!(matches!(
        ui.plex.entries.get("continue"),
        Some(Load::Ready(_))
    ));
    ui.plex.apply_list(&read, Err("timeout".into()));
    assert!(matches!(
        ui.plex.entries.get("continue"),
        Some(Load::Ready(_))
    ));
    assert!(ui.plex.continue_stale);
    ui.plex.apply_list(&read, Ok(vec![]));
    assert!(!ui.plex.continue_stale);
    ui.plex.entries.clear();
    ui.plex.apply_list(&read, Err("timeout".into()));
    assert!(matches!(
        ui.plex.entries.get("continue"),
        Some(Load::Failed(_))
    ));
}

#[test]
fn holding_a_paged_movie_offers_resume_while_details_load() {
    let (mut ui, mut m) = signed_in();
    m.screen = Screen::PlexList;
    m.navigation.filter = "lib:movies\u{1f}Movies".into();
    ui.plex.entries.insert(
        "lib:movies".into(),
        Load::Ready(vec![MediaItem {
            id: "film".into(),
            title: "Film".into(),
            kind: Some(MediaKind::Movie),
            resume_ticks: 60_000_000,
            duration_ticks: 600_000_000,
            ..Default::default()
        }]),
    );
    ui.model_action(&mut m, Action::ContextMenu);
    assert_eq!(m.screen, Screen::MediaInfo);
    assert_eq!(
        ui.rows(&m, &[])
            .iter()
            .map(|r| r.key.as_str())
            .collect::<Vec<_>>(),
        ["px_resume:film", "px_play:film", "px_targets"]
    );
}

#[test]
fn switching_cast_state_keeps_the_highlighted_action() {
    let (mut ui, mut m) = signed_in();
    m.navigation.focus = keys(&ui, &m).iter().position(|k| k == "px_users").unwrap();
    ui.normalize(&mut m, &[]);
    ui.plex.remote.active = true;
    ui.normalize(&mut m, &[]);
    assert_eq!(keys(&ui, &m)[m.navigation.focus], "px_users");
}

#[test]
fn receiver_focus_follows_id_and_clear_is_last() {
    use reborn_core::video_cast::{CastTarget, CastTargetKind};
    let (mut ui, mut m) = signed_in();
    select(&mut ui, &mut m, "px_targets");
    assert!(keys(&ui, &m).is_empty());
    let target = |id: &str| CastTarget {
        id: id.into(),
        name: id.into(),
        client: "TV".into(),
        kind: CastTargetKind::PlexClient,
        supports_volume: true,
    };
    ui.plex.target = Some(target("b"));
    ui.plex.apply_clients(Ok(vec![target("a"), target("b")]));
    ui.normalize(&mut m, &[]);
    assert_eq!(m.navigation.focus, 1);
    ui.plex.apply_clients(Ok(vec![target("b"), target("a")]));
    ui.normalize(&mut m, &[]);
    assert_eq!(m.navigation.focus, 0);
    assert_eq!(keys(&ui, &m).last().unwrap(), "px_target_clear");
}
