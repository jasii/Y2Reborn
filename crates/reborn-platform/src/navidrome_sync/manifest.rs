//! What is on the player from Navidrome: the manifest (`<root>/state/navidrome-sync.json`), the
//! names files get, and the index the player reads to prefer a local file.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Where the songs go, under the music folder of Internal Storage.
pub const DIR: &str = "Navidrome";
/// The manifest, under the player's root.
pub const MANIFEST: &str = "state/navidrome-sync.json";
/// The cover saved into an album's folder so the local library shows it.
pub const COVER_FILE: &str = "cover.jpg";
/// The longest a file or folder name gets, in bytes (ext4 allows 255; room is left for ".part").
const NAME_MAX: usize = 120;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Album,
    Playlist,
}

/// What a sync job copies to the player: an album or a playlist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    pub kind: Kind,
    pub id: String,
    pub name: String,
}

impl Target {
    /// The manifest's key of this target ("album:al1").
    pub fn key(&self) -> String {
        key(self.kind, &self.id)
    }
}

pub fn key(kind: Kind, id: &str) -> String {
    match kind {
        Kind::Album => format!("album:{id}"),
        Kind::Playlist => format!("playlist:{id}"),
    }
}

/// A song copied to the player.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Copied {
    /// Under the Navidrome folder: "Artist/Album/01 Title.flac".
    pub path: String,
    pub size: u64,
}

/// An album or a playlist on the player.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Group {
    pub kind: Kind,
    pub name: String,
    /// Who made it (an album's artist); empty for a playlist.
    #[serde(default)]
    pub artist: String,
    /// The Subsonic ids of its songs, in order.
    pub songs: Vec<String>,
    /// Every song is on the player.
    #[serde(default)]
    pub complete: bool,
    /// A playlist's `.m3u8`, under the music folder.
    #[serde(default)]
    pub playlist_file: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Manifest {
    /// Subsonic song id to its file.
    pub songs: BTreeMap<String, Copied>,
    pub groups: BTreeMap<String, Group>,
    /// Jobs not done yet, the first one running: they survive a restart.
    pub queue: Vec<Target>,
}

impl Manifest {
    /// A missing or unreadable file is an empty manifest.
    pub fn load(path: &Path) -> Manifest {
        fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let bytes = serde_json::to_vec(self).map_err(std::io::Error::other)?;
        reborn_core::atomic_write(path, &bytes)
    }

    /// The song's file when it is on the player.
    pub fn present(&self, id: &str, dir: &Path) -> bool {
        self.songs
            .get(id)
            .is_some_and(|c| fs::metadata(dir.join(&c.path)).is_ok_and(|m| m.is_file()))
    }

    /// Whether some group other than `except` holds the song.
    fn held_elsewhere(&self, id: &str, except: &str) -> bool {
        self.groups
            .iter()
            .any(|(k, g)| k != except && g.songs.iter().any(|s| s == id))
    }

    /// Give up `ids` of the group `key` (all of them when the group goes): the files no other group
    /// holds any more leave the manifest. Their paths are returned for deletion.
    pub fn release(&mut self, key: &str, ids: &[String]) -> Vec<String> {
        let mut freed = Vec::new();
        for id in ids {
            if self.held_elsewhere(id, key) {
                continue;
            }
            if let Some(copied) = self.songs.remove(id) {
                freed.push(copied.path);
            }
        }
        freed
    }

    /// Take the group away; the paths of the files nothing else holds.
    pub fn remove_group(&mut self, key: &str) -> Vec<String> {
        let Some(group) = self.groups.remove(key) else {
            return Vec::new();
        };
        // The group is gone: nothing "else" holds the songs but the other groups.
        self.release(key, &group.songs)
    }

    /// A path another song has already (compared case-blind: the card is FAT).
    pub fn path_taken(&self, path: &str, id: &str) -> bool {
        self.songs
            .iter()
            .any(|(other, c)| other != id && c.path.eq_ignore_ascii_case(path))
    }
}

// ---------------------------------------------------------------------- names

/// A name fit for a file or folder on ext4 and FAT: no `/ \ : * ? " < > |`, no control characters,
/// no dots or spaces at the ends, no longer than [`NAME_MAX`] bytes, never empty or reserved.
pub fn sanitize(name: &str) -> String {
    let swapped: String = name
        .chars()
        .map(|c| {
            if c.is_control() || r#"/\:*?"<>|"#.contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let mut kept = String::new();
    for c in swapped.trim().trim_matches(['.', ' ']).chars() {
        if kept.len() + c.len_utf8() > NAME_MAX {
            break;
        }
        kept.push(c);
    }
    let kept = kept.trim_end_matches(['.', ' ']).to_owned();
    if kept.is_empty() {
        return "Unknown".to_owned();
    }
    let stem = kept.split('.').next().unwrap_or(&kept).to_ascii_uppercase();
    let reserved = ["CON", "PRN", "AUX", "NUL"].contains(&stem.as_str())
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.ends_with(|c: char| c.is_ascii_digit()));
    if reserved {
        format!("{kept}_")
    } else {
        kept
    }
}

/// "03 Title", "2-03 Title" from the second disc, "Title" when the song has no number.
pub fn song_name(track: Option<u32>, disc: Option<u32>, title: &str) -> String {
    let title = sanitize(title);
    match (track.filter(|n| *n > 0), disc.filter(|d| *d > 1)) {
        (Some(n), Some(d)) => format!("{d}-{n:02} {title}"),
        (Some(n), None) => format!("{n:02} {title}"),
        (None, _) => title,
    }
}

/// The extension a file gets: the original's suffix (letters and digits only), else "bin".
pub fn extension(suffix: &str) -> String {
    let clean: String = suffix
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(5)
        .collect();
    if clean.is_empty() {
        "bin".to_owned()
    } else {
        clean.to_ascii_lowercase()
    }
}

/// Free bytes where `path` is (its nearest folder that exists).
pub fn free_bytes(path: &Path) -> Option<u64> {
    let mut at = path;
    while !at.exists() {
        at = at.parent()?;
    }
    let c = std::ffi::CString::new(at.as_os_str().as_encoded_bytes()).ok()?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::zeroed();
    // SAFETY: `c` is a valid NUL-terminated path and `stat` is a properly sized, writable buffer.
    let rc = unsafe { libc::statvfs(c.as_ptr(), stat.as_mut_ptr()) };
    if rc != 0 {
        return None;
    }
    // SAFETY: statvfs returned 0, so it filled the whole struct.
    let stat = unsafe { stat.assume_init() };
    Some((stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64))
}

// ---------------------------------------------------------------------- index

#[derive(Default)]
struct Index {
    by_id: HashMap<String, PathBuf>,
    by_path: HashMap<PathBuf, String>,
}

static INDEX: Mutex<Option<Index>> = Mutex::new(None);

/// Tell the player which songs are on it (`dir` is the Navidrome folder).
pub fn publish(manifest: &Manifest, dir: &Path) {
    let mut index = Index::default();
    for (id, copied) in &manifest.songs {
        let path = dir.join(&copied.path);
        index.by_path.insert(path.clone(), id.clone());
        index.by_id.insert(id.clone(), path);
    }
    if let Ok(mut slot) = INDEX.lock() {
        *slot = Some(index);
    }
}

/// The file of a synced song, if it is still there.
pub fn local_path(id: &str) -> Option<PathBuf> {
    let path = INDEX
        .lock()
        .ok()
        .and_then(|slot| slot.as_ref().and_then(|i| i.by_id.get(id).cloned()))?;
    fs::metadata(&path)
        .is_ok_and(|m| m.is_file())
        .then_some(path)
}

/// The Subsonic id of a file of the player's library, when it is a synced song.
pub fn id_of_path(path: &Path) -> Option<String> {
    INDEX
        .lock()
        .ok()
        .and_then(|slot| slot.as_ref().and_then(|i| i.by_path.get(path).cloned()))
}

/// Remove the empty folders above a deleted file, up to (not including) `root`; a folder with
/// only its cover left goes too.
pub fn prune(root: &Path, from: &Path) {
    let mut at = from.to_path_buf();
    while at != root && at.starts_with(root) {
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
