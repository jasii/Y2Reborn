//! The Audiobookshelf account on the player: the state file, its settings and the
//! `Audiobookshelf.json` import.
//!
//! `<root>/state/audiobookshelf.json` keeps the [`Credentials`] (server, user and the two
//! tokens, never the password), the device id play sessions are recorded under, the libraries
//! the server has and the settings. A listener sets an account up by copying
//! `Audiobookshelf.json` (`{"url", "alt_url"?, "user", "password"}`) to the root of a storage.
//! [`find_import`] reads it; the caller signs in with the password (the one call that needs
//! the network), saves the state with [`State::adopt`] and only then deletes the file.

use crate::audiobookshelf::{Credentials, DeviceInfo, Library, MediaType, CLIENT_NAME};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

/// The file a listener copies to a storage to sign in.
pub const IMPORT_FILE: &str = "Audiobookshelf.json";
/// The state file under `<root>/state`.
pub const STATE_FILE: &str = "state/audiobookshelf.json";
/// Where streamed audio is cached, under the music storage; hidden from the scan.
pub const CACHE_DIR: &str = ".audiobookshelf-cache";
/// An import file larger than this is not ours.
const IMPORT_MAX_BYTES: u64 = 16 * 1024;
/// The sizes Cache Size steps through (MB).
pub const CACHE_SIZES_MB: [u32; 5] = [256, 512, 1024, 2048, 4096];
/// The default cache cap (MB).
pub const DEFAULT_CACHE_MB: u32 = 1024;
/// "Keep next books offline" counts 0 to this.
pub const KEEP_NEXT_MAX: u8 = 3;

/// Where downloaded books and episodes are stored.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Location {
    #[default]
    Internal,
    Sd,
}

impl Location {
    pub fn next(self) -> Location {
        match self {
            Location::Internal => Location::Sd,
            Location::Sd => Location::Internal,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Location::Internal => "Internal Storage",
            Location::Sd => "SD Card",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub downloaded_only: bool,
    /// Libraries left off the browse pages (a new library shows until it is hidden).
    pub hidden_libraries: Vec<String>,
    /// The cap of the streaming cache in megabytes.
    pub cache_mb: u32,
    pub download_location: Location,
    /// How many next books of a series or playlist stay downloaded (0 to [`KEEP_NEXT_MAX`]).
    pub keep_next: u8,
    /// Download new episodes of followed podcasts on Wi-Fi and the charger.
    pub auto_podcasts: bool,
    /// When a book ends, play the next one of its series, else of a playlist or collection.
    pub smart_continue: bool,
    /// Ask the server to group series in Books, independently of the sort.
    pub collapse_series: bool,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            hidden_libraries: Vec::new(),
            cache_mb: DEFAULT_CACHE_MB,
            download_location: Location::default(),
            keep_next: 0,
            auto_podcasts: false,
            downloaded_only: false,
            smart_continue: true,
            collapse_series: true,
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

    /// 0, 1, 2, 3, then 0 again.
    pub fn next_keep(&self) -> u8 {
        if self.keep_next >= KEEP_NEXT_MAX {
            0
        } else {
            self.keep_next + 1
        }
    }
}

/// A library the server has, as the picker lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryChoice {
    pub id: String,
    pub name: String,
    pub podcasts: bool,
}

impl LibraryChoice {
    pub fn of(library: &Library) -> LibraryChoice {
        LibraryChoice {
            id: library.id.clone(),
            name: library.name.clone(),
            podcasts: library.media_type == MediaType::Podcast,
        }
    }
}

/// What `audiobookshelf.json` holds. There is no password field: it is never kept.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub credentials: Option<Credentials>,
    /// Made once, on the first save: the id the server records plays under.
    pub device_id: String,
    pub libraries: Vec<LibraryChoice>,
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

    /// Write `.tmp`, then rename, so a power cut never leaves half a file. The device id is
    /// made here when there is none.
    pub fn save(&mut self, path: &Path) -> io::Result<()> {
        if self.device_id.is_empty() {
            self.device_id = new_device_id()?;
        }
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

    /// A new account (or fresh tokens): its libraries replace the old list, and the choice of
    /// hidden libraries is dropped when the server or user changed.
    pub fn adopt(&mut self, credentials: Credentials, libraries: &[Library]) {
        let same = self
            .credentials
            .as_ref()
            .is_some_and(|old| old.url == credentials.url && old.user_id == credentials.user_id);
        if !same {
            self.settings.hidden_libraries.clear();
        }
        self.credentials = Some(credentials);
        self.set_libraries(libraries);
    }

    /// The server's libraries as they are now; hidden ones that no longer exist are forgotten.
    pub fn set_libraries(&mut self, libraries: &[Library]) {
        self.libraries = libraries.iter().map(LibraryChoice::of).collect();
        let known = &self.libraries;
        self.settings
            .hidden_libraries
            .retain(|id| known.iter().any(|l| &l.id == id));
    }

    /// Show or hide a library on the browse pages.
    pub fn toggle_library(&mut self, id: &str) {
        let hidden = &mut self.settings.hidden_libraries;
        if let Some(at) = hidden.iter().position(|h| h == id) {
            hidden.remove(at);
        } else if self.libraries.iter().any(|l| l.id == id) {
            hidden.push(id.to_owned());
        }
    }

    pub fn is_hidden(&self, id: &str) -> bool {
        self.settings.hidden_libraries.iter().any(|h| h == id)
    }

    /// The libraries the browse pages show.
    pub fn visible_libraries(&self) -> Vec<&LibraryChoice> {
        self.libraries
            .iter()
            .filter(|l| !self.is_hidden(&l.id))
            .collect()
    }

    /// Signed out: the tokens go, the settings and the device id stay.
    pub fn sign_out(&mut self) {
        self.credentials = None;
        self.libraries.clear();
        self.settings.hidden_libraries.clear();
    }

    /// The device play sessions are recorded under (`None` before the first save).
    pub fn device(&self, client_version: &str) -> Option<DeviceInfo> {
        (!self.device_id.is_empty()).then(|| DeviceInfo {
            device_id: self.device_id.clone(),
            client_name: CLIENT_NAME.to_owned(),
            client_version: client_version.to_owned(),
            manufacturer: "Y2Linux".to_owned(),
            model: "Y2".to_owned(),
        })
    }
}

/// 128 random bits as hex.
fn new_device_id() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(crate::lastfm::hex(&bytes))
}

pub use crate::navidrome::{cache_label, clear_cache};

/// `Audiobookshelf.json` as the listener wrote it.
#[derive(Deserialize)]
struct ImportFile {
    url: String,
    #[serde(default)]
    alt_url: Option<String>,
    user: String,
    password: String,
    #[serde(flatten)]
    net: crate::endpoints::ImportNet,
}

/// An import file read and checked, not signed in yet. Not `Debug`: it holds a password.
pub struct Pending {
    pub file: PathBuf,
    pub url: String,
    pub alt_url: Option<String>,
    /// All the networking the file asked for (`url`/`alt_url` are its first two addresses).
    pub net: crate::endpoints::Endpoints,
    pub user: String,
    pub password: String,
}

/// The import at the root of one of the storages, in order; `Ok(None)` when there is none.
/// An unusable file is `Err` with the text for the screen (the file stays, so it can be fixed).
pub fn find_import(roots: &[PathBuf]) -> Result<Option<Pending>, String> {
    let Some(file) = roots.iter().find_map(|root| find_file(root)) else {
        return Ok(None);
    };
    read_import(&file)
        .map(Some)
        .map_err(|why| format!("{IMPORT_FILE}: {why}"))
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

fn read_import(path: &Path) -> Result<Pending, String> {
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
    let alt_url = file
        .alt_url
        .map(|alt| alt.trim().to_owned())
        .filter(|alt| !alt.is_empty());
    // The addresses are checked here, so a typo in the file doesn't wait for the network.
    let net = file.net.checked(&file.url, alt_url.as_deref())?;
    crate::audiobookshelf::Client::with_endpoints(net.clone()).map_err(|e| e.to_string())?;
    let (url, alt_url) = net.legacy_pair();
    Ok(Pending {
        file: path.to_owned(),
        url,
        alt_url,
        net,
        user: user.to_owned(),
        password: file.password,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("reborn-abs-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    fn credentials(url: &str, user_id: &str) -> Credentials {
        Credentials {
            url: url.into(),
            alt_url: None,
            user: "luca".into(),
            user_id: user_id.into(),
            access: "access-token-secret".into(),
            refresh: "refresh-token-secret".into(),
            net: Default::default(),
        }
    }

    fn library(id: &str, name: &str, kind: MediaType) -> Library {
        Library {
            id: id.into(),
            name: name.into(),
            media_type: kind,
            display_order: 1,
        }
    }

    fn write_import(root: &Path, body: &str) -> PathBuf {
        let path = root.join(IMPORT_FILE);
        fs::write(&path, body).expect("import file");
        path
    }

    #[test]
    fn the_cache_is_hidden_from_the_scan() {
        assert!(crate::playlists::hidden_or_system(CACHE_DIR));
    }

    #[test]
    fn the_state_round_trips_with_a_device_id_made_once_and_mode_0600() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("round");
        let path = dir.join(STATE_FILE);
        assert_eq!(State::load(&path), State::default());
        assert!(State::default().device("1").is_none());
        let mut state = State::default();
        state.adopt(
            credentials("https://abs.example", "u1"),
            &[library("l1", "Books", MediaType::Book)],
        );
        state.settings.keep_next = 2;
        state.settings.download_location = Location::Sd;
        state.save(&path).expect("save");
        let id = state.device_id.clone();
        assert_eq!(id.len(), 32);
        let loaded = State::load(&path);
        assert_eq!(loaded, state);
        assert_eq!(
            loaded.device("1.0").map(|d| (d.device_id, d.client_name)),
            Some((id.clone(), "Reborn Y2".to_owned()))
        );
        state.save(&path).expect("save again");
        assert_eq!(state.device_id, id, "the id is made once");
        let mode = fs::metadata(&path).expect("meta").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert!(!path.with_extension("json.tmp").exists());
        fs::write(&path, "not json").expect("corrupt");
        assert_eq!(State::load(&path), State::default());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn sign_out_removes_the_tokens_from_the_file_and_keeps_the_device() {
        let dir = scratch("out");
        let path = dir.join(STATE_FILE);
        let mut state = State::default();
        state.adopt(credentials("https://abs.example", "u1"), &[]);
        state.save(&path).expect("save");
        let text = fs::read_to_string(&path).expect("file");
        assert!(text.contains("access-token-secret"));
        state.sign_out();
        state.save(&path).expect("save");
        let text = fs::read_to_string(&path).expect("file");
        assert!(!text.contains("token-secret"), "{text}");
        assert!(State::load(&path).credentials.is_none());
        assert_eq!(State::load(&path).device_id, state.device_id);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn libraries_hide_and_show_and_a_new_account_starts_with_all_shown() {
        let mut state = State::default();
        let libraries = [
            library("l1", "Books", MediaType::Book),
            library("l2", "Shows", MediaType::Podcast),
        ];
        state.adopt(credentials("https://abs.example", "u1"), &libraries);
        assert_eq!(state.visible_libraries().len(), 2);
        assert!(state.libraries[1].podcasts && !state.libraries[0].podcasts);
        state.toggle_library("l2");
        state.toggle_library("nope");
        assert_eq!(state.settings.hidden_libraries, ["l2"]);
        assert_eq!(state.visible_libraries().len(), 1);
        // Fresh tokens of the same account keep the choice; a library that is gone is forgotten.
        state.adopt(credentials("https://abs.example", "u1"), &libraries);
        assert!(state.is_hidden("l2"));
        state.set_libraries(&libraries[..1]);
        assert!(state.settings.hidden_libraries.is_empty());
        state.toggle_library("l1");
        state.adopt(credentials("https://other.example", "u9"), &libraries);
        assert!(state.settings.hidden_libraries.is_empty());
        state.toggle_library("l1");
        state.toggle_library("l1");
        assert!(!state.is_hidden("l1"));
    }

    #[test]
    fn collapse_series_defaults_on_for_existing_accounts_and_saves_off() {
        let mut settings: Settings = serde_json::from_str("{}").unwrap();
        assert!(settings.collapse_series);
        settings.collapse_series = false;
        let saved = serde_json::to_vec(&settings).unwrap();
        assert!(
            !serde_json::from_slice::<Settings>(&saved)
                .unwrap()
                .collapse_series
        );
    }

    #[test]
    fn settings_step_through_their_values() {
        let mut settings = Settings::default();
        assert_eq!(settings.cache_mb, 1024);
        assert_eq!(settings.next_cache_mb(), 2048);
        settings.cache_mb = 4096;
        assert_eq!(settings.next_cache_mb(), 256);
        let mut seen = vec![];
        for _ in 0..5 {
            settings.keep_next = settings.next_keep();
            seen.push(settings.keep_next);
        }
        assert_eq!(seen, [1, 2, 3, 0, 1]);
        assert_eq!(Location::Internal.next(), Location::Sd);
        assert_eq!(Location::Sd.next().label(), "Internal Storage");
        assert_eq!(cache_label(1024), "1 GB");
    }

    #[test]
    fn a_good_file_is_read_with_its_alternate_address_and_never_stored() {
        let root = scratch("good");
        let body = r#"{"url":"https://abs.example.com/","alt_url":"http://100.1.2.3:13378",
            "user":" luca ","password":"hunter2-secret"}"#;
        let file = write_import(&root, body);
        let pending = find_import(std::slice::from_ref(&root))
            .expect("usable")
            .expect("found");
        assert_eq!(pending.file, file);
        assert_eq!(pending.url, "https://abs.example.com");
        assert_eq!(pending.alt_url.as_deref(), Some("http://100.1.2.3:13378"));
        assert_eq!(pending.user, "luca");
        assert_eq!(pending.password, "hunter2-secret");
        // Whatever state the account makes carries no password.
        let mut state = State::default();
        state.adopt(credentials(&pending.url, "u1"), &[]);
        let json = serde_json::to_string(&state).expect("json");
        assert!(!json.contains("hunter2-secret") && !json.contains("password"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_missing_file_is_none_and_a_bad_one_says_why_and_stays() {
        let root = scratch("bad");
        assert!(find_import(std::slice::from_ref(&root))
            .expect("no file")
            .is_none());
        for body in [
            "not json",
            r#"{"url":"ftp://x","user":"u","password":"p"}"#,
            r#"{"url":"https://x.example","alt_url":"nope","user":"u","password":"p"}"#,
            r#"{"url":"https://x.example","user":"","password":"p"}"#,
            r#"{"url":"https://x.example","user":"u"}"#,
        ] {
            let file = write_import(&root, body);
            let found = find_import(std::slice::from_ref(&root));
            assert!(
                found.as_ref().is_err_and(|e| e.starts_with(IMPORT_FILE)),
                "{body}"
            );
            assert!(file.exists(), "{body}");
        }
        let _ = fs::remove_dir_all(root);
    }
}
