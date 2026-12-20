//! Navigation identities shared by the model and the UI.
use serde::{Deserialize, Serialize};
/// Every user-facing route. The tree is documented in
/// `docs/ui/REBORN-PRODUCT-NAVIGATION-V2.md`; Diagnostics is the only
/// technical subtree and is reached through Settings → System.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Screen {
    #[default]
    #[serde(alias = "main")]
    Home,
    Music,
    Artists,
    Albums,
    /// Genres from the files' tags; each opens its albums.
    Genres,
    Tracks,
    Folders,
    Album,
    Artist,
    NowPlaying,
    Lyrics,
    /// Settings → System → Software Update → What's New (Y2Linux #128).
    WhatsNew,
    Queue,
    TrackInfo,
    Settings,
    Wifi,
    Bluetooth,
    /// Quick Menu > Cast: This Player and the receivers found on the network.
    Cast,
    PcTransfer,
    SettingsAudio,
    Equalizer,
    SettingsPlayback,
    /// Crossfade length picker.
    Crossfade,
    /// Left/right balance picker.
    Balance,
    /// Screen-off delay picker.
    ScreenTimeout,
    /// Where music plays, and the headphone jack's settings (Settings > Sound).
    Output,
    /// Wired headphone output level picker (Settings > Sound > Output).
    HeadphoneLevel,
    /// DAC interpolation filter picker (Settings > Sound).
    DacFilter,
    /// Skin picker: the built-in look and the installed skins.
    Theme,
    /// Time zone picker (Settings > Display).
    TimeZone,
    /// The date and time set by hand (Settings > Display, #53).
    DateTime,
    /// Which Music lists also stand on Home (Settings > Customize).
    HomeMenu,
    SettingsLibrary,
    SettingsDisplay,
    /// How Reborn behaves: wrap-around lists, Home Menu, Album View.
    Customize,
    /// The audiobooks: in progress first, then new, then finished.
    Audiobooks,
    /// One audiobook (`navigation.filter` is its key): buttons and chapters.
    Book,
    /// The library's films (video files), each opened on Now Playing.
    Videos,
    SettingsSystem,
    Battery,
    Sleep,
    Storage,
    Update,
    About,
    Maintenance,
    Diagnostics,
    /// One Diagnostics section; the navigation filter holds its id.
    DiagnosticSection,
    /// A full-length value; the navigation filter holds label and text.
    ValueDetail,
    TextEntry,
    Pairing,
    /// Internet radio: favorites, own stations, the directory, search.
    Radio,
    /// A list of stations (the list's title is in the navigation filter).
    RadioStations,
    /// Countries or genres of the station directory.
    RadioCategories,
    /// Library search results; the navigation filter holds the search text.
    Search,
    /// One station's details (logo, country, language, genres, format).
    RadioInfo,
    /// The SUB/WAVE station playing: its song, a Like row and (when the station has them on)
    /// Lyrics and Request.
    SubWave,
    /// Saved SUB/WAVE stations, independent of Radio.
    SubWaveStations,
    /// The lyrics of the song the SUB/WAVE station has on air, timed by the station's clock.
    SubWaveLyrics,
    /// Where the song requested from a SUB/WAVE station stands.
    SubWaveRequest,
    /// Every playlist file, Favorites first.
    Playlists,
    /// Settings > Last.fm: sign-in, scrobbling and the scrobbler log.
    LastFm,
    /// Spotify: sign-in, then the account's library.
    Spotify,
    /// One Spotify list; the navigation filter holds its key.
    SpotifyList,
    /// Settings > Navidrome: account, connection test, quality and cache.
    Navidrome,
    /// Settings > Audiobookshelf: account, connection test, libraries, cache and downloads.
    Audiobookshelf,
    /// Settings > Jellyfin: the account, Open, Web Setup and Sign Out.
    JellyfinAccount,
    /// Settings > Plex: the account, Open, Web Setup and Sign Out.
    PlexAccount,
    /// Settings > Immich: the account, Open, Web Setup and Sign Out.
    ImmichAccount,
    /// Settings > SUB/WAVE: its stations, Open and Web Setup.
    SubWaveAccount,
    /// The Audiobookshelf library: shelves, Books, Authors, Narrators, Series and Search.
    AudiobookshelfRoot,
    /// An Audiobookshelf list (`filter`: the read it shows, `AbsRead::key`, then `\u{1f}` and the
    /// title). `libraries`: the library switcher.
    AudiobookshelfList,
    /// One book (`filter`: `book:ID`, `\u{1f}`, the title).
    AudiobookshelfBook,
    /// One book's chapters (same filter as the book).
    AudiobookshelfChapters,
    /// Searching Audiobookshelf (`filter`: the words).
    AudiobookshelfSearch,
    /// Jellyfin remote/cast root: Continue Watching, Libraries, Target, Search.
    JellyfinRoot,
    /// A Jellyfin list (Continue Watching, Libraries, Library items, Series, Season).
    JellyfinList,
    /// One Jellyfin playable item: Resume, Play from Beginning, Target.
    JellyfinItem,
    /// Active Jellyfin /Sessions (and cast targets).
    JellyfinTargets,
    /// Dedicated remote control screen while casting.
    JellyfinRemote,
    /// Searching Jellyfin (`filter`: the query).
    JellyfinSearch,
    /// Plex & Plezy remote/cast root.
    PlexRoot,
    /// A Plex list (Continue Watching, Libraries, Library items, Show/Season).
    PlexList,
    /// One Plex playable item: Resume, Play from Beginning, Target.
    PlexItem,
    /// A Plex or Jellyfin movie's, show's or episode's details (`filter`: `px:` or `jf:`, `s:`
    /// for a show or `v:` for a video, the id, `\u{1f}`, the title).
    MediaInfo,
    /// Active Plex Companion & Plezy Companion targets.
    PlexTargets,
    /// Dedicated remote control screen while casting Plex.
    PlexRemote,
    /// The cast video player's options (`filter`: "", "audio", "subs", "chapters",
    /// "speed" or "quality").
    VideoOptions,
    /// Searching Plex (`filter`: the query).
    PlexSearch,
    /// Plezy Remote: hosts heard on the LAN, connection state and remote actions.
    PlezyHosts,
    /// Plezy Remote D-pad: the wheel and buttons drive the connected Plezy host.
    PlezyRemote,
    /// Built-in HTTPS Web Setup page (QR code + 6-digit PIN).
    WebSetup,
    /// Settings > System > Wi-Fi SSH: toggleable Wi-Fi Dropbear SSH listener.
    WifiSsh,
    /// Immich photo casting & slideshow root.
    ImmichRoot,
    /// An Immich album or photo list (Recent, Favorites, Album).
    ImmichList,
    /// Immich photo/slideshow remote & preview.
    ImmichViewer,
    /// Immich cast target picker (Chromecast / AirPlay 1 & 2).
    ImmichTargets,
    /// The Navidrome library: Artists, Albums, Playlists, Search.
    NavidromeRoot,
    /// Navidrome's artists, A to Z.
    NavidromeArtists,
    /// One Navidrome artist's albums (`filter`: the artist's id).
    NavidromeArtist,
    /// Navidrome's album lists: Recently Added, Most Played, Random, A to Z.
    NavidromeAlbums,
    /// One of those lists (`filter`: its kind).
    NavidromeAlbumList,
    /// One Navidrome album's songs (`filter`: the album's id).
    NavidromeAlbum,
    /// Navidrome's playlists.
    NavidromePlaylists,
    /// One Navidrome playlist's songs (`filter`: the playlist's id).
    NavidromePlaylist,
    /// Searching Navidrome: the field, then artists, albums and songs.
    NavidromeSearch,
    /// The albums and playlists synced to the player, with Remove from Player.
    NavidromeSynced,
    /// One playlist; the navigation filter holds its file's path.
    Playlist,
    /// About & Updates > Error Reports; filter "info": what is sent, "save":
    /// where Save Report writes the file.
    ErrorReports,
}
