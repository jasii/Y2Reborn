//! What Select does on the Audiobookshelf browse pages, their menus, search and paging.
use crate::audiobookshelf_browse::{
    named, AbsBook, AbsData, AbsEntry, AbsProgress, AbsRead, DownloadState, CONTINUE_LISTENING,
    OFFLINE,
};
use crate::*;
use reborn_core::{audiobookshelf_play, AbsSort, AudiobookshelfRequest as Request, BookStart};

pub(crate) fn is_abs_screen(screen: Screen) -> bool {
    matches!(
        screen,
        Screen::AudiobookshelfRoot
            | Screen::AudiobookshelfList
            | Screen::AudiobookshelfBook
            | Screen::AudiobookshelfChapters
            | Screen::AudiobookshelfSearch
    )
}

/// The filter of a row key that opens a page (`abs_list:FILTER`, `abs_book:FILTER`).
pub(crate) fn opened<'a>(key: &'a str, prefix: &str) -> Option<&'a str> {
    key.strip_prefix(prefix)
}

/// The id of the book a page or row filter names.
fn book_id(filter: &str) -> Option<String> {
    match AbsRead::from_filter(filter)? {
        AbsRead::Book(id) => Some(id),
        _ => None,
    }
}

/// A book row's key.
pub(crate) fn book_key(book: &AbsBook) -> String {
    let read = if book.podcast {
        AbsRead::Podcast(book.id.clone())
    } else {
        AbsRead::Book(book.id.clone())
    };
    let prefix = if book.podcast {
        "abs_list:"
    } else {
        "abs_book:"
    };
    format!("{prefix}{}", named(&read.key(), &book.title))
}

impl Ui {
    /// The read that fills the Audiobookshelf page on screen; none for pages that need no server.
    pub fn abs_read(&self, m: &AppModel) -> Option<AbsRead> {
        let filter = m.navigation.filter.as_str();
        match m.screen {
            Screen::AudiobookshelfList
            | Screen::AudiobookshelfBook
            | Screen::AudiobookshelfChapters => {
                Self::abs_picker_read(filter).or_else(|| AbsRead::from_filter(filter))
            }
            Screen::AudiobookshelfSearch => Some(AbsRead::Search(filter.to_owned())),
            _ => None,
        }
    }

    /// Resume an offline page on connection or when returning from Wi-Fi settings.
    pub fn abs_resume_online(&mut self, m: &AppModel) -> Option<(String, AbsRead)> {
        let read = self.abs_read(m)?;
        if self.abs.entry(&read.key()).is_none() {
            let library = self.abs.library()?.id.clone();
            self.abs.asking(&read);
            return Some((library, read));
        }
        if !self.abs_online() {
            return None;
        }
        self.abs.resume(read)
    }

    /// Ask for a read and note that the page waits for it.
    pub(crate) fn abs_ask(&mut self, read: AbsRead) -> Effect {
        let Some(library) = self.abs.library().map(|l| l.id.clone()) else {
            return Effect::None;
        };
        self.abs.asking(&read);
        Effect::Audiobookshelf(Request::Browse { library, read })
    }

    /// Open a page and read what it shows.
    fn abs_open(&mut self, m: &mut AppModel, screen: Screen, filter: &str) -> Effect {
        Self::go(m, screen, filter);
        match self.abs_read(m) {
            Some(read) => self.abs_ask(read),
            None => Effect::None,
        }
    }

    pub(crate) fn abs_go_book(&mut self, m: &mut AppModel) -> Effect {
        let Some((book, _)) = m.book_part() else {
            return Effect::None;
        };
        let Some(item) =
            audiobookshelf_play::item_of_key(&book.key).or(self.abs.playing_download.as_deref())
        else {
            return Effect::None;
        };
        let (id, episode) = reborn_core::audiobookshelf_episode::split_item(item);
        let (screen, read) = if episode.is_some() {
            (Screen::AudiobookshelfList, AbsRead::Podcast(id.to_owned()))
        } else {
            (Screen::AudiobookshelfBook, AbsRead::Book(id.to_owned()))
        };
        let filter = named(&read.key(), &book.title);
        self.abs_open(m, screen, &filter)
    }

    /// Select on an Audiobookshelf page.
    pub(crate) fn abs_select(&mut self, m: &mut AppModel, key: &str) -> Effect {
        match key {
            "abs_libraries" => Self::go(m, Screen::AudiobookshelfList, "libraries"),
            "abs_search" | "abs_search_again" => {
                let typed = if key == "abs_search_again" {
                    m.navigation.filter.clone()
                } else {
                    String::new()
                };
                self.keyboard = Some(keyboard::Keyboard::new(
                    keyboard::Purpose::AudiobookshelfSearch,
                    typed,
                ));
            }
            "abs_sorts" => {
                let sort = crate::app_menus::book_sort(self, m);
                let read = AbsRead::Books {
                    sort,
                    collapse_series: self.audiobookshelf.collapse_series,
                    offset: 0,
                };
                return self.abs_open(m, Screen::AudiobookshelfList, &named(&read.key(), "Books"));
            }
            "abs_retry" | "abs_more_retry" => {
                let read = match self.abs_next_batch(m) {
                    Some(read) if key == "abs_more_retry" => Some(read),
                    _ => self.abs_read(m),
                };
                if let Some(read) = read {
                    return self.abs_ask(read);
                }
            }
            "abs_wifi" => Self::go(m, Screen::Wifi, ""),
            "abs_settings" => Self::go(m, Screen::Audiobookshelf, ""),
            "abs_chapters" => {
                let filter = m.navigation.filter.clone();
                Self::go(m, Screen::AudiobookshelfChapters, filter);
            }
            "abs_finish" | "abs_unfinish" => {
                return self.abs_set_finished(m, None, key == "abs_finish")
            }
            "abs_hide" => return self.abs_hide(m, None),
            "abs_download" | "abs_undownload" => {
                return self.abs_download(m, None, key == "abs_download")
            }
            "abs_cancel_downloads" => return Effect::Audiobookshelf(Request::CancelDownloads),
            "abs_play" => return self.abs_play(m, None, BookStart::Resume),
            "abs_restart" => return self.abs_play(m, None, BookStart::Beginning),
            _ => {
                if let Some(effect) = self.abs_bookmark_select(m, key) {
                    return effect;
                }
                if let Some(effect) = self.abs_episode_select(m, key) {
                    return effect;
                }
                if let Some(effect) = self.abs_list_select(m, key) {
                    return effect;
                }
                let chapter = key
                    .strip_prefix("abs_chapter:")
                    .and_then(|n| n.parse::<usize>().ok());
                return match chapter {
                    Some(n) => self.abs_play(m, None, BookStart::Chapter(n)),
                    None => self.abs_open_item(m, key),
                };
            }
        }
        Effect::None
    }

    /// Select on a row that opens something.
    fn abs_open_item(&mut self, m: &mut AppModel, key: &str) -> Effect {
        if let Some(id) = key.strip_prefix("abs_pick:") {
            self.abs.choose(id);
            Self::back(m);
            return Effect::None;
        }
        if let Some(filter) = opened(key, "abs_list:") {
            return self.abs_open(m, Screen::AudiobookshelfList, filter);
        }
        if let Some(filter) = opened(key, "abs_book:") {
            return self.abs_open(m, Screen::AudiobookshelfBook, filter);
        }
        Effect::None
    }

    /// Mark a book finished or not: the pages change now, the server is told. `row`: the book
    /// of a menu's row; else the book page on screen.
    fn abs_set_finished(&mut self, m: &mut AppModel, row: Option<&str>, finished: bool) -> Effect {
        let id = row
            .and_then(book_id_of_key)
            .or_else(|| book_id(&m.navigation.filter));
        let Some(item) = id else {
            return Effect::None;
        };
        self.abs.set_finished(&item, finished);
        Effect::Audiobookshelf(Request::SetFinished { item, finished })
    }

    /// Play a book from the server: the player takes it from here (`Effect::PlayBook` with the
    /// book's key). `row`: the book of a menu's row; else the book page on screen.
    pub(crate) fn abs_play(
        &mut self,
        m: &mut AppModel,
        row: Option<&str>,
        start: BookStart,
    ) -> Effect {
        let id = row
            .and_then(book_id_of_key)
            .or_else(|| book_id(&m.navigation.filter));
        let Some(item) = id else {
            return Effect::None;
        };
        // A book on the player plays without the network.
        let on_player = self.abs.downloads.state(&item) == DownloadState::Done;
        if !on_player && !self.abs_online() {
            self.flash(OFFLINE);
            return Effect::None;
        }
        // Retain the playlist or collection through a book's detail and chapter pages.
        let list_filter = if m.screen == Screen::AudiobookshelfList {
            Some(&m.navigation.filter)
        } else {
            m.navigation
                .history
                .iter()
                .rev()
                .find(|f| {
                    !matches!(
                        f.screen,
                        Screen::AudiobookshelfBook | Screen::AudiobookshelfChapters
                    )
                })
                .filter(|f| f.screen == Screen::AudiobookshelfList)
                .map(|f| &f.filter)
        };
        let list = list_filter
            .and_then(|filter| AbsRead::from_filter(filter))
            .and_then(|r| crate::audiobookshelf_lists::list_of(&r));
        Self::go(m, Screen::NowPlaying, "");
        if let Some(list) = list {
            return Effect::Audiobookshelf(Request::PlayFrom { list, item, start });
        }
        Effect::PlayBook(audiobookshelf_play::book_key(&item), start)
    }

    /// Download a book, or take it (or its waiting download) off the player.
    fn abs_download(&mut self, m: &mut AppModel, row: Option<&str>, download: bool) -> Effect {
        let id = row
            .and_then(book_id_of_key)
            .or_else(|| book_id(&m.navigation.filter));
        let Some(item) = id else {
            return Effect::None;
        };
        if !download {
            return Effect::Audiobookshelf(Request::RemoveDownload { item });
        }
        let title = self
            .abs
            .find_book(&item)
            .map(|b| b.title.clone())
            .unwrap_or_default();
        Effect::Audiobookshelf(Request::Download { item, title })
    }

    /// Take a book off Continue Listening.
    fn abs_hide(&mut self, m: &mut AppModel, row: Option<&str>) -> Effect {
        let id = row
            .and_then(book_id_of_key)
            .or_else(|| book_id(&m.navigation.filter));
        let progress = id
            .and_then(|id| self.abs.find_book(&id))
            .and_then(|b| b.progress.as_ref())
            .map(|p| p.id.clone());
        let Some(progress) = progress else {
            return Effect::None;
        };
        self.abs.forget_continue(&progress);
        Effect::Audiobookshelf(Request::HideFromContinue { progress })
    }

    /// The menu of a book row: Continue or Play, Start Over, Mark Finished and Remove from
    /// Continue Listening. The actions that download, bookmark and add to a playlist come with
    /// their own steps.
    pub(crate) fn abs_context_rows(&self, key: &str) -> Vec<Item> {
        if key.starts_with("abs_bookmark:") {
            return crate::audiobookshelf_bookmarks::menu_rows();
        }
        if key.starts_with(crate::audiobookshelf_episodes::ROW) {
            return self.abs_episode_rows(key);
        }
        let Some(book) = book_id_of_key(key).and_then(|id| self.abs.find_book(&id)) else {
            return Vec::new();
        };
        let mut rows = play_rows(book);
        if !book.podcast {
            rows.push(Item::new("Chapters", "abs_chapters"));
            rows.push(Item::new("Sleep Timer", "abs_sleep"));
        }
        rows.extend(download_rows(self, book));
        let finished = book.progress.as_ref().is_some_and(|p| p.finished);
        rows.push(if finished {
            Item::new("Mark Not Finished", "abs_unfinish")
        } else {
            Item::new("Mark Finished", "abs_finish")
        });
        if on_continue_listening(book.progress.as_ref()) {
            rows.push(Item::new("Remove from Continue Listening", "abs_hide"));
        }
        rows
    }

    /// A choice of a book row's menu.
    pub(crate) fn abs_context_action(
        &mut self,
        m: &mut AppModel,
        key: &str,
        choice: &str,
    ) -> Effect {
        Self::close_modal(m);
        if let Some(effect) = self.abs_bookmark_action(m, key, choice) {
            return effect;
        }
        if let Some(effect) = self.abs_episode_action(m, key, choice) {
            return effect;
        }
        match choice {
            "abs_chapters" => opened(key, "abs_book:").map_or(Effect::None, |filter| {
                self.abs_open(m, Screen::AudiobookshelfChapters, filter)
            }),
            "abs_sleep" => {
                Self::open_sleep_timer(m);
                Effect::None
            }
            "abs_finish" | "abs_unfinish" => {
                self.abs_set_finished(m, Some(key), choice == "abs_finish")
            }
            "abs_hide" => self.abs_hide(m, Some(key)),
            "abs_download" | "abs_undownload" => {
                self.abs_download(m, Some(key), choice == "abs_download")
            }
            "abs_play" => self.abs_play(m, Some(key), BookStart::Resume),
            "abs_restart" => self.abs_play(m, Some(key), BookStart::Beginning),
            _ => Effect::None,
        }
    }

    /// The words of the Search keyboard were typed: search for them.
    pub(crate) fn abs_search(&mut self, m: &mut AppModel, query: String) -> Effect {
        self.keyboard = None;
        let query = query.trim();
        // A search from a results page replaces it.
        if m.screen == Screen::AudiobookshelfSearch {
            Self::back(m);
        }
        if query.is_empty() {
            return Effect::None;
        }
        self.abs_open(m, Screen::AudiobookshelfSearch, query)
    }

    /// The next batch of the list on screen, if it is one that is paged and was read.
    fn abs_next_batch(&self, m: &AppModel) -> Option<AbsRead> {
        if m.screen != Screen::AudiobookshelfList {
            return None;
        }
        let read = self.abs_read(m)?;
        let entry = self.abs.entry(&read.key())?;
        let paged = matches!(read, AbsRead::Books { .. } | AbsRead::Podcasts { .. });
        (paged && entry.data.is_some()).then(|| read.at(entry.next))
    }

    /// As the listener scrolls a long list towards its end, the next batch is asked for.
    pub(crate) fn abs_paging(&mut self, m: &AppModel) -> Option<Effect> {
        let read = self.abs_next_batch(m)?;
        let entry = self.abs.entry(&read.key())?;
        let near_end = m.navigation.focus + 10 >= entry_len(entry);
        if !entry.more || entry.asking || entry.error.is_some() || !near_end {
            return None;
        }
        Some(self.abs_ask(read))
    }

    /// Whether the list on screen reads A to Z (its rows have letters).
    pub(crate) fn abs_lettered(m: &AppModel) -> bool {
        m.screen == Screen::AudiobookshelfList
            && matches!(
                AbsRead::from_filter(&m.navigation.filter),
                Some(
                    AbsRead::Books {
                        sort: AbsSort::Title,
                        ..
                    } | AbsRead::Podcasts { .. }
                        | AbsRead::Authors
                        | AbsRead::Narrators
                        | AbsRead::SeriesList
                        | AbsRead::Collections
                )
            )
    }

    /// The letter row `index` of the list on screen files under.
    pub(crate) fn abs_letter(&self, m: &AppModel, index: usize) -> Option<char> {
        if !Self::abs_lettered(m) {
            return None;
        }
        let list = self.abs_rows(m)?;
        let letters = list.letters;
        if index >= list.count {
            return None;
        }
        let after = letters.partition_point(|(start, _)| *start <= index);
        Some(letters.get(after.checked_sub(1)?)?.1)
    }

    /// Jump between runs without rebuilding the list on every wheel turn.
    pub(crate) fn abs_letter_step(&self, m: &AppModel, forward: bool) -> Option<usize> {
        if !Self::abs_lettered(m) {
            return None;
        }
        let list = self.abs_rows(m)?;
        let letters = list.letters;
        let last = list.count.checked_sub(1)?;
        let from = m.navigation.focus.min(last);
        let after = letters.partition_point(|(start, _)| *start <= from);
        let here = after.checked_sub(1)?;
        if forward {
            return Some(letters.get(after).map_or(last, |r| r.0));
        }
        let first = letters[here].0;
        Some(if first == from {
            letters[here.saturating_sub(1)].0
        } else {
            first
        })
    }
}

/// The id of the book a row key names (`abs_book:book:ID\u{1f}Title`).
pub(crate) fn book_id_of_key(key: &str) -> Option<String> {
    book_id(key.strip_prefix("abs_book:")?)
}

/// Play, or Continue for a book begun and not finished, and Start Over for a book begun. A
/// podcast has its episodes to play instead.
pub(crate) fn play_rows(book: &AbsBook) -> Vec<Item> {
    if book.podcast {
        return Vec::new();
    }
    let progress = book.progress.as_ref();
    let begun = progress.is_some_and(|p| p.percent > 0 || p.seconds > 0 || p.finished);
    let finished = progress.is_some_and(|p| p.finished);
    let mut rows = vec![Item::new(
        if begun && !finished {
            "Continue"
        } else {
            "Play"
        },
        "abs_play",
    )];
    if begun {
        rows.push(Item::new("Start Over", "abs_restart"));
    }
    rows
}

/// Download, or Remove Download for a book on the player, or Cancel Download for one on its way.
/// A podcast downloads by its episodes.
pub(crate) fn download_rows(ui: &Ui, book: &AbsBook) -> Vec<Item> {
    if book.podcast {
        return Vec::new();
    }
    vec![match ui.abs.downloads.state(&book.id) {
        DownloadState::None => Item::new("Download", "abs_download"),
        DownloadState::Waiting => {
            Item::new("Cancel Download", "abs_undownload").with_secondary("Waiting")
        }
        DownloadState::Running(percent) => {
            Item::new("Cancel Download", "abs_undownload").with_secondary(format!("{percent} %"))
        }
        DownloadState::Done => Item::new("Remove Download", "abs_undownload"),
    }]
}

/// A book with progress that Continue Listening still shows.
pub(crate) fn on_continue_listening(progress: Option<&AbsProgress>) -> bool {
    progress.is_some_and(|p| !p.hidden && !p.finished && p.percent > 0)
}

fn entry_len(entry: &AbsEntry) -> usize {
    match &entry.data {
        Some(AbsData::Books(books)) => books.len(),
        _ => 0,
    }
}

/// The shelf of books being listened to, as a list's filter.
pub(crate) fn continue_listening_filter() -> String {
    named(
        &AbsRead::Shelf(CONTINUE_LISTENING.into()).key(),
        "Continue Listening",
    )
}

/// The cover a row shows, as the application fetches it: `item:ID` for a book or a podcast,
/// `author:ID` for an author.
pub(crate) fn cover_of_key(key: &str) -> Option<String> {
    if let Some(item) = key.strip_prefix(crate::audiobookshelf_episodes::ROW) {
        let (show, _) = reborn_core::audiobookshelf_episode::split_item(item);
        return Some(format!("item:{show}"));
    }
    if let Some(filter) = key.strip_prefix("abs_book:") {
        return book_id(filter).map(|id| format!("item:{id}"));
    }
    match AbsRead::from_filter(key.strip_prefix("abs_list:")?)? {
        AbsRead::Podcast(id) => Some(format!("item:{id}")),
        AbsRead::Author(id) => Some(format!("author:{id}")),
        _ => None,
    }
}

/// The title of an Audiobookshelf list, book or chapter page: the name its filter carries, else
/// what the list is.
pub(crate) fn title(m: &AppModel) -> String {
    let filter = m.navigation.filter.as_str();
    let name = filter.split_once('\u{1f}').map_or("", |(_, name)| name);
    if m.screen == Screen::AudiobookshelfChapters {
        return "Chapters".into();
    }
    if !name.is_empty() {
        return name.to_owned();
    }
    match AbsRead::from_filter(filter) {
        _ if crate::audiobookshelf_lists::addto(filter).is_some() => "Add to List".into(),
        _ if filter == "libraries" => "Library".into(),
        _ if filter == "sorts" => "Books".into(),
        Some(AbsRead::Books { sort, .. }) => format!("Books by {}", sort.label()),
        Some(AbsRead::Podcasts { .. }) => "Podcasts".into(),
        Some(AbsRead::Authors) => "Authors".into(),
        Some(AbsRead::Narrators) => "Narrators".into(),
        Some(AbsRead::SeriesList) => "Series".into(),
        Some(AbsRead::Collections) => "Collections".into(),
        Some(AbsRead::Playlists) => "Playlists".into(),
        Some(AbsRead::Episodes) => "Latest Episodes".into(),
        Some(AbsRead::Stats) => "Stats".into(),
        Some(AbsRead::Downloaded) => "Downloaded".into(),
        _ => "Audiobookshelf".into(),
    }
}
