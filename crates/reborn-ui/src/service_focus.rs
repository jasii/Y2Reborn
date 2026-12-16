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
