//! Podcast pages: what Select and the menu do on an episode, and the follow row.
use crate::audiobookshelf_browse::*;
use crate::*;
use reborn_core::{AudiobookshelfRequest as Request, BookStart};

fn episode(id: &str, title: &str, percent: u8, finished: bool) -> AbsEpisode {
    AbsEpisode {
        id: id.into(),
        show_id: "li_1".into(),
        title: title.into(),
        show: "The Show".into(),
        seconds: 1800,
        published: Some(1_700_000_000),
        progress: (percent > 0 || finished).then(|| AbsProgress {
            percent,
            seconds: u32::from(percent) * 18,
            finished,
            ..AbsProgress::default()
        }),
    }
}

fn page(ui: &mut Ui, episodes: Vec<AbsEpisode>) -> AppModel {
    ui.audiobookshelf.signed_in = true;
    ui.abs.set_libraries(vec![AbsLibrary {
        id: "l1".into(),
        name: "Shows".into(),
        podcasts: true,
    }]);
    let read = AbsRead::Podcast("li_1".into());
    ui.abs.apply(AbsDelivered {
        read: read.clone(),
        data: AbsData::Episodes(episodes),
        more: false,
        next: 0,
    });
    let mut m = AppModel {
        screen: Screen::AudiobookshelfList,
        ..Default::default()
    };
    m.navigation.filter = read.key();
    m
}

fn the_request(effect: Effect) -> Request {
    match effect {
        Effect::Audiobookshelf(request) => request,
        other => panic!("expected an Audiobookshelf request, got {other:?}"),
    }
}

#[test]
fn a_podcast_page_starts_with_the_follow_row_then_the_episodes_by_their_ids() {
    let mut ui = Ui::default();
    let m = page(&mut ui, vec![episode("ep_1", "Pilot", 0, false)]);
    let rows = ui.rows(&m, &[]);
    assert_eq!(rows[0].key, "abs_follow");
    assert_eq!(rows[0].secondary, "Off");
    assert_eq!(rows[1].key, "abs_episode:li_1~ep_1");
}

#[test]
fn select_on_an_episode_plays_it_and_offline_says_so() {
    let mut ui = Ui::default();
    let mut m = page(&mut ui, vec![episode("ep_1", "Pilot", 0, false)]);
    m.navigation.focus = 1;
    assert_eq!(ui.model_action(&mut m, Action::Select), Effect::None);
    assert_eq!(m.screen, Screen::AudiobookshelfList);
    ui.wifi.status = WifiStatus::Connected("Home".into());
    let effect = ui.model_action(&mut m, Action::Select);
    assert!(matches!(
        effect,
        Effect::PlayBook(ref key, BookStart::Resume) if key == "abs:li_1~ep_1"
    ));
    assert_eq!(m.screen, Screen::NowPlaying);
}

#[test]
fn an_episode_on_the_player_plays_without_wifi() {
    let mut ui = Ui::default();
    let mut m = page(&mut ui, vec![episode("ep_1", "Pilot", 0, false)]);
    ui.abs.set_downloads(AbsDownloads {
        ids: ["li_1~ep_1".to_owned()].into(),
        ..AbsDownloads::default()
    });
    m.navigation.focus = 1;
    assert!(matches!(
        ui.model_action(&mut m, Action::Select),
        Effect::PlayBook(..)
    ));
}

#[test]
fn the_menu_of_an_episode_plays_downloads_and_marks_it_played() {
    let mut ui = Ui::default();
    let mut m = page(
        &mut ui,
        vec![
            episode("ep_1", "Pilot", 0, false),
            episode("ep_2", "Second", 40, false),
            episode("ep_3", "Third", 100, true),
        ],
    );
    let menu = |ui: &Ui, key: &str| -> Vec<String> {
        ui.abs_context_rows(key)
            .into_iter()
            .map(|r| r.key)
            .collect()
    };
    assert_eq!(
        menu(&ui, "abs_episode:li_1~ep_1"),
        ["abs_play", "abs_download", "abs_finish"]
    );
    let begun = ui.abs_context_rows("abs_episode:li_1~ep_2");
    assert_eq!(begun[0].label, "Continue");
    assert_eq!(begun[1].key, "abs_restart");
    let done = ui.abs_context_rows("abs_episode:li_1~ep_3");
    assert_eq!(
        done.last().map(|r| r.label.as_str()),
        Some("Mark Not Played")
    );

    let effect = ui.abs_context_action(&mut m, "abs_episode:li_1~ep_1", "abs_download");
    assert_eq!(
        the_request(effect),
        Request::Download {
            item: "li_1~ep_1".into(),
            title: "Pilot".into()
        }
    );
    let effect = ui.abs_context_action(&mut m, "abs_episode:li_1~ep_1", "abs_finish");
    assert_eq!(
        the_request(effect),
        Request::SetFinished {
            item: "li_1~ep_1".into(),
            finished: true
        }
    );
    // The page says Played at once.
    let rows = ui.rows(&m, &[]);
    assert!(rows[1].secondary.contains("Played"));
    let effect = ui.abs_context_action(&mut m, "abs_episode:li_1~ep_1", "abs_undownload");
    assert_eq!(
        the_request(effect),
        Request::RemoveDownload {
            item: "li_1~ep_1".into()
        }
    );
}

#[test]
fn the_follow_row_turns_automatic_downloads_of_a_podcast_on_and_off() {
    let mut ui = Ui::default();
    let mut m = page(&mut ui, vec![episode("ep_1", "Pilot", 0, false)]);
    m.navigation.focus = 0;
    let effect = ui.model_action(&mut m, Action::Select);
    assert_eq!(
        the_request(effect),
        Request::FollowPodcast {
            show: "li_1".into(),
            title: "The Show".into(),
            follow: true
        }
    );
    let rows = ui.rows(&m, &[]);
    assert!(matches!(rows[0].kind, RowKind::Toggle(true)));
    // The setting that allows it is off: the row says where to turn it on.
    assert_eq!(rows[0].secondary, "Turn on in Settings");
    ui.audiobookshelf.auto_podcasts = true;
    assert_eq!(ui.rows(&m, &[])[0].secondary, "On");
    let effect = ui.model_action(&mut m, Action::Select);
    assert!(matches!(
        the_request(effect),
        Request::FollowPodcast { follow: false, .. }
    ));
}
