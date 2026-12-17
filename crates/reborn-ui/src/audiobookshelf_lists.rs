//! Audiobookshelf playlists and collections on a book's page: Add to Playlist and Add to
//! Collection open a list of them (a check marks those that hold the book; Select adds or takes
//! out) with a row that makes a new one. A playlist or collection page plays its books in order.
//! The server's side is the application's; here the pages change at once and a request tells
//! the application.
use crate::audiobookshelf_browse::{
    named, AbsBook, AbsData, AbsGroup, AbsRead, DownloadState, OFFLINE,
};
use crate::keyboard::{Keyboard, Purpose};
use crate::*;
use reborn_core::{AbsListKind, AbsListRef, AudiobookshelfRequest as Request};

/// The longest name of a new playlist or collection.
pub const NAME_MAX: usize = 60;

/// Row keys: the row that makes a new list, a list of the picker, the row that plays a list.
const NEW: &str = "abs_new_list";
const TOGGLE: &str = "abs_toggle_list:";
const PLAY: &str = "abs_play_list";

/// The read that lists the playlists or the collections of the library.
pub(crate) fn list_read(kind: AbsListKind) -> AbsRead {
    match kind {
        AbsListKind::Playlist => AbsRead::Playlists,
        AbsListKind::Collection => AbsRead::Collections,
    }
}

/// The filter of the page that picks a list for a book.
fn picker_filter(kind: AbsListKind, item: &str) -> String {
    named(
        &format!("addto:{}:{item}", kind.key()),
        &format!("Add to {}", kind.word()),
    )
}

/// The kind and the book a picker page's filter names.
pub(crate) fn addto(filter: &str) -> Option<(AbsListKind, String)> {
    let key = filter.split_once('\u{1f}').map_or(filter, |(key, _)| key);
    let mut parts = key.splitn(3, ':');
    (parts.next()? == "addto").then_some(())?;
    let kind = AbsListKind::from_key(parts.next()?)?;
    let item = parts.next().filter(|id| !id.is_empty())?;
    Some((kind, item.to_owned()))
}

/// The two rows of a book's page; a podcast has none.
pub(crate) fn page_rows(book: &AbsBook) -> Vec<Item> {
    if book.podcast {
        return Vec::new();
    }
    [AbsListKind::Playlist, AbsListKind::Collection]
        .into_iter()
        .map(|kind| {
            let key = format!("abs_list:{}", picker_filter(kind, &book.id));
            Item::new(format!("Add to {}", kind.word()), key).with_kind(RowKind::Chevron)
        })
        .collect()
}

/// The rows of a picker page: a new list, then each list with a check where it holds the book.
pub(crate) fn picker_rows(kind: AbsListKind, item: &str, groups: &[AbsGroup]) -> Vec<Item> {
    let mut rows = vec![Item::new(format!("New {}", kind.word()), NEW)];
    rows.extend(groups.iter().map(|g| {
        let held = g.members.iter().any(|id| id == item);
        Item::new(g.name.clone(), format!("{TOGGLE}{}", g.id))
            .with_secondary(crate::components::count(g.books as usize, "book", "books"))
            .with_kind(RowKind::Check(held))
    }));
    rows
}

/// The Play row at the head of a playlist's or a collection's books.
pub(crate) fn play_row(read: &AbsRead, books: &[AbsBook]) -> Option<Item> {
    matches!(read, AbsRead::Playlist(_) | AbsRead::Collection(_))
        .then(|| books.iter().any(|b| !b.podcast))
        .filter(|any| *any)
        .map(|_| Item::new("Play", PLAY))
}

/// The list a Playlist or Collection page shows.
pub(crate) fn list_of(read: &AbsRead) -> Option<AbsListRef> {
    match read {
        AbsRead::Playlist(id) => Some(AbsListRef {
            kind: AbsListKind::Playlist,
            id: id.clone(),
        }),
        AbsRead::Collection(id) => Some(AbsListRef {
            kind: AbsListKind::Collection,
            id: id.clone(),
        }),
        _ => None,
    }
}

/// Where Play starts: the first book not finished, else the first.
fn first_to_play(books: &[AbsBook]) -> Option<&AbsBook> {
    let books = || books.iter().filter(|b| !b.podcast);
    books()
        .find(|b| !b.progress.as_ref().is_some_and(|p| p.finished))
        .or_else(|| books().next())
}

impl crate::audiobookshelf_browse::AbsBrowse {
    /// A book joined a list or left it: the picker says so at once, and the list's own page is
    /// read again when it opens.
    fn set_member(&mut self, list: &AbsListRef, item: &str, present: bool) {
        let key = list_read(list.kind).key();
        if let Some(group) = self
            .groups_mut(&key)
            .and_then(|groups| groups.iter_mut().find(|g| g.id == list.id))
        {
            group.members.retain(|id| id != item);
            if present {
                group.members.push(item.to_owned());
            }
            group.books = u32::try_from(group.members.len()).unwrap_or(u32::MAX);
        }
        let page = match list.kind {
            AbsListKind::Playlist => AbsRead::Playlist(list.id.clone()),
            AbsListKind::Collection => AbsRead::Collection(list.id.clone()),
        };
        self.forget_page(&page.key());
    }
}

impl Ui {
    /// Select on a picker page, a Playlist or Collection page's Play row, or the new-list row.
    pub(crate) fn abs_list_select(&mut self, m: &mut AppModel, key: &str) -> Option<Effect> {
        if key == NEW {
            return Some(self.abs_new_list(m));
        }
        if key == PLAY {
            return Some(self.abs_play_list(m));
        }
        let id = key.strip_prefix(TOGGLE)?;
        Some(self.abs_toggle_list(m, id))
    }

    fn abs_new_list(&mut self, m: &AppModel) -> Effect {
        let Some((kind, item)) = addto(&m.navigation.filter) else {
            return Effect::None;
        };
        if !self.abs_online() {
            self.flash(format!("Go online to edit {}s", kind.word().to_lowercase()));
            return Effect::None;
        }
        self.keyboard = Some(Keyboard::new(
            Purpose::AudiobookshelfNewList { kind, item },
            String::new(),
        ));
        Effect::None
    }

    /// The picker's row: the book joins the list, or leaves it.
    fn abs_toggle_list(&mut self, m: &AppModel, id: &str) -> Effect {
        let Some((kind, item)) = addto(&m.navigation.filter) else {
            return Effect::None;
        };
        if !self.abs_online() {
            self.flash(format!("Go online to edit {}s", kind.word().to_lowercase()));
            return Effect::None;
        }
        let list = AbsListRef {
            kind,
            id: id.to_owned(),
        };
        let held = self
            .abs
            .groups_mut(&list_read(kind).key())
            .and_then(|groups| groups.iter().find(|g| g.id == id))
            .is_some_and(|g| g.members.contains(&item));
        self.abs.set_member(&list, &item, !held);
        if held {
            Effect::Audiobookshelf(Request::RemoveFromList { list, item })
        } else {
            Effect::Audiobookshelf(Request::AddToList { list, item })
        }
    }

    /// Play the books of the playlist or collection on screen, one after the other.
    fn abs_play_list(&mut self, m: &mut AppModel) -> Effect {
        let Some(read) = AbsRead::from_filter(&m.navigation.filter) else {
            return Effect::None;
        };
        let Some(list) = list_of(&read) else {
            return Effect::None;
        };
        let book = match self.abs.entry(&read.key()).and_then(|e| e.data.as_ref()) {
            Some(AbsData::Books(books)) => first_to_play(books).map(|b| b.id.clone()),
            _ => None,
        };
        let Some(item) = book else {
            return Effect::None;
        };
        let on_player = self.abs.downloads.state(&item) == DownloadState::Done;
        if !on_player && !self.abs_online() {
            self.flash(OFFLINE);
            return Effect::None;
        }
        Self::go(m, Screen::NowPlaying, "");
        Effect::Audiobookshelf(Request::PlayFrom {
            list,
            item,
            start: reborn_core::BookStart::Resume,
        })
    }

    /// The name of a new list was typed: the list is made with the book in it.
    pub(crate) fn abs_new_list_typed(
        &mut self,
        m: &mut AppModel,
        purpose: &Purpose,
        text: String,
    ) -> Effect {
        let Purpose::AudiobookshelfNewList { kind, item } = purpose else {
            return Effect::None;
        };
        if !self.abs_online() {
            self.flash(format!(
                "Go online to create a {}",
                kind.word().to_lowercase()
            ));
            return Effect::None;
        }
        let name = text.trim().to_owned();
        if name.is_empty() {
            self.flash(format!(
                "Type a name for the {}",
                kind.word().to_lowercase()
            ));
            return Effect::None;
        }
        let Some(library) = self.abs.library().map(|l| l.id.clone()) else {
            return Effect::None;
        };
        self.keyboard = None;
        // The picker closes; the lists are read again when it opens.
        Self::back(m);
        self.abs.forget_page(&list_read(*kind).key());
        self.flash(format!("Creating {}…", kind.word().to_lowercase()));
        Effect::Audiobookshelf(Request::NewList {
            kind: *kind,
            library,
            name,
            item: item.clone(),
        })
    }

    /// The read the page on screen needs when it is a picker.
    pub(crate) fn abs_picker_read(filter: &str) -> Option<AbsRead> {
        addto(filter).map(|(kind, _)| list_read(kind))
    }
}
