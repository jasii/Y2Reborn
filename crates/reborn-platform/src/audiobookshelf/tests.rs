use super::*;
use crate::curl_exchange::test_support::fake_curl;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

macro_rules! fixture {
    ($name:literal) => {
        include_str!(concat!(
            "../../tests/fixtures/audiobookshelf/",
            $name,
            ".json"
        ))
    };
}

fn parsed<T: for<'de> Deserialize<'de>>(text: &str) -> T {
    serde_json::from_str(text).expect("fixture parses")
}

pub(super) fn sandbox(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("audiobookshelf-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("temp dir");
    dir
}

/// The reply of the `n`th curl run: the body, a newline and the HTTP status, as `--write-out`
/// would print it. Runs past the last reply get the last one again.
fn put(dir: &Path, n: &str, status: u16, body: &str) {
    fs::write(dir.join(format!("reply.{n}")), format!("{body}\n{status}")).expect("reply");
}

/// A curl that logs each run's arguments (`argv.N`) and stdin (`stdin.N`) and plays `reply.N`.
fn recorder(dir: &Path) -> String {
    let d = dir.display();
    fake_curl(
        dir,
        &format!(
            "n=$(cat '{d}/count' 2>/dev/null || echo 0); n=$((n+1)); echo $n > '{d}/count'\n\
             printf '%s\\n' \"$@\" > '{d}/argv.'$n\n\
             cat > '{d}/stdin.'$n\n\
             f='{d}/reply.'$n; [ -f \"$f\" ] || f='{d}/reply.last'\n\
             cat \"$f\""
        ),
    )
}

fn runs(dir: &Path) -> u32 {
    fs::read_to_string(dir.join("count"))
        .map(|t| t.trim().parse().expect("count"))
        .unwrap_or(0)
}

pub(super) fn stdin(dir: &Path, n: u32) -> String {
    fs::read_to_string(dir.join(format!("stdin.{n}"))).expect("stdin")
}

fn credentials() -> Credentials {
    Credentials {
        url: "https://abs.example/".into(),
        alt_url: None,
        user: "joe".into(),
        user_id: "usr_1".into(),
        access: "ACCESS-TOK".into(),
        refresh: "REFRESH-TOK".into(),
        net: Default::default(),
    }
}

fn client(program: &str) -> Client {
    Client::from_credentials(&credentials())
        .expect("client")
        .with_curl(program)
}

/// A client that gets `body` with `status` on every call.
pub(super) fn serving(dir: &Path, status: u16, body: &str) -> Client {
    put(dir, "last", status, body);
    client(&recorder(dir))
}

fn device() -> DeviceInfo {
    DeviceInfo {
        device_id: "reborn-1".into(),
        client_name: CLIENT_NAME.into(),
        client_version: "1.0".into(),
        manufacturer: "Reborn".into(),
        model: "Y2".into(),
    }
}

// ------------------------------------------------------ versions, status

#[test]
fn versions_are_read_with_prefixes_and_suffixes() {
    assert_eq!(parse_version("2.26.1"), Some((2, 26, 1)));
    assert_eq!(parse_version("v2.27.0-beta.1"), Some((2, 27, 0)));
    assert_eq!(parse_version(" 3.0 "), Some((3, 0, 0)));
    assert_eq!(parse_version("latest"), None);
    assert_eq!(parse_version(""), None);
}

#[test]
fn the_status_decides_whether_the_server_is_usable() {
    let ok: ServerStatus = parsed(fixture!("status"));
    assert_eq!(ok.check_supported(), Ok(()));
    assert!(ok.supports_local());

    let old: ServerStatus = parsed(fixture!("status_old"));
    assert_eq!(
        old.check_supported(),
        Err(Error::ServerTooOld {
            found: "2.17.5".into()
        })
    );
    let sso: ServerStatus = parsed(fixture!("status_sso_only"));
    assert_eq!(sso.check_supported(), Err(Error::LocalSignInOff));
    let other: ServerStatus = parsed(fixture!("status_other_app"));
    assert!(matches!(
        other.check_supported(),
        Err(Error::BadResponse(_))
    ));
    let empty: ServerStatus = parsed("{}");
    assert!(matches!(
        empty.check_supported(),
        Err(Error::BadResponse(_))
    ));
}

#[test]
fn error_texts_read_well() {
    assert_eq!(
        Error::WrongCredentials.to_string(),
        "Wrong user name or password."
    );
    assert_eq!(
        Error::Unreachable {
            address: "https://a.example and http://10.0.0.2:13378".into()
        }
        .to_string(),
        "Couldn't reach https://a.example and http://10.0.0.2:13378."
    );
    assert_eq!(
        Error::ServerTooOld {
            found: "2.1.0".into()
        }
        .to_string(),
        "Audiobookshelf 2.1.0 is too old; 2.26.0 or newer is needed."
    );
    assert_eq!(
        Error::ServerTooOld {
            found: String::new()
        }
        .to_string(),
        "Audiobookshelf 2.26.0 or newer is needed."
    );
}

// ------------------------------------------------------------------ records

#[test]
fn the_login_reply_carries_tokens_and_hides_them_in_debug() {
    let login: Authorize = parsed(fixture!("login"));
    assert_eq!(login.user.id, "usr_1");
    assert_eq!(login.user.kind, UserType::User);
    assert_eq!(
        login.user.access_token.as_deref(),
        Some("eyJaccess.payload.sig")
    );
    assert_eq!(
        login.user.refresh_token.as_deref(),
        Some("refresh-secret-123")
    );
    assert_eq!(login.user_default_library_id.as_deref(), Some("lib_books"));
    assert_eq!(login.server_settings.version.as_deref(), Some("2.26.1"));
    assert!(login.user.permissions.download && !login.user.permissions.update);
    let progress = &login.user.media_progress[0];
    assert_eq!(progress.library_item_id, "li_a");
    assert_eq!(progress.current_time, 9000.);
    assert!(!progress.is_finished && progress.finished_at.is_none());
    assert_eq!(login.user.bookmarks[0].time, 120.);
    let debug = format!("{login:?}");
    assert!(!debug.contains("refresh-secret") && !debug.contains("legacy-token"));
}

#[test]
fn a_reply_with_few_fields_still_reads() {
    let old: Authorize = parsed(fixture!("login_no_refresh"));
    assert!(old.user.access_token.is_none());
    assert_eq!(old.user.kind, UserType::Admin);
    assert!(old.user_default_library_id.is_none());
    let nothing: Authorize = parsed("{}");
    assert!(nothing.user.id.is_empty() && nothing.user.media_progress.is_empty());
    let renewed: Refreshed = parsed(fixture!("refresh"));
    assert_eq!(
        renewed.user.refresh_token.as_deref(),
        Some("refresh-new-456")
    );
    assert!(!format!("{renewed:?}").contains("refresh-new"));
    let authorized: Authorize = parsed(fixture!("authorize"));
    assert!(authorized.server_settings.sorting_ignore_prefix);
}

#[test]
fn libraries_know_books_and_podcasts_and_tolerate_other_kinds() {
    let libraries: Libraries = parsed(fixture!("libraries"));
    let kinds: Vec<_> = libraries.libraries.iter().map(|l| l.media_type).collect();
    assert_eq!(
        kinds,
        [MediaType::Book, MediaType::Podcast, MediaType::Book]
    );
    assert_eq!(libraries.libraries[0].name, "Audiobooks");
    assert_eq!(libraries.libraries[1].display_order, 2);
}

#[test]
fn a_page_of_list_items_reads_with_nulls_floats_and_numbers_as_text() {
    let page: Page<LibraryItem> = parsed(fixture!("items_page"));
    assert_eq!((page.total, page.limit, page.page), (2, 50, 0));
    let hound = &page.results[0];
    assert_eq!(hound.title(), "The Hound of the Baskervilles");
    assert_eq!(hound.author(), "Arthur Conan Doyle");
    assert_eq!(
        hound.media.metadata.narrator_name.as_deref(),
        Some("Ralph Cosham")
    );
    assert_eq!(
        hound.media.metadata.series_name.as_deref(),
        Some("Sherlock Holmes #5")
    );
    assert_eq!(hound.media.metadata.published_year.as_deref(), Some("1902"));
    assert_eq!(hound.duration(), 25000.25);
    assert_eq!(hound.media.num_chapters, Some(14));
    assert_eq!(hound.media.size, 123_456_789);
    assert_eq!(hound.added_at, 1_700_000_000_000);

    let folded = &page.results[1];
    assert_eq!(
        folded.media.metadata.published_year.as_deref(),
        Some("2015")
    );
    assert!(folded.media.metadata.genres.is_empty());
    assert_eq!(folded.duration(), 0.);
    let series = folded.collapsed_series.as_ref().expect("series");
    assert_eq!((series.name.as_str(), series.num_books), ("The Saga", 3));
    assert_eq!(series.sequence.as_deref(), Some("1"));
    assert_eq!(series.library_item_ids, ["li_b", "li_c", "li_d"]);
}

#[test]
fn items_without_optional_fields_read() {
    let page: Page<LibraryItem> = parsed(fixture!("items_sparse"));
    assert_eq!(page.results.len(), 2);
    assert_eq!(page.results[0].title(), "Bare");
    assert_eq!(page.results[0].author(), "");
    assert!(page.results[0].library_id.is_empty());
    assert_eq!(page.results[1].media_type, MediaType::Podcast);
    assert_eq!(page.limit, 0);
    let nothing: Page<LibraryItem> = parsed("{}");
    assert!(nothing.results.is_empty());
}

#[test]
fn an_expanded_book_has_files_chapters_tracks_and_series() {
    let book: LibraryItem = parsed(fixture!("item_book"));
    let m = &book.media.metadata;
    assert_eq!(m.subtitle.as_deref(), Some("A Sherlock Holmes Novel"));
    assert_eq!(m.authors[0].id, "aut_1");
    assert_eq!(m.narrators, ["Ralph Cosham"]);
    assert_eq!(m.series[0].name, "Sherlock Holmes");
    assert_eq!(m.series[0].sequence.as_deref(), Some("5"));
    assert_eq!(m.genres, ["Mystery", "Classics"]);
    assert_eq!(book.author(), "Arthur Conan Doyle");
    assert_eq!(book.media.audio_files.len(), 2);
    assert_eq!(book.media.audio_files[0].ino, "ino_1");
    assert_eq!(book.media.audio_files[0].metadata.size, 50_000_000);
    assert_eq!(book.media.audio_files[1].bit_rate, 64000);
    assert_eq!(book.media.chapters.len(), 2);
    assert_eq!(book.media.chapters[1].start, 600.5);
    assert_eq!(book.media.tracks[1].start_offset, 12000.5);
    assert_eq!(
        book.media.tracks[1].content_url.as_deref(),
        Some("/api/items/li_a/file/ino_2")
    );
    assert_eq!(book.library_files[1].file_type.as_deref(), Some("image"));
}

#[test]
fn an_expanded_podcast_has_episodes_with_their_files() {
    let show: LibraryItem = parsed(fixture!("item_podcast"));
    assert_eq!(show.media_type, MediaType::Podcast);
    assert_eq!(show.author(), "Host");
    assert_eq!(
        show.media.metadata.feed_url.as_deref(),
        Some("https://feed.example/rss")
    );
    assert!(show.media.auto_download_episodes);
    assert_eq!(show.media.max_episodes_to_keep, Some(5));
    let first = &show.media.episodes[0];
    assert_eq!(first.title, "Pilot");
    assert_eq!(first.published_at, Some(1_704_067_200_000));
    assert_eq!(first.length(), 1800.5);
    assert_eq!(first.audio_file.as_ref().expect("file").ino, "ino_e1");
    let second = &show.media.episodes[1];
    assert_eq!(second.published_at, None);
    assert_eq!(second.length(), 900.);
    assert!(second.audio_track.is_none());
}

#[test]
fn the_personalized_shelves_are_typed_and_unknown_ones_are_kept_empty() {
    let sections: Vec<Section> = parsed(fixture!("personalized"));
    let ids: Vec<_> = sections.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "continue-listening",
            "continue-series",
            "recently-added",
            "recent-series",
            "newest-authors",
            "newest-episodes",
            "recent-podcasts",
            "something-new",
        ]
    );
    assert_eq!(sections[0].label, "Continue Listening");
    match &sections[0].shelf {
        Shelf::Books(books) => assert_eq!(books[0].title(), "The Hound of the Baskervilles"),
        other => panic!("{other:?}"),
    }
    match &sections[1].shelf {
        Shelf::Books(books) => {
            assert_eq!(books[0].series_sequence.as_deref(), Some("2"));
            assert_eq!(
                books[0].media.metadata.series[0].sequence.as_deref(),
                Some("2")
            );
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(sections[2].shelf, Shelf::Books(Vec::new()));
    match &sections[3].shelf {
        Shelf::Series(series) => {
            assert_eq!(series[0].name, "The Saga");
            assert_eq!(series[0].books[0].title(), "Book One");
        }
        other => panic!("{other:?}"),
    }
    match &sections[4].shelf {
        Shelf::Authors(authors) => assert_eq!(authors[0].num_books, Some(4)),
        other => panic!("{other:?}"),
    }
    match &sections[5].shelf {
        Shelf::Episodes(shows) => {
            let episode = shows[0].recent_episode.as_ref().expect("episode");
            assert_eq!(episode.title, "Pilot");
            assert_eq!(episode.length(), 1800.5);
        }
        other => panic!("{other:?}"),
    }
    match &sections[6].shelf {
        Shelf::Podcasts(shows) => assert_eq!(shows[0].num_episodes_incomplete, Some(2)),
        other => panic!("{other:?}"),
    }
    assert_eq!(sections[7].shelf, Shelf::Unknown);
    let none: Vec<Section> = parsed("[]");
    assert!(none.is_empty());
}

#[test]
fn series_read_flat_or_nested_and_series_numbers_may_be_numbers() {
    let page: Page<Series> = parsed(fixture!("series_page"));
    let saga = &page.results[0];
    assert_eq!(
        (saga.id.as_str(), saga.name.as_str()),
        ("ser_1", "The Saga")
    );
    assert_eq!(saga.total_duration, 3000.5);
    assert_eq!(saga.books.len(), 2);
    assert_eq!(
        saga.books[0].media.metadata.series[0].sequence.as_deref(),
        Some("1")
    );
    assert_eq!(
        saga.books[1].media.metadata.series[0].sequence.as_deref(),
        Some("2")
    );

    let found: SearchResults = parsed(fixture!("search"));
    assert_eq!(found.series[0].name, "Hound Saga");
    assert_eq!(found.series[0].books[0].title(), "Book One");
}

#[test]
fn the_author_list_arrives_as_authors_and_an_author_has_books_and_series() {
    let page: Page<Author> = parsed(fixture!("authors_page"));
    assert_eq!(page.results.len(), 2);
    assert_eq!(page.results[0].num_books, Some(4));
    assert_eq!(page.results[1].num_books, None);
    assert!(page.results[0].image_path.is_some());
    let detail: AuthorDetail = parsed(fixture!("author_detail"));
    assert_eq!(
        detail.library_items[0].title(),
        "The Hound of the Baskervilles"
    );
    assert_eq!(detail.series[0].items.len(), 1);
    assert_eq!(detail.description.as_deref(), Some("Wrote a lot."));
}

#[test]
fn narrators_collections_and_playlists_read() {
    let narrators: Narrators = parsed(fixture!("narrators"));
    assert_eq!(narrators.narrators[0].name, "Ralph Cosham");
    assert_eq!(narrators.narrators[0].num_books, Some(3));
    assert_eq!(narrators.narrators[1].num_books, None);

    let collections: Page<Collection> = parsed(fixture!("collections_page"));
    assert_eq!(collections.results[0].name, "Favorites");
    let collection: Collection = parsed(fixture!("collection"));
    assert_eq!(collection.books.len(), 2);
    assert_eq!(collection.last_update, 1_733_000_000_000);

    let playlists: Playlists = parsed(fixture!("playlists"));
    let items = &playlists.results[0].items;
    assert_eq!(
        items[0].library_item.title(),
        "The Hound of the Baskervilles"
    );
    assert_eq!(items[0].episode_id, None);
    assert_eq!(items[1].episode_id.as_deref(), Some("ep_1"));
    assert_eq!(items[1].episode.as_ref().expect("episode").length(), 1800.5);
    let playlist: Playlist = parsed(fixture!("playlist"));
    assert_eq!(playlist.description.as_deref(), Some("Long drive"));
    assert_eq!(playlist.user_id, "usr_1");
}

#[test]
fn a_search_reads_every_kind_and_nothing_found_is_empty() {
    let found: SearchResults = parsed(fixture!("search"));
    assert_eq!(
        found.book[0].library_item.title(),
        "The Hound of the Baskervilles"
    );
    assert_eq!(found.book[0].match_key.as_deref(), Some("title"));
    assert_eq!(found.narrators[0].num_books, Some(3));
    assert_eq!(found.tags[0].num_items, Some(1));
    assert_eq!(found.authors[0].name, "Hound Author");
    assert_eq!(
        found.episodes[0]
            .library_item
            .recent_episode
            .as_ref()
            .expect("episode")
            .title,
        "Hound pilot"
    );
    assert!(found.podcast.is_empty() && found.genres.is_empty());
    let empty: SearchResults = parsed(fixture!("search_empty"));
    assert_eq!(empty, SearchResults::default());
}

#[test]
fn recent_episodes_carry_their_show() {
    let recent: RecentEpisodes = parsed(fixture!("recent_episodes"));
    assert_eq!(recent.total, 2);
    let first = &recent.episodes[0];
    assert_eq!(first.episode.library_item_id.as_deref(), Some("li_p"));
    assert_eq!(first.episode.title, "Pilot");
    assert_eq!(first.podcast.metadata.title, "The Show");
    assert_eq!(first.podcast.metadata.author.as_deref(), Some("Host"));
    assert_eq!(recent.episodes[1].episode.length(), 600.);
    assert_eq!(recent.episodes[1].podcast.metadata.author, None);
}

#[test]
fn a_play_session_has_tracks_chapters_and_the_place_to_resume() {
    let session: PlaySession = parsed(fixture!("play_session"));
    assert_eq!(session.id, "play_1");
    assert_eq!(session.library_item_id, "li_a");
    assert_eq!(session.current_time, 13000.25);
    assert_eq!(session.duration, 25000.5);
    assert_eq!(session.audio_tracks.len(), 2);
    assert_eq!(session.audio_tracks[1].start_offset, 12000.5);
    assert_eq!(session.chapters[1].title, "Chapter 2");
    assert_eq!(
        session.display_author.as_deref(),
        Some("Arthur Conan Doyle")
    );
    assert_eq!(
        session.library_item.as_ref().expect("item").title(),
        "The Hound of the Baskervilles"
    );

    let minimal: PlaySession = parsed(fixture!("play_session_minimal"));
    assert_eq!(minimal.episode_id.as_deref(), Some("ep_1"));
    assert_eq!(minimal.current_time, 0.);
    assert!(minimal.chapters.is_empty() && minimal.library_item.is_none());
}

#[test]
fn progress_bookmarks_and_the_local_sync_results_read() {
    let progress: MediaProgress = parsed(fixture!("progress"));
    assert_eq!(progress.progress, 0.52);
    assert!(progress.hide_from_continue_listening);
    assert_eq!(progress.last_update, 1_733_600_000_000);
    let bookmark: Bookmark = parsed(fixture!("bookmark"));
    assert_eq!(
        (bookmark.time, bookmark.title.as_str()),
        (120., "Chapter 2 at 2:00")
    );

    let me: User = parsed(fixture!("me"));
    assert!(me.media_progress[0].is_finished && me.media_progress[0].finished_at.is_some());
    assert_eq!(me.media_progress[1].episode_id.as_deref(), Some("ep_1"));
    assert_eq!(me.bookmarks.len(), 1);

    let results: LocalSessionResults = parsed(fixture!("local_all"));
    assert!(results.results[0].success);
    assert_eq!(
        results.results[0]
            .progress
            .as_ref()
            .expect("progress")
            .current_time,
        14000.
    );
    assert!(!results.results[1].success);
    assert_eq!(
        results.results[1].error.as_deref(),
        Some("Library item not found")
    );
}

#[test]
fn listening_stats_read_with_missing_numbers() {
    let stats: ListeningStats = parsed(fixture!("listening_stats"));
    assert_eq!(stats.total_time, 363_600.25);
    assert_eq!(stats.today, 60.);
    assert_eq!(stats.days["2026-12-07"], 3600.);
    assert_eq!(stats.day_of_week["Sunday"], 1200.5);
    assert_eq!(stats.items["li_a"].time_listening, 7200.5);
    assert_eq!(
        stats.items["li_a"].media_metadata.authors[0].name,
        "Arthur Conan Doyle"
    );
    assert_eq!(stats.items["li_b"].time_listening, 0.);
    assert_eq!(stats.recent_sessions[0].time_listening, 600.);
    assert_eq!(parsed::<ListeningStats>("{}"), ListeningStats::default());
}

// --------------------------------------------------------- request builders

#[test]
fn base64_matches_the_standard_examples() {
    assert_eq!(base64(b""), "");
    assert_eq!(base64(b"M"), "TQ==");
    assert_eq!(base64(b"Ma"), "TWE=");
    assert_eq!(base64(b"Man"), "TWFu");
    assert_eq!(base64(b"any carnal pleas"), "YW55IGNhcm5hbCBwbGVhcw==");
}

#[test]
fn filters_are_group_dot_value_with_the_value_encoded() {
    assert_eq!(Filter::InProgress.to_query(), "progress.in-progress");
    assert_eq!(Filter::Finished.to_query(), "progress.finished");
    assert_eq!(Filter::NotStarted.to_query(), "progress.not-started");
    assert_eq!(Filter::NotFinished.to_query(), "progress.not-finished");
    // base64("ser_1")
    assert_eq!(Filter::Series("ser_1".into()).to_query(), "series.c2VyXzE=");
    // base64("Ralph%20Cosham")
    assert_eq!(
        Filter::Narrator("Ralph Cosham".into()).to_query(),
        "narrators.UmFscGglMjBDb3NoYW0="
    );
}

#[test]
fn the_item_list_asks_for_what_the_options_say() {
    let dir = sandbox("items-query");
    let c = serving(&dir, 200, fixture!("items_page"));
    let query = ItemsQuery {
        paging: Paging {
            limit: Some(50),
            page: Some(2),
            descending: true,
        },
        sort: Some(ItemSort::AddedAt),
        filter: Some(Filter::Series("ser_1".into())),
        collapse_series: true,
        episode_counts: false,
    };
    let page = c.items("lib_books", &query).expect("items");
    assert_eq!(page.results.len(), 2);
    let config = stdin(&dir, 1);
    assert!(config.contains(
        "url = \"https://abs.example/api/libraries/lib_books/items?minified=1&limit=50\
         &page=2&desc=1\
         &sort=addedAt&collapseseries=1&filter=series.c2VyXzE%3D\"\n"
    ));
    // The signed-in call is a GET with the bearer token.
    assert!(!config.contains("request ="));
    assert!(config.contains("header = \"Authorization: Bearer ACCESS-TOK\"\n"));
}

#[test]
fn each_call_goes_to_its_path() {
    let dir = sandbox("paths");
    let c = serving(&dir, 200, "{}");
    type Call = Box<dyn Fn(&Client)>;
    let calls: Vec<(&str, Call)> = vec![
        ("/api/libraries\"", Box::new(|c| drop(c.libraries()))),
        (
            "/api/libraries/L/personalized\"",
            Box::new(|c| drop(c.personalized("L"))),
        ),
        ("/api/items/I?expanded=1\"", Box::new(|c| drop(c.item("I")))),
        (
            "/api/libraries/L/series?limit=10&sort=numBooks\"",
            Box::new(|c| {
                let paging = Paging {
                    limit: Some(10),
                    ..Paging::default()
                };
                drop(c.series("L", paging, Some(SeriesSort::NumBooks), None))
            }),
        ),
        (
            "/api/libraries/L/authors?minified=1&sort=name\"",
            Box::new(|c| drop(c.authors("L", Paging::default(), Some(AuthorSort::Name)))),
        ),
        (
            "/api/authors/A?include=items%2Cseries\"",
            Box::new(|c| drop(c.author("A"))),
        ),
        (
            "/api/libraries/L/narrators\"",
            Box::new(|c| drop(c.narrators("L"))),
        ),
        (
            "/api/libraries/L/collections\"",
            Box::new(|c| drop(c.collections("L", Paging::default()))),
        ),
        (
            "/api/collections/C\"",
            Box::new(|c| drop(c.collection("C"))),
        ),
        (
            "/api/libraries/L/playlists\"",
            Box::new(|c| drop(c.playlists("L"))),
        ),
        ("/api/playlists/P\"", Box::new(|c| drop(c.playlist("P")))),
        (
            "/api/libraries/L/search?q=the%20hound&limit=12\"",
            Box::new(|c| drop(c.search("L", "the hound", 12))),
        ),
        (
            "/api/libraries/L/recent-episodes?limit=20&page=1\"",
            Box::new(|c| drop(c.recent_episodes("L", 20, 1))),
        ),
        (
            "/api/me/progress/I\"",
            Box::new(|c| drop(c.progress("I", None))),
        ),
        (
            "/api/me/progress/I/E\"",
            Box::new(|c| drop(c.progress("I", Some("E")))),
        ),
        ("/api/me\"", Box::new(|c| drop(c.me()))),
        (
            "/api/me/listening-stats\"",
            Box::new(|c| drop(c.listening_stats())),
        ),
        ("/api/authorize\"", Box::new(|c| drop(c.authorize()))),
    ];
    for (n, (path, call)) in calls.iter().enumerate() {
        call(&c);
        let config = stdin(&dir, n as u32 + 1);
        let url = config.lines().next().expect("url line");
        assert!(url.ends_with(path), "{url} should end with {path}");
    }
    // The only POST in the list is the token check.
    assert!(stdin(&dir, calls.len() as u32).contains("request = \"POST\"\n"));
}

#[test]
fn paths_and_values_in_addresses_are_encoded() {
    let dir = sandbox("encode");
    let c = serving(&dir, 200, "{}");
    drop(c.item("a/b c"));
    assert!(stdin(&dir, 1).contains("/api/items/a%2Fb%20c?expanded=1\""));
}

#[test]
fn mutating_calls_use_the_right_method_and_json_body() {
    let dir = sandbox("mutations");
    let c = serving(&dir, 200, fixture!("bookmark"));
    c.sync_session(
        "S1",
        SyncPoint {
            time_listened: 15.5,
            current_time: 100.,
        },
    )
    .expect("sync");
    c.close_session("S1", None).expect("close");
    c.close_session(
        "S1",
        Some(SyncPoint {
            time_listened: 2.,
            current_time: 101.,
        }),
    )
    .expect("close");
    c.update_progress("I", None, &ProgressUpdate::at(500., 1000.))
        .expect("progress");
    c.update_progress("I", Some("E"), &ProgressUpdate::finished(true))
        .expect("finished");
    c.reset_progress("PID").expect("reset");
    c.hide_from_continue_listening("PID").expect("hide");
    c.add_bookmark("I", 120, "Chapter 2").expect("bookmark");
    c.rename_bookmark("I", 120, "Renamed").expect("rename");
    c.delete_bookmark("I", 120).expect("delete");

    let shown = |n| stdin(&dir, n);
    let first = shown(1);
    assert!(first.contains("url = \"https://abs.example/api/session/S1/sync\"\n"));
    assert!(first.contains("request = \"POST\"\n"));
    assert!(first.contains("header = \"Content-Type: application/json\"\n"));
    assert!(
        first.contains("data-raw = \"{\\\"timeListened\\\":15.5,\\\"currentTime\\\":100.0}\"\n")
    );
    let close = shown(2);
    assert!(close.contains("/api/session/S1/close\"\n") && !close.contains("data-raw"));
    assert!(
        shown(3).contains("data-raw = \"{\\\"timeListened\\\":2.0,\\\"currentTime\\\":101.0}\"")
    );
    let progress = shown(4);
    assert!(progress.contains("request = \"PATCH\"\n"));
    assert!(progress.contains("/api/me/progress/I\"\n"));
    assert!(progress.contains(concat!(
        "\\\"currentTime\\\":500.0,\\\"duration\\\":1000.0,",
        "\\\"progress\\\":0.5,\\\"isFinished\\\":false"
    )));
    let finished = shown(5);
    assert!(finished.contains("/api/me/progress/I/E\"\n"));
    assert!(finished.contains("data-raw = \"{\\\"isFinished\\\":true}\""));
    assert!(shown(6).contains("request = \"DELETE\"\n"));
    assert!(shown(6).contains("/api/me/progress/PID\"\n"));
    assert!(shown(7).contains("/api/me/progress/PID/remove-from-continue-listening\"\n"));
    assert!(shown(8).contains("/api/me/item/I/bookmark\"\n"));
    assert!(shown(8).contains("data-raw = \"{\\\"time\\\":120,\\\"title\\\":\\\"Chapter 2\\\"}\""));
    assert!(shown(9).contains("request = \"PATCH\"\n"));
    assert!(shown(10).contains("request = \"DELETE\"\n"));
    assert!(shown(10).contains("/api/me/item/I/bookmark/120\"\n"));
}

#[test]
fn progress_of_a_finished_or_unknown_length_item() {
    let done = ProgressUpdate::at(1100., 1000.);
    assert_eq!(done.progress, Some(1.));
    assert_eq!(done.is_finished, Some(true));
    let unknown = ProgressUpdate::at(30., 0.);
    assert_eq!((unknown.progress, unknown.is_finished), (None, None));
}

#[test]
fn a_play_request_asks_for_direct_play_of_what_the_player_decodes() {
    let dir = sandbox("play");
    let c = serving(&dir, 200, fixture!("play_session"));
    let session = c.play("li_a", None, &device()).expect("play");
    assert_eq!(session.audio_tracks.len(), 2);
    c.play("li_p", Some("ep_1"), &device()).expect("episode");
    let config = stdin(&dir, 1);
    assert!(config.contains("url = \"https://abs.example/api/items/li_a/play\"\n"));
    assert!(config.contains("request = \"POST\"\n"));
    for needle in [
        "forceDirectPlay\\\":true",
        "forceTranscode\\\":false",
        "audio/mpeg",
        "audio/flac",
        "\\\"mediaPlayer\\\":\\\"reborn\\\"",
        "\\\"clientName\\\":\\\"Reborn Y2\\\"",
        "\\\"deviceId\\\":\\\"reborn-1\\\"",
    ] {
        assert!(config.contains(needle), "{needle} in {config}");
    }
    assert!(stdin(&dir, 2).contains("/api/items/li_p/play/ep_1\"\n"));
    // Starting a session may take the server a while.
    let argv = fs::read_to_string(dir.join("argv.1")).expect("argv");
    assert!(argv.contains("--max-time\n30\n"));
}

#[test]
fn local_sessions_go_in_one_request() {
    let dir = sandbox("local-all");
    let c = serving(&dir, 200, fixture!("local_all"));
    let session = LocalSession {
        id: "loc_1".into(),
        library_item_id: "li_a".into(),
        episode_id: None,
        media_type: "book".into(),
        duration: 25000.5,
        start_time: 100.,
        current_time: 200.,
        time_listening: 100.,
        play_method: 3,
        media_player: "reborn".into(),
        device_info: device(),
        started_at: 1_733_600_000_000,
        updated_at: 1_733_600_100_000,
        display_title: Some("The Hound".into()),
        display_author: None,
    };
    let results = c.sync_local_sessions(&[session], &device()).expect("sync");
    assert_eq!(results.len(), 2);
    let config = stdin(&dir, 1);
    assert!(config.contains("/api/session/local-all\"\n"));
    for needle in [
        "\\\"sessions\\\":[{",
        "\\\"id\\\":\\\"loc_1\\\"",
        "\\\"timeListening\\\":100.0",
        "\\\"playMethod\\\":3",
        "\\\"startedAt\\\":1733600000000",
        "\\\"deviceInfo\\\":{",
    ] {
        assert!(config.contains(needle), "{needle} in {config}");
    }
    assert!(!config.contains("episodeId"));
    assert!(!config.contains("displayAuthor"));
}

#[test]
fn file_addresses() {
    assert_eq!(
        Client::cover_path("li_a", Some(240)),
        "/api/items/li_a/cover?format=jpeg&width=240"
    );
    assert_eq!(
        Client::cover_path("li_a", None),
        "/api/items/li_a/cover?format=jpeg"
    );
    assert_eq!(
        Client::author_image_path("aut_1", Some(120)),
        "/api/authors/aut_1/image?format=jpeg&width=120"
    );
    assert_eq!(
        Client::file_download_path("li_a", "ino 1"),
        "/api/items/li_a/file/ino%201/download"
    );
}

#[test]
fn an_address_is_built_only_for_this_server() {
    let c = client("/bin/false");
    assert_eq!(
        c.absolute("/api/items/li_a/file/ino_1").as_deref(),
        Ok("https://abs.example/api/items/li_a/file/ino_1")
    );
    assert_eq!(
        c.absolute("https://abs.example/api/x").as_deref(),
        Ok("https://abs.example/api/x")
    );
    for foreign in [
        "https://evil.example/api/x",
        "https://abs.example.evil.example/x",
        "https://abs.examplefoo/x",
        "file:///etc/passwd",
        "api/relative",
    ] {
        assert_eq!(c.absolute(foreign), Err(Error::InvalidUrl), "{foreign}");
    }
}

#[test]
fn a_bad_server_address_is_refused() {
    assert_eq!(
        Client::new("ftp://abs", None).err(),
        Some(Error::InvalidUrl)
    );
    assert_eq!(Client::new("", None).err(), Some(Error::InvalidUrl));
    assert_eq!(
        Client::new("https://ok.example", Some("nope")).err(),
        Some(Error::InvalidUrl)
    );
    // An empty or repeated alternate address is no alternate.
    let same = Client::new("https://ok.example/", Some("https://ok.example")).expect("client");
    assert_eq!(same.credentials().alt_url, None);
    let blank = Client::new("https://ok.example", Some("  ")).expect("client");
    assert_eq!(blank.credentials().alt_url, None);
}

// ---------------------------------------------------------- sign-in, tokens

#[test]
fn signing_in_checks_the_server_then_keeps_tokens_and_not_the_password() {
    let dir = sandbox("login");
    put(&dir, "1", 200, fixture!("status"));
    put(&dir, "2", 200, fixture!("login"));
    let c = Client::new("https://abs.example/", None)
        .expect("client")
        .with_curl(&recorder(&dir));
    let authorized = c.login("joe", "p\"w\\d@1").expect("login");
    assert_eq!(authorized.user.id, "usr_1");
    assert_eq!(runs(&dir), 2);

    let status_call = stdin(&dir, 1);
    assert!(status_call.contains("url = \"https://abs.example/status\"\n"));
    assert!(!status_call.contains("Authorization"));

    let login_call = stdin(&dir, 2);
    assert!(login_call.contains("url = \"https://abs.example/login\"\n"));
    assert!(login_call.contains("request = \"POST\"\n"));
    assert!(login_call.contains("header = \"x-return-tokens: true\"\n"));
    assert!(!login_call.contains("Authorization"));
    // The password is in the body, quoted for curl and for JSON, and nowhere else.
    let body = serde_json::json!({ "username": "joe", "password": "p\"w\\d@1" }).to_string();
    assert!(login_call.contains(&subsonic::config_line("data-raw", &body)));
    for n in 1..=2 {
        let argv = fs::read_to_string(dir.join(format!("argv.{n}"))).expect("argv");
        for secret in ["p\"w", "joe", "abs.example", "ACCESS", "login"] {
            assert!(!argv.contains(secret), "{secret} on the command line");
        }
        assert!(argv.contains("--config\n-\n"));
    }

    let kept = c.credentials();
    assert_eq!(kept.access, "eyJaccess.payload.sig");
    assert_eq!(kept.refresh, "refresh-secret-123");
    assert_eq!(
        (kept.user.as_str(), kept.user_id.as_str()),
        ("joe", "usr_1")
    );
    assert_eq!(kept.url, "https://abs.example");
    let stored = serde_json::to_string(&kept).expect("json");
    assert!(!stored.contains("p\\\"w") && !stored.contains("legacy-token"));
    assert!(!format!("{kept:?}").contains("refresh-secret"));
    assert!(!format!("{c:?}").contains("refresh-secret"));
    assert_eq!(c.user_id(), "usr_1");
}

#[test]
fn credentials_survive_a_round_trip_through_json() {
    let mut original = credentials();
    original.url = "https://abs.example".into();
    original.alt_url = Some("http://10.0.0.2:13378".into());
    let text = serde_json::to_string(&original).expect("json");
    let back: Credentials = serde_json::from_str(&text).expect("back");
    assert_eq!(back, original);
    let without = serde_json::to_string(&Credentials {
        alt_url: None,
        ..original.clone()
    })
    .expect("json");
    assert!(!without.contains("alt_url"));
    let c = Client::from_credentials(&back).expect("client");
    assert_eq!(c.credentials(), original);
}

#[test]
fn temporary_library_failure_retries_only_the_read() {
    let dir = sandbox("library-retry");
    put(&dir, "1", 200, fixture!("status"));
    put(&dir, "2", 200, fixture!("login"));
    put(&dir, "3", 503, "temporarily unavailable");
    put(&dir, "4", 200, fixture!("libraries"));
    let c = Client::new("https://abs.example", None)
        .expect("client")
        .with_curl(&recorder(&dir));
    c.login("joe", "pw").expect("login");
    c.libraries().expect("recovered");
    assert_eq!(runs(&dir), 4);
    assert!(stdin(&dir, 3).contains("/api/libraries"));
    assert_eq!(stdin(&dir, 3), stdin(&dir, 4));
}

#[test]
fn wrong_credentials_are_told_apart_from_an_expired_token() {
    let dir = sandbox("wrong-password");
    put(&dir, "1", 200, fixture!("status"));
    put(&dir, "2", 401, "Invalid username or password");
    let c = Client::new("https://abs.example", None)
        .expect("client")
        .with_curl(&recorder(&dir));
    assert_eq!(c.login("joe", "bad").err(), Some(Error::WrongCredentials));
    // The sign-in is not retried through a refresh.
    assert_eq!(runs(&dir), 2);
    assert_eq!(c.credentials().access, "");
}

#[test]
fn an_old_server_is_turned_away_before_the_password_is_sent() {
    let dir = sandbox("old-server");
    let c = Client::new("https://abs.example", None)
        .expect("client")
        .with_curl(&{
            put(&dir, "last", 200, fixture!("status_old"));
            recorder(&dir)
        });
    assert_eq!(
        c.login("joe", "pw").err(),
        Some(Error::ServerTooOld {
            found: "2.17.5".into()
        })
    );
    assert_eq!(runs(&dir), 1);
}

#[test]
fn a_login_without_a_refresh_token_means_a_server_that_is_too_old() {
    let dir = sandbox("no-refresh");
    put(&dir, "1", 200, fixture!("status"));
    put(&dir, "2", 200, fixture!("login_no_refresh"));
    let c = Client::new("https://abs.example", None)
        .expect("client")
        .with_curl(&recorder(&dir));
    assert_eq!(
        c.login("joe", "pw").err(),
        Some(Error::ServerTooOld {
            found: "2.26.0".into()
        })
    );
    assert_eq!(c.credentials().access, "");
}

#[test]
fn a_sign_in_only_server_is_reported() {
    let dir = sandbox("sso");
    let c = serving_unsigned(&dir, fixture!("status_sso_only"));
    assert_eq!(c.login("joe", "pw").err(), Some(Error::LocalSignInOff));
}

fn serving_unsigned(dir: &Path, body: &str) -> Client {
    put(dir, "last", 200, body);
    Client::new("https://abs.example", None)
        .expect("client")
        .with_curl(&recorder(dir))
}

#[test]
fn a_call_before_sign_in_asks_to_sign_in() {
    let dir = sandbox("unsigned");
    let c = serving_unsigned(&dir, "{}");
    assert_eq!(c.libraries().err(), Some(Error::SignInAgain));
    assert_eq!(runs(&dir), 0);
}

#[test]
fn a_401_refreshes_the_token_once_and_repeats_the_call() {
    let dir = sandbox("refresh");
    put(&dir, "1", 401, "Unauthorized");
    put(&dir, "2", 200, fixture!("refresh"));
    put(&dir, "3", 200, fixture!("libraries"));
    let c = client(&recorder(&dir));
    let before = c.credentials();
    assert!(c.refreshed_since(before.clone()).is_none());
    let libraries = c.libraries().expect("libraries");
    assert_eq!(libraries.len(), 3);
    assert_eq!(runs(&dir), 3);

    let refresh = stdin(&dir, 2);
    assert!(refresh.contains("url = \"https://abs.example/auth/refresh\"\n"));
    assert!(refresh.contains("request = \"POST\"\n"));
    assert!(refresh.contains("header = \"x-refresh-token: REFRESH-TOK\"\n"));
    assert!(!refresh.contains("Authorization"));
    let argv = fs::read_to_string(dir.join("argv.2")).expect("argv");
    assert!(!argv.contains("REFRESH-TOK"));

    assert!(stdin(&dir, 3).contains("Authorization: Bearer eyJnew-access.payload.sig"));
    let kept = c.credentials();
    let replaced = before.access.clone();
    assert_eq!(c.refreshed_since(before), Some((replaced, kept.clone())));
    assert_eq!(kept.access, "eyJnew-access.payload.sig");
    assert_eq!(kept.refresh, "refresh-new-456");

    // The next call uses the new token straight away.
    put(&dir, "4", 200, fixture!("libraries"));
    c.libraries().expect("libraries");
    assert_eq!(runs(&dir), 4);
    assert!(stdin(&dir, 4).contains("Bearer eyJnew-access.payload.sig"));
}

#[test]
fn clones_share_a_refreshed_token() {
    let dir = sandbox("shared");
    put(&dir, "1", 401, "Unauthorized");
    put(&dir, "2", 200, fixture!("refresh"));
    put(&dir, "last", 200, fixture!("libraries"));
    let a = client(&recorder(&dir));
    let b = a.clone();
    a.libraries().expect("libraries");
    assert_eq!(b.credentials().access, "eyJnew-access.payload.sig");
}

#[test]
fn a_refused_refresh_means_sign_in_again_and_no_retry_loop() {
    let dir = sandbox("refresh-refused");
    put(&dir, "1", 401, "Unauthorized");
    put(&dir, "last", 401, "Unauthorized");
    let c = client(&recorder(&dir));
    assert_eq!(c.libraries().err(), Some(Error::SignInAgain));
    assert_eq!(runs(&dir), 2);
    // Tokens stay as they were: the user signs in again.
    assert_eq!(c.credentials().access, "ACCESS-TOK");
}

#[test]
fn a_401_after_a_good_refresh_still_means_sign_in_again() {
    let dir = sandbox("refresh-twice");
    put(&dir, "1", 401, "Unauthorized");
    put(&dir, "2", 200, fixture!("refresh"));
    put(&dir, "last", 401, "Unauthorized");
    let c = client(&recorder(&dir));
    assert_eq!(c.libraries().err(), Some(Error::SignInAgain));
    assert_eq!(runs(&dir), 3);
}

#[test]
fn a_refresh_that_returns_no_tokens_means_sign_in_again() {
    let dir = sandbox("refresh-empty");
    put(&dir, "1", 401, "Unauthorized");
    put(&dir, "last", 200, "{}");
    let c = client(&recorder(&dir));
    assert_eq!(c.libraries().err(), Some(Error::SignInAgain));
    assert_eq!(c.credentials().access, "ACCESS-TOK");
}

// -------------------------------------------------------------- other errors

#[test]
fn http_statuses_map_to_errors() {
    for (status, expected) in [
        (403, Error::NotAuthorized),
        (404, Error::NotFound),
        (500, Error::Http(500)),
        (502, Error::Http(502)),
        (301, Error::Http(301)),
    ] {
        let dir = sandbox("status");
        let c = serving(&dir, status, "nope");
        assert_eq!(c.libraries().err(), Some(expected), "{status}");
    }
}

#[test]
fn an_item_without_progress_is_none_not_an_error() {
    let dir = sandbox("no-progress");
    let c = serving(&dir, 404, "Not found");
    assert_eq!(c.progress("li_a", None), Ok(None));
    let c = serving(&sandbox("progress-ok"), 200, fixture!("progress"));
    assert_eq!(
        c.progress("li_a", None)
            .expect("progress")
            .expect("some")
            .progress,
        0.52
    );
    let c = serving(&sandbox("progress-403"), 403, "no");
    assert_eq!(c.progress("li_a", None), Err(Error::NotAuthorized));
}

#[test]
fn rate_limiting_backs_the_client_off_without_calling_the_server() {
    let dir = sandbox("rate");
    let c = serving(&dir, 429, "Too many requests");
    assert_eq!(
        c.libraries().err(),
        Some(Error::RateLimited { retry_in: 30 })
    );
    assert_eq!(runs(&dir), 1);
    // The next call does not reach curl.
    match c.libraries() {
        Err(Error::RateLimited { retry_in }) => assert!((1..=30).contains(&retry_in)),
        other => panic!("{other:?}"),
    }
    assert_eq!(runs(&dir), 1);
    assert!(Error::RateLimited { retry_in: 30 }
        .to_string()
        .contains("30 s"));
}

#[test]
fn a_failing_curl_reaches_the_caller_with_the_address() {
    let dir = sandbox("exit");
    let address = "https://abs.example".to_owned();
    let down = client(&fake_curl(&dir, "echo 'curl: (7) refused' >&2; exit 7"));
    assert_eq!(
        down.libraries().err(),
        Some(Error::Unreachable {
            address: address.clone()
        })
    );
    let dns = client(&fake_curl(&dir, "echo 'curl: (6) no host' >&2; exit 6"));
    assert_eq!(
        dns.libraries().err(),
        Some(Error::Unreachable {
            address: address.clone()
        })
    );
    let slow = client(&fake_curl(&dir, "echo 'curl: (28) timed out' >&2; exit 28"));
    assert_eq!(
        slow.libraries().err(),
        Some(Error::Timeout {
            address: address.clone()
        })
    );
    let tls = client(&fake_curl(&dir, "echo 'curl: (60) bad cert' >&2; exit 60"));
    assert_eq!(tls.libraries().err(), Some(Error::Tls { address }));
    let missing = client("/nonexistent/curl");
    assert!(matches!(missing.libraries(), Err(Error::Tool(_))));
    let odd = client(&fake_curl(&dir, "echo 'curl: (3) bad url' >&2; exit 3"));
    assert!(matches!(odd.libraries(), Err(Error::Curl { code: 3, .. })));
}

#[test]
fn an_oversized_reply_is_cut_off() {
    let dir = sandbox("big");
    let c = client(&fake_curl(&dir, "head -c 33000000 /dev/zero"));
    assert_eq!(c.libraries().err(), Some(Error::TooLarge));
}

#[test]
fn a_reply_that_is_not_json_is_a_bad_response() {
    let dir = sandbox("html");
    let c = serving(&dir, 200, "<html>captive portal</html>");
    assert!(matches!(c.libraries(), Err(Error::BadResponse(_))));
    let c = client(&fake_curl(&sandbox("nostatus"), "printf 'hello'"));
    assert!(matches!(c.libraries(), Err(Error::BadResponse(_))));
}

#[test]
fn tokens_never_show_in_an_error() {
    let dir = sandbox("scrub");
    let c = client(&fake_curl(
        &dir,
        "echo 'curl: (3) bad ACCESS-TOK and REFRESH-TOK here' >&2; exit 3",
    ));
    match c.libraries() {
        Err(Error::Curl { detail, .. }) => {
            assert!(!detail.contains("ACCESS-TOK") && !detail.contains("REFRESH-TOK"));
            assert!(detail.contains("<redacted>"));
        }
        other => panic!("{other:?}"),
    }
}

// ----------------------------------------------------- the alternate address

fn two_addresses(dir: &Path, script_body: &str) -> Client {
    let mut credentials = credentials();
    credentials.url = "https://lan.example".into();
    credentials.alt_url = Some("http://100.64.0.1:13378".into());
    let program = fake_curl(dir, script_body);
    Client::from_credentials(&credentials)
        .expect("client")
        .with_curl(&program)
}

#[test]
fn the_alternate_address_is_tried_when_the_main_one_is_down_and_then_remembered() {
    let dir = sandbox("alt");
    let d = dir.display();
    put(&dir, "ok", 200, fixture!("libraries"));
    let c = two_addresses(
        &dir,
        &format!(
            "cfg=$(cat)\necho \"$cfg\" >> '{d}/seen'\n\
             case \"$cfg\" in *lan.example*) echo 'curl: (7) refused' >&2; exit 7;; esac\n\
             cat '{d}/reply.ok'"
        ),
    );
    assert_eq!(c.libraries().expect("libraries").len(), 3);
    assert_eq!(c.base(), "http://100.64.0.1:13378");
    c.libraries().expect("again");
    let seen = fs::read_to_string(dir.join("seen")).expect("seen");
    let urls: Vec<_> = seen.lines().filter(|l| l.starts_with("url")).collect();
    // lan (fails), alt (works), then alt straight away.
    assert_eq!(urls.len(), 3, "{urls:?}");
    assert!(urls[0].contains("lan.example") && urls[1].contains("100.64.0.1"));
    assert!(urls[2].contains("100.64.0.1"));
    assert_eq!(
        c.credentials().alt_url.as_deref(),
        Some("http://100.64.0.1:13378")
    );
    assert_eq!(c.credentials().url, "https://lan.example");
}

#[test]
fn when_both_addresses_fail_both_are_named() {
    let dir = sandbox("alt-down");
    let c = two_addresses(&dir, "cat >/dev/null; echo 'curl: (7) refused' >&2; exit 7");
    assert_eq!(
        c.libraries().err(),
        Some(Error::Unreachable {
            address: "https://lan.example and http://100.64.0.1:13378".into()
        })
    );
}

#[test]
fn a_refusal_from_the_server_does_not_try_the_other_address() {
    let dir = sandbox("alt-refusal");
    let d = dir.display();
    put(&dir, "nope", 403, "no");
    let c = two_addresses(
        &dir,
        &format!("echo x >> '{d}/runs'\ncat >/dev/null\ncat '{d}/reply.nope'"),
    );
    assert_eq!(c.libraries().err(), Some(Error::NotAuthorized));
    assert_eq!(
        fs::read_to_string(dir.join("runs"))
            .expect("runs")
            .lines()
            .count(),
        1
    );
}

// ---------------------------------------------------------- images, streams

#[test]
fn an_image_comes_back_as_bytes_and_is_size_limited() {
    let dir = sandbox("image");
    let c = client(&fake_curl(
        &dir,
        "cat >/dev/null; printf '\\377\\330JPEGDATA\\n200'",
    ));
    let bytes = c
        .fetch_image(&Client::cover_path("li_a", Some(240)))
        .expect("image");
    assert_eq!(bytes, b"\xff\xd8JPEGDATA");
    let big = client(&fake_curl(&dir, "head -c 5000000 /dev/zero"));
    assert_eq!(
        big.fetch_image("/api/items/x/cover").err(),
        Some(Error::TooLarge)
    );
    let missing = serving(&sandbox("image-404"), 404, "Not found");
    assert_eq!(
        missing.fetch_image("/api/items/x/cover").err(),
        Some(Error::NotFound)
    );
}

#[test]
fn a_stream_starts_curl_with_the_sign_in_on_stdin() {
    let dir = sandbox("stream");
    let d = dir.display();
    let program = fake_curl(
        &dir,
        &format!("printf '%s\\n' \"$@\" > '{d}/argv'\ncat > '{d}/stdin'\nprintf 'AUDIO'"),
    );
    let c = client(&program);
    let mut child = c.open_stream("/api/items/li_a/file/ino_1").expect("stream");
    let mut body = String::new();
    child
        .stdout
        .take()
        .expect("stdout")
        .read_to_string(&mut body)
        .expect("read");
    child.wait().expect("wait");
    assert_eq!(body, "AUDIO");
    let argv = fs::read_to_string(dir.join("argv")).expect("argv");
    assert!(argv.contains("--fail\n") && argv.contains("--speed-limit\n1024\n"));
    assert!(!argv.contains("ACCESS-TOK") && !argv.contains("abs.example"));
    let config = fs::read_to_string(dir.join("stdin")).expect("stdin");
    assert!(config.contains("url = \"https://abs.example/api/items/li_a/file/ino_1\"\n"));
    assert!(config.contains("header = \"Authorization: Bearer ACCESS-TOK\"\n"));
    assert_eq!(
        c.open_stream("https://evil.example/x").err(),
        Some(Error::InvalidUrl)
    );
}

fn download_script(dir: &Path, body: &str) -> String {
    let d = dir.display();
    fake_curl(
        dir,
        &format!(
            "n=$(cat '{d}/count' 2>/dev/null || echo 0); n=$((n+1)); echo $n > '{d}/count'\n\
             printf '%s\\n' \"$@\" > '{d}/argv.'$n\n\
             cat > '{d}/stdin.'$n\n\
             while [ $# -gt 0 ]; do [ \"$1\" = --output ] && out=\"$2\"; shift; done\n\
             printf '%s' '{body}' >> \"$out\"\n\
             printf 'audio/mpeg'"
        ),
    )
}

#[test]
fn a_download_goes_through_a_part_file_with_the_sign_in_on_stdin() {
    let dir = sandbox("download");
    let c = client(&download_script(&dir, "AUDIO"));
    let dest = dir.join("Books/Author/Title/01.mp3");
    let cancel = AtomicBool::new(false);
    let mut seen = Vec::new();
    let path = Client::file_download_path("li_a", "ino_1");
    assert_eq!(
        c.download_file(&path, &dest, &cancel, &mut |n| seen.push(n)),
        Ok(5)
    );
    assert_eq!(fs::read(&dest).expect("file"), b"AUDIO");
    assert_eq!(seen.last(), Some(&5));
    let argv = fs::read_to_string(dir.join("argv.1")).expect("argv");
    assert!(argv.contains("--continue-at\n-\n"));
    assert!(!argv.contains("ACCESS-TOK") && !argv.contains("abs.example"));
    let config = stdin(&dir, 1);
    assert!(config.contains("/api/items/li_a/file/ino_1/download\""));
    assert!(config.contains("Authorization: Bearer ACCESS-TOK"));
}

#[test]
fn a_download_refreshes_an_expired_token_once() {
    let dir = sandbox("download-refresh");
    let d = dir.display();
    put(&dir, "refresh", 200, fixture!("refresh"));
    let program = fake_curl(
        &dir,
        &format!(
            "n=$(cat '{d}/count' 2>/dev/null || echo 0); n=$((n+1)); echo $n > '{d}/count'\n\
             cat > '{d}/stdin.'$n\n\
             case $n in\n\
             1) echo 'curl: (22) The requested URL returned error: 401' >&2; exit 22;;\n\
             2) cat '{d}/reply.refresh';;\n\
             *) while [ $# -gt 0 ]; do [ \"$1\" = --output ] && out=\"$2\"; shift; done\n\
                printf 'AUDIO' >> \"$out\"; printf 'audio/mpeg';;\n\
             esac"
        ),
    );
    let c = client(&program);
    let dest = dir.join("a.mp3");
    let cancel = AtomicBool::new(false);
    assert_eq!(
        c.download_file(
            "/api/items/li_a/file/i/download",
            &dest,
            &cancel,
            &mut |_| {}
        ),
        Ok(5)
    );
    assert!(stdin(&dir, 3).contains("Bearer eyJnew-access.payload.sig"));
    assert_eq!(c.credentials().refresh, "refresh-new-456");
}

#[test]
fn download_failures_map_to_our_errors() {
    let dir = sandbox("download-fail");
    let cancel = AtomicBool::new(false);
    for (code, expected) in [
        (404, Error::NotFound),
        (403, Error::NotAuthorized),
        (500, Error::Http(500)),
    ] {
        let c = client(&fake_curl(
            &dir,
            &format!(
                "cat >/dev/null; echo 'curl: (22) The requested URL returned error: {code}' \
                 >&2; exit 22"
            ),
        ));
        let result = c.download_file(
            "/api/items/x/file/y/download",
            &dir.join("f.mp3"),
            &cancel,
            &mut |_| {},
        );
        assert_eq!(result, Err(expected), "{code}");
    }
    let c = client(&fake_curl(
        &dir,
        "cat >/dev/null; echo 'curl: (28) slow' >&2; exit 28",
    ));
    let result = c.download_file(
        "/api/items/x/file/y/download",
        &dir.join("g.mp3"),
        &cancel,
        &mut |_| {},
    );
    assert_eq!(
        result,
        Err(Error::Timeout {
            address: "https://abs.example".into()
        })
    );
    let c = client("/bin/false");
    assert_eq!(
        c.download_file(
            "https://evil.example/x",
            &dir.join("h.mp3"),
            &cancel,
            &mut |_| {}
        ),
        Err(Error::InvalidUrl)
    );
}

// ------------------------------------------------------------- networking

fn typed_credentials() -> Credentials {
    let mut credentials = credentials();
    credentials.net = crate::endpoints::Endpoints {
        auto_switch: true,
        local: Some(crate::endpoints::Local {
            ssid: "Home".into(),
            url: "http://192.168.1.9:13378/".into(),
        }),
        external: vec![
            "https://abs.example/".into(),
            "http://100.64.0.1:13378".into(),
        ],
        headers: vec![crate::endpoints::Header {
            name: "X-Access".into(),
            value: "hdr-secret".into(),
        }],
    };
    credentials
}

#[test]
fn receiver_tracks_use_the_session_and_server_index_without_login_details() {
    let client = Client::new("https://abs.example/books/", None).unwrap();
    assert_eq!(
        client.receiver_track("session-1", 7).as_deref(),
        Some("https://abs.example/books/public/session/session-1/track/7")
    );
    assert!(client.receiver_track("session-1", 0).is_none());
    for invalid in ["", "..", "a/b", "s?token=secret"] {
        assert!(client.receiver_track(invalid, 1).is_none());
    }
    let client = Client::from_credentials(&typed_credentials()).unwrap();
    assert!(client.receiver_track("session-1", 1).is_none());
}

#[test]
fn custom_headers_go_on_every_request_and_the_local_address_leads_on_its_wifi() {
    let dir = sandbox("net");
    put(&dir, "last", 200, fixture!("libraries"));
    let program = recorder(&dir);
    let home: crate::endpoints::SsidFn = Arc::new(|| Some("Home".to_owned()));
    let c = Client::from_credentials(&typed_credentials())
        .expect("client")
        .with_curl(&program)
        .with_ssid(home);
    c.libraries().expect("libraries");
    c.libraries().expect("again");
    for n in 1..=2 {
        let sent = stdin(&dir, n);
        assert!(sent.contains("X-Access: hdr-secret"), "{sent}");
        assert!(sent.contains("192.168.1.9:13378"), "{sent}");
        assert!(!fs::read_to_string(dir.join(format!("argv.{n}")))
            .expect("argv")
            .contains("hdr-secret"));
    }
    assert_eq!(c.base(), "http://192.168.1.9:13378");
}

#[test]
fn off_the_local_wifi_the_external_addresses_are_used_in_order() {
    let dir = sandbox("net-away");
    put(&dir, "last", 200, fixture!("libraries"));
    let program = recorder(&dir);
    let away: crate::endpoints::SsidFn = Arc::new(|| Some("Cafe".to_owned()));
    let c = Client::from_credentials(&typed_credentials())
        .expect("client")
        .with_curl(&program)
        .with_ssid(away);
    c.libraries().expect("libraries");
    assert!(stdin(&dir, 1).contains("https://abs.example"));
    assert!(!stdin(&dir, 1).contains("192.168.1.9"));
}

#[test]
fn an_old_file_without_typed_addresses_reads_as_before() {
    let old: Credentials = serde_json::from_str(
        r#"{"url":"https://lan.example","alt_url":"http://100.64.0.1:13378","user":"u",
            "user_id":"1","access":"a","refresh":"r"}"#,
    )
    .expect("old file");
    assert_eq!(
        old.endpoints().ordered(Some("Home")),
        ["https://lan.example", "http://100.64.0.1:13378"]
    );
    let c = Client::from_credentials(&old).expect("client");
    let saved = c.credentials();
    assert_eq!(saved.url, "https://lan.example");
    assert_eq!(saved.alt_url.as_deref(), Some("http://100.64.0.1:13378"));
}

#[test]
fn unlinked_progress_does_not_reject_the_user_or_the_remaining_books() {
    let response = r#"{"mediaProgress":[{"id":"removed","libraryItemId":null},{"id":"kept","libraryItemId":"book","currentTime":421.5}]}"#;
    let me: User = parsed(response);
    assert_eq!(me.media_progress.len(), 1);
    assert_eq!(me.media_progress[0].current_time, 421.5);
    let rows: records::ProgressList = parsed(response);
    assert_eq!(rows.rows, me.media_progress);
    assert!(parse::<records::ProgressList>(br#"{}"#).is_err());
}

#[test]
fn a_different_shelf_or_unrelated_bookmark_cannot_break_continue_listening() {
    let dir = sandbox("selected-shelf");
    let home = r#"[{"id":"recent-series","type":"series","entities":[{"books":false}]},
        {"id":"continue-listening","type":"book","entities":[{"id":"book","mediaType":"book"}]}]"#;
    assert!(parse::<Vec<Section>>(home.as_bytes()).is_err());
    let c = serving(&dir, 200, home);
    assert!(
        matches!(c.personalized_shelf("L","continue-listening"),Ok(Some(Shelf::Books(items))) if items[0].id=="book")
    );
    assert!(selected_shelf(home.as_bytes(), "recent-series").is_err());
    assert_eq!(selected_shelf(home.as_bytes(), "empty").unwrap(), None);
    let me = r#"{"bookmarks":[{"title":null}],"mediaProgress":[{"libraryItemId":"book","currentTime":421.5}]}"#;
    let c = serving(&dir, 200, me);
    let progress = c.browsing_progress().unwrap();
    assert_eq!(progress[0].current_time, 421.5);
    let _ = fs::remove_dir_all(dir);
}
