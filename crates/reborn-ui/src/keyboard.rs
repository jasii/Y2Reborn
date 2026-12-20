//! The full-screen keyboard for Wi-Fi passwords, station search and library
//! search (Beta 5).
//!
//! Driven by buttons, not the wheel (`reborn_platform::input::ActionRouter`
//! in keyboard mode): Back, Play/Pause, Previous and Next move the focus up,
//! down, left and right; Select types the focused key; holding Select is
//! Done, holding Back cancels. Rows wrap, so Done is one press above the
//! letters.
//!
//! The library search (Beta 8.32) is the Search page with the keys over it:
//! its first results show above the keys as you type. The wheel or Search
//! opens the results. Back from the search controls leaves the search.
use crate::{
    canvas::{Canvas, Icon},
    components,
    text::{self, Face},
    theme::{alpha, color, WIDTH},
};
use reborn_core::Action;
#[path = "keyboard_voice.rs"]
mod voice;
pub use voice::{ReviewAction, Voice};

/// The longest name for the player, in bytes: the radio daemon's limit
/// (`y2p_contract::radiod::NAME_MAX_BYTES`, checked by the app's tests).
pub const DEVICE_NAME_MAX_BYTES: usize = 32;

/// What the typed text is for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Purpose {
    /// `hidden`: typed under Other Network, so it may be open (an empty password).
    WifiPassword {
        ssid: String,
        hidden: bool,
    },
    /// Other Network: the name of a network that is not broadcast (Y2Reborn #61).
    WifiName,
    SpotifySearch,
    RadioSearch,
    LibrarySearch,
    /// Searching the Navidrome server.
    NavidromeSearch,
    NavidromeCreate(String),
    NavidromeRename(String),
    /// Searching the Audiobookshelf server.
    AudiobookshelfSearch,
    /// The title of a new Audiobookshelf bookmark at `time` seconds of the book `item`, and the
    /// new title of the bookmark at that time.
    AudiobookshelfBookmark {
        item: String,
        time: u32,
    },
    AudiobookshelfBookmarkRename {
        item: String,
        time: u32,
    },
    /// The name of a new Audiobookshelf playlist or collection that starts with the book `item`.
    AudiobookshelfNewList {
        kind: reborn_core::AbsListKind,
        item: String,
    },
    /// A new playlist's name, or a playlist's new name.
    PlaylistNew,
    PlaylistRename,
    /// Last.fm fallback sign-in: the username, then the password.
    LastFmUser,
    LastFmPassword {
        username: String,
    },
    /// Navidrome sign-in: the server address (`next`: the user name and password follow),
    /// then the user name, then the password.
    NavidromeServer {
        next: bool,
    },
    NavidromeUser {
        url: String,
    },
    NavidromePassword {
        url: String,
        user: String,
    },
    /// Audiobookshelf sign-in: the server address (`next`: the user name and password follow),
    /// then the user name, then the password. The alternate address is its own page row.
    AudiobookshelfServer {
        next: bool,
    },
    AudiobookshelfAltServer,
    AudiobookshelfUser {
        url: String,
    },
    AudiobookshelfPassword {
        url: String,
        user: String,
    },
    /// The name cars, phones and headphones list the player by (#217).
    DeviceName,
    /// The code an AirPlay 2 receiver shows to pair with it (`name`: the receiver).
    AirPlayPin {
        name: String,
    },
    /// The 4-digit PIN of a protected Plex Home user (`name`: the user).
    PlexPin {
        uuid: String,
        name: String,
    },
    /// The song asked of a SUB/WAVE station: up to its 280 characters.
    SubWaveRequest,
    /// The name a SUB/WAVE request goes under (optional).
    SubWaveName,
    /// On-device setup & networking for Jellyfin, Plex, Immich and SubWave.
    ServicePrimary {
        service: reborn_core::NetService,
        next: bool,
    },
    JellyfinUser {
        url: String,
    },
    JellyfinPassword {
        url: String,
        user: String,
    },
    PlexToken {
        url: String,
    },
    ImmichApiKey {
        url: String,
    },
    SubWaveStationName,
    SubWaveStationUrl {
        name: String,
    },
    SubWaveStationPassword {
        name: String,
        url: String,
    },
    ServiceBackup(reborn_core::NetService),
    ServiceLocalUrl(reborn_core::NetService),
    ServiceLocalSsid(reborn_core::NetService),
    ServiceHeaderName(reborn_core::NetService),
    ServiceHeaderValue {
        service: reborn_core::NetService,
        name: String,
    },
}

/// The longest request text a SUB/WAVE station takes, in characters.
const REQUEST_MAX: usize = 280;
/// The longest requester name a SUB/WAVE station takes, in characters.
const REQUESTER_MAX: usize = 40;

impl Purpose {
    fn max_chars(&self) -> usize {
        match self {
            // WPA passphrases: 8 to 63 bytes.
            Self::WifiPassword { .. } => 63,
            // An SSID: up to 32 bytes.
            Self::WifiName => 32,
            Self::SpotifySearch
            | Self::RadioSearch
            | Self::LibrarySearch
            | Self::NavidromeSearch
            | Self::AudiobookshelfSearch => 40,
            Self::NavidromeCreate(_)
            | Self::PlaylistNew
            | Self::NavidromeRename(_)
            | Self::PlaylistRename => 60,
            Self::AudiobookshelfNewList { .. } => crate::audiobookshelf_lists::NAME_MAX,
            Self::AudiobookshelfBookmark { .. } | Self::AudiobookshelfBookmarkRename { .. } => {
                crate::audiobookshelf_bookmarks::TITLE_MAX
            }
            Self::LastFmUser => 32,
            Self::LastFmPassword { .. } => 64,
            Self::NavidromeServer { .. } => 200,
            Self::NavidromeUser { .. } => 64,
            Self::NavidromePassword { .. } | Self::AudiobookshelfPassword { .. } => 128,
            Self::AudiobookshelfServer { .. } | Self::AudiobookshelfAltServer => 200,
            Self::AudiobookshelfUser { .. } => 64,
            Self::DeviceName => DEVICE_NAME_MAX_BYTES,
            Self::AirPlayPin { .. } => 8,
            Self::PlexPin { .. } => 4,
            Self::SubWaveRequest => REQUEST_MAX,
            Self::SubWaveName => REQUESTER_MAX,
            Self::ServicePrimary { .. }
            | Self::ServiceBackup(_)
            | Self::ServiceLocalUrl(_)
            | Self::SubWaveStationUrl { .. } => 512,
            Self::JellyfinUser { .. } | Self::SubWaveStationName => 64,
            Self::JellyfinPassword { .. }
            | Self::PlexToken { .. }
            | Self::ImmichApiKey { .. }
            | Self::SubWaveStationPassword { .. } => 128,
            Self::ServiceLocalSsid(_) => 32,
            Self::ServiceHeaderName(_) => 64,
            Self::ServiceHeaderValue { .. } => 256,
        }
    }
    /// Wi-Fi limits are in bytes (a 32 byte SSID, a 63 byte passphrase), and so is the
    /// player's Bluetooth name, so an accented letter takes two.
    fn counts_bytes(&self) -> bool {
        matches!(
            self,
            Self::WifiName | Self::WifiPassword { .. } | Self::DeviceName
        )
    }
    fn secret(&self) -> bool {
        matches!(
            self,
            Self::WifiPassword { .. }
                | Self::LastFmPassword { .. }
                | Self::NavidromePassword { .. }
                | Self::AudiobookshelfPassword { .. }
                | Self::PlexPin { .. }
                | Self::JellyfinPassword { .. }
                | Self::PlexToken { .. }
                | Self::ImmichApiKey { .. }
                | Self::SubWaveStationPassword { .. }
                | Self::ServiceHeaderValue { .. }
        )
    }
    pub fn done_label(&self) -> &'static str {
        match self {
            Self::WifiPassword { .. } => "Join",
            Self::WifiName => "Next",
            Self::SpotifySearch
            | Self::RadioSearch
            | Self::LibrarySearch
            | Self::NavidromeSearch
            | Self::AudiobookshelfSearch => "Search",
            Self::NavidromeCreate(_) | Self::PlaylistNew | Self::AudiobookshelfNewList { .. } => {
                "Create"
            }
            Self::NavidromeRename(_)
            | Self::PlaylistRename
            | Self::AudiobookshelfBookmarkRename { .. } => "Rename",
            Self::AudiobookshelfBookmark { .. } => "Save",
            Self::LastFmUser => "Next",
            Self::LastFmPassword { .. }
            | Self::NavidromePassword { .. }
            | Self::AudiobookshelfPassword { .. }
            | Self::JellyfinPassword { .. }
            | Self::PlexToken { .. }
            | Self::ImmichApiKey { .. } => "Sign In",
            Self::NavidromeServer { next: true }
            | Self::NavidromeUser { .. }
            | Self::AudiobookshelfServer { next: true }
            | Self::AudiobookshelfUser { .. }
            | Self::ServicePrimary { next: true, .. }
            | Self::JellyfinUser { .. }
            | Self::SubWaveStationName
            | Self::SubWaveStationUrl { .. }
            | Self::ServiceHeaderName(_) => "Next",
            Self::NavidromeServer { next: false }
            | Self::AudiobookshelfServer { next: false }
            | Self::AudiobookshelfAltServer
            | Self::ServicePrimary { next: false, .. }
            | Self::ServiceBackup(_)
            | Self::ServiceLocalUrl(_)
            | Self::ServiceLocalSsid(_)
            | Self::SubWaveStationPassword { .. }
            | Self::ServiceHeaderValue { .. } => "Save",
            Self::DeviceName => "Save",
            Self::AirPlayPin { .. } => "Pair",
            Self::PlexPin { .. } => "Switch",
            Self::SubWaveRequest => "Send",
            Self::SubWaveName => "Save",
        }
    }
    pub(crate) fn title(&self) -> String {
        match self {
            // The prompt names the network; the title says what this is.
            Self::WifiPassword { .. } => "Wi-Fi Password".into(),
            Self::WifiName => "Other Network".into(),
            Self::SpotifySearch => "Spotify Search".into(),
            Self::RadioSearch => "Radio Search".into(),
            Self::LibrarySearch => "Search".into(),
            Self::NavidromeSearch => "Navidrome Search".into(),
            Self::AudiobookshelfSearch => "Audiobookshelf Search".into(),
            Self::NavidromeCreate(_) | Self::PlaylistNew => "New Playlist".into(),
            Self::AudiobookshelfNewList { kind, .. } => format!("New {}", kind.word()),
            Self::NavidromeRename(_) | Self::PlaylistRename => "Rename Playlist".into(),
            Self::AudiobookshelfBookmark { .. } => "Add Bookmark".into(),
            Self::AudiobookshelfBookmarkRename { .. } => "Rename Bookmark".into(),
            Self::LastFmUser => "Last.fm Username".into(),
            Self::LastFmPassword { .. } => "Last.fm Password".into(),
            Self::NavidromeServer { .. } => "Navidrome Server".into(),
            Self::NavidromeUser { .. } => "Navidrome User".into(),
            Self::NavidromePassword { .. } => "Navidrome Password".into(),
            Self::AudiobookshelfServer { .. } => "Audiobookshelf Server".into(),
            Self::AudiobookshelfAltServer => "Alternate Address".into(),
            Self::AudiobookshelfUser { .. } => "Audiobookshelf User".into(),
            Self::AudiobookshelfPassword { .. } => "Audiobookshelf Password".into(),
            Self::DeviceName => "Name".into(),
            Self::AirPlayPin { .. } => "AirPlay Code".into(),
            Self::PlexPin { .. } => "Plex PIN".into(),
            Self::SubWaveRequest => "Request a Song".into(),
            Self::SubWaveName => "Your Name".into(),
            Self::ServicePrimary { service, .. } => format!("{} Primary Address", service.label()),
            Self::JellyfinUser { .. } => "Jellyfin Username".into(),
            Self::JellyfinPassword { .. } => "Jellyfin Password".into(),
            Self::PlexToken { .. } => "X-Plex-Token".into(),
            Self::ImmichApiKey { .. } => "Immich API Key".into(),
            Self::SubWaveStationName => "Station Name".into(),
            Self::SubWaveStationUrl { .. } => "Station URL".into(),
            Self::SubWaveStationPassword { .. } => "Stream Password".into(),
            Self::ServiceBackup(s) => format!("{} Backup Address", s.label()),
            Self::ServiceLocalUrl(s) => format!("{} Local Address", s.label()),
            Self::ServiceLocalSsid(s) => format!("{} Local Wi-Fi", s.label()),
            Self::ServiceHeaderName(s) => format!("{} Header Name", s.label()),
            Self::ServiceHeaderValue { service, .. } => {
                format!("{} Header Value", service.label())
            }
        }
    }
    fn prompt(&self) -> String {
        match self {
            Self::WifiPassword {
                ssid,
                hidden: false,
            } => format!("Password for “{ssid}”"),
            Self::WifiPassword { ssid, hidden: true } => {
                format!("Password for “{ssid}” (none: Join)")
            }
            Self::WifiName => "Network name".into(),
            Self::RadioSearch => "Station name".into(),
            Self::SpotifySearch | Self::LibrarySearch | Self::NavidromeSearch => {
                "Artist, album or song".into()
            }
            Self::AudiobookshelfSearch => "Title, author or series".into(),
            Self::NavidromeCreate(_)
            | Self::PlaylistNew
            | Self::NavidromeRename(_)
            | Self::PlaylistRename => "Playlist name".into(),
            Self::AudiobookshelfNewList { kind, .. } => {
                format!("{} name", kind.word())
            }
            Self::AudiobookshelfBookmark { .. } | Self::AudiobookshelfBookmarkRename { .. } => {
                "Bookmark name".into()
            }
            Self::LastFmUser => "Username".into(),
            Self::LastFmPassword { username } => format!("Password for “{username}”"),
            Self::NavidromeServer { .. } => "Server address".into(),
            Self::NavidromeUser { .. } => "User name".into(),
            Self::NavidromePassword { user, .. } | Self::AudiobookshelfPassword { user, .. } => {
                format!("Password for “{user}”")
            }
            Self::AudiobookshelfServer { .. } => "Server address".into(),
            Self::AudiobookshelfAltServer => "Address to try next (empty: none)".into(),
            Self::AudiobookshelfUser { .. } => "User name".into(),
            Self::DeviceName => "What cars and headphones show (empty: Y2Linux)".into(),
            Self::AirPlayPin { name } => format!("Code shown on “{name}”"),
            Self::PlexPin { name, .. } => format!("PIN for “{name}”"),
            Self::SubWaveRequest => "A song, an artist or a mood".into(),
            Self::SubWaveName => "Shown to the DJ with a request (empty: none)".into(),
            Self::ServicePrimary { .. } => "Server address (http:// or https://)".into(),
            Self::JellyfinUser { .. } => "Username".into(),
            Self::JellyfinPassword { user, .. } => format!("Password for “{user}”"),
            Self::PlexToken { .. } => "X-Plex-Token".into(),
            Self::ImmichApiKey { .. } => "Immich API key".into(),
            Self::SubWaveStationName => "Station name (optional)".into(),
            Self::SubWaveStationUrl { .. } => "Station URL (http:// or https://)".into(),
            Self::SubWaveStationPassword { .. } => "Password (optional)".into(),
            Self::ServiceBackup(_) => "Backup address (empty: none)".into(),
            Self::ServiceLocalUrl(_) => "Local address (empty: none)".into(),
            Self::ServiceLocalSsid(_) => "Home Wi-Fi name (empty: none)".into(),
            Self::ServiceHeaderName(_) => "Header name (e.g. CF-Access-Token)".into(),
            Self::ServiceHeaderValue { name, .. } => format!("Value for “{name}”"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layer {
    Letters,
    Digits,
    Symbols,
    Accents,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shift {
    Off,
    /// The next letter only.
    Once,
    Locked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Shift,
    /// Switch to another page of keys.
    Page(Layer),
    Mic,
    Clear,
    Space,
    Delete,
    /// Show or hide the password.
    Reveal,
    Cancel,
    Done,
}

/// A key and its width in tenths of the row.
type Slot = (Key, f32);

const LETTERS: [&str; 3] = ["qwertyuiop", "asdfghjkl", "zxcvbnm"];
const DIGITS: [&str; 3] = ["1234567890", "-/:;()$&@\"", ".,?!'_%"];
const SYMBOLS: [&str; 3] = ["[]{}#^*+=`", "\\|~<>.,?!'", "_-/:;\"@"];
const ACCENTS: [&str; 3] = ["äöüßéèêàâá", "íìîóòôúùû", "çñøåæëï"];

#[derive(Clone, Debug)]
pub struct Keyboard {
    pub voice: Voice,
    pub(crate) voice_edit: bool,
    pub purpose: Purpose,
    pub(crate) recent: Option<usize>,
    pub text: String,
    pub layer: Layer,
    pub shift: Shift,
    /// Show the password instead of dots.
    pub reveal: bool,
    pub row: usize,
    pub col: usize,
    /// A short line in the field (the library search's live count).
    pub note: String,
    /// Library search: how many results the text finds.
    pub found: usize,
    /// Library search: the search reopened over its results (its keys rise
    /// into place); Cancel still leaves the search (#51).
    pub restore: Option<String>,
    /// Where up/down aim, kept over several rows so Down then Up returns to
    /// the same key across the half-key offsets.
    aim: Option<f32>,
}

/// What a key press asks of the owner of the keyboard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Nothing beyond redrawing.
    Stay,
    /// The text changed (the library search recounts).
    Edited,
    Done,
    Cancel,
    /// Library search: fold the keys away into the results.
    Browse,
}

/// Results visible at once above the live keyboard.
pub const LIVE_ROWS: usize = 3;

impl Keyboard {
    /// The library search shows its results while typing.
    pub fn live(&self) -> bool {
        self.purpose == Purpose::LibrarySearch
    }

    pub fn new(purpose: Purpose, text: impl Into<String>) -> Self {
        // A code is digits: the keys start on them.
        let layer = if matches!(
            purpose,
            Purpose::AirPlayPin { .. } | Purpose::PlexPin { .. }
        ) {
            Layer::Digits
        } else {
            Layer::Letters
        };
        let mut k = Self {
            recent: None,
            purpose,
            voice: Voice::Off,
            voice_edit: false,
            text: text.into(),
            layer,
            shift: Shift::Off,
            reveal: false,
            row: 0,
            col: 0,
            note: String::new(),
            found: 0,
            restore: None,
            aim: None,
        };
        if k.search_input() && !k.text.is_empty() {
            k.row = 3;
            k.col = k.rows()[3].len() - 1;
        }
        k
    }

    /// The rows of the current page, each 10 tenths wide.
    pub fn rows(&self) -> [Vec<Slot>; 4] {
        let chars = match self.layer {
            Layer::Letters => LETTERS,
            Layer::Digits => DIGITS,
            Layer::Symbols => SYMBOLS,
            Layer::Accents => ACCENTS,
        };
        let upper =
            self.shift != Shift::Off && matches!(self.layer, Layer::Letters | Layer::Accents);
        let keys = |s: &str| -> Vec<Slot> {
            s.chars()
                .map(|c| {
                    let c = if upper { upper_case(c) } else { c };
                    (Key::Char(c), 1.)
                })
                .collect()
        };
        let mut third = vec![match self.layer {
            Layer::Letters | Layer::Accents => (Key::Shift, 1.5),
            Layer::Digits => (Key::Page(Layer::Symbols), 1.5),
            Layer::Symbols => (Key::Page(Layer::Digits), 1.5),
        }];
        third.extend(keys(chars[2]));
        third.push((Key::Delete, 1.5));
        let page = match self.layer {
            Layer::Letters | Layer::Accents => Key::Page(Layer::Digits),
            Layer::Digits | Layer::Symbols => Key::Page(Layer::Letters),
        };
        // Passwords are ASCII: their extra key shows the password instead.
        let extra = if self.purpose.secret() {
            Key::Reveal
        } else if self.layer == Layer::Accents {
            Key::Page(Layer::Letters)
        } else {
            Key::Page(Layer::Accents)
        };
        [
            keys(chars[0]),
            keys(chars[1]),
            third,
            if self.search_input() {
                let mut controls = vec![
                    (page, 1.1),
                    (extra, 1.),
                    (Key::Space, 1.6),
                    (Key::Clear, 1.4),
                    (Key::Cancel, 1.7),
                    (Key::Done, 2.),
                ];
                if self.voice == Voice::Off {
                    controls[2].1 += 1.2;
                } else {
                    controls.insert(0, (Key::Mic, 1.2));
                }
                controls
            } else {
                vec![
                    (page, 1.5),
                    (extra, 1.),
                    (Key::Space, 3.5),
                    (Key::Cancel, 1.5),
                    (Key::Done, 2.5),
                ]
            },
        ]
    }

    /// Each key's left edge and width in tenths; short rows are centred.
    pub fn spans(row: &[Slot]) -> Vec<(f32, f32)> {
        let total: f32 = row.iter().map(|(_, w)| w).sum();
        let mut x = (10. - total) / 2.;
        row.iter()
            .map(|&(_, w)| {
                let span = (x, w);
                x += w;
                span
            })
            .collect()
    }

    pub fn focused(&self) -> Key {
        let rows = self.rows();
        let row = &rows[self.row.min(3)];
        row[self.col.min(row.len() - 1)].0
    }

    /// Keep the focus on the key under the same spot after the page changed.
    fn keep_column(&mut self, from: f32) {
        let rows = self.rows();
        let spans = Self::spans(&rows[self.row]);
        self.col = spans
            .iter()
            .enumerate()
            // On a tie (half-key offsets) the right-hand key wins.
            .min_by(|(_, a), (_, b)| {
                let da = (a.0 + a.1 / 2. - from).abs();
                let db = (b.0 + b.1 / 2. - from).abs();
                da.total_cmp(&db).then(std::cmp::Ordering::Greater)
            })
            .map_or(0, |(i, _)| i);
    }

    fn centre(&self) -> f32 {
        let rows = self.rows();
        let spans = Self::spans(&rows[self.row]);
        let (x, w) = spans[self.col.min(spans.len() - 1)];
        x + w / 2.
    }

    /// One button press or a turn of the wheel in live search.
    pub fn action(&mut self, action: Action) -> Outcome {
        if self.voice.active() {
            return self.voice_action(action);
        }
        // The Back button is the Up arrow here, as the router maps it
        // (#51: a Back of its own never reaches the open keys).
        let action = if action == Action::Back {
            Action::NavigateUp
        } else {
            action
        };
        // Search draws the function row above Q. At that edge Back
        // returns to the caller, including before voice becomes available.
        if self.search_input()
            && action == Action::NavigateUp
            && (self.row == 3
                || (self.row == 0
                    && self.col == 0
                    && self.voice == Voice::Off
                    && self.text.is_empty()))
        {
            return Outcome::Cancel;
        }
        if self.live()
            && self.found > 0
            && matches!(
                action,
                Action::WheelClockwise(_) | Action::WheelCounterClockwise(_)
            )
        {
            return Outcome::Browse;
        }
        if !matches!(action, Action::NavigateUp | Action::NavigateDown) {
            self.aim = None;
        }
        match action {
            Action::NavigateLeft | Action::NavigateRight => {
                let len = self.rows()[self.row].len();
                self.col = if action == Action::NavigateLeft {
                    (self.col + len - 1) % len
                } else {
                    (self.col + 1) % len
                };
                Outcome::Stay
            }
            Action::NavigateUp | Action::NavigateDown => {
                let from = *self.aim.get_or_insert(self.centre());
                self.row = if action == Action::NavigateDown {
                    (self.row + 1) % 4
                } else {
                    (self.row + 3) % 4
                };
                self.keep_column(from);
                Outcome::Stay
            }
            Action::Select => self.press(),
            Action::ContextMenu => Outcome::Done,
            Action::Home => Outcome::Cancel,
            _ => Outcome::Stay,
        }
    }

    fn press(&mut self) -> Outcome {
        match self.focused() {
            Key::Char(c) => self.type_char(c),
            Key::Mic => {
                self.voice = Voice::Start;
                Outcome::Stay
            }
            Key::Clear => {
                self.text.clear();
                self.voice_edit = false;
                self.note.clear();
                self.row = 0;
                self.col = 0;
                Outcome::Edited
            }
            Key::Space => self.type_char(' '),
            Key::Delete => {
                if crate::clusters::pop(&mut self.text) {
                    Outcome::Edited
                } else {
                    Outcome::Stay
                }
            }
            Key::Shift => {
                self.shift = match self.shift {
                    Shift::Off => Shift::Once,
                    Shift::Once => Shift::Locked,
                    Shift::Locked => Shift::Off,
                };
                Outcome::Stay
            }
            Key::Page(layer) => {
                let from = self.centre();
                self.layer = layer;
                if layer == Layer::Digits || layer == Layer::Symbols {
                    self.shift = Shift::Off;
                }
                self.keep_column(from);
                Outcome::Stay
            }
            Key::Reveal => {
                self.reveal = !self.reveal;
                Outcome::Stay
            }
            Key::Cancel => Outcome::Cancel,
            Key::Done => Outcome::Done,
        }
    }

    fn type_char(&mut self, c: char) -> Outcome {
        if self.purpose.counts_bytes() {
            if self.text.len() + c.len_utf8() > self.purpose.max_chars() {
                return Outcome::Stay;
            }
        } else if self.text.chars().count() >= self.purpose.max_chars() {
            return Outcome::Stay;
        }
        self.text.push(c);
        if self.shift == Shift::Once {
            self.shift = Shift::Off;
        }
        Outcome::Edited
    }
}

/// Upper case where that is one letter (ß stays ß).
fn upper_case(c: char) -> char {
    let mut upper = c.to_uppercase();
    match (upper.next(), upper.next()) {
        (Some(u), None) => u,
        _ => c,
    }
}

// ---------------------------------------------------------------- drawing

/// Where the field and the keys go: roomy for a password or a station,
/// compact under the live results for the library search.
struct Layout {
    field_y: f32,
    field_h: f32,
    key_top: f32,
    key_h: f32,
    row_step: f32,
}
const ROOMY: Layout = Layout {
    field_y: 70.,
    field_h: 42.,
    key_top: 124.,
    // No hint line under the keys (UI v4): Cancel and the done key say it.
    key_h: 48.,
    row_step: 54.,
};
const COMPACT: Layout = Layout {
    field_y: FIELD_Y,
    field_h: FIELD_H,
    key_top: 200.,
    key_h: 34.,
    row_step: 39.,
};
/// The library search's field, here and on the search page under the keys:
/// it stays in place when the keys fold away.
pub(crate) const FIELD_Y: f32 = 42.;
pub(crate) const FIELD_H: f32 = 36.;
const RESULTS_TOP: f32 = 82.;
const RESULT_H: f32 = 37.;
const UNIT: f32 = 46.;
const LEFT: f32 = (WIDTH - 10. * UNIT) / 2.;
/// How far the search's keys travel as they rise or fold away.
const KEYS_TRAVEL: f32 = 170.;

pub fn draw(
    c: &mut Canvas,
    ui: &crate::Ui,
    m: &reborn_core::AppModel,
    tracks: &[reborn_core::Track],
    k: &Keyboard,
) {
    draw_with(c, ui, m, tracks, k, true);
}

/// The keyboard under a skin's own title bar (its `keyboard` layout).
pub(crate) fn draw_body(
    c: &mut Canvas,
    ui: &crate::Ui,
    m: &reborn_core::AppModel,
    tracks: &[reborn_core::Track],
    k: &Keyboard,
) {
    draw_with(c, ui, m, tracks, k, false);
}

fn draw_with(
    c: &mut Canvas,
    ui: &crate::Ui,
    m: &reborn_core::AppModel,
    tracks: &[reborn_core::Track],
    k: &Keyboard,
    header: bool,
) {
    let accent = ui.accent();
    let live = k.live();
    let at = if live { &COMPACT } else { &ROOMY };
    c.rect(0., 0., WIDTH, crate::theme::HEIGHT, color::BG);
    if header {
        components::status_bar(
            c,
            ui,
            m,
            &if live {
                ui.search_prompt().to_owned()
            } else {
                k.purpose.title()
            },
            false,
        );
    }
    if let Some(at) = k.recent {
        ui.recent_queries.draw(c, k, &ui.search_filter, at, accent);
        return;
    }
    if k.voice.active() {
        k.voice.draw(c, accent);
        return;
    }
    if !live {
        c.text(
            LEFT + 4.,
            58. + Face::R13.mid_offset(),
            &text::fit(Face::R13, &k.purpose.prompt(), 10. * UNIT - 8.),
            Face::R13,
            color::MUTED,
        );
    }
    let shown = if k.purpose.secret() && !k.reveal {
        "•".repeat(k.text.chars().count())
    } else {
        k.text.clone()
    };
    // The live search names what it finds where the text will go.
    let placeholder = if live {
        ui.search_prompt().to_owned()
    } else {
        String::new()
    };
    // The search's field is the search page's, which leaves the rail room.
    let field_w = if live { WIDTH - 24. } else { 10. * UNIT };
    let counted = format!("{}/{REQUEST_MAX}", k.text.chars().count());
    // Deliveries can change both the rows and the count without another keystroke.
    let preview = if live && !k.voice_edit && !k.text.trim().is_empty() {
        ui.search_preview(m, tracks, LIVE_ROWS)
    } else {
        Default::default()
    };
    let note = if live {
        if preview.found == 0 {
            ""
        } else {
            preview.summary.as_str()
        }
    } else if k.purpose == Purpose::SubWaveRequest && k.note.is_empty() {
        &counted
    } else {
        &k.note
    };
    field(
        c,
        (LEFT, at.field_y, field_w, at.field_h),
        &shown,
        note,
        &placeholder,
        Some(accent),
    );
    if live && k.voice_edit {
        c.text_mid_center(
            WIDTH / 2.,
            135.,
            "Edit, then hold Select to search",
            Face::S15,
            color::MUTED,
        );
    } else if live {
        draw_results(c, ui, m, tracks, k, &preview, accent);
    }
    // Keys coming back over the search's results rise into place.
    let dy = if live && k.restore.is_some() {
        ui.ease(
            "keyboard:rise",
            Some(KEYS_TRAVEL),
            0.,
            crate::motion::CALM,
            0.5,
        )
    } else {
        0.
    };
    draw_keys(c, k, at, dy, true, accent);
}

/// The keys of `k` folding away (`p` 0 to 1) over the page under them, on
/// a panel of their own: the page's text never shows through the keys.
pub(crate) fn draw_folding(c: &mut Canvas, ui: &crate::Ui, k: &Keyboard, p: f32) {
    let at = if k.live() { &COMPACT } else { &ROOMY };
    let dy = p * KEYS_TRAVEL;
    c.rect(
        0.,
        at.key_top - 6. + dy,
        WIDTH,
        crate::theme::HEIGHT,
        color::BG,
    );
    draw_keys(c, k, at, dy, false, ui.accent());
}

fn draw_keys(c: &mut Canvas, k: &Keyboard, at: &Layout, dy: f32, focus: bool, accent: u32) {
    let rows = k.rows();
    for (r, row) in rows.iter().enumerate() {
        // Keep the same cyclic navigation and letter indices as normal entry.
        let visual = if k.search_input() { (r + 1) % 4 } else { r };
        let y = at.key_top + visual as f32 * at.row_step + dy;
        for (i, ((key, _), (x, w))) in row.iter().zip(Keyboard::spans(row)).enumerate() {
            let focused = focus && r == k.row && i == k.col.min(row.len() - 1);
            let (x, w) = (LEFT + x * UNIT + 2., w * UNIT - 4.);
            draw_key(c, k, *key, x, y, w, at.key_h, focused, accent);
        }
    }
}

/// A text field: the end of the text stays in view, a short note (the
/// search's count) shows at the right only while the text leaves room for
/// it, and `caret` draws the typing caret in that colour.
pub(crate) fn field(
    c: &mut Canvas,
    (x, y, w, h): (f32, f32, f32, f32),
    shown: &str,
    note: &str,
    placeholder: &str,
    caret: Option<u32>,
) {
    let mid = y + h / 2.;
    c.rrect(x, y, w, h, 12., color::GLASS);
    let room = w - 34.;
    let note_w = if note.is_empty() {
        0.
    } else {
        text::width(Face::R11, note) + 14.
    };
    let with_note = note_w > 0. && text::width(Face::S20, shown) <= room - note_w;
    let shown = tail(
        Face::S20,
        shown,
        if with_note { room - note_w } else { room },
    );
    let text_w = text::width(Face::S20, &shown);
    if shown.is_empty() && !placeholder.is_empty() {
        c.text(
            x + 22.,
            mid + Face::R15.mid_offset(),
            &text::fit(Face::R15, placeholder, room),
            Face::R15,
            color::DIM,
        );
    }
    c.text(
        x + 14.,
        mid + Face::S20.mid_offset(),
        &shown,
        Face::S20,
        color::TEXT,
    );
    if let Some(caret) = caret {
        let caret_h = (h - 20.).max(16.);
        c.rect(
            (x + 14. + text_w + 2.).round(),
            (mid - caret_h / 2.).round(),
            2.,
            caret_h,
            caret,
        );
    }
    if with_note {
        c.text_mid_right(x + w - 12., mid, note, Face::R11, color::MUTED);
    }
}

/// The first results above the keys, or a hint while there are none. The
/// search page lists them all, under headings; here each says what it is.
fn draw_results(
    c: &mut Canvas,
    ui: &crate::Ui,
    m: &reborn_core::AppModel,
    tracks: &[reborn_core::Track],
    k: &Keyboard,
    preview: &crate::search_flow::SearchPreview,
    accent: u32,
) {
    let area = LIVE_ROWS as f32 * RESULT_H;
    let items = &preview.items;
    if items.is_empty() {
        let line = if k.text.trim().is_empty() {
            if k.voice == Voice::Idle && k.focused() == Key::Mic {
                "Select to speak   •   Play/Pause to type   •   Back to exit"
            } else {
                "Results appear as you type"
            }
        } else {
            preview.summary.as_str()
        };
        let mid = RESULTS_TOP + area / 2.;
        c.text_center(
            240.,
            mid + Face::S15.mid_offset(),
            line,
            Face::S15,
            color::MUTED,
        );
        return;
    }
    for (i, item) in items.iter().enumerate() {
        let y = RESULTS_TOP + i as f32 * RESULT_H;
        let art = item.art.and_then(|a| tracks.get(a).map(|t| (a, t)));
        let size = RESULT_H - 9.;
        if !crate::search_art::draw(c, ui, m, item, LEFT + 6., y + 4.5, size) {
            components::cover(c, ui, art, LEFT + 6., y + 4.5, size);
        }
        if item.key.starts_with("artist:") {
            c.round_off(LEFT + 6., y + 4.5, size, size / 2., color::BG);
        }
        let x = LEFT + 16. + size;
        let room = 10. * UNIT - (x - LEFT) - 12.;
        let sub_w = text::width(Face::R11, &item.secondary).min(room * 0.45);
        c.text_mid(
            x,
            y + RESULT_H / 2.,
            room - sub_w - 12.,
            &item.label,
            Face::R15,
            color::TEXT,
        );
        c.text_mid_right(
            LEFT + 10. * UNIT - 12.,
            y + RESULT_H / 2.,
            &text::fit(Face::R11, &item.secondary, sub_w + 1.),
            Face::R11,
            color::MUTED,
        );
    }
    // More than fit: the rail says how much the page below holds.
    components::scroll_rail(
        c,
        RESULTS_TOP + 2.,
        area - 4.,
        0,
        preview.found,
        LIVE_ROWS,
        accent,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_key(
    c: &mut Canvas,
    k: &Keyboard,
    key: Key,
    x: f32,
    y: f32,
    w: f32,
    key_h: f32,
    focused: bool,
    accent: u32,
) {
    let function = !matches!(key, Key::Char(_) | Key::Space);
    let lit = match key {
        Key::Shift => k.shift != Shift::Off,
        Key::Reveal => k.reveal,
        Key::Done | Key::Mic => true,
        _ => false,
    };
    let (fill, ink) = if focused {
        (0xF2F3F5FF, color::INK)
    } else if lit {
        (
            alpha(accent, if key == Key::Done { 120 } else { 90 }),
            color::ON_ACCENT,
        )
    } else if function {
        (color::GLASS_FAINT, color::MUTED)
    } else {
        (color::GLASS, color::TEXT)
    };
    let at = c.draw.len();
    if focused {
        // The focused key is lifted a little, as in the rest of Reborn.
        c.rrect(x - 3., y - 4., w + 6., key_h + 6., 11., fill);
        c.mark_focus(at);
    } else {
        c.rrect(x, y, w, key_h, 9., fill);
    }
    let (cx, cy) = (x + w / 2., y + key_h / 2. - if focused { 1. } else { 0. });
    let word = |c: &mut Canvas, s: &str| c.text_mid_center(cx, cy, s, Face::S13, ink);
    match key {
        Key::Char(ch) => {
            c.text_mid_center(cx, cy, &ch.to_string(), Face::S20, ink);
        }
        Key::Shift => c.icon(
            if k.shift == Shift::Off {
                Icon::Shift
            } else {
                Icon::ShiftOn
            },
            cx,
            cy,
            24.,
            ink,
        ),
        Key::Delete => c.icon(Icon::Backspace, cx, cy, 24., ink),
        Key::Reveal => c.icon(
            if k.reveal { Icon::EyeOff } else { Icon::Eye },
            cx,
            cy,
            24.,
            ink,
        ),
        Key::Page(Layer::Letters) => word(c, "abc"),
        Key::Page(Layer::Digits) => word(c, "123"),
        Key::Page(Layer::Symbols) => word(c, "#+="),
        Key::Page(Layer::Accents) => word(c, "àé"),
        Key::Mic => word(c, "Mic"),
        Key::Clear => word(c, if k.text.is_empty() { "Recent" } else { "Clear" }),
        Key::Space => word(c, "space"),
        Key::Cancel => word(c, "Cancel"),
        Key::Done => word(c, k.purpose.done_label()),
    }
    if key == Key::Shift && k.shift == Shift::Locked {
        c.rect(cx - 7., y + key_h - 8., 14., 2., ink);
    }
}

/// The end of `s` that fits `width`, with "…" in front when cut.
// Only submitted queries are kept. Never persist speech, credentials or a draft.
#[derive(Default, Clone, Debug)]
pub(crate) struct RecentQueries(Vec<(Option<crate::catalog::SearchFilter>, String)>);
impl RecentQueries {
    fn scope(
        k: &Keyboard,
        filter: &crate::catalog::SearchFilter,
    ) -> Option<crate::catalog::SearchFilter> {
        use crate::catalog::SearchFilter;
        match k.purpose {
            Purpose::SpotifySearch => Some(SearchFilter::All),
            Purpose::RadioSearch => None,
            Purpose::NavidromeSearch => Some(SearchFilter::Navidrome),
            Purpose::AudiobookshelfSearch => Some(SearchFilter::Audiobookshelf),
            _ => Some(filter.clone()),
        }
    }
    pub(crate) fn save(&mut self, k: &Keyboard, filter: &crate::catalog::SearchFilter) {
        let text = k.text.trim();
        if !k.search_input() || text.is_empty() {
            return;
        }
        let scope = Self::scope(k, filter);
        self.0
            .retain(|(s, t)| *s != scope || !t.eq_ignore_ascii_case(text));
        self.0.insert(0, (scope, text.into()));
        self.0.truncate(48);
    }
    pub(crate) fn action(
        &mut self,
        k: &mut Keyboard,
        filter: &crate::catalog::SearchFilter,
        a: Action,
    ) -> Option<Outcome> {
        if !k.search_input() || k.voice.active() {
            return None;
        }
        let Some(at) = k.recent else {
            if a == Action::Select && k.text.is_empty() && k.focused() == Key::Clear {
                k.recent = Some(0);
                return Some(Outcome::Stay);
            }
            return None;
        };
        let scope = Self::scope(k, filter);
        let mut indexes = self
            .0
            .iter()
            .enumerate()
            .filter(|(_, r)| r.0 == scope)
            .map(|(i, _)| i);
        let index = indexes.nth(at);
        let count = self.0.iter().filter(|r| r.0 == scope).count();
        match a {
            Action::WheelClockwise(_) | Action::NavigateRight | Action::NavigateDown => {
                k.recent = Some((at + 1).min(count))
            }
            Action::WheelCounterClockwise(_) | Action::NavigateLeft => {
                k.recent = Some(at.saturating_sub(1))
            }
            Action::Back | Action::NavigateUp => k.recent = None,
            Action::ContextMenu => {
                if let Some(i) = index {
                    self.0.remove(i);
                    k.recent = Some(at.min(count.saturating_sub(2)));
                } else {
                    self.0.retain(|r| r.0 != scope);
                    k.recent = None;
                }
            }
            Action::Select => {
                if index.is_none() && count > 0 {
                    return Some(Outcome::Stay);
                }
                k.recent = None;
                if let Some(i) = index {
                    k.text.clone_from(&self.0[i].1);
                    k.row = 3;
                    k.col = k.rows()[3].len() - 1;
                    return Some(Outcome::Edited);
                }
            }
            _ => {}
        }
        Some(Outcome::Stay)
    }
    fn draw(
        &self,
        c: &mut Canvas,
        k: &Keyboard,
        filter: &crate::catalog::SearchFilter,
        at: usize,
        accent: u32,
    ) {
        let scope = Self::scope(k, filter);
        let terms: Vec<_> = self
            .0
            .iter()
            .filter(|r| r.0 == scope)
            .map(|r| r.1.as_str())
            .collect();
        let end = if terms.is_empty() {
            "No recent searches"
        } else {
            "Hold to Clear History"
        };
        let source = scope.as_ref().map_or_else(|| "Radio".into(), |s| s.label());
        let count = terms.len();
        c.text(
            22.,
            62.,
            &text::fit(Face::S15, &format!("Recent · {source}"), 388.),
            Face::S15,
            color::TEXT,
        );
        for (i, term) in terms
            .into_iter()
            .chain([end])
            .skip(at.saturating_sub(4))
            .take(5)
            .enumerate()
        {
            let y = 76. + i as f32 * 40.;
            if count > 0 && i + at.saturating_sub(4) == count {
                c.rect(20., y - 1., 380., 1., color::DIM);
            }
            let selected = i == at.min(4);
            if selected {
                c.rrect(14., y, 392., 38., 7., accent);
            }
            c.text(
                24.,
                y + 24.,
                &text::fit(Face::R15, term, 370.),
                Face::R15,
                if selected { color::BG } else { color::TEXT },
            );
        }
        c.text(
            22.,
            303.,
            "Select to edit with Search ready · Hold to remove",
            Face::R13,
            color::MUTED,
        );
    }
}

fn tail(face: Face, s: &str, width: f32) -> String {
    if text::width(face, s) <= width {
        return s.to_owned();
    }
    let chars: Vec<char> = s.chars().collect();
    for start in 1..chars.len() {
        let candidate: String = std::iter::once('…')
            .chain(chars[start..].iter().copied())
            .collect();
        if text::width(face, &candidate) <= width {
            return candidate;
        }
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kb(purpose: Purpose) -> Keyboard {
        Keyboard::new(purpose, "")
    }
    fn press(k: &mut Keyboard, actions: &[Action]) {
        for &a in actions {
            k.action(a);
        }
    }

    #[test]
    fn every_row_fills_the_width_and_keys_do_not_overlap() {
        for purpose in [
            Purpose::WifiPassword {
                ssid: "Home".into(),
                hidden: false,
            },
            Purpose::WifiName,
            Purpose::LibrarySearch,
        ] {
            let mut k = kb(purpose);
            for layer in [
                Layer::Letters,
                Layer::Digits,
                Layer::Symbols,
                Layer::Accents,
            ] {
                k.layer = layer;
                for row in k.rows() {
                    let spans = Keyboard::spans(&row);
                    let (x, w) = *spans.last().unwrap();
                    assert!(spans[0].0 >= 0. && x + w <= 10.001, "{layer:?}");
                    for pair in spans.windows(2) {
                        assert!((pair[0].0 + pair[0].1 - pair[1].0).abs() < 0.001);
                    }
                }
            }
        }
    }

    #[test]
    fn the_players_name_takes_32_bytes() {
        // #217: the radio daemon's limit, in bytes like a network name.
        let mut k = Keyboard::new(Purpose::DeviceName, "Kitchen");
        for _ in 0..40 {
            k.type_char('é');
        }
        assert_eq!(k.text.len(), 31, "7 + 12 two-byte letters");
        k.type_char('x');
        assert_eq!(k.text.len(), 32);
        k.type_char('x');
        assert_eq!(k.text.len(), 32, "full");
        assert!(!Purpose::DeviceName.secret());
        assert_eq!(Purpose::DeviceName.done_label(), "Save");
    }

    #[test]
    fn wifi_limits_count_bytes_not_letters() {
        // 'é' is two bytes: 16 of them fill a 32 byte network name, and a 17th
        // (or a one byte letter after them) does not fit.
        let mut k = kb(Purpose::WifiName);
        for _ in 0..20 {
            k.type_char('é');
        }
        assert_eq!(k.text.len(), 32);
        assert_eq!(k.type_char('a'), Outcome::Stay);
        // Other fields still count letters.
        let mut s = kb(Purpose::LibrarySearch);
        for _ in 0..50 {
            s.type_char('é');
        }
        assert_eq!(s.text.chars().count(), 40);
    }

    #[test]
    fn arrows_move_and_wrap_and_select_types() {
        let mut k = kb(Purpose::LibrarySearch);
        assert_eq!(k.focused(), Key::Char('q'));
        press(&mut k, &[Action::NavigateLeft]);
        assert_eq!(k.focused(), Key::Char('p'), "left wraps to the row's end");
        press(&mut k, &[Action::NavigateRight, Action::NavigateRight]);
        assert_eq!(k.focused(), Key::Char('w'));
        assert_eq!(k.action(Action::Select), Outcome::Edited);
        press(&mut k, &[Action::NavigateDown]);
        assert_eq!(k.focused(), Key::Char('s'), "down keeps the column");
        press(&mut k, &[Action::NavigateUp]);
        assert_eq!(k.focused(), Key::Char('w'), "and up comes back");
        press(&mut k, &[Action::NavigateDown]);
        // Up from the letters reaches the action row.
        press(&mut k, &[Action::NavigateUp, Action::NavigateUp]);
        assert_eq!(k.row, 3);
        k.col = k.rows()[3].len() - 1;
        assert_eq!(k.focused(), Key::Done);
        assert_eq!(k.action(Action::Select), Outcome::Done);
        assert_eq!(k.text, "w");
    }

    #[test]
    fn shift_once_then_lock_and_pages_keep_the_spot() {
        let mut k = kb(Purpose::LibrarySearch);
        k.row = 2;
        k.col = 0;
        assert_eq!(k.focused(), Key::Shift);
        k.action(Action::Select);
        assert_eq!(k.shift, Shift::Once);
        k.action(Action::NavigateRight);
        k.action(Action::Select);
        k.action(Action::Select);
        assert_eq!(k.text, "Zz", "shift applies to one letter");
        k.col = 0;
        k.action(Action::Select);
        k.action(Action::Select);
        assert_eq!(k.shift, Shift::Locked);
        k.col = 1;
        k.action(Action::Select);
        k.action(Action::Select);
        assert_eq!(k.text, "ZzZZ");
        // 123 and back: digits, then the symbol page.
        k.row = 3;
        k.col = 0;
        k.action(Action::Select);
        assert_eq!(k.layer, Layer::Digits);
        assert_eq!(k.shift, Shift::Off);
        k.row = 0;
        k.col = 0;
        k.action(Action::Select);
        assert_eq!(k.text, "ZzZZ1");
        k.row = 2;
        k.action(Action::Select);
        assert_eq!(k.layer, Layer::Symbols);
        k.action(Action::Back);
        assert_eq!(k.row, 1, "Back is up");
    }

    #[test]
    fn passwords_reveal_instead_of_accents_and_stop_at_63() {
        let mut k = kb(Purpose::WifiPassword {
            ssid: "Home".into(),
            hidden: false,
        });
        k.row = 3;
        k.col = 1;
        assert_eq!(k.focused(), Key::Reveal);
        k.action(Action::Select);
        assert!(k.reveal);
        k.row = 0;
        k.col = 0;
        for _ in 0..70 {
            k.action(Action::Select);
        }
        assert_eq!(k.text.len(), 63);
        // The search keyboard has the accent page there.
        let mut s = kb(Purpose::RadioSearch);
        s.row = 3;
        s.col = 1;
        assert_eq!(s.focused(), Key::Page(Layer::Accents));
        s.action(Action::Select);
        s.row = 0;
        s.col = 0;
        s.action(Action::Select);
        assert_eq!(s.text, "ä");
    }

    #[test]
    fn delete_hold_select_and_hold_back() {
        let mut k = Keyboard::new(Purpose::RadioSearch, "jazz");
        k.row = 2;
        k.col = 8;
        assert_eq!(k.focused(), Key::Delete);
        assert_eq!(k.action(Action::Select), Outcome::Edited);
        assert_eq!(k.text, "jaz");
        assert_eq!(k.action(Action::ContextMenu), Outcome::Done);
        assert_eq!(k.action(Action::Home), Outcome::Cancel);
        k.row = 3;
        k.col = k.rows()[3].len() - 2;
        assert_eq!(k.focused(), Key::Cancel);
        assert_eq!(k.action(Action::Select), Outcome::Cancel);
        // The wheel never types or moves.
        let before = (k.row, k.col, k.text.clone());
        k.action(Action::WheelClockwise(3));
        assert_eq!(before, (k.row, k.col, k.text.clone()));
    }

    /// Renaming a playlist named with emoji (Y2Reborn #213): Delete takes a
    /// skin-toned emoji or a flag in one press, never half of it.
    #[test]
    fn delete_removes_a_whole_emoji() {
        let mut k = Keyboard::new(Purpose::RadioSearch, "Mix 🇮🇹👍🏽");
        k.row = 2;
        k.col = 8;
        assert_eq!(k.action(Action::Select), Outcome::Edited);
        assert_eq!(k.text, "Mix 🇮🇹");
        assert_eq!(k.action(Action::Select), Outcome::Edited);
        assert_eq!(k.text, "Mix ");
    }

    #[test]
    fn search_back_leaves_from_the_controls_and_the_wheel_browses() {
        let mut k = kb(Purpose::LibrarySearch);
        assert_eq!(k.action(Action::Back), Outcome::Cancel);
        assert_eq!(k.action(Action::WheelClockwise(1)), Outcome::Stay);
        k.text = "music".into();
        k.found = 5;
        assert_eq!(k.action(Action::NavigateUp), Outcome::Stay);
        assert_eq!(k.row, 3);
        assert_eq!(k.action(Action::Back), Outcome::Cancel);
        // Lower rows move up until the controls are reached.
        k.row = 2;
        assert_eq!(k.action(Action::NavigateUp), Outcome::Stay);
        assert_eq!(k.row, 1);
        // Either wheel direction browses results.
        assert_eq!(k.action(Action::WheelClockwise(3)), Outcome::Browse);
        assert_eq!(k.action(Action::WheelCounterClockwise(1)), Outcome::Browse);
        // Passwords and station search have no results to go to.
        let mut station = kb(Purpose::RadioSearch);
        station.found = 5;
        assert!(!station.live());
        assert_eq!(station.action(Action::NavigateUp), Outcome::Cancel);
    }

    #[test]
    fn the_field_shows_the_end_of_long_text() {
        let long = "a very long station name that does not fit";
        let shown = tail(Face::S20, long, 120.);
        assert!(shown.starts_with('…') && shown.ends_with("fit"));
        assert!(text::width(Face::S20, &shown) <= 120.);
    }
}

#[cfg(test)]
mod recent_tests {
    use super::*;
    use crate::catalog::SearchFilter;
    #[test]
    fn history_requires_hold_and_clears_on_profile_change() {
        let mut ui = crate::Ui::default();
        ui.check_search_scope();
        let mut k = Keyboard::new(Purpose::LibrarySearch, "Dune");
        let scope = SearchFilter::Plex(None);
        ui.recent_queries.save(&k, &scope);
        ui.recent_queries.save(&k, &SearchFilter::All);
        k.recent = Some(1);
        ui.recent_queries.action(&mut k, &scope, Action::Select);
        assert_eq!(ui.recent_queries.0.len(), 2);
        ui.recent_queries
            .action(&mut k, &scope, Action::ContextMenu);
        assert_eq!(ui.recent_queries.0.len(), 1);
        ui.plex.poster_scope = 17;
        ui.check_search_scope();
        assert!(ui.recent_queries.0.is_empty());
    }

    #[test]
    fn only_search_queries_are_recalled_and_can_be_removed() {
        let mut history = RecentQueries::default();
        let mut k = Keyboard::new(Purpose::LibrarySearch, "Dune");
        history.save(&k, &SearchFilter::Plex(None));
        history.save(&k, &SearchFilter::Plex(None));
        history.save(
            &Keyboard::new(Purpose::DeviceName, "private"),
            &SearchFilter::All,
        );
        assert_eq!(history.0.len(), 1);
        k.text.clear();
        k.recent = Some(0);
        history.action(&mut k, &SearchFilter::All, Action::Select);
        assert!(k.text.is_empty());
        k.recent = Some(0);
        history.action(&mut k, &SearchFilter::Plex(None), Action::Select);
        assert_eq!(k.text, "Dune");
        assert_eq!(k.focused(), Key::Done);
        k.recent = Some(0);
        history.action(&mut k, &SearchFilter::Plex(None), Action::ContextMenu);
        assert!(history.0.is_empty());
    }
}

impl crate::Ui {
    pub fn clear_search_history(&mut self) {
        self.recent_queries = Default::default();
        if let Some(k) = self.keyboard.as_mut().filter(|k| k.search_input()) {
            k.recent = None;
            k.text.clear();
        }
    }
    pub fn check_search_scope(&mut self) {
        let scope = [
            self.plex.poster_scope,
            self.jf.poster_scope,
            self.abs
                .library()
                .map_or(0, |l| reborn_core::logo_key(&l.id)),
        ];
        if self
            .search_accounts
            .replace(scope)
            .is_some_and(|previous| previous != scope)
        {
            self.clear_search_history();
        }
    }
}
