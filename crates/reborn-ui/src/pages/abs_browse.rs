//! The Audiobookshelf library's pages: the root, lists of books, authors, narrators, series,
//! collections and playlists, a book's page and its chapters, and search. A page that is still
//! loading or could not load is a message with a way on.
use super::*;
use crate::audiobookshelf_browse::{
    clock, hours, named, AbsAuthor, AbsBook, AbsBookPage, AbsData, AbsEntry, AbsEpisode, AbsFound,
    AbsGroup, AbsName, AbsRead, AbsSeries, OFFLINE,
};
use crate::audiobookshelf_select::{
    book_key, continue_listening_filter, download_rows, on_continue_listening, play_rows,
};
use reborn_core::AbsSort;

fn loading() -> Page {
    Page::hero("Loading…", "Asking your Audiobookshelf server.")
}

/// A page that could not be read: why, and how to try again (or get online).
fn failed(why: &str) -> Page {
    let mut rows = vec![row("Try Again", "abs_retry", "")];
    if why == OFFLINE {
        rows.push(row("Connect to Wi-Fi", "abs_wifi", ""));
    }
    Page::hero("Couldn't Load", why).with_rows(rows)
}

fn books_word(n: u32) -> String {
    crate::components::count(n as usize, "book", "books")
}

/// A row that opens a list.
fn list_row(label: &str, read: &AbsRead, secondary: impl Into<String>) -> Item {
    let key = format!("abs_list:{}", named(&read.key(), label));
    row(label, &key, secondary).with_kind(RowKind::Chevron)
}

/// "45 %" for a book begun, "Finished" for one done.
fn progress_text(book: &AbsBook) -> Option<String> {
    let progress = book.progress.as_ref()?;
    if progress.finished {
        Some("Finished".to_owned())
    } else if progress.percent > 0 {
        Some(format!("{} %", progress.percent))
    } else {
        None
    }
}

fn listed_book(b: &AbsBook, read: &AbsRead) -> Item {
    let mut item = book_row(b, matches!(read, AbsRead::Series(_)));
    if let Some(progress) = b.progress.as_ref().filter(|p| {
        !p.finished
            && b.seconds > p.seconds
            && matches!(read,AbsRead::Shelf(s) if s=="continue-listening")
    }) {
        let left = hours(b.seconds - progress.seconds);
        item.secondary = format!("{}% · {left} left · {}", progress.percent, b.author)
            .trim_end_matches(" · ")
            .into();
    }
    if matches!(
        read,
        AbsRead::Books {
            sort: AbsSort::Title,
            ..
        }
    ) {
        item.label = crate::audiobookshelf_browse::filed_title(&b.title).into_owned();
    }
    item
}

/// A book's row: title over author, length and how far the listener is. `numbered`: the book's
/// place in the series leads the line.
fn book_row(b: &AbsBook, numbered: bool) -> Item {
    if let Some(count) = b.series_count {
        return list_row(&b.title, &AbsRead::Series(b.id.clone()), books_word(count));
    }
    let mut detail = Vec::new();
    if numbered && !b.sequence.is_empty() {
        detail.push(format!("#{}", b.sequence));
    }
    if b.podcast {
        if b.episodes > 0 {
            detail.push(crate::components::count(
                b.episodes as usize,
                "episode",
                "episodes",
            ));
        }
        if !b.author.is_empty() {
            detail.push(b.author.clone());
        }
    } else {
        if !b.author.is_empty() {
            detail.push(b.author.clone());
        }
        let length = hours(b.seconds);
        if !length.is_empty() {
            detail.push(length);
        }
        detail.extend(progress_text(b));
    }
    let mut item = row(&b.title, &book_key(b), detail.join(" \u{b7} "));
    if b.downloaded {
        item = item.with_kind(RowKind::Check(true));
    }
    item
}

fn author_row(a: &AbsAuthor) -> Item {
    list_row(&a.name, &AbsRead::Author(a.id.clone()), books_word(a.books))
}

fn name_row(n: &AbsName) -> Item {
    list_row(
        &n.name,
        &AbsRead::Narrator(n.name.clone()),
        books_word(n.books),
    )
}

fn series_row(s: &AbsSeries) -> Item {
    let mut detail = vec![books_word(s.books)];
    let length = hours(s.seconds);
    if !length.is_empty() {
        detail.push(length);
    }
    list_row(
        &s.name,
        &AbsRead::Series(s.id.clone()),
        detail.join(" \u{b7} "),
    )
}

fn group_row(g: &AbsGroup, read: AbsRead) -> Item {
    let mut detail = vec![books_word(g.books)];
    let length = hours(g.seconds);
    if !length.is_empty() {
        detail.push(length);
    }
    list_row(&g.name, &read, detail.join(" \u{b7} "))
}

fn episode_row(e: &AbsEpisode, with_show: bool) -> Item {
    let mut detail = Vec::new();
    if with_show && !e.show.is_empty() {
        detail.push(e.show.clone());
    }
    if let Some(published) = e.published {
        detail.push(crate::audiobookshelf_browse::date_text(published));
    }
    let length = hours(e.seconds);
    if !length.is_empty() {
        detail.push(length);
    }
    if e.progress.as_ref().is_some_and(|p| p.finished) {
        detail.push("Played".to_owned());
    }
    row(
        &e.title,
        &crate::audiobookshelf_episodes::row_key(e),
        detail.join(" \u{b7} "),
    )
}

fn header(label: &str) -> Item {
    let mut head = row(label, &format!("abs_head:{label}"), "");
    head.enabled = false;
    head
}

pub(super) fn page(ui: &Ui, m: &AppModel) -> Page {
    let filter = m.navigation.filter.as_str();
    match m.screen {
        Screen::AudiobookshelfRoot if m.navigation.filter == "menu:discover" => {
            let mut rows = vec![list_row("Narrators", &AbsRead::Narrators, "")];
            if ui.abs_online() {
                for (name, id) in [
                    ("Recently Added", "recently-added"),
                    ("Continue Series", "continue-series"),
                ] {
                    rows.push(list_row(name, &AbsRead::Shelf(id.into()), ""));
                }
            }
            Page::rows(rows)
        }
        Screen::AudiobookshelfRoot => root(ui),
        Screen::AudiobookshelfList => {
            let mut page = list(ui, filter);
            if matches!(AbsRead::from_filter(filter), Some(AbsRead::Downloaded)) {
                page.rows.extend(download_status_rows(ui));
            }
            page
        }
        Screen::AudiobookshelfBook => book(ui, filter),
        Screen::AudiobookshelfChapters => chapters(ui, filter),
        Screen::AudiobookshelfSearch => search(ui, filter),
        _ => Page::default(),
    }
}

/// Shelves and lists of the current library; without an account or a library, how to get one.
fn root(ui: &Ui) -> Page {
    if !ui.audiobookshelf.signed_in {
        return Page::hero(
            "Not Signed In",
            "Add your server under Settings, Library, Audiobookshelf.",
        )
        .with_rows(vec![row(
            "Open Audiobookshelf Settings",
            "abs_settings",
            "",
        )]);
    }
    let Some(library) = ui.abs.library() else {
        return Page::hero(
            "No Libraries",
            "Show a library under Settings, Library, Audiobookshelf.",
        )
        .with_rows(vec![row(
            "Open Audiobookshelf Settings",
            "abs_settings",
            "",
        )]);
    };
    let mut rows = Vec::new();
    if library.podcasts {
        if ui.abs_online() {
            rows.push(list_row("Podcasts", &AbsRead::Podcasts { offset: 0 }, ""));
            rows.push(list_row("Latest Episodes", &AbsRead::Episodes, ""));
        }
        let count = ui.abs.saved_count.unwrap_or_default();
        rows.push(list_row(
            "Downloaded",
            &AbsRead::Downloaded,
            crate::components::count(count, "episode", "episodes"),
        ));
        if ui.abs_online() {
            rows.push(list_row("Statistics", &AbsRead::Stats, ""));
        }
    } else {
        rows.push(
            row(
                "Continue Listening",
                &format!("abs_list:{}", continue_listening_filter()),
                if ui.audiobookshelf.downloaded_only {
                    "Downloaded Only"
                } else if ui.abs_online() {
                    ""
                } else {
                    ui.audiobookshelf.unavailable.unwrap_or("Offline")
                },
            )
            .with_kind(RowKind::Chevron),
        );
        let count = ui.abs.saved_count.unwrap_or(ui.abs.downloads.ids.len());
        let held = if count == 0 {
            String::new()
        } else {
            books_word(count as u32)
        };
        rows.push(row("Books", "abs_sorts", "").with_kind(RowKind::Chevron));
        rows.push(list_row("Series", &AbsRead::SeriesList, ""));
        rows.push(list_row("Authors", &AbsRead::Authors, ""));
        rows.push(list_row("Downloaded", &AbsRead::Downloaded, held));
        rows.push(row("Search", "abs_search", "").with_kind(RowKind::Chevron));
        rows.push(list_row("Collections", &AbsRead::Collections, ""));
        rows.push(list_row("Playlists", &AbsRead::Playlists, ""));
        rows.push(row("Discover", "menu:discover", "").with_kind(RowKind::Chevron));
        if ui.abs_online() {
            rows.push(list_row("Statistics", &AbsRead::Stats, ""));
        }
    }
    if library.podcasts && ui.abs_online() {
        rows.push(row("Search", "abs_search", "").with_kind(RowKind::Chevron));
    }
    if ui.abs.libraries().len() > 1 {
        rows.push(
            row("Library", "abs_libraries", library.name.clone()).with_kind(RowKind::Chevron),
        );
    }
    if let Some(line) = &ui.abs.downloads.line {
        if let Some(download) = rows.iter_mut().find(|r| r.label == "Downloaded") {
            download.secondary = line.clone();
        }
    }
    Page::rows(rows)
}

/// While books download: what they are doing, and a way to stop them.
fn download_status_rows(ui: &Ui) -> Vec<Item> {
    let Some(line) = ui.abs.downloads.line.as_ref() else {
        return Vec::new();
    };
    let mut status = row(line, "abs_download_status", "");
    status.enabled = false;
    let mut rows = vec![status];
    if ui.abs.downloads.active() {
        rows.push(row("Cancel Downloads", "abs_cancel_downloads", ""));
    }
    rows
}

/// A page's data, or the message that stands for its state.
fn loaded(entry: Option<&AbsEntry>, rows: impl FnOnce(&AbsEntry, &AbsData) -> Page) -> Page {
    match entry {
        None => loading(),
        Some(e) => match (&e.data, &e.error) {
            (Some(data), _) => rows(e, data),
            (None, Some(why)) => failed(why),
            (None, None) => loading(),
        },
    }
}

/// The rows that close a list that is read in batches: why the next one failed, or that it is
/// on the way.
fn batch_tail(entry: &AbsEntry) -> Option<Item> {
    if let Some(why) = entry.error.as_ref().filter(|_| entry.more) {
        Some(row("Couldn't load more. Try Again", "abs_more_retry", why))
    } else if entry.asking {
        let mut waiting = row("Loading more…", "abs_more", "");
        waiting.enabled = false;
        Some(waiting)
    } else {
        None
    }
}

fn libraries(ui: &Ui) -> Page {
    let current = ui.abs.library().map(|l| l.id.clone());
    Page::rows(
        ui.abs
            .libraries()
            .iter()
            .map(|l| {
                row(&l.name, &format!("abs_pick:{}", l.id), "")
                    .with_kind(RowKind::Check(current.as_deref() == Some(l.id.as_str())))
            })
            .collect(),
    )
}

fn sorts(ui: &Ui) -> Page {
    Page::rows(
        AbsSort::ALL
            .iter()
            .filter(|sort| ui.abs_online() || **sort != AbsSort::Added)
            .map(|sort| {
                let read = AbsRead::Books {
                    collapse_series: ui.audiobookshelf.collapse_series,
                    sort: *sort,
                    offset: 0,
                };
                list_row(sort.label(), &read, "")
            })
            .collect(),
    )
}

/// A flat list borrows the catalog. Only the visible window needs formatted items.
pub(crate) struct FlatList<'a> {
    read: AbsRead,
    data: &'a AbsData,
    pub(crate) count: usize,
    pub(crate) letters: &'a [(usize, char)],
    tail: Option<Item>,
}

impl Ui {
    pub(crate) fn abs_rows(&self, m: &AppModel) -> Option<FlatList<'_>> {
        if m.screen != Screen::AudiobookshelfList {
            return None;
        }
        let read = AbsRead::from_filter(&m.navigation.filter)?;
        let entry = self.abs.entry(&read.key())?;
        let data = entry.data.as_ref()?;
        // Play and Follow headers and sectioned pages keep their own layouts.
        let count = match data {
            AbsData::Books(b) if !matches!(read, AbsRead::Playlist(_) | AbsRead::Collection(_)) => {
                b.len()
            }
            AbsData::Authors(a) => a.len(),
            AbsData::Narrators(n) => n.len(),
            AbsData::Series(s) => s.len(),
            AbsData::Groups(g) => g.len(),
            AbsData::Episodes(e) if matches!(read, AbsRead::Episodes | AbsRead::Downloaded) => {
                e.len()
            }
            _ => return None,
        };
        let cancel = matches!(read, AbsRead::Downloaded) && self.abs.downloads.active();
        (count > 0).then(|| FlatList {
            read,
            data,
            count,
            letters: &entry.letters,
            tail: if cancel {
                Some(row("Cancel Downloads", "abs_cancel_downloads", ""))
            } else {
                batch_tail(entry)
            },
        })
    }
}

impl FlatList<'_> {
    pub(crate) fn len(&self) -> usize {
        self.count + usize::from(self.tail.is_some())
    }

    pub(crate) fn first_book(&self, i: usize) -> Option<&str> {
        match self.data {
            AbsData::Series(series) => series.get(i)?.first_book.as_deref(),
            AbsData::Books(books) => books.get(i)?.first_book.as_deref(),
            _ => None,
        }
    }

    pub(crate) fn series_count(&self, i: usize) -> Option<u32> {
        let AbsData::Books(books) = self.data else {
            return None;
        };
        books.get(i)?.series_count
    }

    pub(crate) fn selectable(&self) -> usize {
        self.count + usize::from(self.tail.as_ref().is_some_and(|t| t.enabled))
    }

    pub(crate) fn get(&self, i: usize) -> Option<Item> {
        if i == self.count {
            return self.tail.clone();
        }
        Some(match self.data {
            AbsData::Books(b) => listed_book(b.get(i)?, &self.read),
            AbsData::Authors(a) => author_row(a.get(i)?),
            AbsData::Narrators(n) => name_row(n.get(i)?),
            AbsData::Series(s) => series_row(s.get(i)?),
            AbsData::Groups(g) => {
                let group = g.get(i)?;
                group_row(group, group_read(&self.read, &group.id))
            }
            AbsData::Episodes(e) => episode_row(e.get(i)?, true),
            _ => return None,
        })
    }
}

fn list(ui: &Ui, filter: &str) -> Page {
    match filter {
        "libraries" => return libraries(ui),
        "sorts" => return sorts(ui),
        _ => {}
    }
    if let Some((kind, item)) = crate::audiobookshelf_lists::addto(filter) {
        let read = crate::audiobookshelf_lists::list_read(kind);
        return loaded(ui.abs.entry(&read.key()), |_, data| match data {
            AbsData::Groups(groups) => Page::rows(crate::audiobookshelf_lists::picker_rows(
                kind, &item, groups,
            )),
            _ => Page::default(),
        });
    }
    let Some(read) = AbsRead::from_filter(filter) else {
        return Page::default();
    };
    loaded(ui.abs.entry(&read.key()), |entry, data| {
        let mut rows = match data {
            AbsData::Books(books) => {
                if books.is_empty() {
                    return Page::hero(empty_title(&read), empty_body(&read));
                }
                let mut rows: Vec<Item> = crate::audiobookshelf_lists::play_row(&read, books)
                    .into_iter()
                    .collect();
                rows.extend(books.iter().map(|b| listed_book(b, &read)));
                rows
            }
            AbsData::Authors(authors) => authors.iter().map(author_row).collect(),
            AbsData::Narrators(names) => names.iter().map(name_row).collect(),
            AbsData::Series(series) => series.iter().map(series_row).collect(),
            AbsData::Groups(groups) => groups
                .iter()
                .map(|g| group_row(g, group_read(&read, &g.id)))
                .collect(),
            AbsData::Episodes(episodes) => episodes
                .iter()
                .map(|e| episode_row(e, matches!(read, AbsRead::Episodes | AbsRead::Downloaded)))
                .collect(),
            AbsData::Author(author) => author_rows(author),
            AbsData::Bookmarks(list) => crate::audiobookshelf_bookmarks::list_rows(ui, list),
            AbsData::Stats(stats) => crate::audiobookshelf_stats::rows(stats),
            AbsData::Book(_) | AbsData::Found(_) => Vec::new(),
        };
        if rows.is_empty() {
            return Page::hero(empty_title(&read), empty_body(&read));
        }
        if let AbsRead::Podcast(show) = &read {
            rows.insert(0, crate::audiobookshelf_episodes::follow_row(ui, show));
        }
        rows.extend(batch_tail(entry));
        Page::rows(rows)
    })
}

/// What opens a row of the collections or the playlists list.
fn group_read(list: &AbsRead, id: &str) -> AbsRead {
    match list {
        AbsRead::Playlists => AbsRead::Playlist(id.to_owned()),
        _ => AbsRead::Collection(id.to_owned()),
    }
}

fn author_rows(author: &crate::audiobookshelf_browse::AbsAuthorPage) -> Vec<Item> {
    let mut rows = Vec::new();
    if !author.series.is_empty() {
        rows.push(header("Series"));
        rows.extend(author.series.iter().map(series_row));
    }
    if !author.books.is_empty() {
        rows.push(header("Books"));
        rows.extend(author.books.iter().map(|b| book_row(b, false)));
    }
    rows
}

fn empty_title(read: &AbsRead) -> &'static str {
    match read {
        AbsRead::Shelf(_) => "Nothing Here",
        AbsRead::Authors => "No Authors",
        AbsRead::Narrators => "No Narrators",
        AbsRead::SeriesList => "No Series",
        AbsRead::Collections => "No Collections",
        AbsRead::Playlists => "No Playlists",
        AbsRead::Episodes | AbsRead::Podcast(_) => "No Episodes",
        AbsRead::Podcasts { .. } => "No Podcasts",
        AbsRead::Bookmarks(_) => "No Bookmarks",
        AbsRead::Stats => "No Listening Yet",
        AbsRead::Downloaded => "Nothing Downloaded",
        _ => "No Books",
    }
}

fn empty_body(read: &AbsRead) -> &'static str {
    match read {
        AbsRead::Shelf(id) if id == crate::audiobookshelf_browse::CONTINUE_LISTENING => {
            "Books you start listening to appear here."
        }
        AbsRead::Shelf(_) => "The server has nothing on this shelf.",
        AbsRead::Playlists | AbsRead::Collections => "This library has none yet.",
        AbsRead::Episodes | AbsRead::Podcast(_) => "There are no episodes yet.",
        AbsRead::Bookmarks(_) => crate::audiobookshelf_bookmarks::empty_body(),
        AbsRead::Stats => "Listen to a book and your numbers appear here.",
        AbsRead::Downloaded => "Download a book or episode to listen without Wi-Fi.",
        _ => "This library has nothing here yet.",
    }
}

/// A book's page: what its header shows is drawn by the view; the rows are what can be done.
fn book(ui: &Ui, filter: &str) -> Page {
    let Some(AbsRead::Book(id)) = AbsRead::from_filter(filter) else {
        return Page::default();
    };
    loaded(
        ui.abs.entry(&AbsRead::Book(id).key()),
        |_, data| match data {
            AbsData::Book(page) => book_facts(page).with_rows(book_actions(ui, page)),
            _ => Page::default(),
        },
    )
}

/// What a book's page says about it: the view draws these as its header, a skin lists them.
fn book_facts(page: &AbsBookPage) -> Page {
    let book = &page.book;
    let series = match (book.series.is_empty(), book.sequence.is_empty()) {
        (true, _) => String::new(),
        (false, true) => book.series.clone(),
        (false, false) => format!("{} #{}", book.series, book.sequence),
    };
    let facts = [
        ("Author", book.author.clone()),
        ("Progress", page.progress_line()),
        ("Narrator", book.narrator.clone()),
        ("Series", series),
        ("Length", hours(book.seconds)),
    ];
    facts
        .into_iter()
        .filter(|(_, value)| !value.is_empty())
        .fold(Page::default(), |page, (label, value)| {
            page.fact(label, value)
        })
}

/// What can be done with a book.
fn book_actions(ui: &Ui, page: &AbsBookPage) -> Vec<Item> {
    let mut rows = play_rows(&page.book);
    rows.extend(download_rows(ui, &page.book));
    if !page.chapters.is_empty() {
        let detail = crate::components::count(page.chapters.len(), "chapter", "chapters");
        rows.push(row("Chapters", "abs_chapters", detail).with_kind(RowKind::Chevron));
    }
    rows.extend(crate::audiobookshelf_bookmarks::page_row(ui, &page.book));
    if ui.abs_online() {
        rows.extend(crate::audiobookshelf_lists::page_rows(&page.book));
    }
    if let Some(id) = &page.series_id {
        if !page.book.series.is_empty() {
            rows.push(list_row(
                "Series",
                &AbsRead::Series(id.clone()),
                &page.book.series,
            ));
        }
    }
    if let Some(id) = &page.author_id {
        if !page.book.author.is_empty() {
            rows.push(list_row(
                "Author",
                &AbsRead::Author(id.clone()),
                &page.book.author,
            ));
        }
    }
    let finished = page.book.progress.as_ref().is_some_and(|p| p.finished);
    rows.push(if finished {
        row("Mark Not Finished", "abs_unfinish", "")
    } else {
        row("Mark Finished", "abs_finish", "")
    });
    if on_continue_listening(page.book.progress.as_ref()) {
        rows.push(row("Remove from Continue Listening", "abs_hide", ""));
    }
    rows
}

fn chapters(ui: &Ui, filter: &str) -> Page {
    let Some(AbsRead::Book(id)) = AbsRead::from_filter(filter) else {
        return Page::default();
    };
    loaded(ui.abs.entry(&AbsRead::Book(id).key()), |_, data| {
        let AbsData::Book(page) = data else {
            return Page::default();
        };
        if page.chapters.is_empty() {
            return Page::hero("No Chapters", "This book has no chapters.");
        }
        let now = page
            .book
            .progress
            .as_ref()
            .filter(|p| !p.finished)
            .and_then(|p| page.chapter_at(p.seconds));
        Page::rows(
            page.chapters
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    let detail = format!(
                        "{} \u{b7} {}",
                        clock(c.start),
                        hours(c.end.saturating_sub(c.start))
                    );
                    row(&c.title, &format!("abs_chapter:{i}"), detail)
                        .with_kind(RowKind::Check(now == Some(i)))
                })
                .collect(),
        )
    })
}

fn search(ui: &Ui, query: &str) -> Page {
    let again = row("Search Again", "abs_search_again", query).with_kind(RowKind::Chevron);
    let mut page = loaded(
        ui.abs.entry(&AbsRead::Search(query.to_owned()).key()),
        |_, data| {
            let AbsData::Found(found) = data else {
                return Page::default();
            };
            if found.is_empty() {
                return Page::hero("Nothing Found", format!("No match for “{query}”."));
            }
            let mut rows = Vec::new();
            found_rows(found, &mut rows);
            Page::rows(rows)
        },
    );
    page.rows.insert(0, again);
    page
}

fn found_rows(found: &AbsFound, rows: &mut Vec<Item>) {
    if !found.books.is_empty() {
        rows.push(header("Books"));
        rows.extend(found.books.iter().map(|b| book_row(b, false)));
    }
    if !found.podcasts.is_empty() {
        rows.push(header("Podcasts"));
        rows.extend(found.podcasts.iter().map(|b| book_row(b, false)));
    }
    if !found.episodes.is_empty() {
        rows.push(header("Episodes"));
        rows.extend(found.episodes.iter().map(|e| episode_row(e, true)));
    }
    if !found.authors.is_empty() {
        rows.push(header("Authors"));
        rows.extend(found.authors.iter().map(author_row));
    }
    if !found.series.is_empty() {
        rows.push(header("Series"));
        rows.extend(found.series.iter().map(series_row));
    }
    if !found.narrators.is_empty() {
        rows.push(header("Narrators"));
        rows.extend(found.narrators.iter().map(name_row));
    }
}
