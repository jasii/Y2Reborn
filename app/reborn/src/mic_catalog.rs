//! Read published pages only, using the active account keys. Never request
//! network access or modify a service's cache for the microphone diagnostic.
use crate::Runtime;
use reborn_core::{AbsRead, AbsSort};
use rusqlite::{Connection, OpenFlags};
use std::{collections::HashSet, path::PathBuf, time::Duration};

#[derive(Default)]
pub(super) struct Catalog {
    names: HashSet<String>,
    music: Option<(PathBuf, String)>,
    books: (PathBuf, Vec<String>),
}

impl Catalog {
    pub(super) fn snapshot(rt: &Runtime) -> Self {
        Self::scoped(rt, &reborn_ui::SearchFilter::All)
    }

    pub(super) fn scoped(rt: &Runtime, filter: &reborn_ui::SearchFilter) -> Self {
        use reborn_ui::navidrome_browse::Load;
        let mut names = HashSet::new();
        for (allowed, entries) in [
            (
                filter.plex_scope() == Some(None) && rt.ui.plex.signed_in,
                &rt.ui.plex.entries,
            ),
            (
                filter.jellyfin_scope() == Some(None) && rt.ui.jf.signed_in,
                &rt.ui.jf.entries,
            ),
        ] {
            if allowed {
                for row in entries
                    .values()
                    .filter_map(|v| match v {
                        Load::Ready(rows) => Some(rows),
                        _ => None,
                    })
                    .flatten()
                    .take(3000)
                {
                    names.insert(row.title.clone());
                }
            }
        }
        use reborn_ui::SearchFilter::{All, Immich, SubWave, Videos};
        if matches!(filter, All | Immich) && rt.ui.immich.signed_in {
            if let Load::Ready(albums) = &rt.ui.immich.albums {
                names.extend(albums.iter().take(1000).map(|album| album.name.clone()));
            }
        }
        if matches!(filter, All | SubWave) {
            names.extend(rt.ui.radio.subwave_stations.iter().map(|s| s.name.clone()));
        }
        if matches!(filter, All) {
            names.extend(rt.ui.radio.stations.iter().map(|s| s.name.clone()));
        }
        if filter.includes_local() || matches!(filter, Videos) {
            for track in rt.model.library.tracks.iter().take(10000) {
                if matches!(filter, Videos) && !track.is_video() {
                    continue;
                }
                for value in [&track.artist, &track.album, &track.title] {
                    if !value.is_empty() && !names.contains(value) {
                        names.insert(value.clone());
                    }
                }
            }
        }
        let music = rt
            .navidrome
            .state
            .credentials
            .as_ref()
            .filter(|_| filter.includes_navidrome())
            .map(|c| {
                (
                    rt.root.join("cache/navidrome.sqlite"),
                    crate::navidrome::catalog::scope(c, None),
                )
            });
        let abs = &rt.audiobookshelf;
        let mut keys = Vec::new();
        if let Some(c) = abs
            .state
            .credentials
            .as_ref()
            .filter(|_| filter.includes_abs())
        {
            for library in abs.state.visible_libraries() {
                let mut key = |read| {
                    keys.push(crate::audiobookshelf_browse::catalog::account_scope(
                        c,
                        &library.id,
                        &read,
                    ))
                };
                key(AbsRead::Authors);
                for sort in AbsSort::ALL {
                    for collapse_series in [true, false] {
                        key(AbsRead::Books {
                            sort,
                            offset: 0,
                            collapse_series,
                        });
                    }
                }
            }
        }
        Self {
            names,
            music,
            books: (abs.storage.root.join("cache/audiobookshelf.sqlite"), keys),
        }
    }

    pub(super) fn load(&mut self) {
        if let Some((path, owner)) = &self.music {
            let _ = pages(
                path,
                "SELECT body FROM catalog WHERE scope=? AND draft=0
                AND list IN ('artists','az')
                UNION ALL SELECT body FROM catalog WHERE scope=?1 AND draft=0
                AND (list LIKE 'album:%' OR list LIKE 'artist:%') LIMIT 500",
                std::slice::from_ref(owner),
                &mut self.names,
            );
        }
        let _ = pages(
            &self.books.0,
            "SELECT body FROM lists WHERE scope=? AND staging=0 LIMIT 100",
            &self.books.1,
            &mut self.names,
        );
    }

    pub(super) fn best(&self, words: &str) -> Option<&str> {
        best(words, self.names.iter().map(String::as_str))
    }
}

fn pages(
    path: &std::path::Path,
    sql: &str,
    keys: &[String],
    names: &mut HashSet<String>,
) -> rusqlite::Result<()> {
    if keys.is_empty() {
        return Ok(());
    }
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(Duration::from_millis(30))?;
    let mut statement = db.prepare(sql)?;
    for key in keys {
        let mut rows = statement.query([key])?;
        while let Some(row) = rows.next()? {
            let bytes: &[u8] = row.get_ref(0)?.as_blob().unwrap_or_default();
            if let Ok(body) = serde_json::from_slice::<serde_json::Value>(bytes) {
                let items = body.as_array().or_else(|| body.get("songs")?.as_array());
                for item in items.into_iter().flatten() {
                    for field in ["name", "title", "artist", "album", "author", "series"] {
                        if let Some(s) = item
                            .get(field)
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.is_empty())
                        {
                            names.insert(s.to_owned());
                        }
                    }
                    if names.len() >= 40000 {
                        return Ok(());
                    }
                }
            }
        }
    }
    Ok(())
}

fn normalize(text: &str) -> String {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

// Compare word boundaries loosely. Keep the initial sound and consonants,
// folding unstressed vowels and common English spelling variations.
fn sounds(text: &str) -> String {
    let mut key = String::new();
    for c in text
        .replace("ph", "f")
        .replace("th", "t")
        .replace("nd", "n")
        .chars()
    {
        let next = match c {
            ' ' => continue,
            'a' | 'e' | 'i' | 'o' | 'u' | 'y' | 'h' if !key.is_empty() => continue,
            'c' | 'q' => 'k',
            'z' => 's',
            _ => c,
        };
        if !key.ends_with(next) {
            key.push(next);
        }
    }
    key
}

// Both keys are ASCII. Allow one insertion, deletion or substitution
// only on longer phrases, after trying identical sound keys.
fn one_edit(a: &str, b: &str) -> bool {
    if a.len().abs_diff(b.len()) > 1 {
        return false;
    }
    let prefix = a.bytes().zip(b.bytes()).take_while(|(x, y)| x == y).count();
    let (a, b) = (&a[prefix..], &b[prefix..]);
    match a.len().cmp(&b.len()) {
        std::cmp::Ordering::Greater => &a[1..] == b,
        std::cmp::Ordering::Less => a == &b[1..],
        std::cmp::Ordering::Equal => a.get(1..) == b.get(1..),
    }
}

fn best<'a>(words: &str, candidates: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let text = normalize(words);
    let query = text.strip_prefix("play ").unwrap_or(&text);
    let key = sounds(query);
    let mut winner = None;
    for name in candidates {
        let clean = normalize(name);
        if clean.is_empty() {
            continue;
        }
        if clean == text || clean == query {
            return Some(name);
        }
        if key.len() < 5 || !query.is_ascii() || !clean.is_ascii() {
            continue;
        }
        let other = sounds(&clean);
        if clean.len().abs_diff(query.len()) > 6 {
            continue;
        }
        let cost = clean.len().abs_diff(query.len());
        let mismatch = other != key;
        if mismatch && (key.len() < 7 || !one_edit(&other, &key)) {
            continue;
        }
        let rank = (mismatch, cost, name);
        if winner.is_none_or(|old| rank < old) {
            winner = Some(rank);
        }
    }
    winner.map(|(_, _, name)| name)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn published_pages_are_scoped_to_the_selected_account() {
        let path = std::env::temp_dir().join(format!("mic-pages-{}.sqlite", std::process::id()));
        std::fs::File::create_new(&path).unwrap();
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            r#"CREATE TABLE catalog(scope, draft, list, body);
        INSERT INTO catalog VALUES
        ('one',0,'artists',CAST('[{"name":"The Bird and the Bee"}]' AS BLOB)),
            ('two',0,'artists',CAST('[{"name":"Not Mine"}]' AS BLOB)),
            ('one',1,'az',CAST('[{"title":"Unpublished"}]' AS BLOB));
        CREATE TABLE lists(scope, staging, body);
        INSERT INTO lists VALUES
        ('visible',0,CAST('[{"title":"Underlord","author":"Will Wight"}]' AS BLOB));"#,
        )
        .unwrap();
        let mut catalog = Catalog {
            music: Some((path.clone(), "one".into())),
            books: (path.clone(), vec!["visible".into()]),
            ..Default::default()
        };
        catalog.load();
        drop(db);
        std::fs::remove_file(path).unwrap();
        assert_eq!(catalog.names.len(), 3);
        assert_eq!(
            catalog.best("The burden to be."),
            Some("The Bird and the Bee")
        );
        assert_eq!(catalog.best("Play Underlord"), Some("Underlord"));
        assert!(one_edit("abcdefg", "abcdfg"));
        assert!(!one_edit("abcdefg", "abcxyfg"));
    }

    #[test]
    fn suggests_only_catalog_entries_and_prefers_exact_words() {
        let names = ["The Beatles", "The Bird and the Bee", "Bored"];
        assert_eq!(best("The burden to be.", names.into_iter()), Some(names[1]));
        assert_eq!(best("Play the Beatles!", names.into_iter()), Some(names[0]));
        assert_eq!(
            best(
                "The burden to be.",
                names.into_iter().chain(["The Burden To Be"])
            ),
            Some("The Burden To Be")
        );
        assert_eq!(
            best("Hello how are you doing today", names.into_iter()),
            None
        );
    }
}
