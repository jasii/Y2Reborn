use super::*;
use crate::{Action, Effect, Screen, Ui};
use reborn_core::video_cast::{JellyfinRead, MediaItem, MediaKind, PlexRead};
use reborn_core::AppModel;

fn movie(id: &str, resume_ticks: u64) -> MediaItem {
    MediaItem {
        id: id.into(),
        title: "Arrival".into(),
        kind: Some(MediaKind::Movie),
        resume_ticks,
        ..MediaItem::default()
    }
}

fn plex_list(items: Vec<MediaItem>) -> (Ui, AppModel) {
    let mut ui = Ui::default();
    ui.plex.signed_in = true;
    let read = PlexRead::Library("1".into());
    ui.plex.apply_page(&read, Ok((items, None)));
    let mut m = AppModel {
        screen: Screen::PlexList,
        ..AppModel::default()
    };
    m.navigation.filter = "lib:1\u{1f}Movies".into();
    (ui, m)
}

fn long_details() -> MediaDetails {
    MediaDetails {
        id: "m1".into(),
        kind: Some(MediaKind::Movie),
        title: "Arrival".into(),
        year: Some(2016),
        content_rating: "PG-13".into(),
        runtime_ms: 6_960_000,
        badges: vec!["4K".into(), "DV".into(), "HDR10".into()],
        ratings: vec!["RT 94%".into(), "Audience 82%".into()],
        genres: vec!["Drama".into(), "Sci-Fi".into()],
        overview: "A linguist works with the military to talk with aliens. ".repeat(12),
        directors: vec!["Denis Villeneuve".into()],
        studio: "Paramount".into(),
        cast: (1..=14)
            .map(|n| format!("Cast Member Number {n}"))
            .collect(),
        seasons: Some(1),
        ..MediaDetails::default()
    }
}

#[test]
fn holding_select_on_a_movie_opens_its_info_and_asks_once() {
    let (mut ui, mut m) = plex_list(vec![movie("m1", 0)]);
    let effect = ui.model_action(&mut m, Action::ContextMenu);
    assert_eq!(m.screen, Screen::MediaInfo);
    assert_eq!(
        effect,
        Effect::MediaInfo {
            service: VideoService::Plex,
            item_id: "m1".into()
        }
    );
    // Loading: the title from the list and Play.
    let keys: Vec<String> = ui.rows(&m, &[]).into_iter().map(|r| r.key).collect();
    assert_eq!(keys, ["px_play:m1", "px_targets"]);
    ui.apply_media_info(VideoService::Plex, "m1", Ok(long_details()));
    ui.model_action(&mut m, Action::Back);
    assert_eq!(m.screen, Screen::PlexList);
    // Cached for the session: no second fetch.
    assert_eq!(ui.model_action(&mut m, Action::ContextMenu), Effect::None);
    assert_eq!(m.screen, Screen::MediaInfo);
}

#[test]
fn info_actions_resume_or_play_as_the_item_page_does() {
    let (mut ui, mut m) = plex_list(vec![movie("m1", 600_000_000)]);
    ui.model_action(&mut m, Action::ContextMenu);
    let rows = ui.rows(&m, &[]);
    assert_eq!(rows[0].label, "Resume 1:00");
    assert_eq!(rows[0].key, "px_resume:m1");
    assert_eq!(rows[1].key, "px_play:m1");
    // No target yet: Play asks for one, as the list's own Play does.
    ui.model_action(&mut m, Action::Select);
    assert_eq!(m.screen, Screen::PlexTargets);
}

#[test]
fn a_jellyfin_show_offers_its_seasons_and_a_season_has_no_info() {
    let mut ui = Ui::default();
    let show = MediaItem {
        id: "s1".into(),
        title: "Severance".into(),
        kind: Some(MediaKind::Series),
        ..MediaItem::default()
    };
    ui.jf
        .apply_list(&JellyfinRead::ContinueWatching, Ok(vec![show]));
    let mut m = AppModel {
        screen: Screen::JellyfinList,
        ..AppModel::default()
    };
    m.navigation.filter = "continue\u{1f}Continue Watching".into();
    let effect = ui.model_action(&mut m, Action::ContextMenu);
    assert_eq!(
        effect,
        Effect::MediaInfo {
            service: VideoService::Jellyfin,
            item_id: "s1".into()
        }
    );
    let rows = ui.rows(&m, &[]);
    assert_eq!(rows[0].label, "Seasons");
    ui.model_action(&mut m, Action::Select);
    assert_eq!(m.screen, Screen::JellyfinList);
    assert!(m.navigation.filter.starts_with("series:s1"));
    // A Plex season row opens its episodes, never an Info screen.
    let season = MediaItem {
        kind: Some(MediaKind::Season),
        ..movie("se1", 0)
    };
    let (mut ui, mut m) = plex_list(vec![season]);
    assert!(ui.media_info_hold(&mut m, &[]).is_none());
}

#[test]
fn the_wheel_scrolls_the_body_one_line_per_detent_past_the_actions() {
    let (mut ui, mut m) = plex_list(vec![movie("m1", 0)]);
    ui.model_action(&mut m, Action::ContextMenu);
    ui.apply_media_info(VideoService::Plex, "m1", Ok(long_details()));
    let v = view(&ui, &m).expect("view");
    let lines = body_lines(&v);
    assert!(lines.len() > BODY_LINES, "{}", lines.len());
    let rows = ui.rows(&m, &[]);
    assert_eq!(rows.len(), 2 + lines.len() - BODY_LINES);
    assert_eq!(first_line(0, 1), 0);
    assert_eq!(first_line(1, 1), 1);
    assert_eq!(first_line(rows.len() - 1, 2), lines.len() - BODY_LINES);
    for _ in 0..3 {
        ui.model_action(&mut m, Action::WheelClockwise(1));
    }
    assert_eq!(m.navigation.focus, 3);
    // Every line fits the body's width.
    for line in &lines {
        assert!(
            crate::text::width(line.face, &line.text) <= BODY_W + 1.,
            "{}",
            line.text
        );
    }
}

#[test]
fn the_info_screen_stays_within_480_by_360() {
    let (mut ui, mut m) = plex_list(vec![movie("m1", 600_000_000)]);
    ui.model_action(&mut m, Action::ContextMenu);
    ui.apply_media_info(VideoService::Plex, "m1", Ok(long_details()));
    for focus in [0, 1, 5] {
        m.navigation.focus = focus;
        let quads = crate::screens::draw(&ui, &m, &[], false);
        assert!(!quads.is_empty());
        for q in &quads {
            assert!(q.x >= -0.5 && q.y >= -0.5, "{q:?}");
            assert!(q.x + q.w <= 480.5 && q.y + q.h <= 360.5, "{q:?}");
        }
    }
    let (px, py, pw, ph) = POSTER;
    assert!((ph / pw - 1.5).abs() < 0.01, "2:3 poster");
    assert!(px + pw < COL_X && py + ph < BODY_TOP);
    let bottom = BODY_TOP + LINE_H * BODY_LINES as f32;
    assert!(bottom <= 360. && BUTTON_Y + BUTTON_H < BODY_TOP - 6.);
    const { assert!(BODY_X + BODY_W <= 480. - 16.) };
}
