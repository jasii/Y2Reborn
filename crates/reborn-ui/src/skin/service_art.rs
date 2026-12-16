//! Skin artwork uses the same service addresses and resident textures as native pages.
//! A remote ID must never be treated as an index into the local music library.
use crate::{
    canvas::Canvas,
    components,
    navidrome_browse::{self as nd, Load},
    views_navidrome, Item, Ui,
};
use reborn_core::{video_cast::MediaKind, AppModel, Screen};
use reborn_graphics::{Quad, Tex};

pub(super) struct Art {
    address: (u64, String),
    aspect: (f32, f32),
}

impl Art {
    pub(super) fn row(
        ui: &Ui,
        m: &AppModel,
        row: &Item,
        index: usize,
        queue: Option<&crate::up_next::Layout>,
    ) -> Option<Self> {
        let key = &row.key;
        let square = |address| Self {
            address,
            aspect: (1., 1.),
        };
        if let Some(layout) = queue {
            use crate::up_next::Row;
            let pos = match layout.row(index)? {
                Row::Now => m.queue_position,
                Row::Queued(i) | Row::Source(i) => i,
                _ => return None,
            };
            return crate::views_queue::service_cover(m.queue.get(pos)?).map(square);
        }
        if key.starts_with("nd_") {
            return navidrome(ui, m, key, index).map(square);
        }
        if key.starts_with("abs_") {
            let first = ui
                .abs_rows(m)
                .and_then(|rows| rows.first_book(index).map(|id| format!("item:{id}")));
            let what = first.or_else(|| crate::audiobookshelf_select::cover_of_key(key))?;
            return Some(square(crate::audiobookshelf_browse::cover_address(&what)));
        }
        if m.screen == Screen::ImmichList {
            let asset = if let Some(album) = key
                .strip_prefix("im_album:")
                .or_else(|| key.strip_prefix("im_ss_album:"))
            {
                let Load::Ready(list) = &ui.immich.albums else {
                    return None;
                };
                let id = album.split('\u{1f}').next()?;
                list.get(index)
                    .filter(|a| a.id == id)?
                    .thumb_id
                    .as_deref()?
            } else {
                crate::views_immich::photo_asset_id(ui, row)?
            };
            return Some(square(crate::immich::cover_address(asset)));
        }
        if !matches!(m.screen, Screen::PlexList | Screen::JellyfinList) {
            return None;
        }
        let list = m.navigation.filter.split('\u{1f}').next()?;
        let (items, thumb): (_, crate::views_plex::ThumbAddress) = match m.screen {
            Screen::PlexList if key.starts_with("px_") => {
                (&ui.plex.entries, crate::views_plex::thumb_address)
            }
            Screen::JellyfinList if key.starts_with("jf_") => {
                (&ui.jf.entries, crate::views_jellyfin::thumb_address)
            }
            _ => return None,
        };
        let Load::Ready(items) = items.get(list)? else {
            return None;
        };
        let item = items.get(index)?;
        if item.kind == Some(MediaKind::Library) {
            return None;
        }
        let wide = item.kind == Some(MediaKind::Episode);
        Some(Self {
            address: ui.scoped_poster(thumb(&item.id, wide)),
            aspect: if wide { (16., 9.) } else { (2., 3.) },
        })
    }

    pub(super) fn draw(&self, c: &mut Canvas, ui: &Ui, label: &str, b: super::Bx, tint: u32) {
        let (key, url) = &self.address;
        if !ui.thumb_resident(*key) {
            ui.want_logo(*key, url);
            if !components::service_fallback(c, ui, Some(*key), (b.x, b.y, b.w, b.w)) {
                components::initials_tile(c, label, b.x, b.y, b.w);
            }
            return;
        }
        let (w, h) = self.aspect;
        let scale = b.w / w.max(h);
        let (w, h) = (w * scale, h * scale);
        c.draw.push(Quad {
            tex: Tex::Thumb(*key),
            ..Quad::rect(b.x + (b.w - w) / 2., b.y + (b.w - h) / 2., w, h, tint)
        });
    }
}

fn navidrome(ui: &Ui, m: &AppModel, key: &str, index: usize) -> Option<(u64, String)> {
    let id = if let Some(id) = key.strip_prefix("nd_artist:") {
        let artist = if m.screen == Screen::NavidromeArtists {
            let Load::Ready(artists) = ui.nd.artists()? else {
                return None;
            };
            artists.get(index)?
        } else {
            ui.nd.find_artist(id)?
        };
        views_navidrome::artist_art(ui, artist).or(artist.cover.as_deref())?
    } else if let Some(id) = key
        .strip_prefix("nd_album:")
        .or_else(|| key.strip_prefix("nd_synced:album:"))
    {
        views_navidrome::album_at(ui, m, index)
            .or_else(|| ui.nd.find_album(id))?
            .cover
            .as_deref()?
    } else if let Some(id) = key.strip_prefix("nd_song:") {
        let songs = ui.navidrome_page_songs(m);
        let song = songs
            .get(index)
            .filter(|s| s.id == id)
            .or_else(|| songs.iter().find(|s| s.id == id))?;
        song.cover_art
            .as_deref()
            .filter(|v| !v.is_empty())
            .or_else(|| {
                let parent = nd::id_and_name(&m.navigation.filter).0;
                let Load::Ready(page) = (match m.screen {
                    Screen::NavidromeAlbum => ui.nd.album(parent),
                    Screen::NavidromePlaylist => ui.nd.playlist(parent),
                    _ => None,
                })?
                else {
                    return None;
                };
                page.cover.as_deref()
            })?
    } else {
        let id = key
            .strip_prefix("nd_playlist:")
            .or_else(|| key.strip_prefix("nd_synced:playlist:"))?;
        let Load::Ready(page) = ui.nd.playlist(id)? else {
            return None;
        };
        page.cover
            .as_deref()
            .or_else(|| page.songs.first()?.cover_art.as_deref())?
    };
    (!id.is_empty()).then(|| nd::cover_address(id))
}
