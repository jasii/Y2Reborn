use crate::navidrome_browse::Load;
use crate::{Action, Effect, Screen, Ui};
use reborn_core::video_cast::{MediaItem, MediaKind, PlexHomeUser, PlexRead, PlexRequest};
use reborn_core::AppModel;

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
    for key in [
        "px_recent:recent_tv_added",
        "px_recent:recent_albums_released",
        "px_servers",
        "px_customize",
    ] {
        assert!(shown.iter().any(|k| k == key), "{key} in {shown:?}");
    }
    assert_eq!(shown.last().map(String::as_str), Some("px_customize"));
    m.settings.show_plex_row("servers", false);
    m.settings.show_plex_row("recent_movies_added", false);
    let shown = keys(&ui, &m);
    assert!(!shown.iter().any(|k| k == "px_servers"));
    assert!(!shown.iter().any(|k| k == "px_recent:recent_movies_added"));
    assert!(shown.iter().any(|k| k == "px_recent:recent_tv_added"));
}

#[test]
fn customize_switches_each_row() {
    let (mut ui, mut m) = signed_in();
    select(&mut ui, &mut m, "px_customize");
    assert_eq!(m.screen, Screen::PlexList);
    assert_eq!(keys(&ui, &m).len(), 7);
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
