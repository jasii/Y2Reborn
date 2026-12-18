//! Shared types for Jellyfin, Plex & Plezy Remote control and video casting.

use serde::{Deserialize, Serialize};

/// A kind of media item returned by Jellyfin or Plex.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaKind {
    Library,
    Movie,
    Series,
    Season,
    Episode,
    Other,
}

impl MediaKind {
    /// Whether this item is directly playable (vs. a container to drill into).
    pub fn is_playable(self) -> bool {
        matches!(self, Self::Movie | Self::Episode | Self::Other)
    }
}

/// A browsable or playable video item from Jellyfin or Plex.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MediaItem {
    /// Initial of the server's sort title, which may differ from the displayed name.
    pub sort_initial: Option<char>,
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub kind: Option<MediaKind>,
    /// Resume position in 100-nanosecond ticks (Jellyfin) or converted from ms (Plex).
    pub resume_ticks: u64,
    pub duration_ticks: u64,
    /// Series/season context when available.
    pub series_id: Option<String>,
}

impl MediaItem {
    /// Human-readable resume timestamp (`MM:SS` or `H:MM:SS`).
    pub fn resume_clock(&self) -> String {
        ticks_clock(self.resume_ticks)
    }

    pub fn duration_clock(&self) -> String {
        ticks_clock(self.duration_ticks)
    }
}

/// Format 100-nanosecond ticks as `M:SS` or `H:MM:SS`.
pub fn ticks_clock(ticks: u64) -> String {
    let total_secs = ticks / 10_000_000;
    let h = total_secs / 3600;
    let m = (total_secs % 3600) / 60;
    let s = total_secs % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// Where video/audio can be cast from Jellyfin or Plex.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CastTargetKind {
    JellyfinSession,
    PlexClient,
    Chromecast,
    AirPlay,
}

/// A selectable cast/remote target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CastTarget {
    pub id: String,
    pub name: String,
    pub client: String,
    pub kind: CastTargetKind,
    pub supports_volume: bool,
}

/// Transport control sent to the active cast target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransportCommand {
    PlayPause,
    Play,
    Pause,
    Stop,
    Next,
    Previous,
    SkipSeconds(i32),
    SeekTicks(u64),
    SetVolume(u8),
}

/// Live state of the active remote/cast session.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RemoteState {
    pub target_name: String,
    pub target_id: String,
    pub title: String,
    pub subtitle: String,
    pub position_ticks: u64,
    pub duration_ticks: u64,
    pub paused: bool,
    pub volume: u8,
    pub active: bool,
}

/// What `reborn-ui` asks the Jellyfin background worker to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JellyfinRequest {
    Browse(JellyfinRead),
    Cast {
        item_id: String,
        target_id: String,
        start_ticks: u64,
    },
    Command {
        target_id: String,
        command: TransportCommand,
    },
    PollSession(String),
    Test,
    Forget,
}

/// A read against the Jellyfin server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JellyfinRead {
    Root,
    ContinueWatching,
    Libraries,
    Library(String),
    Series(String),
    Season {
        series_id: String,
        season_id: String,
    },
    Item(String),
    Search(String),
    /// Searching one library (a user view) by its id.
    SearchIn {
        library: String,
        query: String,
    },
    Sessions,
    /// A later page of a library (`JELLYFIN_PAGE` items), from item `start`.
    LibraryPage {
        library: String,
        start: usize,
    },
    /// One of the Jellyfin main screen's "Recently …" lists, across every library.
    Recent(RecentList),
}

/// Items asked for per page of a Jellyfin library.
pub const JELLYFIN_PAGE: usize = 100;

/// What `reborn-ui` asks the Plex & Plezy background worker to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlexRequest {
    Browse(PlexRead),
    Cast {
        item_id: String,
        target_id: String,
        start_ms: u64,
    },
    Command {
        target_id: String,
        command: TransportCommand,
    },
    PollClient(String),
    Forget,
    /// Probe the server's connections again (local, then remote, then relay).
    Reprobe,
    /// List the Plex Home users of the signed-in account.
    Users,
    /// Make this Plex Home user the active one; `pin` for a protected user.
    SwitchUser {
        uuid: String,
        pin: Option<PlexPin>,
    },
    /// Plezy Remote: Plezy's own companion protocol (LAN beacons on UDP 48633, encrypted
    /// WebSocket), not Plex Companion.
    Plezy(PlezyRequest),
}

/// A Plex Home user's 4-digit PIN. Never stored, and never shown by `{:?}`.
#[derive(Clone, PartialEq, Eq)]
pub struct PlexPin(pub String);

impl std::fmt::Debug for PlexPin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PlexPin(<redacted>)")
    }
}

/// One Plex Home user, as the Switch User list shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlexHomeUser {
    pub uuid: String,
    pub title: String,
    pub admin: bool,
    /// A PIN is asked before switching to this user.
    pub protected: bool,
    /// The avatar's address (plex.tv `thumb`), empty when the user has none.
    pub thumb: String,
}

/// What the UI asks the Plezy Remote worker to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlezyRequest {
    /// Derive the account keys if needed and listen for Plezy hosts.
    Discover,
    /// Connect to the host with this id (its Plezy client id).
    Connect(String),
    Command(PlezyCommand),
    Disconnect,
}

/// A remote key sent to a Plezy host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlezyCommand {
    DpadUp,
    DpadDown,
    DpadLeft,
    DpadRight,
    Select,
    Back,
    PlayPause,
    SeekForward,
    SeekBackward,
    VolumeUp,
    VolumeDown,
    TabNext,
    TabPrevious,
    Home,
}

/// A Plezy host heard on the LAN whose beacon verified with this account's key.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlezyHost {
    pub id: String,
    pub name: String,
    pub platform: String,
}

/// State of the Plezy Remote connection.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum PlezyLink {
    #[default]
    Idle,
    /// Deriving keys / listening; the text says what is happening.
    Searching,
    Connecting(String),
    Connected(String),
    Failed(String),
}

/// A read against the Plex server or LAN Companion clients.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlexRead {
    Root,
    ContinueWatching,
    Libraries,
    /// A library section's first page (`PLEX_PAGE` items) and its total size.
    Library(String),
    /// A later page of a library section, from item `start`.
    LibraryPage {
        library: String,
        start: usize,
    },
    Children(String),
    Item(String),
    Search(String),
    /// Searching one library section by its id.
    SearchIn {
        library: String,
        query: String,
    },
    Clients,
    /// One of the Plex main screen's "Recently …" lists, merged across libraries.
    Recent(PlexRecent),
    /// Every other server the account can use (shared servers included).
    Servers,
    /// Another server's libraries, by its machine id.
    ServerLibraries(String),
}

/// The Plex and Jellyfin main screens' "Recently …" lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecentList {
    TvAdded,
    MoviesAdded,
    TvReleased,
    MoviesReleased,
    AlbumsAdded,
    AlbumsReleased,
}

/// The Plex name of the "Recently …" lists.
pub type PlexRecent = RecentList;

impl RecentList {
    pub const ALL: [Self; 6] = [
        Self::TvAdded,
        Self::MoviesAdded,
        Self::TvReleased,
        Self::MoviesReleased,
        Self::AlbumsAdded,
        Self::AlbumsReleased,
    ];

    /// The key the list is cached, hidden and opened by.
    pub fn key(self) -> &'static str {
        match self {
            Self::TvAdded => "recent_tv_added",
            Self::MoviesAdded => "recent_movies_added",
            Self::TvReleased => "recent_tv_released",
            Self::MoviesReleased => "recent_movies_released",
            Self::AlbumsAdded => "recent_albums_added",
            Self::AlbumsReleased => "recent_albums_released",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|r| r.key() == key)
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::TvAdded => "Recently Added TV Shows",
            Self::MoviesAdded => "Recently Added Movies",
            Self::TvReleased => "Recently Released TV Shows",
            Self::MoviesReleased => "Recently Released Movies",
            Self::AlbumsAdded => "Recently Added Albums",
            Self::AlbumsReleased => "Recently Released Albums",
        }
    }

    /// The library type it reads (`/library/sections` `type`).
    pub fn section_type(self) -> &'static str {
        match self {
            Self::TvAdded | Self::TvReleased => "show",
            Self::MoviesAdded | Self::MoviesReleased => "movie",
            Self::AlbumsAdded | Self::AlbumsReleased => "artist",
        }
    }

    /// Plex's metadata type number: episodes, movies or albums.
    pub fn item_type(self) -> u8 {
        match self {
            Self::TvAdded | Self::TvReleased => 4,
            Self::MoviesAdded | Self::MoviesReleased => 1,
            Self::AlbumsAdded | Self::AlbumsReleased => 9,
        }
    }

    /// Newest by date added (otherwise by release date).
    pub fn by_added(self) -> bool {
        matches!(self, Self::TvAdded | Self::MoviesAdded | Self::AlbumsAdded)
    }

    /// Jellyfin's item type: episodes, movies or albums.
    pub fn jellyfin_type(self) -> &'static str {
        match self {
            Self::TvAdded | Self::TvReleased => "Episode",
            Self::MoviesAdded | Self::MoviesReleased => "Movie",
            Self::AlbumsAdded | Self::AlbumsReleased => "MusicAlbum",
        }
    }
}

/// The Servers row's key in the Plex main screen's hidden rows.
pub const PLEX_SERVERS_ROW: &str = "servers";

/// An Immich album.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImmichAlbum {
    pub id: String,
    pub name: String,
    pub count: u32,
    pub thumb_id: Option<String>,
}

/// How Immich photos and videos are sent to Chromecast (`CC1AD845`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImmichCastMode {
    /// Fetch on the Y2 and serve over the player's local HTTP host (API key stays on Y2).
    #[default]
    Relay,
    /// Pass the Immich URL with `?apiKey=` straight to Chromecast (faster; smoother video).
    Direct,
}

impl ImmichCastMode {
    pub fn next(self) -> Self {
        match self {
            Self::Relay => Self::Direct,
            Self::Direct => Self::Relay,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Relay => "Relay",
            Self::Direct => "Direct",
        }
    }
}

/// Order photos are shown in the Immich charging screensaver.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImmichScreensaverOrder {
    #[default]
    InOrder,
    Random,
}

impl ImmichScreensaverOrder {
    pub fn next(self) -> Self {
        match self {
            Self::InOrder => Self::Random,
            Self::Random => Self::InOrder,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::InOrder => "In Order",
            Self::Random => "Random",
        }
    }
}

/// The Immich album chosen for the charging screensaver.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImmichScreensaverAlbum {
    pub id: String,
    pub name: String,
}

/// An Immich photo or video asset.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImmichAsset {
    pub id: String,
    pub title: String,
    pub date: String,
    pub is_favorite: bool,
    pub is_video: bool,
}

/// A read against the Immich server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImmichRead {
    Recent,
    ListPage { list: String, page: u32 },
    Favorites,
    Videos,
    Albums,
    Album(String),
}

/// What `reborn-ui` asks the Immich worker to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImmichRequest {
    Favorite {
        asset_id: String,
        value: bool,
    },
    Browse(ImmichRead),
    CastPhoto {
        asset_id: String,
        target_id: String,
    },
    CastVideo {
        asset_id: String,
        title: String,
        target_id: String,
    },
    PlayLocalVideo {
        asset_id: String,
        title: String,
    },
    StartSlideshow {
        target_id: String,
        auto_advance: bool,
    },
    SlideshowNext,
    SlideshowPrev,
    SlideshowTogglePause,
    SlideshowStop,
    Forget,
}
