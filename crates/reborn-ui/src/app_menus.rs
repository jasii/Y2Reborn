//! Short, stable entry menus. Submenus reuse the owning app's navigation history.
use crate::{
    pages::{row, Page},
    AppModel, Effect, Item, RowKind, Screen, Ui,
};
use reborn_core::{AbsSort, AlbumKind};

pub(crate) fn book_sort(ui: &Ui, m: &AppModel) -> AbsSort {
    AbsSort::from_key(&m.settings.book_sort)
        .filter(|s| ui.abs_online() || *s != AbsSort::Added)
        .unwrap_or(AbsSort::Title)
}

pub(crate) fn root(screen: Screen) -> bool {
    matches!(
        screen,
        Screen::NavidromeRoot
            | Screen::AudiobookshelfRoot
            | Screen::ImmichRoot
            | Screen::PlexRoot
            | Screen::JellyfinRoot
    )
}

pub(crate) fn title(screen: Screen, filter: &str) -> Option<&'static str> {
    if !root(screen) {
        return None;
    }
    Some(match filter {
        "menu:added" => "Recently Added",
        "menu:released" => "Recently Released",
        "menu:discover" => "Discover",
        "menu:settings" => "Photo Settings",
        "menu:slideshow" => "Slideshow",
        "menu:customize" => "Customize",
        "menu:genres" => "Genres",

        _ => return None,
    })
}

fn link(label: &str, key: &str) -> Item {
    row(label, key, "").with_kind(RowKind::Chevron)
}

fn optional(key: &str) -> bool {
    matches!(
        key,
        "nd_playlists"
            | "nd_favorites"
            | "nd_search"
            | "nd_list:newest"
            | "nd_list:recent"
            | "nd_genres"
            | "nd_songs"
            | "nd_shuffle_all"
            | "menu:discover"
            | "abs_search"
            | "im_favorites"
            | "im_videos"
            | "svc_search"
            | "menu:slideshow"
    ) || key.starts_with("abs_list:")
        && !key.contains("continue-listening")
        && !key.contains("downloaded")
        && !key.contains("podcasts")
}

pub(crate) fn arrange(ui: &Ui, m: &AppModel, page: &mut Page) {
    let rows = &mut page.rows;
    if m.screen == Screen::PlexTargets
        && !matches!(ui.plex.targets, crate::navidrome_browse::Load::Loading)
    {
        let at = rows
            .iter()
            .position(|r| r.key == "px_target_clear")
            .unwrap_or(rows.len());
        rows.insert(at, link("Plezy Remote", "pz_open"));
    }
    if !root(m.screen) || page.hero.is_some() {
        return;
    }
    let filter = m.navigation.filter.as_str();
    if matches!(m.screen, Screen::PlexRoot | Screen::JellyfinRoot) {
        let recent = |r: &Item| r.key.starts_with("px_recent:") || r.key.starts_with("jf_recent:");
        if matches!(filter, "menu:added" | "menu:released") {
            rows.retain(|r| recent(r) && r.key.ends_with(&filter[5..]));
            for r in rows {
                r.label = if r.key.contains("_tv_") {
                    "TV Shows"
                } else if r.key.contains("_movies_") {
                    "Movies"
                } else {
                    "Albums"
                }
                .into();
            }
            return;
        }
        let added = rows.iter().any(|r| recent(r) && r.key.ends_with("_added"));
        let released = rows
            .iter()
            .any(|r| recent(r) && r.key.ends_with("_released"));
        rows.retain(|r| !recent(r) && r.key != "pz_open");
        if released {
            rows.insert(3, link("Recently Released", "menu:released"));
        }
        if added {
            rows.insert(3, link("Recently Added", "menu:added"));
        }
        return;
    }
    if m.screen == Screen::ImmichRoot {
        let settings = |r: &Item| {
            matches!(
                r.key.as_str(),
                "im_cast_mode" | "im_screensaver" | "im_screensaver_order" | "im_ss_interval"
            )
        };
        if filter == "menu:settings" {
            rows.retain(settings);
            return;
        }
        if filter == "menu:slideshow" {
            rows.retain(|r| {
                matches!(
                    r.key.as_str(),
                    "im_show_current" | "im_ss_stop" | "im_ss_interval"
                )
            });
            rows.insert(0, link("From Recent Photos", "im_recent"));
            rows.insert(1, link("From an Album", "im_albums"));
            return;
        }
        rows.retain(|r| !settings(r));
        rows.swap(1, 2);
        rows.insert(4, link("Search Albums", "svc_search"));
        rows.insert(5, link("Slideshow", "menu:slideshow"));
        rows.push(link("Settings", "menu:settings"));
    }
    if !matches!(filter, "" | "menu:customize") {
        return;
    }
    if filter.is_empty() {
        for (i, r) in rows.iter_mut().enumerate() {
            let hint = |value: &str, first: bool| {
                if first && i == m.navigation.focus {
                    format!("{value} · Hold to sort")
                } else {
                    value.to_string()
                }
            };
            match r.key.as_str() {
                "nd_albums" => {
                    r.secondary = hint(
                        AlbumKind::from_key(&m.settings.music_album_sort)
                            .filter(|_| ui.nd_online())
                            .unwrap_or(AlbumKind::AlphabeticalByName)
                            .label(),
                        m.settings.music_album_sort.is_empty(),
                    )
                }
                "abs_sorts" => {
                    r.secondary = hint(book_sort(ui, m).label(), m.settings.book_sort.is_empty())
                }
                _ => {}
            }
        }
    }
    let visible = |r: &Item| !m.settings.hidden_service_rows.contains(&r.key);
    if filter == "menu:customize" {
        rows.retain(|r| optional(&r.key));
        for r in rows {
            r.kind = RowKind::Toggle(visible(r));
            r.key = format!("menu_toggle:{}", r.key);
            r.secondary.clear();
        }
        return;
    }
    if rows.iter().any(|r| optional(&r.key)) {
        rows.retain(|r| !optional(&r.key) || visible(r));
        rows.push(link("Customize", "menu:customize"));
    }
}

impl Ui {
    pub(crate) fn app_menu_action(&mut self, m: &mut AppModel, key: &str) -> Option<Effect> {
        if !root(m.screen) {
            return None;
        }
        if let Some(k) = key.strip_prefix("menu_toggle:") {
            let hidden = &mut m.settings.hidden_service_rows;
            if let Some(i) = hidden.iter().position(|s| s == k) {
                hidden.remove(i);
            } else {
                hidden.push(k.into());
            }
            return Some(Effect::Checkpoint);
        }
        title(m.screen, key)?;
        Self::go(m, m.screen, key);
        Some(Effect::None)
    }
    pub(crate) fn media_actions(&self, key: &str) -> Option<Vec<Item>> {
        use crate::navidrome_browse::Load;
        if let Some(rest) = key.strip_prefix("im_photo:") {
            let (list, index) = rest.split_once('\u{1f}')?;
            let Load::Ready(assets) = self.immich.lists.get(list)? else {
                return None;
            };
            let asset = assets.get(index.parse::<usize>().ok()?)?;
            let mut rows = vec![Item::new(
                if asset.is_video { "Play" } else { "View" },
                "im_open",
            )];
            if !asset.is_video {
                rows.push(Item::new("Start Slideshow", "im_slide"));
            }
            rows.push(Item::new("Play On", "im_targets"));
            rows.push(Item::new(
                if asset.is_favorite {
                    "Remove from Favorites"
                } else {
                    "Add to Favorites"
                },
                format!("im_fav:{}:{}", !asset.is_favorite, asset.id),
            ));
            return Some(rows);
        }
        None
    }

    pub(crate) fn sort_menu(&self, m: &AppModel, key: &str) -> Option<Vec<Item>> {
        match (m.screen, key) {
            (Screen::NavidromeRoot, "nd_synced") => {
                let mut rows = vec![Item::new("Open Downloaded", "transfer:nd_synced")];
                if self.nd.sync.active {
                    rows.push(Item::new("Cancel Sync", "transfer:nd_cancel_sync"));
                } else if self.nd_online() && !self.nd.sync.items.is_empty() {
                    rows.push(Item::new("Sync All", "transfer:nd_sync_all"));
                }
                Some(rows)
            }
            (Screen::AudiobookshelfRoot, k) if k.starts_with("abs_list:downloaded") => {
                let mut rows = vec![Item::new("Open Downloaded", format!("transfer:{k}"))];
                if self.abs.downloads.active() {
                    rows.push(Item::new(
                        "Cancel Downloads",
                        "transfer:abs_cancel_downloads",
                    ));
                }
                Some(rows)
            }
            (Screen::NavidromeRoot, "nd_albums") => Some(
                AlbumKind::ALL
                    .into_iter()
                    .filter(|k| self.nd_online() || *k == AlbumKind::AlphabeticalByName)
                    .map(|k| {
                        let active = AlbumKind::from_key(&m.settings.music_album_sort)
                            .filter(|_| self.nd_online())
                            .unwrap_or(AlbumKind::AlphabeticalByName);
                        Item::new(k.label(), format!("album_sort:{}", k.key()))
                            .with_kind(RowKind::Check(active == k))
                    })
                    .collect(),
            ),
            (Screen::AudiobookshelfRoot, "abs_sorts") => {
                let mut rows: Vec<_> = AbsSort::ALL
                    .into_iter()
                    .filter(|k| self.abs_online() || *k != AbsSort::Added)
                    .map(|k| {
                        Item::new(k.label(), format!("book_sort:{}", k.key()))
                            .with_kind(RowKind::Check(book_sort(self, m) == k))
                    })
                    .collect();
                rows.push(
                    Item::new("Collapse Series", "book_collapse")
                        .with_kind(RowKind::Toggle(self.audiobookshelf.collapse_series)),
                );
                Some(rows)
            }
            _ => None,
        }
    }
    pub(crate) fn choose_sort(&mut self, m: &mut AppModel, key: &str) -> Option<Effect> {
        let open = if let Some(kind) = key
            .strip_prefix("album_sort:")
            .and_then(AlbumKind::from_key)
        {
            m.settings.music_album_sort = kind.key().into();
            "nd_albums"
        } else if let Some(kind) = key.strip_prefix("book_sort:").and_then(AbsSort::from_key) {
            m.settings.book_sort = kind.key().into();
            "abs_sorts"
        } else if key == "book_collapse" {
            return Some(Effect::Audiobookshelf(
                reborn_core::AudiobookshelfRequest::ToggleCollapseSeries,
            ));
        } else {
            return None;
        };
        Self::close_modal(m);
        let effect = if open == "nd_albums" {
            self.navidrome_select(m, open)
        } else {
            self.abs_select(m, open)
        };
        Some(Effect::Batch(vec![Effect::Checkpoint, effect]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn showing_the_current_slideshow_preserves_transport() {
        let mut ui = Ui::default();
        let mut m = AppModel {
            screen: Screen::ImmichRoot,
            ..Default::default()
        };
        ui.immich.signed_in = true;
        ui.immich.slideshow.active = true;
        ui.immich.slideshow.index = 3;
        ui.immich.slideshow.paused = true;
        ui.immich.slideshow.target_id = "tv".into();
        let before = ui.immich.slideshow.clone();
        m.navigation.filter = "menu:slideshow".into();
        m.navigation.focus = ui
            .rows(&m, &[])
            .iter()
            .position(|r| r.key == "im_show_current")
            .unwrap();
        ui.model_action(&mut m, reborn_core::Action::Select);
        assert_eq!(m.screen, Screen::ImmichViewer);
        assert_eq!(ui.immich.slideshow, before);
    }
}
