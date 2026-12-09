//! Paging of large Plex and Jellyfin library lists: the first page shows at once, later
//! pages are asked for as focus nears the loaded end, and a loaded list stays for the session.

use crate::navidrome_browse::Load;
use crate::{AppModel, Item};
use reborn_core::video_cast::MediaItem;
use std::collections::{HashMap, HashSet};

/// Most items a library list holds, however large the library.
const MAX_LIBRARY_ITEMS: usize = 20_000;
/// The next library page is asked for once focus comes this near the loaded end.
const PAGE_AHEAD: usize = 30;

/// Media lists and the items they hold, by list key and item id.
pub type Entries = HashMap<String, Load<Vec<MediaItem>>>;
pub type Items = HashMap<String, Load<MediaItem>>;

/// Where each paged library list stands.
#[derive(Default)]
pub struct Paging {
    /// A library list's total size on the server, by list key (`lib:<id>`).
    totals: HashMap<String, usize>,
    /// Library lists with a later page on its way.
    asked: HashSet<String>,
    /// Library lists whose later page failed: no more are asked for until retried.
    failed: HashSet<String>,
}

impl Paging {
    /// A page from item `start` arrived: the first replaces the list, a later one is
    /// appended when it follows on from what is loaded.
    pub fn apply(
        &mut self,
        (entries, items): (&mut Entries, &mut Items),
        key: String,
        start: usize,
        result: Result<(Vec<MediaItem>, Option<usize>), String>,
    ) {
        self.asked.remove(&key);
        let (page, total) = match result {
            Ok(got) => got,
            Err(why) if start == 0 => {
                entries.insert(key, Load::Failed(why));
                return;
            }
            Err(_) => {
                self.failed.insert(key);
                return;
            }
        };
        for item in &page {
            items.insert(item.id.clone(), Load::Ready(item.clone()));
        }
        let got = page.len();
        if start == 0 {
            entries.insert(key.clone(), Load::Ready(Vec::new()));
        }
        let Some(Load::Ready(list)) = entries.get_mut(&key) else {
            return;
        };
        if list.len() != start {
            return;
        }
        list.extend(page);
        let loaded = list.len();
        // No total, or an empty page: what is loaded is all there is.
        let total = match total {
            Some(t) if got > 0 => t.max(loaded),
            _ => loaded,
        };
        self.totals
            .insert(key.clone(), total.min(MAX_LIBRARY_ITEMS));
        self.failed.remove(&key);
    }

    /// The list's `(loaded, total)` while more of it is on the server.
    pub fn progress(&self, entries: &Entries, key: &str) -> Option<(usize, usize)> {
        let Some(Load::Ready(list)) = entries.get(key) else {
            return None;
        };
        let total = *self.totals.get(key)?;
        (list.len() < total).then_some((list.len(), total))
    }

    /// The library on screen and where its next page starts, when it has more on the server
    /// and focus is near its loaded end. Marks it asked for.
    pub fn next(&mut self, entries: &Entries, m: &AppModel) -> Option<(String, usize)> {
        let key = m.navigation.filter.split('\u{1f}').next()?;
        let library = key.strip_prefix("lib:")?;
        let (loaded, _) = self.progress(entries, key)?;
        if self.asked.contains(key)
            || self.failed.contains(key)
            || m.navigation.focus + PAGE_AHEAD < loaded
        {
            return None;
        }
        self.asked.insert(key.to_owned());
        Some((library.to_owned(), loaded))
    }

    /// A list asked for afresh starts over.
    pub fn restart(&mut self, key: &str) {
        self.asked.remove(key);
        self.failed.remove(key);
    }

    /// The listener chose "Couldn't Load More": ask again.
    pub fn retry(&mut self, key: &str) {
        self.failed.remove(key);
    }

    /// The row after a partly loaded list: "Loading More…" or "Couldn't Load More".
    pub fn more_row(&self, entries: &Entries, key: &str, row_key: &str) -> Option<Item> {
        let (loaded, total) = self.progress(entries, key)?;
        let label = if self.failed.contains(key) {
            "Couldn't Load More"
        } else {
            "Loading More…"
        };
        Some(Item::new(label, row_key).with_secondary(format!("{loaded} of {total}")))
    }
}
