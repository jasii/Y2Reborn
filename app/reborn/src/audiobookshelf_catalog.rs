//! Disk-backed Books, Authors and Series lists. Only the browse worker writes SQLite.
//! Each sort keeps the exact server order. A replacement is published in one
//! transaction, so interrupted scans never overwrite the last complete list.
use super::*;
use rusqlite::{params, Connection, OptionalExtension};
use std::time::{SystemTime, UNIX_EPOCH};

// Bound automatic loading on the Y2. Larger lists continue from disk on demand.
const PREFETCH_BOOKS: u32 = 5000;

pub(super) fn prefetch(page: &AbsDelivered) -> Option<AbsRead> {
    (matches!(page.read, AbsRead::Books { .. })
        && page.more
        && page.next > page.read.offset()
        && page.next < PREFETCH_BOOKS)
        .then(|| page.read.at(page.next))
}

const REFRESH_SECONDS: u64 = 6 * 60 * 60;

pub(super) fn supported(read: &AbsRead) -> bool {
    matches!(
        read,
        AbsRead::Books { .. } | AbsRead::Authors | AbsRead::SeriesList | AbsRead::Series(_)
    )
}

fn scope(client: &Client, library: &str, read: &AbsRead) -> String {
    account_scope(&client.credentials(), library, read)
}

pub(crate) fn account_scope(c: &Credentials, library: &str, read: &AbsRead) -> String {
    // Store no token, headers or server address in the index.
    use std::hash::{Hash, Hasher};
    let mut key = std::collections::hash_map::DefaultHasher::new();
    (&c.url, &c.user_id, &c.user, library, read.key()).hash(&mut key);
    let prefix = if matches!(read, AbsRead::Collections | AbsRead::Playlists) {
        "groups-"
    } else if listening::is(read) {
        "listening-"
    } else {
        ""
    };
    format!("{prefix}{:016x}", key.finish())
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn open(path: &Path) -> Option<Connection> {
    std::fs::create_dir_all(path.parent()?).ok()?;
    let db = Connection::open(path).ok()?;
    db.execute_batch(
        "PRAGMA cache_size=-512;
        CREATE TABLE IF NOT EXISTS lists (
            scope TEXT NOT NULL, staging INTEGER NOT NULL, start INTEGER NOT NULL,
            saved INTEGER NOT NULL, more INTEGER NOT NULL, body BLOB NOT NULL,
            PRIMARY KEY(scope,staging,start)
        ) WITHOUT ROWID;
        DELETE FROM lists WHERE staging=1;",
    )
    .ok()?;
    Some(db)
}

fn store(db: &mut Connection, key: &str, page: &AbsDelivered) -> rusqlite::Result<()> {
    let bytes = match &page.data {
        AbsData::Books(rows) => serde_json::to_vec(rows),
        AbsData::Authors(rows) => serde_json::to_vec(rows),
        AbsData::Groups(rows) => serde_json::to_vec(rows),
        AbsData::Series(rows) => serde_json::to_vec(rows),
        _ => return Err(rusqlite::Error::InvalidQuery),
    }
    .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    let offset = page.read.offset();
    let tx = db.transaction()?;
    if offset == 0 {
        tx.execute("DELETE FROM lists WHERE scope=? AND staging=1", [key])?;
    }
    tx.execute(
        "INSERT INTO lists VALUES (?,1,?,?,?,?)",
        params![key, offset, now(), page.more, bytes],
    )?;
    if !page.more {
        tx.execute("DELETE FROM lists WHERE scope=? AND staging=0", [key])?;
        tx.execute("UPDATE lists SET staging=0 WHERE scope=?", [key])?;
    }
    tx.commit()
}

/// Assemble consecutive cached batches on the worker, leaving the UI with one
/// ordered list. The single SQLite owner never publishes a scan during this read.
fn lookup(db: &Connection, key: &str, read: &AbsRead) -> Option<(AbsDelivered, bool)> {
    let (mut page, mut stale) = batch(db, key, read)?;
    while let Some(next) = prefetch(&page) {
        let Some((tail, tail_stale)) = batch(db, key, &next) else {
            break;
        };
        let (AbsData::Books(books), AbsData::Books(more)) = (&mut page.data, tail.data) else {
            break;
        };
        stale |= tail_stale;
        books.extend(more);
        page.next = tail.next;
        page.more = tail.more;
    }
    Some((page, stale))
}

fn batch(db: &Connection, key: &str, read: &AbsRead) -> Option<(AbsDelivered, bool)> {
    let (saved, more, body, staging): (u64, bool, Vec<u8>, bool) = db
        .query_row(
            // A cold scan can serve batches already fetched. Never mix a replacement
            // into an older complete list, even if the new list is longer.
            "SELECT saved,more,body,staging FROM lists WHERE scope=?1 AND start=?2
             AND (staging=0 OR NOT EXISTS
                 (SELECT 1 FROM lists WHERE scope=?1 AND staging=0 AND start=0))",
            params![key, read.offset()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()
        .ok()??;
    let data = match read {
        AbsRead::Books { .. } | AbsRead::Series(_) | AbsRead::Shelf(_) => {
            AbsData::Books(serde_json::from_slice(&body).ok()?)
        }
        AbsRead::SeriesList => AbsData::Series(serde_json::from_slice(&body).ok()?),
        AbsRead::Playlists | AbsRead::Collections => {
            AbsData::Groups(serde_json::from_slice(&body).ok()?)
        }
        AbsRead::Authors => AbsData::Authors(serde_json::from_slice(&body).ok()?),
        _ => return None,
    };
    // Keep older catalogs usable offline and refresh missing cover IDs on reconnect.
    let missing_covers = match &data {
        AbsData::Series(rows) => rows.iter().any(|s| s.books > 0 && s.first_book.is_none()),
        AbsData::Books(rows) => rows
            .iter()
            .any(|b| b.series_count.is_some() && b.first_book.is_none()),
        _ => false,
    };
    let mut page = whole_page(read, data);
    page.more = more;
    page.next += read.offset();
    Some((
        page,
        staging
            || missing_covers
            || now()
                .checked_sub(saved)
                .is_none_or(|age| age >= REFRESH_SECONDS),
    ))
}

struct Scan {
    key: String,
    client: Client,
    library: String,
    read: AbsRead,
    progress: Option<Progresses>,
    total: Option<u32>,
}

impl Scan {
    fn fetch(&mut self) -> Result<AbsDelivered, Error> {
        let AbsRead::Books {
            collapse_series,
            sort,
            offset,
        } = self.read
        else {
            return read_page(&self.client, &self.library, &self.read);
        };
        let (sort, descending) = sort_of(sort);
        let query = ItemsQuery {
            paging: Paging {
                limit: Some(ABS_BATCH),
                page: Some(offset / ABS_BATCH),
                descending,
            },
            sort: Some(sort),
            collapse_series,
            ..ItemsQuery::default()
        };
        let page = self.client.items(&self.library, &query)?;
        let next = offset + page.results.len() as u32;
        if self.total.is_some_and(|total| total != page.total)
            || (next < page.total && page.results.len() != ABS_BATCH as usize)
            || next > page.total
        {
            return Err(Error::BadResponse(
                "The library changed during sync. Try again.".into(),
            ));
        }
        self.total = Some(page.total);
        let progress = self
            .progress
            .get_or_insert_with(|| progresses(&self.client));
        Ok(AbsDelivered {
            read: self.read.clone(),
            more: next < page.total,
            next,
            data: AbsData::Books(catalog_books(&page.results, progress, &self.read)),
        })
    }
}

pub(super) struct Catalog {
    path: PathBuf,
    db: Option<Connection>,
    scan: Option<Scan>,
    refresh: Sender<(String, Credentials)>,
}

impl Catalog {
    pub(super) fn new(path: PathBuf, refresh: Sender<(String, Credentials)>) -> Self {
        Self {
            path,
            db: None,
            scan: None,
            refresh,
        }
    }

    pub(super) fn clear(&mut self) {
        self.scan = None;
        // Membership is part of the downloaded library, even after clearing browse data.
        if self.db.is_none() && self.path.exists() {
            self.db = open(&self.path);
        }
        if let Some(db) = &self.db {
            let _ = db.execute(
                "DELETE FROM lists WHERE scope NOT LIKE 'groups-%'
                 AND scope NOT LIKE 'listening-%'",
                [],
            );
        }
    }

    // Unlike the catalog, listening positions refresh on every online visit.
    pub(super) fn snapshot(
        &mut self,
        client: &Client,
        library: &str,
        read: &AbsRead,
    ) -> Option<AbsDelivered> {
        if self.db.is_none() {
            self.db = open(&self.path);
        }
        let db = self.db.as_ref()?;
        let key = scope(client, library, read);
        lookup(db, &key, read)
            .or_else(|| lookup(db, key.strip_prefix("listening-")?, read))
            .map(|(page, _)| page)
    }

    pub(super) fn save_snapshot(&mut self, client: &Client, library: &str, page: &AbsDelivered) {
        if self.db.is_none() {
            self.db = open(&self.path);
        }
        if let Some(db) = &mut self.db {
            let _ = store(db, &scope(client, library, &page.read), page);
        }
    }

    pub(super) fn syncing(&self) -> bool {
        self.scan.is_some()
    }

    pub(super) fn read(
        &mut self,
        client: &Client,
        library: &str,
        read: &AbsRead,
        online: bool,
    ) -> Result<Answer, Error> {
        let key = scope(client, library, read);
        if self.db.is_none() {
            self.db = open(&self.path);
        }
        let hit = self.db.as_ref().and_then(|db| lookup(db, &key, read));
        let active = self.scan.as_ref().is_some_and(|scan| scan.key == key);
        if online
            && self.db.is_some()
            && read.offset() == 0
            && !active
            && hit.as_ref().is_none_or(|(_, stale)| *stale)
        {
            self.scan = Some(Scan {
                key: key.clone(),
                client: client.clone(),
                library: library.into(),
                read: read.clone(),
                progress: None,
                total: None,
            });
        }
        if let Some((page, _)) = hit {
            return Ok(Answer::Browsed(page));
        }
        if !online {
            return Ok(Answer::Offline);
        }
        if let Some(scan) = self
            .scan
            .take_if(|scan| scan.key == key && scan.read == *read)
        {
            return self.advance(scan).map(Answer::Browsed);
        }
        read_page(client, library, read).map(Answer::Browsed)
    }

    fn advance(&mut self, mut scan: Scan) -> Result<AbsDelivered, Error> {
        let before = scan.client.credentials().access;
        let result = scan.fetch();
        let after = scan.client.credentials();
        if before != after.access {
            let _ = self.refresh.send((before, after));
        }
        let page = result?;
        if let Some(db) = &mut self.db {
            if store(db, &scan.key, &page).is_ok() && page.more {
                scan.read = scan.read.at(page.next);
                self.scan = Some(scan);
            }
        }
        Ok(page)
    }

    /// One batch between foreground requests. A failure leaves the old copy intact.
    pub(super) fn step(&mut self) -> Result<(), Error> {
        if let Some(scan) = self.scan.take() {
            self.advance(scan)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collapsed_series_uses_its_own_id_count_and_cache() {
        let items: Vec<LibraryItem> = serde_json::from_value(serde_json::json!([
            {"id":"b1","media":{"metadata":{"title":"Dune"}}},
            {"id":"b2","collapsedSeries":{"id":"s1","name":"The Saga","numBooks":3,
             "libraryItemIds":["first","b2","last"]},
             "media":{"metadata":{"title":"Volume One"}}}
        ]))
        .unwrap();
        let grouped = AbsRead::Books {
            collapse_series: true,
            sort: AbsSort::Title,
            offset: 0,
        };
        let plain = AbsRead::Books {
            collapse_series: false,
            sort: AbsSort::Title,
            offset: 0,
        };
        let client = Client::new("https://abs.example", None).unwrap();
        let key = scope(&client, "a", &grouped);
        assert_ne!(key, scope(&client, "a", &plain));
        let rows = catalog_books(&items, &Progresses::new(), &grouped);
        assert_eq!(rows[0].series_count, None);
        assert_eq!(rows[1].series_count, Some(3));
        assert_eq!(rows[1].id, "s1");
        assert_eq!(rows[1].first_book.as_deref(), Some("first"));
        assert_eq!(rows[1].title, "The Saga");
        let mut db = open(Path::new(":memory:")).unwrap();
        let page = whole_page(&grouped, AbsData::Books(rows));
        store(&mut db, &key, &page).unwrap();
        assert_eq!(lookup(&db, &key, &grouped), Some((page, false)));
        let mut fallback = items.clone();
        fallback[1]
            .collapsed_series
            .as_mut()
            .unwrap()
            .library_item_ids
            .clear();
        let mut old = catalog_books(&fallback, &Progresses::new(), &grouped);
        assert_eq!(old[1].first_book.take().as_deref(), Some("b2"));
        // A missing field matches the original catalog format.
        let legacy = whole_page(&grouped, AbsData::Books(old));
        store(&mut db, &key, &legacy).unwrap();
        assert_eq!(lookup(&db, &key, &grouped), Some((legacy, true)));
        let rows = catalog_books(&items, &Progresses::new(), &plain);
        assert_eq!(rows[1].id, "b2");
        assert_eq!(rows[1].series_count, None);
    }

    fn page(id: &str, offset: u32, more: bool) -> AbsDelivered {
        AbsDelivered {
            read: AbsRead::Books {
                collapse_series: false,
                sort: AbsSort::Title,
                offset,
            },
            next: offset + 1,
            more,
            data: AbsData::Books(vec![AbsBook {
                id: id.into(),
                ..Default::default()
            }]),
        }
    }

    #[test]
    fn a_failed_replacement_leaves_the_complete_list_readable() {
        let mut db = open(Path::new(":memory:")).unwrap();
        let old = page("old", 0, false);
        let first = page("first", 0, true);
        let last = page("last", 1, false);
        store(&mut db, "cold", &first).unwrap();
        assert_eq!(
            lookup(&db, "cold", &first.read),
            Some((first.clone(), true))
        );
        store(&mut db, "a", &old).unwrap();
        store(&mut db, "a", &first).unwrap();
        assert_eq!(lookup(&db, "a", &old.read).unwrap().0, old);
        assert!(lookup(&db, "b", &old.read).is_none());
        store(&mut db, "a", &last).unwrap();
        let (all, stale) = lookup(&db, "a", &first.read).unwrap();
        assert!(!stale && !all.more);
        assert_eq!(all.next, 2);
        assert!(matches!(all.data, AbsData::Books(b) if b[0].id == "first" && b[1].id == "last"));
        assert_eq!(lookup(&db, "a", &last.read).unwrap().0, last);
        store(&mut db, "a", &old).unwrap();
        assert!(lookup(&db, "a", &last.read).is_none());
    }

    #[test]
    fn listening_snapshots_are_library_specific_and_empty_refresh_replaces_old_rows() {
        let client = Client::new("https://abs.example", None).unwrap();
        let read = AbsRead::Shelf(reborn_ui::audiobookshelf_browse::CONTINUE_LISTENING.into());
        let mut cache = Catalog::new(PathBuf::from(":memory:"), channel().0);
        assert!(cache.snapshot(&client, "one", &read).is_none());
        let first = whole_page(
            &read,
            AbsData::Books(vec![AbsBook {
                id: "b1".into(),
                ..AbsBook::default()
            }]),
        );
        cache.save_snapshot(&client, "one", &first);
        cache.clear();
        assert!(cache.snapshot(&client, "two", &read).is_none());
        assert_eq!(cache.snapshot(&client, "one", &read), Some(first));
        let empty = whole_page(&read, AbsData::Books(Vec::new()));
        cache.save_snapshot(&client, "one", &empty);
        assert_eq!(cache.snapshot(&client, "one", &read), Some(empty));
    }

    #[test]
    fn offline_books_open_with_all_cached_batches_and_no_network() {
        let client = Client::new("https://abs.example", None).unwrap();
        let first = page("one", 0, true);
        let key = scope(&client, "a", &first.read);
        let mut db = open(Path::new(":memory:")).unwrap();
        store(&mut db, &key, &first).unwrap();
        store(&mut db, &key, &page("two", 1, true)).unwrap();
        let (partial, _) = lookup(&db, &key, &first.read).unwrap();
        assert_eq!(prefetch(&partial), Some(first.read.at(2)));
        store(&mut db, &key, &page("three", 2, false)).unwrap();
        let mut cache = Catalog::new(PathBuf::new(), channel().0);
        cache.db = Some(db);
        assert!(matches!(cache.read(&client, "a", &first.read, false),
            Ok(Answer::Browsed(data)) if data.next == 3 && !data.more));
        assert!(!cache.syncing());
        assert_eq!(prefetch(&page("bound", PREFETCH_BOOKS - 1, true)), None);
    }

    #[test]
    fn series_and_their_books_have_separate_offline_entries() {
        let client = Client::new("https://abs.example", None).unwrap();
        let mut db = open(Path::new(":memory:")).unwrap();
        let series = whole_page(
            &AbsRead::SeriesList,
            AbsData::Series(vec![AbsSeries {
                first_book: Some("book".into()),
                id: "s".into(),
                name: "Cradle".into(),
                books: 1,
                seconds: 100,
            }]),
        );
        let detail = whole_page(&AbsRead::Series("s".into()), page("book", 0, false).data);
        for entry in [&series, &detail] {
            assert!(supported(&entry.read));
            store(&mut db, &scope(&client, "books", &entry.read), entry).unwrap();
        }
        for entry in [series, detail] {
            let key = scope(&client, "books", &entry.read);
            let (cached, _) = lookup(&db, &key, &entry.read).unwrap();
            assert_eq!(cached, entry);
        }
    }

    #[test]
    fn authors_survive_restart_and_stay_in_their_own_library() {
        let dir = std::env::temp_dir().join(format!("abs-catalog-{}", std::process::id()));
        let path = dir.join("test.sqlite");
        let client = Client::new("https://abs.example", None).unwrap();
        let key = scope(&client, "a", &AbsRead::Authors);
        let authors = whole_page(
            &AbsRead::Authors,
            AbsData::Authors(vec![AbsAuthor {
                id: "a1".into(),
                name: "Writer".into(),
                books: 2,
            }]),
        );
        {
            let mut db = open(&path).unwrap();
            store(&mut db, &key, &authors).unwrap();
        }
        let mut cache = Catalog::new(path.clone(), channel().0);
        assert!(matches!(cache.read(&client, "a", &AbsRead::Authors, false),
            Ok(Answer::Browsed(data)) if data == authors));
        assert!(matches!(
            cache.read(&client, "b", &AbsRead::Authors, false),
            Ok(Answer::Offline)
        ));
        assert!(!cache.syncing());
        let groups = whole_page(&AbsRead::Playlists, AbsData::Groups(vec![]));
        cache.save_snapshot(&client, "a", &groups);
        cache.clear();
        drop(cache);
        let mut cache = Catalog::new(path.clone(), channel().0);
        assert_eq!(
            cache.snapshot(&client, "a", &AbsRead::Playlists),
            Some(groups)
        );
        assert!(cache.snapshot(&client, "b", &AbsRead::Playlists).is_none());
        assert!(cache.snapshot(&client, "a", &AbsRead::Authors).is_none());
        drop(cache);
        let _ = std::fs::remove_file(path);
        let _ = std::fs::remove_dir(dir);
    }
}
