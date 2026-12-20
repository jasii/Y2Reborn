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

pub(crate) enum Art {
    Portrait(Option<u64>),
    Image {
        address: (u64, String),
        aspect: (f32, f32),
    },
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
        let square = |address| Self::Image {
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
        if key.starts_with("spotify_row:") || key.starts_with("spotify_hit:") {
            let image = ui.spotify_image(m, key);
            if key.starts_with("spotify_row:artist:") {
                return Some(Self::Portrait(
                    image.map(|(k, _)| k).filter(|k| ui.thumb_resident(*k)),
                ));
            }
            return image.map(square);
        }
        if crate::search_art::is_search(m) {
            return crate::search_art::resolve(ui, m, row);
        }
        // Keep the same two-line artist layout even without an artwork ID.
        if let Some(id) = key.strip_prefix("nd_artist:") {
            return Some(Self::Portrait(views_navidrome::artist_art(
                ui, m, id, index,
            )));
        }
        if key.starts_with("nd_") {
            return navidrome(ui, m, key, index).map(square);
        }
        if key.starts_with("abs_") {
            let first = ui
                .abs_rows(m)
                .and_then(|rows| rows.first_book(index).map(|id| format!("item:{id}")));
            let what = first.or_else(|| crate::audiobookshelf_select::cover_of_key(key))?;
            let address = crate::audiobookshelf_browse::cover_address(&what);
            if what.starts_with("author:") {
                return Some(Self::Portrait(components::portrait_key(ui, address)));
            }
            return Some(square(address));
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
        Self::poster(ui, item, thumb)
    }

    pub(crate) fn poster(
        ui: &Ui,
        item: &reborn_core::video_cast::MediaItem,
        thumb: crate::views_plex::ThumbAddress,
    ) -> Option<Self> {
        if item.kind == Some(MediaKind::Library) {
            return None;
        }
        let wide = item.kind == Some(MediaKind::Episode);
        Some(Self::Image {
            address: ui.scoped_poster(thumb(&item.id, wide)),
            aspect: if wide { (16., 9.) } else { (2., 3.) },
        })
    }

    pub(crate) fn draw(&self, c: &mut Canvas, ui: &Ui, label: &str, b: super::Bx, tint: u32) {
        let (address, (w, h)) = match self {
            Self::Portrait(Some(key)) => return portrait_picture(c, b, *key, tint),
            Self::Portrait(None) => return components::portrait_initials(c, label, b.x, b.y, b.w),
            Self::Image { address, aspect } => (address, *aspect),
        };
        let (key, url) = address;
        if !ui.thumb_resident(*key) {
            ui.want_logo(*key, url);
            if !components::service_fallback(c, ui, Some(*key), (b.x, b.y, b.w, b.w)) {
                components::initials_tile(c, label, b.x, b.y, b.w);
            }
            return;
        }
        let scale = b.w / w.max(h);
        let (w, h) = (w * scale, h * scale);
        c.draw.push(Quad {
            tex: Tex::Thumb(*key),
            ..Quad::rect(b.x + (b.w - w) / 2., b.y + (b.w - h) / 2., w, h, tint)
        });
    }
}

/// A skin's highlight can be a picture or gradient. Crop the thumbnail into
/// horizontal spans so its corners reveal the actual row underneath.
fn portrait_picture(c: &mut Canvas, b: super::Bx, key: u64, tint: u32) {
    let rows = b.w.round().clamp(1., 160.) as usize;
    let step = b.w / rows as f32;
    let radius = b.w / 2.;
    let inset = |i: usize| {
        let dy = (i as f32 + 0.5) * step - radius;
        (radius - (radius * radius - dy * dy).max(0.).sqrt()).round()
    };
    let unit = |v: f32| (v / b.w * reborn_graphics::CROP_UNIT).round() as u16;
    let mut i = 0;
    while i < rows {
        let x = inset(i);
        let start = i;
        i += 1;
        while i < rows && inset(i) == x {
            i += 1;
        }
        let y = start as f32 * step;
        let w = b.w - 2. * x;
        let h = (i - start) as f32 * step;
        c.draw.push(Quad {
            tex: Tex::Thumb(key),
            src: [unit(x), unit(y), unit(w), unit(h)],
            ..Quad::rect(b.x + x, b.y + y, w, h, tint)
        });
    }
}

fn navidrome(ui: &Ui, m: &AppModel, key: &str, index: usize) -> Option<(u64, String)> {
    let id = if let Some(id) = key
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
