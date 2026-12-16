//! Browsing an Audiobookshelf library: what the server answered for each page and the page's
//! state while the answer is on the way. What Select does on these pages is in
//! `audiobookshelf_select`.
pub use reborn_core::AbsRead;
use std::collections::{HashMap, HashSet};

pub use crate::audiobookshelf_stats::{AbsStatBook, AbsStatDay, AbsStats};

pub use crate::audiobookshelf_bookmarks::AbsBookmark;
pub use crate::audiobookshelf_downloads::{AbsDownloads, DownloadState};
pub use crate::navidrome_browse::{named, OFFLINE};

/// The first part of a cover's address in `Ui::take_wanted_logos`; the application fetches what
/// follows it (`item:ID` or `author:ID`) from the server.
pub const COVER_PREFIX: &str = "audiobookshelf:";

/// The thumbnail key and address of a cover (`what`: `item:ID` or `author:ID`).
pub fn cover_address(what: &str) -> (u64, String) {
    let address = format!("{COVER_PREFIX}{what}");
    (reborn_core::logo_key(&address), address)
}

/// How far the listener is in a book or an episode.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct AbsProgress {
    /// The server's id of this progress (what Remove from Continue Listening names).
    pub id: String,
    /// 0 to 100.
    pub percent: u8,
    /// Seconds into the whole book.
    pub seconds: u32,
    pub finished: bool,
    /// Taken off Continue Listening.
    pub hidden: bool,
    /// When the server last heard of it, milliseconds since the Unix epoch (0 when unknown).
    pub updated_ms: i64,
}

/// A book (or podcast) as a row shows it.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct AbsBook {
    /// For a collapsed Books row the title and ID belong to the series.
    /// Absent in earlier SQLite catalogs and in ordinary book records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub series_count: Option<u32>,
    #[serde(default)]
    pub author_id: String,
    #[serde(default)]
    pub series_id: String,
    /// Library item used for the cover, independent of the series navigation ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_book: Option<Box<str>>,
    pub id: String,
    pub title: String,
    pub author: String,
    pub narrator: String,
    /// The series it belongs to, and its place in it.
    pub series: String,
    pub sequence: String,
    pub seconds: u32,
    pub progress: Option<AbsProgress>,
    /// The book is whole on the player (set from the downloads as a page arrives).
    pub downloaded: bool,
    /// A podcast: its page lists episodes.
    pub podcast: bool,
    /// Episodes of a podcast.
    pub episodes: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AbsChapter {
    pub title: String,
    /// Seconds from the start of the book.
    pub start: u32,
    pub end: u32,
}

/// One book's page: what its header says and its chapters.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AbsBookPage {
    pub book: AbsBook,
    pub subtitle: String,
    pub author_id: Option<String>,
    pub series_id: Option<String>,
    pub chapters: Vec<AbsChapter>,
}

impl AbsBookPage {
    /// The chapter a place in the book falls in.
    pub fn chapter_at(&self, seconds: u32) -> Option<usize> {
        self.chapters
            .iter()
            .rposition(|c| c.start <= seconds)
            .filter(|_| !self.chapters.is_empty())
    }

    /// "Chapter 3 of 12 \u{b7} 45 %", "Finished", or nothing for a book not begun.
    pub fn progress_line(&self) -> String {
        let Some(progress) = &self.book.progress else {
            return String::new();
        };
        if progress.finished {
            return "Finished".to_owned();
        }
        let percent = format!("{} %", progress.percent);
        match self.chapter_at(progress.seconds) {
            Some(at) => format!(
                "Chapter {} of {} \u{b7} {percent}",
                at + 1,
                self.chapters.len()
            ),
            None => percent,
        }
    }
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct AbsAuthor {
    pub id: String,
    pub name: String,
    pub books: u32,
}

/// A narrator, as the server counts them: by name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AbsName {
    pub name: String,
    pub books: u32,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct AbsSeries {
    /// Library item used for the cover, independent of the series navigation ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_book: Option<Box<str>>,
    pub id: String,
    pub name: String,
    pub books: u32,
    pub seconds: u32,
}

/// A collection or a playlist in a list.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct AbsGroup {
    pub id: String,
    pub name: String,
    pub books: u32,
    pub seconds: u32,
    /// The ids of the books it holds (a playlist's episodes are not listed).
    pub members: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AbsEpisode {
    pub id: String,
    /// The podcast it belongs to.
    pub show_id: String,
    pub title: String,
    pub show: String,
    pub seconds: u32,
    /// Seconds since the Unix epoch.
    pub published: Option<i64>,
    pub progress: Option<AbsProgress>,
}

/// What a search found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AbsFound {
    pub books: Vec<AbsBook>,
    pub podcasts: Vec<AbsBook>,
    pub authors: Vec<AbsAuthor>,
    pub series: Vec<AbsSeries>,
    pub narrators: Vec<AbsName>,
    pub episodes: Vec<AbsEpisode>,
}

impl AbsFound {
    pub fn is_empty(&self) -> bool {
        self.books.is_empty()
            && self.podcasts.is_empty()
            && self.authors.is_empty()
            && self.series.is_empty()
            && self.narrators.is_empty()
            && self.episodes.is_empty()
    }
}

/// An author's page: their series, then their books.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AbsAuthorPage {
    pub series: Vec<AbsSeries>,
    pub books: Vec<AbsBook>,
}

/// What a read returned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AbsData {
    Books(Vec<AbsBook>),
    Authors(Vec<AbsAuthor>),
    Narrators(Vec<AbsName>),
    Series(Vec<AbsSeries>),
    Groups(Vec<AbsGroup>),
    Episodes(Vec<AbsEpisode>),
    Author(AbsAuthorPage),
    Book(Box<AbsBookPage>),
    Bookmarks(Vec<AbsBookmark>),
    Stats(AbsStats),
    Found(AbsFound),
}

impl AbsData {
    pub fn visit_books(&mut self, visit: &mut impl FnMut(&mut AbsBook)) {
        match self {
            AbsData::Books(books) => books
                .iter_mut()
                .filter(|b| b.series_count.is_none())
                .for_each(&mut *visit),
            AbsData::Author(page) => page.books.iter_mut().for_each(&mut *visit),
            AbsData::Book(page) => visit(&mut page.book),
            AbsData::Found(found) => {
                found.books.iter_mut().for_each(&mut *visit);
                found.podcasts.iter_mut().for_each(&mut *visit);
            }
            _ => {}
        }
    }
}

/// An answer from the server, ready to be shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AbsDelivered {
    pub read: AbsRead,
    pub data: AbsData,
    /// The server may hold more after this batch.
    pub more: bool,
    /// Where the next batch starts (the items the server sent so far).
    pub next: u32,
}

/// A library of the server as the browse pages list it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AbsLibrary {
    pub id: String,
    pub name: String,
    pub podcasts: bool,
}

/// One page: what is shown, or why not.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AbsEntry {
    /// First index and initial of each consecutive run in display order.
    pub(crate) letters: Vec<(usize, char)>,
    pub data: Option<AbsData>,
    /// Why the last request failed.
    pub error: Option<String>,
    /// The exact batch blocked by missing Wi-Fi, including a first page over cached data.
    offline_offset: Option<u32>,
    /// A further batch is on the way.
    pub asking: bool,
    /// The server may hold more after the items here.
    pub more: bool,
    /// Where the next batch starts.
    pub next: u32,
    /// When the page was last asked for or answered (the oldest pages are dropped first).
    stamp: u64,
}

/// Only the alphabetical Books list moves articles. Keep the original title
/// on the record for detail pages, playback and series navigation.
pub(crate) fn filed_title(title: &str) -> std::borrow::Cow<'_, str> {
    let title = title.trim();
    if let Some((article, rest)) = title.split_once(char::is_whitespace) {
        if ["A", "An", "The"]
            .iter()
            .any(|a| article.eq_ignore_ascii_case(a))
        {
            return format!("{}, {article}", rest.trim_start()).into();
        }
    }
    title.into()
}

impl AbsEntry {
    fn index_letters(&mut self, read: &AbsRead, start: usize) {
        use reborn_core::sort::{fold, sort_initial};
        use reborn_core::AbsSort;
        // Libraries differ on whether they ignore articles. Merge in display
        // order on delivery, never during scrolling or drawing.
        let by_title = matches!(
            read,
            AbsRead::Books {
                sort: AbsSort::Title,
                ..
            }
        );
        let start = if by_title {
            if let Some(AbsData::Books(books)) = &mut self.data {
                books
                    .sort_by_cached_key(|b| reborn_core::sort::natural_key(&filed_title(&b.title)));
            }
            0
        } else {
            start
        };
        if start == 0 {
            self.letters.clear();
        }
        let mut record = |i, label: &str| {
            let letter = sort_initial(&fold(label));
            if self.letters.last().is_none_or(|(_, last)| *last != letter) {
                self.letters.push((i, letter));
            }
        };
        match (read, &self.data) {
            (_, Some(AbsData::Books(books))) if by_title => {
                for (i, b) in books.iter().enumerate() {
                    record(i, &filed_title(&b.title));
                }
            }
            (AbsRead::Podcasts { .. }, Some(AbsData::Books(books))) => {
                for (i, b) in books.iter().enumerate().skip(start) {
                    record(i, &b.title);
                }
            }
            (_, Some(AbsData::Authors(rows))) => {
                for (i, r) in rows.iter().enumerate() {
                    record(i, &r.name);
                }
            }
            (_, Some(AbsData::Narrators(rows))) => {
                for (i, r) in rows.iter().enumerate() {
                    record(i, &r.name);
                }
            }
            (_, Some(AbsData::Series(rows))) => {
                for (i, r) in rows.iter().enumerate() {
                    record(i, &r.name);
                }
            }
            (_, Some(AbsData::Groups(rows))) => {
                for (i, r) in rows.iter().enumerate() {
                    record(i, &r.name);
                }
            }
            _ => {}
        }
    }
}

/// The most pages kept; a longer browse drops the ones touched longest ago.
const KEPT: usize = 32;

#[derive(Clone, Debug, Default)]
pub struct AbsBrowse {
    pub(crate) positions: crate::service_focus::Positions,
    pub saved_count: Option<usize>,
    pub playing_download: Option<String>,
    /// Startup or timeout of the current server book, shown on Now Playing.
    pub opening: Option<&'static str>,
    libraries: Vec<AbsLibrary>,
    chosen: Option<String>,
    entries: HashMap<String, AbsEntry>,
    stamp: u64,
    /// The words last typed in Search.
    pub query: String,
    /// The Bookmarks page lists the newest first instead of by place in the book.
    pub bookmarks_by_added: bool,
    /// The books on the player and the downloads under way.
    pub downloads: AbsDownloads,
    /// The podcasts (the server's ids) that download their new episodes by themselves.
    pub followed: HashSet<String>,
}

impl AbsBrowse {
    /// Everything forgotten (sign out).
    pub fn clear(&mut self) {
        *self = AbsBrowse::default();
    }

    /// Rebuild visible pages against the download index when connectivity changes.
    pub fn invalidate_pages(&mut self) {
        self.entries.clear();
    }

    /// The libraries the browse pages show; the pages are forgotten when the list changed.
    pub fn set_libraries(&mut self, libraries: Vec<AbsLibrary>) {
        if libraries != self.libraries {
            self.entries.clear();
            self.libraries = libraries;
        }
    }

    pub fn libraries(&self) -> &[AbsLibrary] {
        &self.libraries
    }

    /// The library the pages show: the one chosen, else the first.
    pub fn library(&self) -> Option<&AbsLibrary> {
        self.chosen
            .as_deref()
            .and_then(|id| self.libraries.iter().find(|l| l.id == id))
            .or_else(|| self.libraries.first())
    }

    /// Show another library; the pages of the old one are forgotten.
    pub fn choose(&mut self, id: &str) {
        if self.library().is_some_and(|l| l.id == id) || !self.libraries.iter().any(|l| l.id == id)
        {
            return;
        }
        self.chosen = Some(id.to_owned());
        self.entries.clear();
    }

    pub fn entry(&self, key: &str) -> Option<&AbsEntry> {
        self.entries.get(key)
    }

    /// The book with this id from whichever page holds it.
    pub fn find_book(&self, id: &str) -> Option<&AbsBook> {
        let page = self.book_page(id).map(|p| &p.book);
        self.entries
            .values()
            .filter_map(|e| match e.data.as_ref()? {
                AbsData::Books(books) => books
                    .iter()
                    .find(|b| b.series_count.is_none() && b.id == id),
                AbsData::Author(page) => page.books.iter().find(|b| b.id == id),
                AbsData::Found(found) => found.books.iter().find(|b| b.id == id),
                _ => None,
            })
            .chain(page)
            .max_by_key(|book| book.progress.as_ref().map(|p| p.updated_ms))
    }

    /// The bookmarks of a book, when its page was read.
    pub(crate) fn bookmarks_mut(&mut self, id: &str) -> Option<&mut Vec<AbsBookmark>> {
        let key = AbsRead::Bookmarks(id.to_owned()).key();
        match self.entries.get_mut(&key)?.data.as_mut()? {
            AbsData::Bookmarks(list) => Some(list),
            _ => None,
        }
    }

    /// The collections or playlists of a page that was read.
    pub(crate) fn groups_mut(&mut self, key: &str) -> Option<&mut Vec<AbsGroup>> {
        match self.entries.get_mut(key)?.data.as_mut()? {
            AbsData::Groups(groups) => Some(groups),
            _ => None,
        }
    }

    /// A page is forgotten: it is read again the next time it opens.
    pub(crate) fn forget_page(&mut self, key: &str) {
        self.entries.remove(key);
    }

    pub fn book_page(&self, id: &str) -> Option<&AbsBookPage> {
        match self
            .entries
            .get(&AbsRead::Book(id.to_owned()).key())?
            .data
            .as_ref()?
        {
            AbsData::Book(page) => Some(page),
            _ => None,
        }
    }

    fn touch(&mut self, key: &str) -> &mut AbsEntry {
        self.stamp += 1;
        if self.entries.len() >= KEPT && !self.entries.contains_key(key) {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.stamp)
                .map(|(k, _)| k.clone());
            if let Some(oldest) = oldest {
                self.entries.remove(&oldest);
            }
        }
        let entry = self.entries.entry(key.to_owned()).or_default();
        entry.stamp = self.stamp;
        entry
    }

    /// A request goes out: a page that is here stays while it is read again, and a further
    /// batch shows as loading.
    pub fn asking(&mut self, read: &AbsRead) {
        let entry = self.touch(&read.key());
        entry.error = None;
        entry.offline_offset = None;
        entry.asking = read.offset() > 0;
    }

    pub fn apply(&mut self, delivered: AbsDelivered) {
        let AbsDelivered {
            read,
            data,
            more,
            next,
        } = delivered;
        let offset = read.offset();
        let mut data = data;
        let mut mark = |book: &mut AbsBook| book.downloaded = self.downloads.ids.contains(&book.id);
        data.visit_books(&mut mark);
        let entry = self.touch(&read.key());
        entry.asking = false;
        entry.error = None;
        entry.offline_offset = None;
        entry.more = more;
        entry.next = next;
        let mut start = 0;
        match (data, entry.data.as_mut()) {
            (AbsData::Books(new), Some(AbsData::Books(old))) if offset > 0 => {
                start = old.len();
                let mut seen: HashSet<_> = old
                    .iter()
                    .map(|b| (b.series_count.is_some(), b.id.as_str()))
                    .collect();
                let keep: Vec<_> = new
                    .iter()
                    .map(|b| seen.insert((b.series_count.is_some(), b.id.as_str())))
                    .collect();
                old.extend(
                    new.into_iter()
                        .zip(keep)
                        .filter_map(|(book, fresh)| fresh.then_some(book)),
                );
            }
            (data, _) => entry.data = Some(data),
        }
        entry.index_letters(&read, start);
    }

    /// The downloads changed: the pages say which books are on the player. Whether it changed.
    pub fn set_downloads(&mut self, downloads: AbsDownloads) -> bool {
        if downloads == self.downloads {
            return false;
        }
        let changed = self.downloads.ids != downloads.ids;
        self.downloads = downloads;
        if changed {
            self.mark_downloaded();
        }
        true
    }

    fn mark_downloaded(&mut self) {
        let ids = self.downloads.ids.clone();
        self.each_book(|_| true, |book| book.downloaded = ids.contains(&book.id));
    }

    /// Keep playable rows on screen while waiting to refresh after reconnecting.
    pub fn refresh_on_connect(&mut self, read: &AbsRead) {
        self.touch(&read.key()).offline_offset = Some(read.offset());
    }

    /// A request failed: the page shows `why`.
    pub fn fail(&mut self, read: &AbsRead, why: String) {
        let entry = self.touch(&read.key());
        entry.asking = false;
        entry.offline_offset = (why == OFFLINE).then(|| read.offset());
        entry.error = Some(why);
    }

    /// Only resume the visible page. Asking clears its offline marker before dispatch.
    pub(crate) fn resume(&mut self, read: AbsRead) -> Option<(String, AbsRead)> {
        let offset = self.entry(&read.key())?.offline_offset?;
        let library = self.library()?.id.clone();
        let read = read.at(offset);
        self.asking(&read);
        Some((library, read))
    }

    /// Change every book `is` picks, wherever the pages hold it.
    fn each_book(&mut self, is: impl Fn(&AbsBook) -> bool, mut change: impl FnMut(&mut AbsBook)) {
        let mut visit = |book: &mut AbsBook| {
            if is(book) {
                change(book);
            }
        };
        for entry in self.entries.values_mut() {
            if let Some(data) = &mut entry.data {
                data.visit_books(&mut visit);
            }
        }
    }

    /// The listener marked a book finished, or not: the pages say so at once.
    pub fn set_finished(&mut self, id: &str, finished: bool) {
        self.each_book(
            |book| book.id == id,
            |book| {
                let seconds = book.seconds;
                let progress = book.progress.get_or_insert_with(|| AbsProgress {
                    id: book.id.clone(),
                    ..AbsProgress::default()
                });
                progress.finished = finished;
                if finished {
                    progress.percent = 100;
                    progress.seconds = seconds;
                } else if progress.percent >= 100 {
                    progress.percent = 0;
                    progress.seconds = 0;
                }
            },
        );
    }

    /// The listener took a book off Continue Listening: the shelf drops it, and the pages that
    /// show the book know it is off.
    pub fn forget_continue(&mut self, progress_id: &str) {
        let shelf = AbsRead::Shelf(CONTINUE_LISTENING.into()).key();
        if let Some(AbsData::Books(books)) =
            self.entries.get_mut(&shelf).and_then(|e| e.data.as_mut())
        {
            books.retain(|b| b.progress.as_ref().is_none_or(|p| p.id != progress_id));
        }
        self.each_book(
            |book| book.progress.as_ref().is_some_and(|p| p.id == progress_id),
            |book| {
                if let Some(progress) = book.progress.as_mut() {
                    progress.hidden = true;
                }
            },
        );
    }

    /// Change every episode `is` picks, wherever the pages hold it.
    pub(crate) fn each_episode(
        &mut self,
        is: impl Fn(&AbsEpisode) -> bool,
        mut change: impl FnMut(&mut AbsEpisode),
    ) {
        let mut visit = |episode: &mut AbsEpisode| {
            if is(episode) {
                change(episode);
            }
        };
        for entry in self.entries.values_mut() {
            match entry.data.as_mut() {
                Some(AbsData::Episodes(list)) => list.iter_mut().for_each(&mut visit),
                Some(AbsData::Found(found)) => found.episodes.iter_mut().for_each(&mut visit),
                _ => {}
            }
        }
    }

    /// The episode of a show from whichever page holds it.
    pub(crate) fn find_episode(&self, show: &str, id: &str) -> Option<&AbsEpisode> {
        self.entries.values().find_map(|e| {
            match e.data.as_ref()? {
                AbsData::Episodes(list) => list.iter(),
                AbsData::Found(found) => found.episodes.iter(),
                _ => [].iter(),
            }
            .find(|ep| ep.id == id && ep.show_id == show)
        })
    }
}

/// The shelf of books being listened to.
pub const CONTINUE_LISTENING: &str = "continue-listening";

/// "12 h 5 min", "9 h", "45 min", "30 s"; nothing for no length.
pub fn hours(seconds: u32) -> String {
    match seconds {
        0 => String::new(),
        1..=59 => format!("{seconds} s"),
        _ => {
            let min = seconds.div_ceil(60);
            if min >= 60 && min.is_multiple_of(60) {
                format!("{} h", min / 60)
            } else if min >= 60 {
                format!("{} h {} min", min / 60, min % 60)
            } else {
                format!("{min} min")
            }
        }
    }
}

/// "m:ss" or "h:mm:ss" of a place in a book.
pub fn clock(seconds: u32) -> String {
    let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// "2026-12-08" of a moment given in seconds since the Unix epoch (UTC).
pub fn date_text(seconds: i64) -> String {
    let days = seconds.div_euclid(86_400);
    // Civil date from a day count (proleptic Gregorian).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}
