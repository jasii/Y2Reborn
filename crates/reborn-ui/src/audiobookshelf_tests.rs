//! Settings > Audiobookshelf: the signed-out page, the sign-in keyboards, the rows of a
//! signed-in account, the library picker and Sign Out.
use crate::keyboard::Purpose;
use crate::*;
use reborn_core::AudiobookshelfRequest as Request;

fn at(screen: Screen, filter: &str) -> AppModel {
    let mut m = AppModel {
        screen,
        ..Default::default()
    };
    m.navigation.filter = filter.into();
    m
}

fn keys(ui: &Ui, m: &AppModel) -> Vec<String> {
    ui.rows(m, &[]).into_iter().map(|r| r.key).collect()
}

fn select(ui: &mut Ui, m: &mut AppModel, key: &str) -> Effect {
    let at = ui
        .rows(m, &[])
        .iter()
        .position(|r| r.key == key)
        .unwrap_or_else(|| panic!("{key} is not on {:?}: {:?}", m.screen, keys(ui, m)));
    m.navigation.focus = at;
    ui.model_action(m, Action::Select)
}

fn type_and_accept(ui: &mut Ui, m: &mut AppModel, text: &str) -> Effect {
    if let Some(k) = ui.keyboard.as_mut() {
        k.text = text.into();
    }
    ui.model_action(m, Action::ContextMenu)
}

fn signed_in() -> Ui {
    Ui {
        audiobookshelf: AudiobookshelfView {
            downloaded_only: false,
            unavailable: None,
            signed_in: true,
            server: "https://abs.example.com".into(),
            alt_server: String::new(),
            user: "luca".into(),
            libraries: vec![
                ("l1".into(), "Books".into(), true),
                ("l2".into(), "Shows".into(), false),
            ],
            cache_size: "1 GB".into(),
            location: "Internal Storage".into(),
            keep_next: 2,
            auto_podcasts: true,
            smart_continue: true,
            collapse_series: true,
            status: Some("OK, Audiobookshelf 2.26.0".into()),
            busy: false,
        },
        ..Default::default()
    }
}

#[test]
fn signed_out_the_page_says_how_and_the_keyboards_chain_to_a_sign_in() {
    let mut ui = Ui::default();
    let mut m = at(Screen::Audiobookshelf, "");
    let page = crate::pages::page(&ui, &m, &[]);
    assert!(page
        .hero
        .expect("how to")
        .body
        .contains("Audiobookshelf.json"));
    assert_eq!(keys(&ui, &m), ["audiobookshelf_sign_in"]);
    assert_eq!(
        select(&mut ui, &mut m, "audiobookshelf_sign_in"),
        Effect::None
    );
    assert_eq!(
        ui.keyboard.as_ref().map(|k| k.purpose.clone()),
        Some(Purpose::AudiobookshelfServer { next: true })
    );
    // A server that is no address stays on the keyboard.
    assert_eq!(
        type_and_accept(&mut ui, &mut m, "abs.example.com"),
        Effect::None
    );
    assert!(ui.keyboard.is_some());
    assert_eq!(
        type_and_accept(&mut ui, &mut m, "https://abs.example.com"),
        Effect::None
    );
    assert_eq!(type_and_accept(&mut ui, &mut m, ""), Effect::None);
    assert_eq!(type_and_accept(&mut ui, &mut m, "luca"), Effect::None);
    ui.keyboard.as_mut().expect("keyboard").text = "hunter2-secret".into();
    let draw = ui.draw(&m, &[], false);
    assert!(!crate::tests::drawn_text(&draw).contains("hunter2-secret"));
    let effect = ui.model_action(&mut m, Action::ContextMenu);
    assert_eq!(
        effect,
        Effect::Audiobookshelf(Request::SignIn {
            url: "https://abs.example.com".into(),
            alt_url: None,
            user: "luca".into(),
            password: "hunter2-secret".into(),
        })
    );
    assert!(!format!("{effect:?}").contains("hunter2-secret"));
    assert!(ui.keyboard.is_none());
}

#[test]
fn a_failed_sign_in_shows_why_on_the_signed_out_page() {
    let ui = Ui {
        audiobookshelf: AudiobookshelfView {
            status: Some("Wrong user name or password.".into()),
            ..Default::default()
        },
        ..Default::default()
    };
    let m = at(Screen::Audiobookshelf, "");
    let page = crate::pages::page(&ui, &m, &[]);
    assert_eq!(page.status.as_deref(), Some("Wrong user name or password."));
}

#[test]
fn a_signed_in_account_has_its_rows_and_each_does_its_thing() {
    let mut ui = signed_in();
    let mut m = at(Screen::Audiobookshelf, "");
    assert_eq!(
        keys(&ui, &m),
        [
            "audiobookshelf_server",
            "audiobookshelf_alt_server",
            "audiobookshelf_user",
            "audiobookshelf_test",
            "audiobookshelf_libraries",
            "svc_hdrs:audiobookshelf",
            "svc_sw:audiobookshelf",
            "svc_lurl:audiobookshelf",
            "svc_lssid:audiobookshelf",
            "svc_wifi:audiobookshelf",
            "audiobookshelf_cache_size",
            "audiobookshelf_clear_cache",
            "audiobookshelf_location",
            "audiobookshelf_keep_next",
            "audiobookshelf_downloaded_only",
            "audiobookshelf_smart_continue",
            "audiobookshelf_auto_podcasts",
            "audiobookshelf_collapse_series",
            "confirm:audiobookshelf_sign_out"
        ]
    );
    let rows = ui.rows(&m, &[]);
    assert_eq!(rows[3].secondary, "OK, Audiobookshelf 2.26.0");
    assert_eq!(rows[4].secondary, "1 of 2");
    assert_eq!(rows[1].secondary, "None");
    assert_eq!(rows[14].kind, RowKind::Toggle(false));
    assert_eq!(rows[16].kind, RowKind::Toggle(true));
    assert_eq!(rows[15].kind, RowKind::Toggle(true));
    for (key, request) in [
        (
            "audiobookshelf_downloaded_only",
            Request::ToggleDownloadedOnly,
        ),
        ("audiobookshelf_test", Request::TestConnection),
        ("audiobookshelf_cache_size", Request::NextCacheSize),
        ("audiobookshelf_clear_cache", Request::ClearCache),
        ("audiobookshelf_location", Request::NextLocation),
        ("audiobookshelf_keep_next", Request::NextKeepNext),
        (
            "audiobookshelf_smart_continue",
            Request::ToggleSmartContinue,
        ),
        ("audiobookshelf_auto_podcasts", Request::ToggleAutoPodcasts),
        (
            "audiobookshelf_collapse_series",
            Request::ToggleCollapseSeries,
        ),
    ] {
        assert_eq!(
            select(&mut ui, &mut m, key),
            Effect::Audiobookshelf(request)
        );
    }
    // The addresses keep their text on the keyboard; an empty alternate address clears it.
    select(&mut ui, &mut m, "audiobookshelf_server");
    assert_eq!(
        ui.keyboard.as_ref().map(|k| k.text.clone()).as_deref(),
        Some("https://abs.example.com")
    );
    assert_eq!(
        type_and_accept(&mut ui, &mut m, "https://abs2.example.org"),
        Effect::Audiobookshelf(Request::SetServer("https://abs2.example.org".into()))
    );
    select(&mut ui, &mut m, "audiobookshelf_alt_server");
    assert_eq!(type_and_accept(&mut ui, &mut m, "ftp://nope"), Effect::None);
    assert_eq!(
        type_and_accept(&mut ui, &mut m, ""),
        Effect::Audiobookshelf(Request::SetAltServer(String::new()))
    );
}

#[test]
fn the_library_picker_lists_each_library_with_a_switch() {
    let mut ui = signed_in();
    let mut m = at(Screen::SettingsLibrary, "");
    assert!(keys(&ui, &m).contains(&"audiobookshelf".to_owned()));
    let row = ui
        .rows(&m, &[])
        .into_iter()
        .find(|r| r.key == "audiobookshelf")
        .expect("row");
    assert_eq!(row.secondary, "luca");
    m.screen = Screen::Audiobookshelf;
    assert_eq!(
        select(&mut ui, &mut m, "audiobookshelf_libraries"),
        Effect::None
    );
    assert_eq!(
        (m.screen, m.navigation.filter.as_str()),
        (Screen::Audiobookshelf, crate::ABS_LIBRARIES)
    );
    assert_eq!(
        crate::screens::screen_title(&m),
        "Audiobookshelf › Libraries"
    );
    let rows = ui.rows(&m, &[]);
    assert_eq!(
        rows.iter()
            .map(|r| (r.label.as_str(), r.kind))
            .collect::<Vec<_>>(),
        [
            ("Books", RowKind::Toggle(true)),
            ("Shows", RowKind::Toggle(false))
        ]
    );
    assert_eq!(
        select(&mut ui, &mut m, "abs_library:l2"),
        Effect::Audiobookshelf(Request::ToggleLibrary("l2".into()))
    );
}

#[test]
fn sign_out_asks_first() {
    let mut ui = signed_in();
    let mut m = at(Screen::Audiobookshelf, "");
    assert_eq!(
        select(&mut ui, &mut m, "confirm:audiobookshelf_sign_out"),
        Effect::None
    );
    let (title, body) = ui.modal_copy(&m);
    assert!(title.contains("Audiobookshelf") && body.len() > 20);
    ui.model_action(&mut m, Action::WheelClockwise(1));
    assert_eq!(
        ui.model_action(&mut m, Action::Select),
        Effect::Audiobookshelf(Request::SignOut)
    );
}
