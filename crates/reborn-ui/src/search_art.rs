//! Search merges sections from several sources. Match each visible row by its
//! service key, since its display index need not match any source list.
use crate::{
    audiobookshelf_browse as abs,
    canvas::Canvas,
    components,
    navidrome_browse::{self as nd, Load},
    skin::{service_art::Art, Bx},
    Item, Ui,
};
use reborn_core::{AppModel, Screen};

pub(crate) fn is_search(m: &AppModel) -> bool {
    matches!(
        m.screen,
        Screen::Search | Screen::NavidromeSearch | Screen::AudiobookshelfSearch
    )
}

pub(crate) fn draw(
    c: &mut Canvas,
    ui: &Ui,
    m: &AppModel,
    row: &Item,
    x: f32,
    y: f32,
    size: f32,
) -> bool {
    if !is_search(m) {
        return false;
    }
    let Some(art) = resolve(ui, m, row) else {
        return false;
    };
    art.draw(
        c,
        ui,
        &row.label,
        Bx {
            x,
            y,
            w: size,
            h: size,
        },
        crate::theme::color::TEXT,
    );
    true
}

fn square(address: (u64, String)) -> Art {
    Art::Image {
        address,
        aspect: (1., 1.),
    }
}

pub(crate) fn resolve(ui: &Ui, m: &AppModel, row: &Item) -> Option<Art> {
    let query = crate::catalog::search_parts(&m.navigation.filter).0.trim();
    let key = row.key.as_str();
    let (kind, value) = key.split_once(':')?;
    let id = value.split('\u{1f}').next()?;
    match kind {
        "nd_artist" | "nd_album" | "nd_song" => music(ui, query, kind, id),
        "px_item" | "px_children" => {
            let read = crate::search_media::plex_read(query, ui.search_filter.plex_scope()?);
            let Load::Ready(items) = ui.plex.entries.get(&crate::plex::read_key(&read))? else {
                return None;
            };
            Art::poster(
                ui,
                items.iter().find(|i| i.id == id)?,
                crate::views_plex::thumb_address,
            )
        }
        "jf_item" | "jf_series" | "jf_season" => {
            let id = if kind == "jf_season" {
                value.split('\u{1f}').nth(1)?
            } else {
                id
            };
            let read =
                crate::search_media::jellyfin_read(query, ui.search_filter.jellyfin_scope()?);
            let Load::Ready(items) = ui.jf.entries.get(&crate::jellyfin::read_key(&read))? else {
                return None;
            };
            Art::poster(
                ui,
                items.iter().find(|i| i.id == id)?,
                crate::views_jellyfin::thumb_address,
            )
        }
        "im_album" => {
            let Load::Ready(albums) = &ui.immich.albums else {
                return None;
            };
            let asset = albums.iter().find(|a| a.id == id)?.thumb_id.as_deref()?;
            Some(square(crate::immich::cover_address(asset)))
        }
        "station" | "subwave_play" => {
            let stations = if kind == "station" {
                &ui.radio.stations
            } else {
                &ui.radio.subwave_stations
            };
            let station = stations.get(id.parse::<usize>().ok()?)?;
            Some(square((station.logo_key()?, station.favicon.clone())))
        }
        _ if kind.starts_with("abs_") => books(ui, query, key),
        _ => None,
    }
}

fn books(ui: &Ui, query: &str, key: &str) -> Option<Art> {
    let what = crate::audiobookshelf_select::cover_of_key(key).or_else(|| {
        let abs::AbsRead::Series(id) = abs::AbsRead::from_filter(key.strip_prefix("abs_list:")?)?
        else {
            return None;
        };
        let entry = ui
            .abs
            .entry(&abs::AbsRead::Search(query.to_owned()).key())?;
        let abs::AbsData::Found(found) = entry.data.as_ref()? else {
            return None;
        };
        let book = found
            .series
            .iter()
            .find(|s| s.id == id)?
            .first_book
            .as_deref()?;
        Some(format!("item:{book}"))
    })?;
    let address = abs::cover_address(&what);
    Some(if what.starts_with("author:") {
        Art::Portrait(components::portrait_key(ui, address))
    } else {
        square(address)
    })
}

fn music(ui: &Ui, query: &str, kind: &str, id: &str) -> Option<Art> {
    let found = match ui.nd.found(query) {
        Some(Load::Ready(page)) => Some(page),
        _ => None,
    };
    if kind == "nd_artist" {
        let picture = found.and_then(|page| {
            let artist = page.artists.iter().find(|a| a.id == id)?;
            crate::views_navidrome::artist_picture(ui, artist).or_else(|| {
                let cover = page
                    .albums
                    .iter()
                    .filter(|a| a.artist_id.as_deref() == Some(id))
                    .filter_map(|a| a.cover.as_deref())
                    .find(|s| !s.is_empty())?;
                components::portrait_key(ui, nd::cover_address(cover))
            })
        });
        return Some(Art::Portrait(picture));
    }
    let page = found?;
    let album = |id: &str| {
        page.albums
            .iter()
            .find(|a| a.id == id)
            .or_else(|| ui.nd.find_album(id))?
            .cover
            .as_deref()
    };
    let cover = if kind == "nd_song" {
        let song = page.songs.iter().find(|s| s.id == id)?;
        song.cover_art
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| album(song.links.album.as_deref()?))
    } else {
        album(id)
    }?;
    (!cover.is_empty()).then(|| square(nd::cover_address(cover)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use reborn_core::video_cast::{MediaItem, MediaKind};

    #[test]
    fn author_and_book_with_same_id_use_distinct_shapes_and_keys() {
        let ui = Ui::default();
        let m = AppModel::default();
        let author = Item::new(
            "Author",
            format!("abs_list:{}", abs::AbsRead::Author("x".into()).key()),
        );
        let book = Item::new(
            "Book",
            format!("abs_book:{}", abs::AbsRead::Book("x".into()).key()),
        );
        assert!(matches!(
            resolve(&ui, &m, &author),
            Some(Art::Portrait(None))
        ));
        assert!(ui
            .take_wanted_logos()
            .contains(&abs::cover_address("author:x")));
        assert!(matches!(resolve(&ui,&m,&book),
                Some(Art::Image{address,..}) if address==abs::cover_address("item:x")));
    }

    #[test]
    fn video_art_uses_the_returning_service_and_media_shape() {
        let mut ui = Ui::default();
        let mut m = AppModel::default();
        m.navigation.filter = "film".into();
        let movie = MediaItem {
            id: "1".into(),
            kind: Some(MediaKind::Movie),
            ..Default::default()
        };
        let episode = MediaItem {
            kind: Some(MediaKind::Episode),
            ..movie.clone()
        };
        let px = Item::new("Film", crate::pages::plex::media_key(&movie));
        let jf = Item::new("Film", crate::pages::jellyfin::media_key(&episode, None));
        ui.plex
            .entries
            .insert("search:film".into(), Load::Ready(vec![movie]));
        ui.jf
            .entries
            .insert("search:film".into(), Load::Ready(vec![episode]));
        assert!(matches!(resolve(&ui,&m,&px),
                Some(Art::Image{address,aspect:(2.,3.)})
                  if address==ui.scoped_poster(crate::views_plex::thumb_address("1",false))));
        assert!(matches!(resolve(&ui,&m,&jf),
                Some(Art::Image{address,aspect:(16.,9.)})
                  if address==ui.scoped_poster(crate::views_jellyfin::thumb_address("1",true))));
    }
}
