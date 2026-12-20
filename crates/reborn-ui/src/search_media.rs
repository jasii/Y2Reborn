//! Jellyfin and Plex in the library search: what it asks them, the sections
//! their answers make and the libraries the filter can narrow to.
use crate::catalog::{SearchLibrary, SearchSources};
use crate::navidrome_browse::Load;
use crate::{Effect, Item, Ui};
use reborn_core::video_cast::{JellyfinRead, MediaItem, MediaKind, PlexRead};

/// Whether a search row opens a Jellyfin or Plex item.
pub(crate) fn is_media_key(key: &str) -> bool {
    key.starts_with("jf_") || key.starts_with("px_")
}

/// The Jellyfin read for a search, in every library or one.
pub(crate) fn jellyfin_read(query: &str, library: Option<&str>) -> JellyfinRead {
    match library {
        None => JellyfinRead::Search(query.to_owned()),
        Some(id) => JellyfinRead::SearchIn {
            library: id.to_owned(),
            query: query.to_owned(),
        },
    }
}

/// The Plex read for a search, in every library or one.
pub(crate) fn plex_read(query: &str, library: Option<&str>) -> PlexRead {
    match library {
        None => PlexRead::Search(query.to_owned()),
        Some(id) => PlexRead::SearchIn {
            library: id.to_owned(),
            query: query.to_owned(),
        },
    }
}

/// The libraries of a loaded Libraries list (none while it loads or failed).
pub(crate) fn libraries(entry: Option<&Load<Vec<MediaItem>>>) -> Vec<SearchLibrary> {
    match entry {
        Some(Load::Ready(list)) => list
            .iter()
            .filter(|i| i.kind == Some(MediaKind::Library))
            .map(|i| SearchLibrary {
                id: i.id.clone(),
                name: i.title.clone(),
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// What a result is, in a word: its source already heads the section.
fn kind_word(kind: Option<MediaKind>) -> &'static str {
    match kind {
        Some(MediaKind::Movie) => "Movie",
        Some(MediaKind::Series) => "Show",
        Some(MediaKind::Season) => "Season",
        Some(MediaKind::Episode) => "Episode",
        Some(MediaKind::Library) => "Library",
        Some(MediaKind::Other) | None => "",
    }
}

/// A result row: the item's title, what it is and its year, opening as browsing does.
pub(crate) fn result_item(item: &MediaItem, key: String) -> Item {
    let parts = [kind_word(item.kind), item.subtitle.as_str()];
    let parts: Vec<&str> = parts.into_iter().filter(|p| !p.is_empty()).collect();
    Item::new(&item.title, key).with_secondary(parts.join(" · "))
}

fn load_status<T>(load: Option<&Load<T>>) -> crate::catalog::SearchStatus {
    use crate::catalog::SearchStatus;
    match load {
        Some(Load::Loading) => SearchStatus::Searching,
        Some(Load::Failed(_)) => SearchStatus::Incomplete,
        _ => SearchStatus::Complete,
    }
}

impl Ui {
    /// Only requests that can contribute rows to this query count. In particular,
    /// fetching the library picker or finishing a previous keystroke must not
    /// delay a final empty result. Pending work takes precedence over failures.
    pub(crate) fn search_status(&self, filter: &str) -> crate::catalog::SearchStatus {
        use crate::audiobookshelf_browse::AbsRead;
        use crate::catalog::{SearchFilter, SearchStatus};
        let (query, section) = crate::catalog::search_parts(filter);
        let query = query.trim();
        if section.is_some() || query.is_empty() {
            return SearchStatus::Complete;
        }
        let mut status = SearchStatus::Complete;
        let mut observe = |state| match state {
            SearchStatus::Searching => status = state,
            SearchStatus::Incomplete if status == SearchStatus::Complete => status = state,
            _ => {}
        };
        if self.search_filter.includes_navidrome() && self.can_search_navidrome() {
            observe(load_status(self.nd.found(query)));
        }
        if self.search_filter.includes_abs() && self.can_search_abs() {
            if let Some(entry) = self.abs.entry(&AbsRead::Search(query.to_owned()).key()) {
                // First reads have no data. The asking flag tracks later pages.
                if entry.error.is_some() {
                    observe(SearchStatus::Incomplete);
                } else if entry.asking || entry.data.is_none() {
                    observe(SearchStatus::Searching);
                }
            }
        }
        if self.online() {
            if let (true, Some(scope)) = (self.plex.signed_in, self.search_filter.plex_scope()) {
                let key = crate::plex::read_key(&plex_read(query, scope));
                observe(load_status(self.plex.entries.get(&key)));
            }
            if let (true, Some(scope)) = (self.jf.signed_in, self.search_filter.jellyfin_scope()) {
                let key = crate::jellyfin::read_key(&jellyfin_read(query, scope));
                observe(load_status(self.jf.entries.get(&key)));
            }
            if matches!(self.search_filter, SearchFilter::All | SearchFilter::Immich)
                && self.immich.signed_in
            {
                if self.immich.albums_pending {
                    observe(SearchStatus::Searching);
                } else if matches!(self.immich.albums, Load::Failed(_)) {
                    observe(SearchStatus::Incomplete);
                }
            }
        }
        status
    }

    pub(crate) fn can_search_abs(&self) -> bool {
        self.abs.library().is_some() && (self.abs_online() || !self.abs.downloads.ids.is_empty())
    }

    pub(crate) fn can_search_navidrome(&self) -> bool {
        self.navidrome.signed_in && (self.nd_online() || !self.nd.sync.items.is_empty())
    }

    /// What the search filter can offer now: downloaded music and books remain searchable offline.
    pub(crate) fn search_sources(&self) -> SearchSources {
        let online = self.online();
        SearchSources {
            navidrome: self.can_search_navidrome(),
            abs: self.can_search_abs(),
            immich: online && self.immich.signed_in,
            subwave: !self.radio.subwave_stations.is_empty(),
            jellyfin: (online && self.jf.signed_in)
                .then(|| libraries(self.jf.entries.get("libraries"))),
            plex: (online && self.plex.signed_in)
                .then(|| libraries(self.plex.entries.get("libraries"))),
        }
    }

    /// The Jellyfin and Plex searches (and their library lists, for the
    /// filter) not yet asked for. They run on the services' own workers.
    pub(crate) fn media_search_asks(&mut self, query: &str) -> Vec<Effect> {
        use crate::catalog::SearchFilter;
        let mut effects = Vec::new();
        if matches!(self.search_filter, SearchFilter::All | SearchFilter::Immich)
            && self.immich.signed_in
            && !self.immich.albums_pending
            && !matches!(self.immich.albums, Load::Ready(_))
        {
            effects.push(self.immich_ask(reborn_core::video_cast::ImmichRead::Albums));
        }
        if let (true, Some(scope)) = (self.jf.signed_in, self.search_filter.jellyfin_scope()) {
            let read = jellyfin_read(query, scope);
            if matches!(
                self.jf.entries.get(&crate::jellyfin::read_key(&read)),
                None | Some(Load::Failed(_))
            ) {
                effects.push(self.jellyfin_ask(read));
            }
            if matches!(
                self.jf.entries.get("libraries"),
                None | Some(Load::Failed(_))
            ) {
                effects.push(self.jellyfin_ask(JellyfinRead::Libraries));
            }
        }
        if let (true, Some(scope)) = (self.plex.signed_in, self.search_filter.plex_scope()) {
            let read = plex_read(query, scope);
            if matches!(
                self.plex.entries.get(&crate::plex::read_key(&read)),
                None | Some(Load::Failed(_))
            ) {
                effects.push(self.plex_ask(read));
            }
            if matches!(
                self.plex.entries.get("libraries"),
                None | Some(Load::Failed(_))
            ) {
                effects.push(self.plex_ask(PlexRead::Libraries));
            }
        }
        effects
    }

    /// Match names already on the player. No search text goes to Immich or a station directory.
    pub(crate) fn named_search_sections(&self, query: &str) -> Vec<(&'static str, Vec<Item>)> {
        use crate::catalog::SearchFilter::*;
        use reborn_core::sort::fold;
        let mut sections = Vec::new();
        let q = fold(query);
        if q.trim().is_empty() {
            return sections;
        }
        let matches = |name: &str| crate::search::words_match(&q, &fold(name));
        if self.search_filter == All && self.online() && self.spotify.signed_in {
            // Only search browsed pages. Never wake the daemon for a search.
            let mut lists: Vec<_> = self.spotify.lists.iter().collect();
            lists.sort_unstable_by_key(|(key, _)| *key);
            let mut seen = std::collections::HashSet::new();
            let mut hits = Vec::new();
            'pages: for (key, list) in lists {
                for row in &list.rows {
                    let id = if row.uri.is_empty() {
                        &row.id
                    } else {
                        &row.uri
                    };
                    if id.is_empty()
                        || !matches(&format!("{} {}", row.title, row.detail))
                        || !seen.insert(id)
                    {
                        continue;
                    }
                    hits.push(
                        Item::new(&row.title, format!("spotify_hit:{key}\u{1f}{id}"))
                            .with_secondary(row.detail.clone()),
                    );
                    if hits.len() == 50 {
                        break 'pages;
                    }
                }
            }
            hits.push(
                Item::new("Search Spotify Online", format!("spotify_online:{query}"))
                    .with_kind(crate::RowKind::Chevron),
            );
            sections.push(("Spotify", hits));
        }
        if matches!(self.search_filter, All | Immich) && self.online() && self.immich.signed_in {
            if let Load::Ready(albums) = &self.immich.albums {
                let rows: Vec<_> = albums
                    .iter()
                    .filter(|a| matches(&a.name))
                    .map(|a| Item::new(&a.name, format!("im_album:{}\u{1f}{}", a.id, a.name)))
                    .collect();
                if !rows.is_empty() {
                    sections.push(("Immich Albums", rows));
                }
            }
        }
        for (include, heading, prefix, stations) in [
            (
                matches!(self.search_filter, All | SubWave),
                "SUB/WAVE",
                "subwave_play",
                &self.radio.subwave_stations,
            ),
            (
                self.search_filter == All,
                "Radio",
                "station",
                &self.radio.stations,
            ),
        ] {
            if include {
                let rows: Vec<_> = stations
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| matches(&s.name))
                    .map(|(i, s)| Item::new(&s.name, format!("{prefix}:{i}")))
                    .collect();
                if !rows.is_empty() {
                    sections.push((heading, rows));
                }
            }
        }
        sections
    }

    /// The Jellyfin and Plex results found so far, each under its source.
    pub(crate) fn media_search_sections(&self, query: &str) -> Vec<(&'static str, Vec<Item>)> {
        let mut sections = Vec::new();
        if let Some(scope) = self
            .search_filter
            .jellyfin_scope()
            .filter(|_| self.jf.signed_in)
        {
            let key = crate::jellyfin::read_key(&jellyfin_read(query, scope));
            if let Some(Load::Ready(found)) = self.jf.entries.get(&key) {
                let items = found
                    .iter()
                    .map(|i| {
                        let key = crate::pages::jellyfin::media_key(i, None);
                        result_item(i, key)
                    })
                    .collect();
                sections.push(("Jellyfin", items));
            }
        }
        if let Some(scope) = self
            .search_filter
            .plex_scope()
            .filter(|_| self.plex.signed_in)
        {
            let key = crate::plex::read_key(&plex_read(query, scope));
            if let Some(Load::Ready(found)) = self.plex.entries.get(&key) {
                let items = found
                    .iter()
                    .map(|i| result_item(i, crate::pages::plex::media_key(i)))
                    .collect();
                sections.push(("Plex", items));
            }
        }
        sections
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::SearchFilter;

    #[test]
    fn spotify_search_uses_current_row_after_refresh() {
        let mut ui = Ui::default();
        ui.wifi.status = crate::WifiStatus::Connected("home".into());
        ui.spotify.signed_in = true;
        let key = "playlist-tracks:abc";
        let row = crate::SpotifyRow::from_label("Song - Band", "spotify:track:123", "album");
        ui.spotify.lists.entry(key.into()).or_default().rows = vec![row.clone(), row];
        let sections = ui.named_search_sections("band");
        assert_eq!(sections[0].1.len(), 2);
        assert_eq!(sections[0].1[1].key, "spotify_online:band");
        let hit = &sections[0].1[0].key;
        ui.spotify
            .lists
            .get_mut(key)
            .unwrap()
            .rows
            .insert(0, Default::default());
        let mut m = reborn_core::AppModel::default();
        assert!(matches!(
            ui.spotify_select(&mut m, hit),
            Effect::Spotify(reborn_core::SpotifyRequest::Play { index: 1, .. })
        ));
        ui.spotify.signed_in = false;
        assert!(ui.named_search_sections("band").is_empty());
    }

    #[test]
    fn menu_and_button_share_the_current_app_and_home_resets_it() {
        use crate::keyboard::Purpose;
        use reborn_core::{buttons::Command, AppModel, Screen};
        for (screen, key, purpose) in [
            (Screen::NavidromeRoot, "nd_search", Purpose::NavidromeSearch),
            (
                Screen::AudiobookshelfRoot,
                "abs_search",
                Purpose::AudiobookshelfSearch,
            ),
            (Screen::Radio, "radio_search", Purpose::RadioSearch),
            (Screen::PlexRoot, "svc_search", Purpose::LibrarySearch),
            (Screen::JellyfinRoot, "svc_search", Purpose::LibrarySearch),
        ] {
            for button in [true, false] {
                let mut ui = Ui::default();
                let mut m = AppModel {
                    screen,
                    ..Default::default()
                };
                let effect = if button {
                    ui.run_command(&mut m, &[], Command::OpenSearch)
                } else {
                    ui.select_row(&mut m, &[], key)
                };
                assert_eq!(effect, Effect::None);
                assert_eq!(ui.keyboard.as_ref().unwrap().purpose, purpose);
                if screen == Screen::PlexRoot {
                    assert_eq!(ui.search_filter, SearchFilter::Plex(None));
                }
                if screen == Screen::JellyfinRoot {
                    assert_eq!(ui.search_filter, SearchFilter::Jellyfin(None));
                }
                ui.keyboard = None;
                m.screen = Screen::Home;
                ui.run_command(&mut m, &[], Command::OpenSearch);
                assert_eq!(ui.search_filter, SearchFilter::All);
            }
        }
    }

    #[test]
    fn empty_results_wait_for_this_query_but_not_library_pickers_or_earlier_queries() {
        use crate::catalog::SearchStatus;
        use reborn_core::{AppModel, Screen};
        let mut ui = Ui::default();
        ui.wifi.status = crate::WifiStatus::NoInternet("LAN".into());
        ui.plex.signed_in = true;
        ui.jf.signed_in = true;
        let mut m = AppModel {
            screen: Screen::Search,
            ..Default::default()
        };
        ui.search_remote("bi", 2);
        ui.search_remote("bird", 1);
        m.navigation.filter = "bird".into();
        assert_eq!(
            ui.search_summary(&m, &[]),
            ("Searching…".into(), 0, SearchStatus::Searching)
        );
        ui.observe(&m);
        ui.draw(&m, &[], false);
        assert!(ui.spinner_drawn.get());
        assert!(ui.gliding() && ui.animating());
        assert!(
            !ui.responding(),
            "the spinner must not request the interactive CPU lease"
        );
        m.screen_off = true;
        ui.observe(&m);
        assert!(!ui.gliding());
        m.screen_off = false;
        ui.observe(&m);
        ui.open_library_search(&mut m, &[]);
        ui.draw(&m, &[], false);
        assert!(!ui.gliding(), "the keyboard covers the ring");
        ui.keyboard = None;
        ui.plex
            .entries
            .insert("search:bird".into(), Load::Ready(vec![]));
        assert_eq!(ui.search_status("bird"), SearchStatus::Searching);
        ui.jf
            .entries
            .insert("search:bird".into(), Load::Ready(vec![]));
        assert_eq!(
            ui.search_summary(&m, &[]),
            ("No matches".into(), 0, SearchStatus::Complete)
        );
        ui.observe(&m);
        ui.draw(&m, &[], false);
        assert!(
            !ui.gliding(),
            "the earlier query cannot keep the panel busy"
        );
        assert_eq!(ui.search_status("bi"), SearchStatus::Searching);
        ui.search_filter = SearchFilter::Local;
        assert_eq!(ui.search_status("bi"), SearchStatus::Complete);
    }

    #[test]
    fn arriving_matches_are_browsable_while_another_service_is_pending() {
        use crate::catalog::SearchStatus;
        use reborn_core::{Action, AppModel};
        let mut ui = Ui::default();
        ui.wifi.status = crate::WifiStatus::NoInternet("LAN".into());
        ui.plex.signed_in = true;
        ui.navidrome.signed_in = true;
        let mut m = AppModel::default();
        ui.open_library_search(&mut m, &[]);
        ui.keyboard.as_mut().unwrap().text = "film".into();
        ui.search_typed(&mut m, &[]);
        assert_eq!(ui.search_preview(&m, &[], 3).summary, "Searching…");
        ui.plex.entries.insert(
            "search:film".into(),
            Load::Ready(vec![MediaItem {
                id: "1".into(),
                title: "Film".into(),
                ..Default::default()
            }]),
        );
        let preview = ui.search_preview(&m, &[], 3);
        assert_eq!(preview.found, 1);
        assert_eq!(preview.summary, "Searching…");
        ui.entry(&mut m, &[], Action::WheelClockwise(1));
        assert!(ui.keyboard.is_none());
        ui.nd.apply(crate::navidrome_browse::Delivered::Search {
            query: "film".into(),
            found: Default::default(),
        });
        assert_eq!(ui.search_summary(&m, &[]).2, SearchStatus::Complete);
    }

    #[test]
    fn first_audiobookshelf_page_and_failure_are_not_empty_matches() {
        use crate::{
            audiobookshelf_browse::{AbsLibrary, AbsRead},
            catalog::SearchStatus,
        };
        let mut ui = Ui::default();
        ui.wifi.status = crate::WifiStatus::NoInternet("LAN".into());
        ui.abs.set_libraries(vec![AbsLibrary {
            id: "books".into(),
            name: "Books".into(),
            podcasts: false,
        }]);
        ui.search_remote("book", 1);
        assert_eq!(ui.search_status("book"), SearchStatus::Searching);
        ui.abs
            .fail(&AbsRead::Search("book".into()), "Unavailable".into());
        assert_eq!(ui.search_status("book"), SearchStatus::Incomplete);
        ui.search_remote("book", 1);
        assert_eq!(ui.search_status("book"), SearchStatus::Searching);
    }

    #[test]
    fn a_plex_query_does_not_contact_other_servers_even_for_library_lists() {
        use reborn_core::{buttons::Command, AppModel, Screen};
        let mut ui = Ui::default();
        ui.wifi.status = crate::WifiStatus::NoInternet("LAN".into());
        ui.plex.signed_in = true;
        ui.jf.signed_in = true;
        ui.immich.signed_in = true;
        let mut m = AppModel {
            screen: Screen::PlexItem,
            ..Default::default()
        };
        ui.run_command(&mut m, &[], Command::OpenSearch);
        ui.search_remote("sf", 2);
        assert!(ui.plex.entries.contains_key("search:sf"));
        assert!(ui.jf.entries.is_empty());
        assert!(!ui.immich.albums_pending);
    }

    #[test]
    fn global_matches_videos_albums_and_stations_and_opens_the_album() {
        use reborn_core::{video_cast::ImmichAlbum, AppModel, RadioStation, Screen, Track};
        let mut ui = Ui::default();
        ui.wifi.status = crate::WifiStatus::NoInternet("LAN".into());
        ui.immich.signed_in = true;
        let tracks = [Track {
            title: "Summer film".into(),
            codec: "h264/aac".into(),
            ..Default::default()
        }];
        let mut m = AppModel::default();
        ui.open_library_search(&mut m, &tracks);
        ui.keyboard.as_mut().unwrap().text = "sum".into();
        assert!(matches!(
            ui.search_typed(&mut m, &tracks),
            Effect::Immich(_)
        ));
        assert!(matches!(ui.search_remote("summ", 2), Effect::None));
        ui.immich.apply_albums(Ok(vec![ImmichAlbum {
            id: "a".into(),
            name: "Summer".into(),
            count: 2,
            thumb_id: None,
        }]));
        ui.radio.subwave_stations.push(RadioStation {
            name: "Summer FM".into(),
            ..Default::default()
        });
        ui.radio.stations.push(RadioStation {
            name: "Summer Hits".into(),
            ..Default::default()
        });
        ui.fold_search(&mut m, &tracks);
        let items = ui.search_preview(&m, &tracks, 10).items;
        for key in [
            "track:0",
            "subwave_play:0",
            "station:0",
            "im_album:a\u{1f}Summer",
        ] {
            assert!(
                items
                    .iter()
                    .any(|item| item.key == key && !item.secondary.contains("Audiobook")),
                "{key}"
            );
        }
        assert!(matches!(
            ui.select_row(&mut m, &tracks, "im_album:a\u{1f}Summer"),
            Effect::Immich(_)
        ));
        assert_eq!(m.screen, Screen::ImmichList);
    }

    #[test]
    fn lan_search_retries_failures_without_duplicating_pending_requests() {
        let mut ui = Ui::default();
        ui.wifi.status = crate::WifiStatus::NoInternet("LAN".into());
        ui.plex.signed_in = true;
        ui.jf.signed_in = true;
        ui.plex
            .entries
            .insert("search:sf".into(), Load::Failed("timeout".into()));
        ui.jf
            .entries
            .insert("search:sf".into(), Load::Failed("timeout".into()));
        ui.search_remote("sf", 2);
        assert!(matches!(
            ui.plex.entries.get("search:sf"),
            Some(Load::Loading)
        ));
        assert!(matches!(
            ui.jf.entries.get("search:sf"),
            Some(Load::Loading)
        ));
        assert!(matches!(ui.search_remote("sf", 2), Effect::None));
    }

    #[test]
    fn clearing_library_search_returns_to_the_service() {
        let mut ui = Ui::default();
        let mut m = reborn_core::AppModel {
            screen: reborn_core::Screen::PlexRoot,
            ..Default::default()
        };
        ui.open_library_search(&mut m, &[]);
        m.navigation.filter = "sf".into();
        ui.keyboard.as_mut().unwrap().text.clear();
        ui.model_action(&mut m, crate::Action::ContextMenu);
        assert!(ui.keyboard.is_none());
        assert_eq!(m.screen, reborn_core::Screen::PlexRoot);
        assert!(m.navigation.filter.is_empty());
    }

    fn lib(id: &str, name: &str) -> SearchLibrary {
        SearchLibrary {
            id: id.into(),
            name: name.into(),
        }
    }

    #[test]
    fn filter_offers_only_signed_in_services_and_their_libraries() {
        let none = SearchSources::default();
        assert_eq!(
            SearchFilter::options(&none),
            [SearchFilter::All, SearchFilter::Local]
        );
        let sources = SearchSources {
            jellyfin: Some(vec![lib("j1", "Movies"), lib("j2", "Music")]),
            plex: Some(vec![lib("3", "TV Shows")]),
            ..SearchSources::default()
        };
        let labels: Vec<String> = SearchFilter::options(&sources)
            .iter()
            .map(SearchFilter::label)
            .collect();
        assert_eq!(
            labels,
            [
                "All",
                "Local",
                "Jellyfin",
                "Jellyfin · Movies",
                "Jellyfin · Music",
                "Plex",
                "Plex · TV Shows"
            ]
        );
    }

    #[test]
    fn filter_steps_through_and_wraps() {
        let sources = SearchSources {
            jellyfin: Some(vec![lib("j1", "Movies")]),
            ..SearchSources::default()
        };
        let mut f = SearchFilter::All;
        let mut seen = Vec::new();
        for _ in 0..4 {
            f = f.next(&sources);
            seen.push(f.label());
        }
        assert_eq!(seen, ["Local", "Jellyfin", "Jellyfin · Movies", "All"]);
        // A library no longer offered (signed out) falls back to All.
        let gone = SearchFilter::Plex(Some(lib("3", "TV")));
        assert_eq!(gone.next(&SearchSources::default()), SearchFilter::All);
    }

    #[test]
    fn scopes_follow_the_filter() {
        assert_eq!(SearchFilter::All.jellyfin_scope(), Some(None));
        assert_eq!(SearchFilter::All.plex_scope(), Some(None));
        let one = SearchFilter::Jellyfin(Some(lib("j1", "Movies")));
        assert_eq!(one.jellyfin_scope(), Some(Some("j1")));
        assert_eq!(one.plex_scope(), None);
        assert!(!one.includes_local() && !one.includes_navidrome() && !one.includes_abs());
        assert_eq!(SearchFilter::Plex(None).plex_scope(), Some(None));
        assert_eq!(SearchFilter::Local.jellyfin_scope(), None);
    }

    #[test]
    fn reads_and_rows_name_their_library_and_source() {
        assert_eq!(jellyfin_read("q", None), JellyfinRead::Search("q".into()));
        assert_eq!(
            crate::plex::read_key(&plex_read("q", Some("3"))),
            "search:3:q"
        );
        let movie = MediaItem {
            id: "m1".into(),
            title: "Alien".into(),
            subtitle: "1979".into(),
            kind: Some(MediaKind::Movie),
            ..MediaItem::default()
        };
        let row = result_item(&movie, crate::pages::plex::media_key(&movie));
        assert_eq!(row.secondary, "Movie · 1979");
        assert_eq!(row.key, "px_item:m1\u{1f}Alien");
        assert!(is_media_key(&row.key));
        let list = Load::Ready(vec![
            MediaItem {
                id: "l1".into(),
                title: "Movies".into(),
                kind: Some(MediaKind::Library),
                ..MediaItem::default()
            },
            movie,
        ]);
        assert_eq!(libraries(Some(&list)), [lib("l1", "Movies")]);
        assert!(libraries(None).is_empty());
    }
}
