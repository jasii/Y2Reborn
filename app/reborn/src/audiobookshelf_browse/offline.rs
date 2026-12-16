//! Offline lists are projections of complete downloads, including after clearing the catalog.
use super::*;
use reborn_core::sort::natural_key;
use std::collections::BTreeMap;

pub(crate) fn id(name: &str) -> String {
    format!("local-{:x}", reborn_core::logo_key(name))
}

pub(super) fn local(read: &AbsRead) -> bool {
    matches!(read,AbsRead::Author(key)|AbsRead::Series(key) if key.starts_with("local-"))
}

fn names(books: &[AbsBook], name: fn(&AbsBook) -> &str) -> Vec<AbsName> {
    let mut counts = BTreeMap::new();
    for b in books {
        let n = name(b);
        if !n.is_empty() {
            *counts.entry(n).or_insert(0) += 1;
        }
    }
    let mut rows: Vec<_> = counts
        .into_iter()
        .map(|(name, books)| AbsName {
            name: name.into(),
            books,
        })
        .collect();
    rows.sort_by_cached_key(|a| natural_key(&a.name));
    rows
}

pub(crate) fn key(server: &str, name: &str) -> String {
    if server.is_empty() {
        id(name)
    } else {
        server.into()
    }
}
fn authors(books: &[AbsBook]) -> Vec<AbsAuthor> {
    let mut grouped = BTreeMap::new();
    for b in books.iter().filter(|b| !b.author.is_empty()) {
        let k = key(&b.author_id, &b.author);
        grouped
            .entry(k.clone())
            .or_insert_with(|| AbsAuthor {
                id: k,
                name: b.author.clone(),
                books: 0,
            })
            .books += 1;
    }
    let mut rows: Vec<_> = grouped.into_values().collect();
    rows.sort_by_cached_key(|a| natural_key(&a.name));
    rows
}

fn series(books: &[AbsBook]) -> Vec<AbsSeries> {
    let mut grouped = BTreeMap::new();
    for b in books.iter().filter(|b| !b.series.is_empty()) {
        grouped
            .entry(key(&b.series_id, &b.series))
            .or_insert_with(Vec::new)
            .push(b.clone());
    }
    let mut rows: Vec<_> = grouped
        .into_iter()
        .map(|(name, mut books)| {
            in_series_order(&mut books);
            AbsSeries {
                id: name,
                name: books[0].series.clone(),
                first_book: Some(books[0].id.clone().into()),
                books: books.len() as u32,
                seconds: books.iter().map(|b| b.seconds).sum(),
            }
        })
        .collect();
    rows.sort_by_cached_key(|s| natural_key(&s.name));
    rows
}

fn data(read: &AbsRead, mut books: Vec<AbsBook>) -> Option<AbsData> {
    Some(match read {
        AbsRead::Books {
            sort,
            collapse_series,
            ..
        } => {
            if *collapse_series {
                let groups = series(&books);
                books.retain(|b| b.series.is_empty());
                books.extend(groups.into_iter().map(|s| AbsBook {
                    id: s.id,
                    title: s.name,
                    series_count: Some(s.books),
                    first_book: s.first_book,
                    seconds: s.seconds,
                    ..Default::default()
                }));
            }
            match sort {
                AbsSort::Author => books.sort_by_cached_key(|b| natural_key(&b.author)),
                AbsSort::Duration => books.sort_by_key(|b| std::cmp::Reverse(b.seconds)),
                AbsSort::Added | AbsSort::Title => {}
            }
            AbsData::Books(books)
        }
        AbsRead::Authors => AbsData::Authors(authors(&books)),
        AbsRead::Narrators => AbsData::Narrators(names(&books, |b| &b.narrator)),
        AbsRead::SeriesList => AbsData::Series(series(&books)),
        AbsRead::Author(key) => {
            books.retain(|b| self::key(&b.author_id, &b.author) == *key);
            AbsData::Author(AbsAuthorPage {
                series: series(&books),
                books,
            })
        }
        AbsRead::Series(key) => {
            books.retain(|b| self::key(&b.series_id, &b.series) == *key);
            in_series_order(&mut books);
            AbsData::Books(books)
        }
        AbsRead::Narrator(name) => {
            books.retain(|b| b.narrator == *name);
            AbsData::Books(books)
        }
        AbsRead::Search(q) => {
            let needle = q.trim().to_lowercase();
            let hit = |s: &str| s.to_lowercase().contains(&needle);
            let mut found = AbsFound {
                authors: authors(&books),
                series: series(&books),
                narrators: names(&books, |b| &b.narrator),
                ..Default::default()
            };
            found.authors.retain(|a| hit(&a.name));
            found.series.retain(|s| hit(&s.name));
            found.narrators.retain(|n| hit(&n.name));
            books.retain(|b| hit(&b.title) || hit(&b.author) || hit(&b.series) || hit(&b.narrator));
            found.books = books;
            AbsData::Found(found)
        }
        _ => return None,
    })
}

pub(super) fn group_list(read: &AbsRead) -> Option<AbsRead> {
    match read {
        AbsRead::Playlists | AbsRead::Playlist(_) => Some(AbsRead::Playlists),
        AbsRead::Collections | AbsRead::Collection(_) => Some(AbsRead::Collections),
        _ => None,
    }
}

pub(super) fn groups(read: &AbsRead, mut groups: Vec<AbsGroup>, books: &[AbsBook]) -> AbsData {
    let saved: HashMap<_, _> = books.iter().map(|b| (&b.id, b)).collect();
    if let AbsRead::Playlist(key) | AbsRead::Collection(key) = read {
        let rows = groups
            .iter()
            .find(|g| g.id == *key)
            .into_iter()
            .flat_map(|g| &g.members)
            .filter_map(|id| saved.get(id).copied().cloned())
            .collect();
        return AbsData::Books(rows);
    }
    for g in &mut groups {
        g.members.retain(|id| saved.contains_key(id));
        g.books = g.members.len() as u32;
        g.seconds = g.members.iter().map(|id| saved[id].seconds).sum();
    }
    groups.retain(|g| g.books > 0);
    AbsData::Groups(groups)
}

pub(super) struct Projection {
    sequence: u64,
    library: String,
    read: AbsRead,
    books: Vec<AbsBook>,
}

// A stalled server must never block a downloaded series, search or alphabet.
pub(super) fn worker(done: Sender<Reply>) -> Option<Sender<Projection>> {
    let (tx, rx) = channel::<Projection>();
    std::thread::Builder::new()
        .name("abs-saved".into())
        .spawn(move || {
            for Projection {
                sequence,
                library,
                read,
                books,
            } in rx
            {
                let result = data(&read, books)
                    .map(|rows| Answer::Saved(whole_page(&read, rows)))
                    .unwrap_or(Answer::Offline);
                if done
                    .send(Reply {
                        failed_endpoint: None,
                        sequence,
                        key: Key::Browse(library, read),
                        refresh: None,
                        result: Ok(result),
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .ok()
        .map(|_| tx)
}

impl Runtime {
    pub(super) fn abs_saved_rows(&self, library: &str) -> Vec<AbsBook> {
        self.abs_listening_downloads(library)
            .map(|b| self.abs_listening_place(b, library))
            .collect()
    }

    pub(super) fn abs_offline_page(&mut self, library: &str, read: &AbsRead) -> bool {
        if self
            .ui
            .abs
            .library()
            .is_none_or(|l| l.podcasts || l.id != library)
            || !matches!(
                read,
                AbsRead::Books { .. }
                    | AbsRead::Authors
                    | AbsRead::Author(_)
                    | AbsRead::Narrators
                    | AbsRead::Narrator(_)
                    | AbsRead::SeriesList
                    | AbsRead::Series(_)
                    | AbsRead::Search(_)
            )
        {
            return false;
        }
        let mut books = self.abs_saved_rows(library);
        let browser = &mut self.audiobookshelf.browser;
        if let Some(tx) = &browser.saved {
            let key = Key::Browse(library.into(), read.clone());
            let sequence = browser.pending.issue(key.clone());
            match tx.send(Projection {
                sequence,
                library: library.into(),
                read: read.clone(),
                books,
            }) {
                Ok(()) => return true,
                Err(err) => {
                    books = err.0.books;
                    browser.pending.accept(&key, sequence);
                }
            }
        }
        let Some(page) = data(read, books) else {
            return false;
        };
        self.abs_show(whole_page(read, page));
        if !local(read) {
            self.ui.abs.refresh_on_connect(read);
        }
        self.dirty.mark_render();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn books() -> Vec<AbsBook> {
        ["2", "1"]
            .into_iter()
            .map(|n| AbsBook {
                id: n.into(),
                title: format!("Volume {n}"),
                series: "Cradle".into(),
                sequence: n.into(),
                author: "Will Wight".into(),
                narrator: "Reader".into(),
                seconds: 50,
                ..Default::default()
            })
            .collect()
    }
    #[test]
    fn offline_series_use_first_cover_and_numeric_order() {
        let AbsData::Books(rows) = data(
            &AbsRead::Books {
                sort: AbsSort::Title,
                collapse_series: true,
                offset: 0,
            },
            books(),
        )
        .unwrap() else {
            panic!()
        };
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].series_count, Some(2));
        assert_eq!(rows[0].first_book.as_deref(), Some("1"));
        let AbsData::Books(rows) = data(&AbsRead::Series(rows[0].id.clone()), books()).unwrap()
        else {
            panic!()
        };
        assert_eq!(rows[0].sequence, "1");
        assert_eq!(rows[1].sequence, "2");
    }
    #[test]
    fn search_and_author_use_saved_records() {
        let AbsData::Found(found) = data(&AbsRead::Search("wIGht".into()), books()).unwrap() else {
            panic!()
        };
        assert_eq!(found.books.len(), 2);
        let AbsData::Author(page) =
            data(&AbsRead::Author(found.authors[0].id.clone()), books()).unwrap()
        else {
            panic!()
        };
        assert_eq!(page.series[0].name, "Cradle");
        assert_eq!(page.books.len(), 2);
    }
    #[test]
    fn playlist_filters_missing_books_in_saved_order() {
        let list = vec![AbsGroup {
            id: "mix".into(),
            members: vec!["1".into(), "missing".into(), "2".into()],
            ..Default::default()
        }];
        let AbsData::Groups(filtered) = groups(&AbsRead::Playlists, list.clone(), &books()) else {
            panic!()
        };
        assert_eq!(filtered[0].seconds, 100);
        assert_eq!(filtered[0].books, 2);
        let AbsData::Books(rows) = groups(&AbsRead::Playlist("mix".into()), list, &books()) else {
            panic!()
        };
        assert_eq!(rows[0].id, "1");
        assert_eq!(rows[1].id, "2");
    }
}
