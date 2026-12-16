//! Smart continue: which book follows the one that just ended.
//!
//! The playlist or collection the listener plays from comes first (when it holds the book and
//! has a next one), then the next book of the book's series, then the first playlist, then the
//! first collection that holds it. A book on the player that cannot ask the server goes on with
//! the next downloaded book of its series.

use crate::audiobookshelf::{
    Client, Collection, Error, Filter, ItemsQuery, LibraryItem, Paging, Playlist,
};
use crate::audiobookshelf_sync::{next_of, order, sequence_in, Downloaded, Next};
use reborn_core::{AbsListKind, AbsListRef};

/// What the choice needs from the server.
pub trait Source {
    fn item(&self, id: &str) -> Result<LibraryItem, Error>;
    /// The books of a series.
    fn series_books(&self, library: &str, series: &str) -> Result<Vec<LibraryItem>, Error>;
    fn playlists(&self, library: &str) -> Result<Vec<Playlist>, Error>;
    fn collections(&self, library: &str) -> Result<Vec<Collection>, Error>;
}

impl Source for Client {
    fn item(&self, id: &str) -> Result<LibraryItem, Error> {
        Client::item(self, id)
    }

    fn series_books(&self, library: &str, series: &str) -> Result<Vec<LibraryItem>, Error> {
        let query = ItemsQuery {
            filter: Some(Filter::Series(series.to_owned())),
            ..ItemsQuery::default()
        };
        Ok(self.items(library, &query)?.results)
    }

    fn playlists(&self, library: &str) -> Result<Vec<Playlist>, Error> {
        Client::playlists(self, library)
    }

    fn collections(&self, library: &str) -> Result<Vec<Collection>, Error> {
        Ok(Client::collections(self, library, Paging::default())?.results)
    }
}

/// The book after `item` in `books` (which is in order) that is not `item` again and has not
/// been played in this run of books (`played`): a list that holds a book twice never loops.
fn after<'a>(
    books: impl IntoIterator<Item = &'a LibraryItem>,
    item: &str,
    played: &[String],
) -> Option<Next> {
    let mut books = books.into_iter();
    books.find(|b| b.id == item)?;
    books
        .find(|b| b.id != item && !played.contains(&b.id))
        .map(next_of)
}

/// The books of a playlist: its books, not its episodes.
fn playlist_books(list: &Playlist) -> Vec<&LibraryItem> {
    list.items
        .iter()
        .filter(|i| i.episode_id.is_none())
        .map(|i| &i.library_item)
        .collect()
}

/// The next book of the list the listener plays from.
fn in_context<S: Source>(
    source: &S,
    library: &str,
    list: &AbsListRef,
    item: &str,
    played: &[String],
) -> Result<Option<Next>, Error> {
    Ok(match list.kind {
        AbsListKind::Playlist => source
            .playlists(library)?
            .iter()
            .find(|p| p.id == list.id)
            .and_then(|p| after(playlist_books(p), item, played)),
        AbsListKind::Collection => source
            .collections(library)?
            .iter()
            .find(|c| c.id == list.id)
            .and_then(|c| after(&c.books, item, played)),
    })
}

/// The next book of the series of `this`.
fn in_series<S: Source>(
    source: &S,
    this: &LibraryItem,
    played: &[String],
) -> Result<Option<Next>, Error> {
    let Some(series) = this.media.metadata.series.first() else {
        return Ok(None);
    };
    let page = source.series_books(&this.library_id, &series.id)?;
    let mut books: Vec<(&LibraryItem, String)> = page
        .iter()
        .map(|b| (b, sequence_in(b, &series.id)))
        .collect();
    books.sort_by(|a, b| order(&a.1, a.0.title(), &b.1, b.0.title()));
    Ok(after(books.iter().map(|(b, _)| *b), &this.id, played))
}

/// The book to play after `item` ended, if there is one. `context` is the playlist or
/// collection the listener started `item` from, `played` the books already played in this run
/// of continues (they are not played again).
pub fn next_book<S: Source>(
    source: &S,
    item: &str,
    context: Option<&AbsListRef>,
    played: &[String],
) -> Result<Option<Next>, Error> {
    let this = source.item(item)?;
    let library = this.library_id.clone();
    if let Some(list) = context {
        if let Some(next) = in_context(source, &library, list, item, played)? {
            return Ok(Some(next));
        }
    }
    if let Some(next) = in_series(source, &this, played)? {
        return Ok(Some(next));
    }
    for list in source.playlists(&library)? {
        if let Some(next) = after(playlist_books(&list), item, played) {
            return Ok(Some(next));
        }
    }
    for list in source.collections(&library)? {
        if let Some(next) = after(&list.books, item, played) {
            return Ok(Some(next));
        }
    }
    Ok(None)
}

/// With no server: the next downloaded book of the series of the one that ended.
pub fn next_on_player(books: &[Downloaded], item: &str) -> Option<String> {
    let this = books.iter().find(|d| d.item == item)?;
    if this.book.series.is_empty() {
        return None;
    }
    let mut series: Vec<&Downloaded> = books
        .iter()
        .filter(|d| {
            d.book.complete
                && d.book.library_id == this.book.library_id
                && d.book.series == this.book.series
        })
        .collect();
    series.sort_by(|a, b| {
        order(
            &a.book.sequence,
            &a.book.title,
            &b.book.sequence,
            &b.book.title,
        )
    });
    let at = series.iter().position(|d| d.item == item)?;
    series.get(at + 1).map(|d| d.item.clone())
}

#[cfg(test)]
mod tests;
