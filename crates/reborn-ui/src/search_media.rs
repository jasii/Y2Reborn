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

impl Ui {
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
            jellyfin: (online && self.jf.signed_in)
                .then(|| libraries(self.jf.entries.get("libraries"))),
            plex: (online && self.plex.signed_in)
                .then(|| libraries(self.plex.entries.get("libraries"))),
        }
    }

    /// The Jellyfin and Plex searches (and their library lists, for the
    /// filter) not yet asked for. They run on the services' own workers.
    pub(crate) fn media_search_asks(&mut self, query: &str) -> Vec<Effect> {
        let mut effects = Vec::new();
        if self.jf.signed_in {
            if matches!(
                self.jf.entries.get("libraries"),
                None | Some(Load::Failed(_))
            ) {
                effects.push(self.jellyfin_ask(JellyfinRead::Libraries));
            }
            if let Some(scope) = self.search_filter.jellyfin_scope() {
                let read = jellyfin_read(query, scope);
                if matches!(
                    self.jf.entries.get(&crate::jellyfin::read_key(&read)),
                    None | Some(Load::Failed(_))
                ) {
                    effects.push(self.jellyfin_ask(read));
                }
            }
        }
        if self.plex.signed_in {
            if matches!(
                self.plex.entries.get("libraries"),
                None | Some(Load::Failed(_))
            ) {
                effects.push(self.plex_ask(PlexRead::Libraries));
            }
            if let Some(scope) = self.search_filter.plex_scope() {
                let read = plex_read(query, scope);
                if matches!(
                    self.plex.entries.get(&crate::plex::read_key(&read)),
                    None | Some(Load::Failed(_))
                ) {
                    effects.push(self.plex_ask(read));
                }
            }
        }
        effects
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
