//! Navidrome metadata only. The existing network worker owns the connection and
//! takes at most one extra page between foreground jobs. Media lives elsewhere.
use super::*;
use rusqlite::{params, Connection};
use std::collections::VecDeque;
use std::time::{SystemTime, UNIX_EPOCH};

const AZ: AlbumKind = AlbumKind::AlphabeticalByName;
// Bound automatic expansion to 50 pages. Longer lists continue from the
// on-disk catalog when the listener approaches the loaded end.
const AUTO_THROUGH: u32 = 49 * NAVIDROME_BATCH;
const MAX_WAITING: usize = 16;

pub(super) fn home_lists() -> [Browse; 2] {
    [
        Browse::Artists,
        Browse::AlbumList {
            kind: AZ,
            offset: 0,
        },
    ]
}

fn stale(browse: &Browse, saved: u64, draft: bool) -> bool {
    let ttl = match browse {
        Browse::Artists | Browse::AlbumList { .. } => 15 * 60,
        _ => 5 * 60,
    };
    draft || now().checked_sub(saved).is_none_or(|age| age >= ttl)
}

/// The configured primary (including its path), not whichever LAN alias answered.
/// None means the combined Subsonic view and cannot collide with a folder ID.
/// Only the combined view is requested today. A folder selector must supply the
/// same musicFolderId to both the endpoint and this key.
pub(crate) fn scope(credentials: &Credentials, folder: Option<&str>) -> String {
    let primary = credentials.url.trim().trim_end_matches('/');
    serde_json::json!([primary, credentials.user, folder]).to_string()
}

fn resource(browse: &Browse) -> Option<(String, u32)> {
    match browse {
        Browse::Artists => Some(("artists".into(), 0)),
        Browse::Artist(id) => Some((format!("artist:{id}"), 0)),
        Browse::Album(id) => Some((format!("album:{id}"), 0)),
        Browse::AlbumList { kind: AZ, offset } => Some(("az".into(), *offset)),
        _ => None,
    }
}

pub(super) fn supported(browse: &Browse) -> bool {
    matches!(
        browse,
        Browse::Artists | Browse::Artist(_) | Browse::Album(_) | Browse::AlbumList { kind: AZ, .. }
    )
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
        CREATE TABLE IF NOT EXISTS catalog (
          scope TEXT NOT NULL, list TEXT NOT NULL, draft INTEGER NOT NULL,
          start INTEGER NOT NULL, saved INTEGER NOT NULL, more INTEGER NOT NULL,
          body BLOB NOT NULL, PRIMARY KEY(scope,list,draft,start)
        ) WITHOUT ROWID;
        CREATE TABLE IF NOT EXISTS album_songs (
          scope TEXT NOT NULL, album TEXT NOT NULL, song TEXT NOT NULL,
          PRIMARY KEY(scope,album,song)
        ) WITHOUT ROWID;
        CREATE INDEX IF NOT EXISTS by_song ON album_songs(scope,song);
        DELETE FROM catalog AS d WHERE draft=1 AND EXISTS
          (SELECT 1 FROM catalog AS p WHERE p.scope=d.scope AND p.list=d.list AND p.draft=0);",
    )
    .ok()?;
    Some(db)
}

fn lookup(db: &Connection, owner: &str, browse: &Browse) -> Option<(Delivered, bool)> {
    let (list, offset) = resource(browse)?;
    // During a first sync the completed batches can already be used. During
    // replacement, readers see only the previous complete generation.
    let (saved, more, bytes, draft): (u64, bool, Vec<u8>, bool) = db
        .query_row(
            "SELECT saved,more,body,draft FROM catalog WHERE scope=?1 AND list=?2 AND start=?3
         AND (draft=0 OR NOT EXISTS (SELECT 1 FROM catalog
              WHERE scope=?1 AND list=?2 AND draft=0 AND start=0))",
            params![owner, list, offset],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .ok()?;
    let page = match browse {
        Browse::Artists => artist_list(serde_json::from_slice(&bytes).ok()?),
        Browse::Artist(id) => Delivered::Artist {
            id: id.clone(),
            albums: serde_json::from_slice(&bytes).ok()?,
        },
        Browse::Album(id) => Delivered::Album {
            id: id.clone(),
            page: serde_json::from_slice(&bytes).ok()?,
        },
        Browse::AlbumList { kind: AZ, .. } => Delivered::AlbumList {
            kind: AZ,
            offset,
            more,
            albums: serde_json::from_slice(&bytes).ok()?,
        },
        _ => return None,
    };
    Some((page, stale(browse, saved, draft)))
}

fn store(
    db: &mut Connection,
    owner: &str,
    browse: &Browse,
    page: &Delivered,
) -> rusqlite::Result<()> {
    let (list, offset) = resource(browse).ok_or(rusqlite::Error::InvalidQuery)?;
    let more = matches!(page, Delivered::AlbumList { more: true, .. });
    let bytes = match page {
        Delivered::Artists(rows) => serde_json::to_vec(rows),
        Delivered::Artist { albums, .. } | Delivered::AlbumList { albums, .. } => {
            serde_json::to_vec(albums)
        }
        Delivered::Album { page, .. } => serde_json::to_vec(page),
        _ => return Err(rusqlite::Error::InvalidQuery),
    }
    .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    let tx = db.transaction()?;
    if let Delivered::Album { id, page } = page {
        tx.execute(
            "DELETE FROM album_songs WHERE scope=? AND album=?",
            params![owner, id],
        )?;
        let mut insert = tx.prepare("INSERT OR IGNORE INTO album_songs VALUES (?,?,?)")?;
        for song in &page.songs {
            insert.execute(params![owner, id, song.id])?;
        }
    }
    if offset == 0 {
        tx.execute(
            "DELETE FROM catalog WHERE scope=? AND list=? AND draft=1",
            params![owner, list],
        )?;
    }
    tx.execute(
        "INSERT INTO catalog VALUES(?,?,1,?,?,?,?)",
        params![owner, list, offset, now(), more, bytes],
    )?;
    if !more {
        tx.execute(
            "DELETE FROM catalog WHERE scope=? AND list=? AND draft=0",
            params![owner, list],
        )?;
        tx.execute(
            "UPDATE catalog SET draft=0 WHERE scope=? AND list=? AND draft=1",
            params![owner, list],
        )?;
    }
    tx.commit()
}

/// Join contiguous pages of one generation. A draft may end before the
/// requested limit, in which case the UI keeps the normal paging tail.
fn prefix(db: &Connection, owner: &str, through: u32) -> Option<Delivered> {
    let mut all = Vec::new();
    let mut offset = 0;
    loop {
        let query = Browse::AlbumList { kind: AZ, offset };
        let Some((Delivered::AlbumList { albums, more, .. }, _)) = lookup(db, owner, &query) else {
            return (!all.is_empty()).then_some(Delivered::AlbumList {
                kind: AZ,
                offset: 0,
                albums: all,
                more: true,
            });
        };
        all.extend(albums);
        if !more || offset >= through {
            return Some(Delivered::AlbumList {
                kind: AZ,
                albums: all,
                offset: 0,
                more,
            });
        }
        offset = offset.checked_add(NAVIDROME_BATCH)?;
    }
}

struct Scan {
    credentials: Credentials,
    owner: String,
    sequence: u64,
    next: Browse,
    through: u32,
    replacing: bool,
    first_ids: HashSet<String>,
}

impl Scan {
    fn matches(&self, owner: &str, browse: &Browse) -> bool {
        self.owner == owner
            && (self.next == *browse
                || matches!(
                    (&self.next, browse),
                    (
                        Browse::AlbumList { kind: AZ, .. },
                        Browse::AlbumList { kind: AZ, .. }
                    )
                ))
    }

    fn fetch(&self) -> Result<Delivered, Error> {
        read(&Client::from_credentials(&self.credentials)?, &self.next)
    }
}

pub(super) struct Catalog {
    path: PathBuf,
    db: Option<Connection>,
    queue: VecDeque<Scan>,
}

impl Catalog {
    pub(super) fn new(path: PathBuf) -> Self {
        Self {
            path,
            db: None,
            queue: VecDeque::new(),
        }
    }

    pub(super) fn reset(&mut self, clear: bool) {
        self.queue.clear();
        if clear {
            if let Some(db) = self.db.take() {
                let _ = db.execute_batch("DELETE FROM catalog; DELETE FROM album_songs;");
            }
            let _ = std::fs::remove_file(&self.path);
        }
    }

    pub(super) fn busy(&self) -> bool {
        !self.queue.is_empty()
    }

    fn queue_refresh(&mut self, job: &Job, browse: &Browse, owner: String, through: u32) {
        if self.queue.len() >= MAX_WAITING {
            return;
        }
        let next = if matches!(browse, Browse::AlbumList { .. }) {
            Browse::AlbumList {
                kind: AZ,
                offset: 0,
            }
        } else {
            browse.clone()
        };
        self.queue.push_back(Scan {
            owner,
            next,
            sequence: job.sequence,
            credentials: job.credentials.clone(),
            through,
            replacing: true,
            first_ids: HashSet::new(),
        });
    }

    /// A list left on screen can outlive its freshness window. Revalidate
    /// without resetting its rows to the first page.
    pub(super) fn check(&mut self, job: &Job, through: u32) {
        let Call::Browse(browse) = &job.call else {
            return;
        };
        let owner = scope(&job.credentials, None);
        if let Some(scan) = self.queue.iter_mut().find(|s| s.matches(&owner, browse)) {
            scan.through = scan.through.max(through);
            return;
        }
        if self.db.is_none() {
            self.db = open(&self.path);
        }
        let Some(db) = self.db.as_ref() else { return };
        let Some((list, offset)) = resource(browse) else {
            return;
        };
        // Opening the menu checks only timestamps, never decodes a whole list.
        let status = db.query_row(
            "SELECT saved,draft FROM catalog WHERE scope=? AND list=? AND start=?
             ORDER BY draft LIMIT 1",
            params![owner, list, offset],
            |row| Ok((row.get(0)?, row.get(1)?)),
        );
        let due = match status {
            Ok((saved, draft)) => stale(browse, saved, draft),
            Err(rusqlite::Error::QueryReturnedNoRows) => home_lists().contains(browse),
            Err(_) => false,
        };
        if due {
            self.queue_refresh(job, browse, owner, through);
        }
    }

    pub(super) fn browse(
        &mut self,
        job: &Job,
        browse: &Browse,
        online: bool,
    ) -> Result<Answer, Error> {
        if self.db.is_none() {
            self.db = open(&self.path);
        }
        let owner = scope(&job.credentials, None);
        let hit = self.db.as_ref().and_then(|db| lookup(db, &owner, browse));
        let offset = match browse {
            Browse::AlbumList { offset, .. } => *offset,
            _ => 0,
        };
        let index = self.queue.iter().position(|s| s.matches(&owner, browse));
        if let Some(i) = index {
            self.queue[i].through = self.queue[i].through.max(offset);
        }
        if let Some((page, stale)) = hit {
            let page = if matches!(
                browse,
                Browse::AlbumList {
                    kind: AZ,
                    offset: 0
                }
            ) {
                self.db
                    .as_ref()
                    .and_then(|db| prefix(db, &owner, AUTO_THROUGH))
                    .unwrap_or(page)
            } else {
                page
            };
            if stale && index.is_none() {
                self.queue_refresh(job, browse, owner, offset);
            }
            return Ok(Answer::Browsed(page));
        }
        if !online {
            return Ok(Answer::Offline);
        }
        let page = read(&Client::from_credentials(&job.credentials)?, browse)?;
        // Only append a contiguous page to a scan. A cache failure never
        // prevents returning a successful live result.
        if let Some(scan) = index
            .filter(|i| self.queue[*i].next == *browse)
            .and_then(|i| self.queue.remove(i))
        {
            self.record(scan, &page);
        } else if offset == 0 && index.is_none() {
            self.record(
                Scan {
                    owner,
                    next: browse.clone(),
                    sequence: job.sequence,
                    credentials: job.credentials.clone(),
                    through: 0,
                    replacing: false,
                    first_ids: HashSet::new(),
                },
                &page,
            );
        }
        Ok(Answer::Browsed(page))
    }

    fn record(&mut self, mut scan: Scan, page: &Delivered) -> Option<Reply> {
        let db = self.db.as_mut()?;
        // A server ignoring offset must not keep a background scan running forever.
        if let Delivered::AlbumList {
            albums, more: true, ..
        } = page
        {
            if !scan.first_ids.insert(albums.first()?.id.clone()) {
                return None;
            }
        }
        store(db, &scan.owner, &scan.next, page).ok()?;
        if let Delivered::AlbumList {
            more: true, offset, ..
        } = page
        {
            // During a cold scan expose progressively larger windows. Never
            // splice a draft into an already published list.
            let batches = offset / NAVIDROME_BATCH + 1;
            let published = "SELECT EXISTS(SELECT 1 FROM catalog
                WHERE scope=? AND list='az' AND draft=0 AND start=0)";
            let show = *offset > 0
                && *offset <= AUTO_THROUGH
                && (batches.is_power_of_two() || *offset == AUTO_THROUGH)
                && !db
                    .query_row(published, [&scan.owner], |r| r.get::<_, bool>(0))
                    .unwrap_or(true);
            let progress = show
                .then(|| prefix(db, &scan.owner, *offset))
                .flatten()
                .map(|data| Reply {
                    sequence: scan.sequence,
                    key: Key::Refresh,
                    result: Ok(Answer::Browsed(data)),
                });
            scan.next = Browse::AlbumList {
                kind: AZ,
                offset: offset.checked_add(NAVIDROME_BATCH)?,
            };
            self.queue.push_back(scan);
            return progress;
        }
        // A cold, multi-page scan can finish without another wheel event.
        // Publish the completed prefix even when the original request was live.
        if !scan.replacing && !matches!(scan.next,Browse::AlbumList{offset,..} if offset>0) {
            return None;
        }
        let updated = if matches!(scan.next, Browse::AlbumList { .. }) {
            prefix(db, &scan.owner, scan.through.max(AUTO_THROUGH))?
        } else {
            page.clone()
        };
        Some(Reply {
            sequence: scan.sequence,
            key: Key::Refresh,
            result: Ok(Answer::Browsed(updated)),
        })
    }

    pub(super) fn step(&mut self) -> Option<Reply> {
        let scan = self.queue.pop_front()?;
        match scan.fetch() {
            Ok(page) => self.record(scan, &page),
            Err(Error::NotFound) if matches!(scan.next, Browse::Artist(_) | Browse::Album(_)) => {
                if let Browse::Album(id) = &scan.next {
                    self.db
                        .as_ref()?
                        .execute(
                            "DELETE FROM album_songs WHERE scope=? AND album=?",
                            params![scan.owner, id],
                        )
                        .ok()?;
                }
                let (list, _) = resource(&scan.next)?;
                self.db
                    .as_ref()?
                    .execute(
                        "DELETE FROM catalog WHERE scope=? AND list=?",
                        params![scan.owner, list],
                    )
                    .ok()?;
                Some(Reply {
                    sequence: scan.sequence,
                    key: Key::Refresh,
                    result: Ok(Answer::Removed(scan.next)),
                })
            }
            Err(error) => Some(Reply {
                sequence: scan.sequence,
                key: Key::Refresh,
                result: Err(error),
            }),
        }
    }

    /// Update only the albums containing the song. Keep their original
    /// timestamps so an edit never extends the lifetime of stale metadata.
    pub(super) fn favorite_changed(
        &mut self,
        c: &Credentials,
        song: &str,
        starred: bool,
    ) -> rusqlite::Result<()> {
        let owner = scope(c, None);
        if self.db.is_none() {
            self.db = open(&self.path);
        }
        let Some(db) = &mut self.db else {
            return Ok(());
        };
        let tx = db.transaction()?;
        {
            let mut query = tx.prepare("SELECT album FROM album_songs WHERE scope=? AND song=?")?;
            let ids = query.query_map(params![owner, song], |r| r.get::<_, String>(0))?;
            for id in ids {
                let id = id?;
                let Some((Delivered::Album { mut page, .. }, _)) =
                    lookup(&tx, &owner, &Browse::Album(id.clone()))
                else {
                    continue;
                };
                for row in page.songs.iter_mut().filter(|s| s.id == song) {
                    row.links.starred = starred;
                }
                let body = serde_json::to_vec(&page)
                    .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
                tx.execute(
                    "UPDATE catalog SET body=? WHERE scope=? AND list=?",
                    params![body, owner, format!("album:{id}")],
                )?;
            }
        }
        tx.commit()
    }
}

#[cfg(test)]
#[path = "navidrome_catalog_tests.rs"]
mod tests;
