//! The Navidrome account on the player: the state file, its settings and the
//! `Navidrome.json` import.
//!
//! `<root>/state/navidrome.json` keeps the [`Credentials`] (server, user, salt
//! and token, never the password) and the settings. A listener sets an account
//! up by copying `Navidrome.json` (`{"url", "user", "password"}`) to the root of
//! a storage; [`import`] turns it into salt and token, saves the state and only
//! then deletes the file.

use crate::endpoints::ImportNet;
use crate::subsonic::{Client, Credentials};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

/// The file a listener copies to a storage to sign in.
pub const IMPORT_FILE: &str = "Navidrome.json";
/// The state file under `<root>/state`.
pub const STATE_FILE: &str = "state/navidrome.json";
/// Where streamed tracks are cached, under the music storage; hidden from the scan.
pub const CACHE_DIR: &str = ".navidrome-cache";
/// An import file larger than this is not ours.
const IMPORT_MAX_BYTES: u64 = 16 * 1024;
/// The sizes Cache Size steps through (MB).
pub const CACHE_SIZES_MB: [u32; 5] = [256, 512, 1024, 2048, 4096];
/// The default cache cap (MB).
pub const DEFAULT_CACHE_MB: u32 = 1024;

/// How streamed songs are sent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamQuality {
    #[default]
    Original,
    Opus192,
    Mp3320,
    Mp3128,
}

impl StreamQuality {
    pub fn next(self) -> StreamQuality {
        match self {
            StreamQuality::Original => StreamQuality::Opus192,
            StreamQuality::Opus192 => StreamQuality::Mp3320,
            StreamQuality::Mp3320 => StreamQuality::Mp3128,
            StreamQuality::Mp3128 => StreamQuality::Original,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            StreamQuality::Original => "Original",
            StreamQuality::Opus192 => "Opus 192",
            StreamQuality::Mp3320 => "MP3 320",
            StreamQuality::Mp3128 => "MP3 128",
        }
    }
    /// The `stream` format and bit rate ceiling (kbit/s); `None` streams the original.
    pub fn transcode(self) -> Option<(&'static str, u32)> {
        match self {
            StreamQuality::Original => None,
            StreamQuality::Opus192 => Some(("opus", 192)),
            StreamQuality::Mp3320 => Some(("mp3", 320)),
            StreamQuality::Mp3128 => Some(("mp3", 128)),
        }
    }
}

/// The format songs are copied to the player in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncFormat {
    #[default]
    Original,
    Opus192,
    Mp3320,
    Opus96,
    Mp3128,
}

impl SyncFormat {
    pub fn next(self) -> SyncFormat {
        match self {
            SyncFormat::Original => SyncFormat::Opus192,
            SyncFormat::Opus192 => SyncFormat::Mp3320,
            SyncFormat::Mp3320 => SyncFormat::Opus96,
            SyncFormat::Opus96 => SyncFormat::Mp3128,
            SyncFormat::Mp3128 => SyncFormat::Original,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            SyncFormat::Original => "Original",
            SyncFormat::Opus192 => "Opus 192",
            SyncFormat::Mp3320 => "MP3 320",
            SyncFormat::Opus96 => "Opus 96",
            SyncFormat::Mp3128 => "MP3 128",
        }
    }
    /// The `stream` format and bit rate ceiling (kbit/s); `None` downloads the original.
    pub fn transcode(self) -> Option<(&'static str, u32)> {
        match self {
            SyncFormat::Original => None,
            SyncFormat::Opus192 => Some(("opus", 192)),
            SyncFormat::Mp3320 => Some(("mp3", 320)),
            SyncFormat::Opus96 => Some(("opus", 96)),
            SyncFormat::Mp3128 => Some(("mp3", 128)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub downloaded_only: bool,
    pub auto_refresh: bool,
    pub stream_quality: StreamQuality,
    pub sync_format: SyncFormat,
    /// The cap of the stream cache in megabytes.
    pub cache_mb: u32,
    /// Tell the server about plays (now playing, and a play once it counts).
    pub send_plays: bool,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            stream_quality: StreamQuality::default(),
            sync_format: SyncFormat::default(),
            cache_mb: DEFAULT_CACHE_MB,
            downloaded_only: false,
            auto_refresh: false,
            send_plays: true,
        }
    }
}

impl Settings {
    /// The next larger cache size, wrapping to the smallest.
    pub fn next_cache_mb(&self) -> u32 {
        CACHE_SIZES_MB
            .iter()
            .copied()
            .find(|size| *size > self.cache_mb)
            .unwrap_or(CACHE_SIZES_MB[0])
    }
}

/// "256 MB", "1 GB".
pub fn cache_label(mb: u32) -> String {
    if mb >= 1024 && mb.is_multiple_of(1024) {
        format!("{} GB", mb / 1024)
    } else {
        format!("{mb} MB")
    }
}

/// What `navidrome.json` holds. There is no password field: it is never kept.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub credentials: Option<Credentials>,
    pub settings: Settings,
}

impl State {
    /// The saved state; a missing or unreadable file is a signed-out player with default settings.
    pub fn load(path: &Path) -> State {
        fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// Write `.tmp`, then rename, so a power cut never leaves half a file.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        {
            let mut file = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .mode(0o600)
                .open(&tmp)?;
            file.write_all(&serde_json::to_vec(self).map_err(io::Error::other)?)?;
            file.sync_all()?;
        }
        fs::rename(tmp, path)
    }
}

/// `Navidrome.json` as the listener wrote it.
#[derive(Deserialize)]
struct ImportFile {
    url: String,
    user: String,
    password: String,
    /// The optional `local`, `external`, `auto_switch` and `headers`.
    #[serde(flatten)]
    net: ImportNet,
}

/// What the import found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Imported {
    /// No file on any storage.
    NoFile,
    /// Signed in; `left_file` is set when the file could not be deleted.
    SignedIn { user: String, left_file: bool },
    /// The file is unusable (and stays, so it can be fixed); the text is for the screen.
    Bad(String),
}

/// Look for `Navidrome.json` at the root of each storage, in order. The first one found is
/// imported: its account replaces `state.credentials`, the state is saved to `state_path`,
/// and only after that succeeded is the file deleted through `remove`.
pub fn import(
    roots: &[PathBuf],
    state: &mut State,
    state_path: &Path,
    remove: impl Fn(&Path) -> io::Result<()>,
) -> Imported {
    let Some(file) = roots.iter().find_map(|root| find_file(root)) else {
        return Imported::NoFile;
    };
    let credentials = match read_import(&file) {
        Ok(credentials) => credentials,
        Err(why) => return Imported::Bad(format!("{IMPORT_FILE}: {why}")),
    };
    let user = credentials.user.clone();
    let previous = state.credentials.replace(credentials);
    if let Err(e) = state.save(state_path) {
        state.credentials = previous;
        return Imported::Bad(format!("Couldn't save the account: {e}"));
    }
    Imported::SignedIn {
        user,
        left_file: remove(&file).is_err(),
    }
}

/// The import file in `root` (any letter case: the cards are FAT).
fn find_file(root: &Path) -> Option<PathBuf> {
    fs::read_dir(root)
        .ok()?
        .flatten()
        .find(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .eq_ignore_ascii_case(IMPORT_FILE)
                && entry.file_type().is_ok_and(|kind| kind.is_file())
        })
        .map(|entry| entry.path())
}

fn read_import(path: &Path) -> Result<Credentials, String> {
    let size = fs::metadata(path).map_err(|e| e.to_string())?.len();
    if size > IMPORT_MAX_BYTES {
        return Err("the file is too large".into());
    }
    let bytes = fs::read(path).map_err(|e| e.to_string())?;
    let file: ImportFile = serde_json::from_slice(&bytes)
        .map_err(|_| "expected {\"url\", \"user\", \"password\"}".to_string())?;
    let user = file.user.trim();
    if user.is_empty() || file.password.is_empty() {
        return Err("user and password can't be empty".into());
    }
    let net = file.net.checked(&file.url, None)?;
    let credentials =
        Credentials::from_password_with(net, user, &file.password).map_err(|e| e.to_string())?;
    Client::from_credentials(&credentials).map_err(|e| e.to_string())?;
    Ok(credentials)
}

/// Delete everything in the stream cache; the bytes freed, 0 when there is no cache.
pub fn clear_cache(dir: &Path) -> io::Result<u64> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    let mut freed = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        let kind = entry.file_type()?;
        freed += entry.metadata().map(|m| m.len()).unwrap_or(0);
        if kind.is_dir() {
            fs::remove_dir_all(&path)?;
        } else {
            fs::remove_file(&path)?;
        }
    }
    Ok(freed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn the_scan_skips_the_stream_cache_folder() {
        // The library walk leaves hidden folders alone (`playlists::hidden_or_system`), and
        // that is the only thing keeping cached songs out of the library.
        assert!(crate::playlists::hidden_or_system(CACHE_DIR));
        assert!(crate::playlists::hidden_or_system(".navidrome-sync"));
    }

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("reborn-navidrome-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    fn write_import(root: &Path, body: &str) -> PathBuf {
        let path = root.join(IMPORT_FILE);
        fs::write(&path, body).expect("import file");
        path
    }

    const GOOD: &str =
        r#"{"url":"https://music.example.com/","user":"luca","password":"hunter2-secret"}"#;

    fn remover(path: &Path) -> io::Result<()> {
        fs::remove_file(path)
    }

    #[test]
    fn the_state_round_trips_and_defaults_when_missing() {
        let dir = scratch("round");
        let path = dir.join("state/navidrome.json");
        assert_eq!(State::load(&path), State::default());
        assert_eq!(State::default().settings.cache_mb, 1024);
        let state = State {
            credentials: Some(
                Credentials::from_password("https://m.example", "luca", "pw").expect("credentials"),
            ),
            settings: Settings {
                downloaded_only: false,
                auto_refresh: false,
                stream_quality: StreamQuality::Mp3320,
                sync_format: SyncFormat::Opus192,
                cache_mb: 2048,
                send_plays: false,
            },
        };
        state.save(&path).expect("save");
        assert_eq!(State::load(&path), state);
        assert!(!path.with_extension("json.tmp").exists());
        fs::write(&path, "not json").expect("corrupt");
        assert_eq!(State::load(&path), State::default());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn settings_step_through_their_values() {
        let mut quality = StreamQuality::Original;
        let mut seen = vec![];
        for _ in 0..4 {
            quality = quality.next();
            seen.push(quality.label());
        }
        assert_eq!(seen, ["Opus 192", "MP3 320", "MP3 128", "Original"]);
        let mut sync = SyncFormat::Original;
        for expected in [
            Some(("opus", 192)),
            Some(("mp3", 320)),
            Some(("opus", 96)),
            Some(("mp3", 128)),
            None,
        ] {
            sync = sync.next();
            assert_eq!(sync.transcode(), expected);
        }
        assert_eq!(sync, SyncFormat::Original);
        let mut settings = Settings::default();
        assert_eq!(settings.next_cache_mb(), 2048);
        settings.cache_mb = 4096;
        assert_eq!(settings.next_cache_mb(), 256);
        assert_eq!(cache_label(1024), "1 GB");
        assert_eq!(cache_label(512), "512 MB");
    }

    #[test]
    fn a_good_file_signs_in_and_is_deleted_after_the_state_is_saved() {
        let root = scratch("good");
        let state_dir = scratch("good-state");
        let state_path = state_dir.join("state/navidrome.json");
        let file = write_import(&root, GOOD);
        let saved_when_removed = Cell::new(false);
        let mut state = State::default();
        let outcome = import(
            std::slice::from_ref(&root),
            &mut state,
            &state_path,
            |path| {
                saved_when_removed.set(State::load(&state_path).credentials.is_some());
                fs::remove_file(path)
            },
        );
        assert_eq!(
            outcome,
            Imported::SignedIn {
                user: "luca".into(),
                left_file: false
            }
        );
        assert!(saved_when_removed.get(), "state saved before the file goes");
        assert!(!file.exists());
        let credentials = State::load(&state_path).credentials.expect("credentials");
        assert_eq!(credentials.url, "https://music.example.com");
        let _ = fs::remove_dir_all(root);
        let _ = fs::remove_dir_all(state_dir);
    }

    #[test]
    fn the_password_is_never_written_to_disk() {
        let root = scratch("secret");
        let state_dir = scratch("secret-state");
        let state_path = state_dir.join("state/navidrome.json");
        write_import(&root, GOOD);
        let mut state = State::default();
        import(
            std::slice::from_ref(&root),
            &mut state,
            &state_path,
            remover,
        );
        let text = fs::read_to_string(&state_path).expect("state file");
        assert!(!text.contains("hunter2-secret"));
        assert!(!text.contains("password"));
        let json: serde_json::Value = serde_json::from_str(&text).expect("json");
        assert!(json["credentials"].get("password").is_none());
        assert_eq!(json["credentials"]["salt"].as_str().map(str::len), Some(16));
        let _ = fs::remove_dir_all(root);
        let _ = fs::remove_dir_all(state_dir);
    }

    #[test]
    fn a_bad_file_stays_and_changes_nothing() {
        let state_dir = scratch("bad-state");
        let state_path = state_dir.join("state/navidrome.json");
        for body in [
            "not json",
            r#"{"url":"ftp://x","user":"u","password":"p"}"#,
            r#"{"url":"https://x.example","user":"","password":"p"}"#,
            r#"{"url":"https://x.example","user":"u"}"#,
        ] {
            let root = scratch("bad");
            let file = write_import(&root, body);
            let mut state = State::default();
            let outcome = import(
                std::slice::from_ref(&root),
                &mut state,
                &state_path,
                remover,
            );
            assert!(matches!(outcome, Imported::Bad(_)), "{body}: {outcome:?}");
            assert!(file.exists(), "{body}");
            assert!(state.credentials.is_none());
            assert!(!state_path.exists());
            let _ = fs::remove_dir_all(root);
        }
        let _ = fs::remove_dir_all(state_dir);
    }

    #[test]
    fn a_failed_save_keeps_the_file_and_the_old_account() {
        let root = scratch("nosave");
        let file = write_import(&root, GOOD);
        // The state path's parent is a file, so the directory can't be made.
        let blocker = root.join("blocker");
        fs::write(&blocker, "x").expect("blocker");
        let state_path = blocker.join("navidrome.json");
        let old = Credentials::from_password("https://old.example", "old", "pw").expect("old");
        let mut state = State {
            credentials: Some(old.clone()),
            ..State::default()
        };
        let outcome = import(
            std::slice::from_ref(&root),
            &mut state,
            &state_path,
            remover,
        );
        assert!(matches!(outcome, Imported::Bad(_)));
        assert!(file.exists());
        assert_eq!(state.credentials, Some(old));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_missing_file_changes_nothing_and_a_stuck_delete_is_reported() {
        let root = scratch("missing");
        let state_dir = scratch("missing-state");
        let state_path = state_dir.join("state/navidrome.json");
        let mut state = State::default();
        assert_eq!(
            import(
                std::slice::from_ref(&root),
                &mut state,
                &state_path,
                remover
            ),
            Imported::NoFile
        );
        assert!(!state_path.exists());
        write_import(&root, GOOD);
        let outcome = import(std::slice::from_ref(&root), &mut state, &state_path, |_| {
            Err(io::Error::other("read-only"))
        });
        assert_eq!(
            outcome,
            Imported::SignedIn {
                user: "luca".into(),
                left_file: true
            }
        );
        assert!(state_path.exists());
        let _ = fs::remove_dir_all(root);
        let _ = fs::remove_dir_all(state_dir);
    }

    #[test]
    fn clearing_the_cache_frees_its_files_and_a_missing_cache_is_empty() {
        let dir = scratch("cache");
        let cache = dir.join(CACHE_DIR);
        assert_eq!(clear_cache(&cache).expect("missing"), 0);
        fs::create_dir_all(cache.join("sub")).expect("dirs");
        fs::write(cache.join("a.opus"), [0u8; 10]).expect("file");
        fs::write(cache.join("sub/b.opus"), [0u8; 5]).expect("file");
        assert!(clear_cache(&cache).expect("clear") >= 10);
        assert_eq!(fs::read_dir(&cache).expect("dir").count(), 0);
        let _ = fs::remove_dir_all(dir);
    }
}
