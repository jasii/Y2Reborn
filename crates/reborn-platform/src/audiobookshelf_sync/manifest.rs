//! What is on the player from Audiobookshelf: the manifest
//! (`<root>/state/audiobookshelf-sync.json`), the names files get and the index the player
//! reads to find a downloaded book from its folder.

use crate::navidrome_sync::sanitize;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// The folder books go to, under a storage root. The library takes any file below a folder of
/// this name for a book.
pub const BOOKS_DIR: &str = "Audiobooks";
/// The folder podcast episodes go to, under a storage root: `Podcasts/<Podcast>/<Episode>/`. The
/// library takes any file below it for a book (an episode a book of its own, the podcast their
/// series), so episodes stay out of Music.
pub const PODCASTS_DIR: &str = "Podcasts";
/// The manifest, under the player's root.
pub const MANIFEST: &str = "state/audiobookshelf-sync.json";
/// The cover saved into a book's folder.
pub const COVER_FILE: &str = "cover.jpg";

/// One audio file of a downloaded book.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct File {
    /// The file's name in the book's folder.
    pub name: String,
    /// The server's id of the file (what a download names it by).
    pub ino: String,
    /// Bytes the server holds (0 when it did not say).
    pub size: u64,
    pub seconds: f64,
}

/// A chapter of a downloaded book, seconds from its start.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Chapter {
    pub title: String,
    pub start: f64,
    pub end: f64,
}

/// A book on the player.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Book {
    pub title: String,
    pub author: String,
    pub narrator: String,
    pub series: String,
    pub sequence: String,
    pub author_id: String,
    pub series_id: String,
    pub seconds: f64,
    pub library_id: String,
    /// The storage the book was downloaded to (kept so a later change of the download location
    /// does not lose it).
    pub root: PathBuf,
    /// Under `root`: `Audiobooks/<Author>/<Title>`.
    pub folder: String,
    pub files: Vec<File>,
    pub chapters: Vec<Chapter>,
    /// Every file is on the player.
    pub complete: bool,
}

impl Book {
    pub fn dir(&self) -> PathBuf {
        self.root.join(&self.folder)
    }

    /// The folder stays below `<root>/Audiobooks` and every file name is one plain name: a
    /// book that is not (a damaged or edited manifest) is never written to or deleted from.
    pub fn contained(&self) -> bool {
        let plain = |name: &str| {
            let mut parts = Path::new(name).components();
            matches!(parts.next(), Some(std::path::Component::Normal(_))) && parts.next().is_none()
        };
        let mut folder = Path::new(&self.folder).components();
        folder
            .next()
            .is_some_and(|c| c.as_os_str() == BOOKS_DIR || c.as_os_str() == PODCASTS_DIR)
            && folder.all(|c| matches!(c, std::path::Component::Normal(_)))
            && self.files.iter().all(|f| plain(&f.name))
    }

    /// Where file `i` is (or goes).
    pub fn file_path(&self, i: usize) -> Option<PathBuf> {
        if !self.contained() {
            return None;
        }
        self.files.get(i).map(|f| self.dir().join(&f.name))
    }

    /// Whether file `i` is whole on the player.
    pub fn has_file(&self, i: usize) -> bool {
        let (Some(file), Some(path)) = (self.files.get(i), self.file_path(i)) else {
            return false;
        };
        fs::metadata(path)
            .is_ok_and(|m| m.is_file() && m.len() > 0 && size_fits(file.size, m.len()))
    }

    /// Every file is there.
    pub fn present(&self) -> bool {
        self.complete && !self.files.is_empty() && (0..self.files.len()).all(|i| self.has_file(i))
    }
}

/// A file of the size the server said (or one it gave no size for).
fn size_fits(expected: u64, found: u64) -> bool {
    expected == 0 || expected == found
}

/// A download waiting or running.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job {
    pub item: String,
    pub title: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Manifest {
    /// Server item id to its book.
    pub books: BTreeMap<String, Book>,
    /// Jobs not done yet, the first one running: they survive a restart.
    pub queue: Vec<Job>,
    /// Books that finished while the next ones could not be asked for (no Wi-Fi): asked again
    /// when the server can be reached.
    pub keep: Vec<Keep>,
}

/// A keep-next request waiting for the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Keep {
    pub item: String,
    pub count: usize,
}

/// Read a JSON file. A missing file is `T::default()`; one that does not parse is renamed to
/// `<name>.bad` (kept, so nothing is lost to the next save) and `T::default()` is returned
/// with `true`.
pub fn load_or_set_aside<T: serde::de::DeserializeOwned + Default>(path: &Path) -> (T, bool) {
    let Ok(bytes) = fs::read(path) else {
        return (T::default(), false);
    };
    match serde_json::from_slice(&bytes) {
        Ok(value) => (value, false),
        Err(_) => {
            let mut bad = path.as_os_str().to_os_string();
            bad.push(".bad");
            let _ = fs::rename(path, bad);
            (T::default(), true)
        }
    }
}

impl Manifest {
    /// A missing file is an empty manifest; a damaged one is set aside (see [`load_checked`]).
    pub fn load(path: &Path) -> Manifest {
        Manifest::load_checked(path).0
    }

    /// The manifest, and whether a damaged file was set aside as `.bad`. A book whose folder or
    /// file names would leave `Audiobooks` is dropped.
    pub fn load_checked(path: &Path) -> (Manifest, bool) {
        let (mut manifest, damaged): (Manifest, bool) = load_or_set_aside(path);
        manifest.books.retain(|_, book| book.contained());
        (manifest, damaged)
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let bytes = serde_json::to_vec(self).map_err(std::io::Error::other)?;
        reborn_core::atomic_write(path, &bytes)
    }

    /// A folder another book has (compared case-blind: the card is FAT).
    pub fn folder_taken(&self, root: &Path, folder: &str, item: &str) -> bool {
        self.books.iter().any(|(other, b)| {
            other != item && b.root == root && b.folder.eq_ignore_ascii_case(folder)
        })
    }

    /// Where a new book goes: `Audiobooks/<Author>/<Title>`, with the item id added when
    /// another book has the folder already. An episode (`author` is the podcast) goes to
    /// `Podcasts/<Podcast>/<Title>`.
    pub fn plan_folder(&self, root: &Path, item: &str, author: &str, title: &str) -> String {
        let dir = if reborn_core::audiobookshelf_episode::is_episode(item) {
            PODCASTS_DIR
        } else {
            BOOKS_DIR
        };
        let who = if author.trim().is_empty() {
            "Unknown Author"
        } else {
            author
        };
        let base = format!("{dir}/{}/{}", sanitize(who), sanitize(title));
        if self.folder_taken(root, &base, item) {
            format!("{base} [{}]", sanitize(item))
        } else {
            base
        }
    }
}

/// The name of file `index` (counting from 0) of a book, so the files sort in the book's order:
/// `01 Chapter One.mp3`.
pub fn file_name(index: usize, count: usize, original: &str, ino: &str) -> String {
    let width = count.to_string().len().max(2);
    let clean = sanitize(original);
    let name = if clean == "Unknown" {
        // The server's id names the file; only plain characters count, so no id can climb out
        // of the book's folder.
        let plain: String = ino
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
            .collect();
        format!("{}.bin", if plain.is_empty() { "file" } else { &plain })
    } else {
        clean
    };
    format!("{:0width$} {name}", index + 1)
}

/// `<file>.part`, where a download is written until it is whole.
pub fn part_of(file: &Path) -> PathBuf {
    let mut name = file.as_os_str().to_os_string();
    name.push(".part");
    PathBuf::from(name)
}

// ---------------------------------------------------------------------- index

#[derive(Default)]
struct Index {
    by_folder: HashMap<PathBuf, String>,
    by_item: HashMap<String, PathBuf>,
}

static INDEX: Mutex<Option<Index>> = Mutex::new(None);

/// Tell the player which books are on it.
pub fn publish(manifest: &Manifest) {
    let mut index = Index::default();
    for (item, book) in &manifest.books {
        if !book.complete {
            continue;
        }
        index.by_folder.insert(book.dir(), item.clone());
        index.by_item.insert(item.clone(), book.dir());
    }
    if let Ok(mut slot) = INDEX.lock() {
        *slot = Some(index);
    }
}

/// The server's id of the book a file of the player's library belongs to.
pub fn item_of_file(path: &Path) -> Option<String> {
    let folder = path.parent()?;
    INDEX
        .lock()
        .ok()
        .and_then(|slot| slot.as_ref().and_then(|i| i.by_folder.get(folder).cloned()))
}

/// The folder of a downloaded book.
pub fn folder_of(item: &str) -> Option<PathBuf> {
    INDEX
        .lock()
        .ok()
        .and_then(|slot| slot.as_ref().and_then(|i| i.by_item.get(item).cloned()))
}

/// Remove the empty folders above a deleted file, up to (not including) the `Audiobooks` or
/// `Podcasts` folder of `root`; a folder with only its cover left goes too.
pub fn prune(root: &Path, from: &Path) {
    let stop = if from.starts_with(root.join(PODCASTS_DIR)) {
        root.join(PODCASTS_DIR)
    } else {
        root.join(BOOKS_DIR)
    };
    let mut at = from.to_path_buf();
    let climbs = from
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir));
    while !climbs && at != stop && at.starts_with(&stop) {
        let names: Vec<String> = match fs::read_dir(&at) {
            Ok(entries) => entries
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect(),
            Err(_) => return,
        };
        if names.iter().any(|n| n != COVER_FILE) {
            return;
        }
        let _ = fs::remove_file(at.join(COVER_FILE));
        if fs::remove_dir(&at).is_err() {
            return;
        }
        match at.parent() {
            Some(parent) => at = parent.to_path_buf(),
            None => return,
        }
    }
}
