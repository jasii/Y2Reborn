//! Audiobookshelf bookmarks: Add Bookmark in Now Playing's menu, a book's Bookmarks page with
//! jump, rename and delete, and the sort of that page. The server's side (and the queue of
//! bookmarks made without Wi-Fi) is the application's; here the pages change at once and a
//! request tells the application.
use crate::audiobookshelf_browse::{clock, named, AbsBook, AbsData, AbsRead, OFFLINE};
use crate::keyboard::{Keyboard, Purpose};
use crate::*;
use reborn_core::{audiobookshelf_play, AudiobookshelfRequest as Request, BookStart};

/// The most characters of a bookmark's title.
pub const TITLE_MAX: usize = 60;

/// Row keys: a bookmark of the page, the sort switch.
const ROW: &str = "abs_bookmark:";
const SORT: &str = "abs_bookmark_sort";

/// One bookmark of a book.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AbsBookmark {
    /// Whole seconds into the book; the server keeps one bookmark per second.
    pub time: u32,
    pub title: String,
    /// Milliseconds since the Unix epoch.
    pub created: i64,
    /// Made on the player and not yet sent to the server.
    pub waiting: bool,
}

/// How the Bookmarks page orders its rows.
fn sorted(bookmarks: &[AbsBookmark], by_added: bool) -> Vec<&AbsBookmark> {
    let mut list: Vec<&AbsBookmark> = bookmarks.iter().collect();
    if by_added {
        list.sort_by_key(|b| (std::cmp::Reverse(b.created), b.time));
    } else {
        list.sort_by_key(|b| b.time);
    }
    list
}

/// The default title of a bookmark made at `seconds`: the chapter's name and the time.
pub fn default_title(chapter: &str, seconds: u32) -> String {
    let title = if chapter.trim().is_empty() {
        clock(seconds)
    } else {
        format!("{} {}", chapter.trim(), clock(seconds))
    };
    title.chars().take(TITLE_MAX).collect()
}

/// The Bookmarks row of a book's page; a podcast has none.
pub(crate) fn page_row(ui: &Ui, book: &AbsBook) -> Option<Item> {
    if book.podcast {
        return None;
    }
    let read = AbsRead::Bookmarks(book.id.clone());
    let count = match ui.abs.entry(&read.key()).and_then(|e| e.data.as_ref()) {
        Some(AbsData::Bookmarks(list)) if !list.is_empty() => {
            crate::components::count(list.len(), "bookmark", "bookmarks")
        }
        _ => String::new(),
    };
    let key = format!("abs_list:{}", named(&read.key(), "Bookmarks"));
    Some(
        Item::new("Bookmarks", key)
            .with_secondary(count)
            .with_kind(RowKind::Chevron),
    )
}

/// The rows of a book's Bookmarks page.
pub(crate) fn list_rows(ui: &Ui, bookmarks: &[AbsBookmark]) -> Vec<Item> {
    if bookmarks.is_empty() {
        return Vec::new();
    }
    let by_added = ui.abs.bookmarks_by_added;
    let mut rows = vec![Item::new("Sort", SORT).with_secondary(if by_added {
        "Date Added"
    } else {
        "Time in Book"
    })];
    rows.extend(sorted(bookmarks, by_added).into_iter().map(|b| {
        let waiting = if b.waiting {
            " \u{b7} Waiting to sync"
        } else {
            ""
        };
        Item::new(b.title.clone(), format!("{ROW}{}", b.time))
            .with_secondary(format!("{}{waiting}", clock(b.time)))
    }));
    rows
}

pub(crate) fn empty_body() -> &'static str {
    "Hold Select on Now Playing and choose Add Bookmark."
}

/// The menu of a bookmark row.
pub(crate) fn menu_rows() -> Vec<Item> {
    vec![
        Item::new("Play from Here", "abs_bookmark_play"),
        Item::new("Rename", "abs_bookmark_rename"),
        Item::new("Delete", "abs_bookmark_delete"),
    ]
}

/// The book of a Bookmarks page.
fn page_item(m: &AppModel) -> Option<String> {
    match AbsRead::from_filter(&m.navigation.filter)? {
        AbsRead::Bookmarks(id) => Some(id),
        _ => None,
    }
}

/// The time a bookmark row names.
fn row_time(key: &str) -> Option<u32> {
    key.strip_prefix(ROW)?.parse().ok()
}

impl crate::audiobookshelf_browse::AbsBrowse {
    /// The server has (or does not yet have) the bookmark at `time` of a book.
    pub fn set_bookmark_waiting(&mut self, item: &str, time: u32, waiting: bool) {
        if let Some(b) = self
            .bookmarks_mut(item)
            .and_then(|l| l.iter_mut().find(|b| b.time == time))
        {
            b.waiting = waiting;
        }
    }
}

impl Ui {
    /// Now Playing's Add Bookmark row, for a book of the Audiobookshelf server.
    pub(crate) fn abs_playing_bookmark_row(m: &AppModel) -> Option<Item> {
        let (book, _) = m.book_part()?;
        audiobookshelf_play::item_of_key(&book.key)?;
        Some(Item::new("Add Bookmark", "abs_add_bookmark"))
    }

    /// Add Bookmark: the keyboard opens with the chapter's name and the time to edit.
    pub(crate) fn abs_bookmark_now(&mut self, m: &mut AppModel) -> Effect {
        Self::close_modal(m);
        let Some((book, part)) = m.book_part() else {
            return Effect::None;
        };
        let Some(item) = audiobookshelf_play::item_of_key(&book.key).map(str::to_owned) else {
            return Effect::None;
        };
        let at_ms = audiobookshelf_play::book_ms(&book.part_ms, part, m.position_ms);
        let time = u32::try_from(at_ms / 1000).unwrap_or(u32::MAX);
        let chapter = book
            .chapter_at(part, m.position_ms)
            .and_then(|i| book.chapters.get(i))
            .map_or("", |c| c.title.as_str());
        let text = default_title(chapter, time);
        self.keyboard = Some(Keyboard::new(
            Purpose::AudiobookshelfBookmark { item, time },
            text,
        ));
        Effect::None
    }

    /// The title was typed: a new bookmark, or another name for one.
    pub(crate) fn abs_bookmark_typed(&mut self, purpose: &Purpose, text: String) -> Effect {
        if text.is_empty() {
            self.flash("Type a name for the bookmark");
            return Effect::None;
        }
        self.keyboard = None;
        match purpose {
            Purpose::AudiobookshelfBookmark { item, time } => {
                let (item, time) = (item.clone(), *time);
                let waiting = !self.online();
                if let Some(list) = self.abs.bookmarks_mut(&item) {
                    list.retain(|b| b.time != time);
                    list.push(AbsBookmark {
                        time,
                        title: text.clone(),
                        created: i64::MAX,
                        waiting,
                    });
                }
                self.flash(format!("Bookmark added at {}", clock(time)));
                Effect::Audiobookshelf(Request::AddBookmark {
                    item,
                    time,
                    title: text,
                })
            }
            Purpose::AudiobookshelfBookmarkRename { item, time } => {
                let (item, time) = (item.clone(), *time);
                if let Some(b) = self
                    .abs
                    .bookmarks_mut(&item)
                    .and_then(|l| l.iter_mut().find(|b| b.time == time))
                {
                    b.title.clone_from(&text);
                }
                Effect::Audiobookshelf(Request::RenameBookmark {
                    item,
                    time,
                    title: text,
                })
            }
            _ => Effect::None,
        }
    }

    /// Select on the Bookmarks page: the sort, or a bookmark to play from.
    pub(crate) fn abs_bookmark_select(&mut self, m: &mut AppModel, key: &str) -> Option<Effect> {
        if key == SORT {
            self.abs.bookmarks_by_added = !self.abs.bookmarks_by_added;
            return Some(Effect::None);
        }
        let time = row_time(key)?;
        Some(self.abs_bookmark_play(m, time))
    }

    fn abs_bookmark_play(&mut self, m: &mut AppModel, time: u32) -> Effect {
        let Some(item) = page_item(m) else {
            return Effect::None;
        };
        if !self.online() {
            self.flash(OFFLINE);
            return Effect::None;
        }
        Self::go(m, Screen::NowPlaying, "");
        Effect::PlayBook(audiobookshelf_play::book_key(&item), BookStart::At(time))
    }

    /// A choice of a bookmark row's menu.
    pub(crate) fn abs_bookmark_action(
        &mut self,
        m: &mut AppModel,
        key: &str,
        choice: &str,
    ) -> Option<Effect> {
        let time = row_time(key)?;
        let item = page_item(m)?;
        let waiting = self
            .abs
            .bookmarks_mut(&item)
            .and_then(|l| l.iter().find(|b| b.time == time).map(|b| b.waiting))
            .unwrap_or(false);
        Some(match choice {
            "abs_bookmark_play" => self.abs_bookmark_play(m, time),
            "abs_bookmark_rename" | "abs_bookmark_delete" if !waiting && !self.online() => {
                self.flash(OFFLINE);
                Effect::None
            }
            "abs_bookmark_rename" => {
                let title = self
                    .abs
                    .bookmarks_mut(&item)
                    .and_then(|l| l.iter().find(|b| b.time == time).map(|b| b.title.clone()))
                    .unwrap_or_default();
                self.keyboard = Some(Keyboard::new(
                    Purpose::AudiobookshelfBookmarkRename { item, time },
                    title,
                ));
                Effect::None
            }
            "abs_bookmark_delete" => {
                if let Some(list) = self.abs.bookmarks_mut(&item) {
                    list.retain(|b| b.time != time);
                }
                m.navigation.focus = m.navigation.focus.saturating_sub(1);
                Effect::Audiobookshelf(Request::DeleteBookmark { item, time })
            }
            _ => Effect::None,
        })
    }
}
