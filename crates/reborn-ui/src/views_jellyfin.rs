//! Jellyfin Cover View: the same look as Plex's (`views_plex::cover_list`), with posters
//! fetched from the Jellyfin server.
use crate::{canvas::Canvas, navidrome_browse::Load, Ui};
use reborn_core::video_cast::{MediaItem, RecentList};
use reborn_core::{AppModel, Track};

/// The cache key and address of an item's small Jellyfin poster: `jfw` for an episode,
/// whose picture is a 16:9 still, `jfs` for a 2:3 poster.
pub fn thumb_address(item_id: &str, wide: bool) -> (u64, String) {
    let prefix = crate::views_video_cast::POSTER_PREFIX;
    let kind = if wide { "jfw" } else { "jfs" };
    let address = format!("{prefix}{kind}:{item_id}");
    (reborn_core::logo_key(&address), address)
}

/// The media list on screen, when Cover or Grid View is on and the list holds posters.
fn cover_items<'a>(ui: &'a Ui, m: &AppModel) -> Option<&'a [MediaItem]> {
    if m.settings.jellyfin_view() == reborn_core::VideoView::List {
        return None;
    }
    let key = m.navigation.filter.split('\u{1f}').next()?;
    let posters = key.starts_with("lib:")
        || key.starts_with("series:")
        || key.starts_with("season:")
        || key == "continue"
        || RecentList::from_key(key).is_some();
    match ui.jf.entries.get(key) {
        Some(Load::Ready(items)) if posters && !items.is_empty() => Some(items),
        _ => None,
    }
}

/// Whether the Jellyfin list on screen is drawn as Cover or Grid View.
pub(crate) fn is_covers(ui: &Ui, m: &AppModel) -> bool {
    cover_items(ui, m).is_some()
}

pub fn covers(c: &mut Canvas, ui: &Ui, m: &AppModel, tracks: &[Track], interactive: bool) {
    let items = cover_items(ui, m);
    let view = m.settings.jellyfin_view();
    let screen = (tracks, interactive);
    crate::views_plex::media_list(c, ui, m, screen, (items, view), thumb_address);
}
