//! Indexed service lists. Keep the full scroll extent, format only requested rows.
use super::*;
use crate::navidrome_browse::Load;
use reborn_core::video_cast::PLEX_SERVERS_ROW;

pub(crate) struct Window<'a> {
    count: usize,
    row: Box<dyn Fn(usize) -> Item + 'a>,
    tail: Option<Item>,
}

impl<'a> Window<'a> {
    pub(crate) fn new(count: usize, row: impl Fn(usize) -> Item + 'a) -> Option<Self> {
        (count != 0).then(|| Self {
            count,
            row: Box::new(row),
            tail: None,
        })
    }

    pub(crate) fn with_tail(mut self, tail: Option<Item>) -> Self {
        self.tail = tail;
        self
    }

    pub(crate) fn len(&self) -> usize {
        self.count + usize::from(self.tail.is_some())
    }

    pub(crate) fn selectable(&self) -> usize {
        self.count + usize::from(self.tail.as_ref().is_some_and(|row| row.enabled))
    }

    pub(crate) fn get(&self, i: usize) -> Option<Item> {
        if i == self.count {
            return self.tail.clone();
        }
        (i < self.count).then(|| (self.row)(i))
    }

    pub(crate) fn range(&self, from: usize, n: usize) -> impl Iterator<Item = (usize, Item)> + '_ {
        (from..from.saturating_add(n).min(self.len())).filter_map(|i| Some((i, self.get(i)?)))
    }
}

impl Ui {
    pub(crate) fn window<'a>(&'a self, m: &'a AppModel) -> Option<Window<'a>> {
        let (entries, paging, more) = match m.screen {
            Screen::SpotifyList => return self.spotify_window(m),
            Screen::ImmichList => return immich::window(self, m),
            Screen::PlexList => (&self.plex.entries, &self.plex.pages, "px_more"),
            Screen::JellyfinList => (&self.jf.entries, &self.jf.pages, "jf_more"),
            _ => return navidrome::window(self, m),
        };
        let key = m.navigation.filter.split('\u{1f}').next()?;
        if m.screen == Screen::PlexList && key == PLEX_SERVERS_ROW {
            return None;
        }
        let Load::Ready(items) = entries.get(key)? else {
            return None;
        };
        let series = key.strip_prefix("series:");
        let rows = Window::new(items.len(), move |i| match m.screen {
            Screen::PlexList => plex::media_row(&items[i]),
            _ => jellyfin::media_row(&items[i], series),
        })?;
        Some(rows.with_tail(paging.more_row(entries, key, more)))
    }
}

/// Run boundaries in server order. Keep only the first row of each letter.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Letters {
    runs: Vec<(usize, char)>,
    count: usize,
}

impl Letters {
    pub(crate) fn extend<'a>(
        &mut self,
        start: usize,
        screen: Screen,
        labels: impl Iterator<Item = &'a str>,
    ) {
        self.extend_initials(start, labels.map(|label| crate::initial(label, screen)));
    }
    pub(crate) fn extend_initials(&mut self, start: usize, letters: impl Iterator<Item = char>) {
        if start == 0 {
            self.runs.clear();
            self.count = 0;
        }
        for letter in letters {
            if self.runs.last().is_none_or(|r| r.1 != letter) {
                self.runs.push((self.count, letter));
            }
            self.count += 1;
        }
    }

    pub(crate) fn letter(&self, index: usize) -> Option<char> {
        if index >= self.count {
            return None;
        }
        let after = self.runs.partition_point(|r| r.0 <= index);
        Some(self.runs.get(after.checked_sub(1)?)?.1)
    }

    pub(crate) fn step(&self, from: usize, forward: bool) -> Option<usize> {
        let last = self.count.checked_sub(1)?;
        let after = self.runs.partition_point(|r| r.0 <= from);
        let here = after.checked_sub(1)?;
        if forward {
            return Some(self.runs.get(after).map_or(last, |r| r.0));
        }
        let first = self.runs[here].0;
        Some(if first == from {
            self.runs[here.saturating_sub(1)].0
        } else {
            first
        })
    }
}

impl Ui {
    pub(crate) fn video_library(m: &AppModel) -> bool {
        matches!(m.screen, Screen::PlexList | Screen::JellyfinList)
            && m.navigation.filter.starts_with("lib:")
    }

    pub(crate) fn video_letters(&self, m: &AppModel) -> Option<&Letters> {
        let key = m.navigation.filter.split('\u{1f}').next()?;
        match m.screen {
            Screen::PlexList => self.plex.pages.letters.get(key),
            Screen::JellyfinList => self.jf.pages.letters.get(key),
            _ => None,
        }
    }
}
