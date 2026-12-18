//! Session-only selection memory. Store identities, never copies of media pages.
use crate::{AppModel, Item, Screen, ServiceSelection, Ui};
use std::cell::RefCell;

#[derive(Clone, Debug, Default)]
pub(crate) struct Positions(RefCell<Vec<(u64, ServiceSelection)>>);

impl Ui {
    fn list_positions(&self, screen: Screen) -> Option<(&Positions, u64)> {
        use Screen::*;
        Some(match screen {
            NavidromeArtists | NavidromeArtist | NavidromeAlbums | NavidromeAlbumList
            | NavidromeAlbum | NavidromePlaylists | NavidromePlaylist | NavidromeSynced => {
                (&self.nd.positions, 0)
            }
            AudiobookshelfList | AudiobookshelfChapters => (
                &self.abs.positions,
                self.abs
                    .library()
                    .map_or(0, |l| reborn_core::logo_key(&l.id)),
            ),
            PlexList => (&self.plex.positions, self.plex.poster_scope),
            JellyfinList => (&self.jf.positions, self.jf.poster_scope),
            ImmichList => (&self.immich.positions, 0),
            _ => return None,
        })
    }

    // A photo row's action contains an index. Its identity is the asset behind it.
    pub(crate) fn list_id(&self, row: Item) -> Option<String> {
        if !row.enabled {
            return None;
        }
        if row.key == "im_slideshow_here" {
            return Some(row.key);
        }
        if let Some(asset) = crate::views_immich::photo_asset_id(self, &row) {
            return Some(asset.to_owned());
        }
        if row.key.starts_with("jf_season:") {
            return Some(
                row.key
                    .rsplit_once('\u{1f}')
                    .map_or(row.key.as_str(), |r| r.0)
                    .to_owned(),
            );
        }
        let key = row.key.split('\u{1f}').next()?;
        if !["nd_", "abs_", "im_album:", "px_", "jf_"]
            .iter()
            .any(|prefix| key.starts_with(prefix))
            || key.ends_with("_retry")
            || key.ends_with("_more")
            || key.ends_with("_connect_wifi")
        {
            return None;
        }
        Some(key.to_owned())
    }

    pub(crate) fn fixed_list(&self, m: &AppModel) -> bool {
        matches!(
            m.screen,
            Screen::NavidromeAlbums | Screen::AudiobookshelfChapters
        ) || (m.screen == Screen::ImmichList
            && m.navigation.filter.split('\u{1f}').next() == Some("albums"))
    }

    pub(crate) fn restore_service_focus(&self, m: &mut AppModel) {
        let mut active = self.active_list.borrow_mut();
        let Some((positions, scope)) = self.list_positions(m.screen) else {
            *active = None;
            return;
        };
        let filter = &m.navigation.filter;
        let entering = active
            .as_ref()
            .is_none_or(|(screen, key)| *screen != m.screen || key != filter);
        if entering
            && m.screen == Screen::ImmichList
            && m.navigation
                .history
                .iter()
                .rev()
                .take(2)
                .any(|f| f.screen == Screen::ImmichRoot && f.filter == "menu:slideshow")
            && self
                .row_at_plain(m, &[], 0)
                .is_some_and(|r| r.key == "im_slideshow_here")
        {
            m.navigation.focus = 0;
            m.navigation.scroll = 0;
            *active = Some((m.screen, filter.clone()));
            return;
        }
        let mut places = positions.0.borrow_mut();
        let index = places
            .iter()
            .position(|(owner, p)| *owner == scope && p.screen == m.screen && p.filter == *filter);
        let current = |model: &AppModel| {
            self.service_selection(model).or_else(|| {
                if !self.fixed_list(model) {
                    return None;
                }
                let position = model.navigation.focus;
                let key = self.list_id(self.row_at_plain(model, &[], position)?)?;
                Some(ServiceSelection {
                    screen: model.screen,
                    filter: model.navigation.filter.clone(),
                    key,
                    position,
                    above: position.saturating_sub(model.navigation.scroll),
                })
            })
        };
        let Some(mut here) = current(m) else {
            if entering {
                *active = None;
            }
            return;
        };
        if entering {
            *active = Some((m.screen, filter.clone()));
        }
        if let Some(i) = index {
            let (_, old) = &places[i];
            // An intentional focus change wins. On entry try the previous index first,
            // searching only when a server refresh actually moved the item.
            if entering || (old.position == here.position && old.key != here.key) {
                self.restore_service_selection(m, &mut Some(old.clone()));
                let Some(updated) = current(m) else {
                    return;
                };
                here = updated;
            }
            places[i] = (scope, here);
        } else {
            if places.len() >= 24 {
                places.remove(0);
            }
            places.push((scope, here));
        }
    }
}

impl Ui {
    // Keep the highlighted action when a service adds rows in front of it.
    // New screens and deliberate wheel movement always win.
    pub(crate) fn restore_menu_anchor(&self, m: &mut AppModel, tracks: &[reborn_core::Track]) {
        let mut anchor = self.menu_anchor.borrow_mut();
        if !crate::app_menus::root(m.screen)
            && !matches!(
                m.screen,
                Screen::Search
                    | Screen::Radio
                    | Screen::PlexTargets
                    | Screen::JellyfinTargets
                    | Screen::ImmichTargets
            )
        {
            *anchor = None;
            return;
        }
        if m.navigation.focus == 0 && anchor.as_ref().is_none_or(|a| a.screen != m.screen) {
            let key = match m.screen {
                Screen::PlexTargets => self
                    .plex
                    .target
                    .as_ref()
                    .map(|t| format!("px_target:{}", t.id)),
                Screen::JellyfinTargets => self
                    .jf
                    .target
                    .as_ref()
                    .map(|t| format!("jf_target:{}", t.id)),
                Screen::ImmichTargets => self
                    .immich
                    .target
                    .as_ref()
                    .map(|t| format!("im_target:{}", t.id)),
                _ => None,
            };
            if let Some(key) = key {
                if let Some(i) = self.rows(m, tracks).iter().position(|r| r.key == key) {
                    m.navigation.focus = i;
                }
            }
        }
        let pos = m.navigation.focus;
        let Some(row) = self.row_at_plain(m, tracks, pos).filter(|r| r.enabled) else {
            *anchor = None;
            return;
        };
        if let Some(old) = anchor.as_mut().filter(|a| {
            a.screen == m.screen
                && a.filter == m.navigation.filter
                && a.position == pos
                && a.key != row.key
        }) {
            if let Some(new) = self
                .rows(m, tracks)
                .iter()
                .position(|r| r.key == old.key && r.enabled)
            {
                m.navigation.focus = new;
                m.navigation.scroll = new.saturating_sub(old.above);
                old.position = new;
                return;
            }
        }
        *anchor = Some(ServiceSelection {
            screen: m.screen,
            filter: m.navigation.filter.clone(),
            key: row.key,
            position: pos,
            above: pos.saturating_sub(m.navigation.scroll),
        });
    }
}
