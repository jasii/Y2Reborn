//! Home's places and the order the listener gave them (Customize > Home Menu, Y2Reborn #53), and the
//! order of the Playlists list (#33). Now Playing stays first and Settings last.
use crate::{Settings, Track};

/// The Music lists that can be pinned to Home, in Home's order: (key, label).
pub const HOME_PINNABLE: [(&str, &str); 5] = [
    ("artists", "Artists"),
    ("albums", "Albums"),
    ("tracks", "Songs"),
    ("genres", "Genres"),
    ("folders", "Folders"),
];
/// Home's own places that can be taken off Home, in Home's order: (key,
/// label). Music stands first, the others after the pinned lists.
pub const HOME_HIDEABLE: [(&str, &str); 13] = [
    ("music", "Music"),
    ("videos", "Videos"),
    ("playlists", "Playlists"),
    ("radio", "Radio"),
    ("spotify", "Spotify"),
    (NAVIDROME_PLACE, "Navidrome"),
    (AUDIOBOOKSHELF_PLACE, "Audiobookshelf"),
    (SUBWAVE_PLACE, "SUB/WAVE"),
    (JELLYFIN_PLACE, "Jellyfin"),
    (PLEX_PLACE, "Plex"),
    (IMMICH_PLACE, "Immich"),
    ("cast", "Cast"),
    ("search", "Search"),
];

/// Every place Home can show between Now Playing and Settings, in the standard order: (key, label).
pub const HOME_PLACES: [(&str, &str); 19] = [
    ("music", "Music"),
    ("audiobooks", "Audiobooks"),
    ("videos", "Videos"),
    ("artists", "Artists"),
    ("albums", "Albums"),
    ("tracks", "Songs"),
    ("genres", "Genres"),
    ("folders", "Folders"),
    ("playlists", "Playlists"),
    ("radio", "Radio"),
    ("spotify", "Spotify"),
    (NAVIDROME_PLACE, "Navidrome"),
    (AUDIOBOOKSHELF_PLACE, "Audiobookshelf"),
    (SUBWAVE_PLACE, "SUB/WAVE"),
    (JELLYFIN_PLACE, "Jellyfin"),
    (PLEX_PLACE, "Plex"),
    (IMMICH_PLACE, "Immich"),
    ("cast", "Cast"),
    ("search", "Search"),
];

/// Home's place for the Navidrome library. It stands on Home once an account exists, unless
/// hidden; a saved Home order that does not know it keeps its order and gets it last.
pub const NAVIDROME_PLACE: &str = "navidrome_library";

/// Home's place for the Audiobookshelf library, kept like Navidrome's: it stands on Home once
/// an account exists, unless hidden, and a saved Home order that does not know it gets it last.
pub const AUDIOBOOKSHELF_PLACE: &str = "audiobookshelf_library";

/// Home's place for SubWave stations, kept like Navidrome and Audiobookshelf.
pub const SUBWAVE_PLACE: &str = "subwave_library";

/// Home's place for Jellyfin remote/casting, kept like Navidrome and Audiobookshelf.
pub const JELLYFIN_PLACE: &str = "jellyfin_library";

/// Home's place for Plex & Plezy remote/casting, kept like Navidrome and Audiobookshelf.
pub const PLEX_PLACE: &str = "plex_library";

/// Home's place for Immich photo browsing, slideshows, and casting.
pub const IMMICH_PLACE: &str = "immich_library";

/// The online accounts on the player; each opens a place on Home.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Accounts {
    pub spotify: bool,
    pub navidrome: bool,
    pub audiobookshelf: bool,
    pub subwave: bool,
    pub jellyfin: bool,
    pub plex: bool,
    pub immich: bool,
}

/// A bare flag is the Navidrome account (how Home was asked before there was a second one).
impl From<bool> for Accounts {
    fn from(navidrome: bool) -> Accounts {
        Accounts {
            spotify: false,
            navidrome,
            audiobookshelf: false,
            subwave: false,
            jellyfin: false,
            plex: false,
            immich: false,
        }
    }
}

/// `known` in `order`'s order first (unknown and repeated names skipped), the rest as they come.
pub fn ordered<'a, T>(known: &'a [T], order: &[String], name: impl Fn(&T) -> &str) -> Vec<&'a T> {
    let mut out: Vec<&T> = Vec::with_capacity(known.len());
    for wanted in order {
        if let Some(item) = known.iter().find(|k| name(k) == wanted) {
            if !out.iter().any(|o| name(o) == wanted) {
                out.push(item);
            }
        }
    }
    out.extend(known.iter().filter(|k| !order.iter().any(|o| o == name(k))));
    out
}

/// `items` with the one at `from` moved to `to`.
pub fn moved<T: Clone>(items: &[T], from: usize, to: usize) -> Vec<T> {
    let mut out = items.to_vec();
    if from < out.len() {
        let item = out.remove(from);
        out.insert(to.min(out.len()), item);
    }
    out
}

/// What the library holds on the player that has a place of its own on Home: (a book, a film).
/// Whether Audiobooks stands there also takes its switch (`Settings::home_place_shown`).
pub fn home_shelves(tracks: &[Track]) -> (bool, bool) {
    (
        tracks.iter().any(|t| t.book && t.online),
        tracks.iter().any(|t| t.online && t.is_video()),
    )
}

impl Settings {
    /// Home's places in the listener's order (all of them, shown or not).
    pub fn home_places(&self) -> Vec<(&'static str, &'static str)> {
        ordered(&HOME_PLACES, &self.home_order, |(key, _)| key)
            .into_iter()
            .copied()
            .collect()
    }
    /// Whether a place stands on Home: Audiobooks once the library holds a book (`has_books`),
    /// Videos once it holds a film (`has_videos`) and unless hidden, a Music list once pinned,
    /// Home's own places unless hidden, Navidrome and Audiobookshelf once their account exists
    /// (`accounts`).
    pub fn home_place_shown(
        &self,
        key: &str,
        has_books: bool,
        has_videos: bool,
        accounts: impl Into<Accounts>,
    ) -> bool {
        let accounts = accounts.into();
        if key == "spotify" {
            accounts.spotify && self.home_shows(key)
        } else if key == NAVIDROME_PLACE {
            accounts.navidrome && self.home_shows(key)
        } else if key == AUDIOBOOKSHELF_PLACE {
            accounts.audiobookshelf && self.home_shows(key)
        } else if key == SUBWAVE_PLACE {
            accounts.subwave && self.home_shows(key)
        } else if key == JELLYFIN_PLACE {
            accounts.jellyfin && self.home_shows(key)
        } else if key == PLEX_PLACE {
            accounts.plex && self.home_shows(key)
        } else if key == IMMICH_PLACE {
            accounts.immich && self.home_shows(key)
        } else if key == "audiobooks" {
            self.audiobooks_on_home && has_books
        } else if key == "videos" {
            has_videos && self.home_shows(key)
        } else if HOME_PINNABLE.iter().any(|(k, _)| *k == key) {
            self.home_pins.iter().any(|p| p == key)
        } else {
            HOME_HIDEABLE.iter().any(|(k, _)| *k == key) && self.home_shows(key)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_order_comes_first_and_new_places_keep_their_standard_place_after_it() {
        let mut s = Settings::default();
        assert_eq!(s.home_places(), HOME_PLACES);
        s.home_order = vec![
            "radio".into(),
            "music".into(),
            "gone".into(),
            "radio".into(),
        ];
        let keys: Vec<_> = s.home_places().into_iter().map(|(k, _)| k).collect();
        assert_eq!(
            keys,
            [
                "radio",
                "music",
                "audiobooks",
                "videos",
                "artists",
                "albums",
                "tracks",
                "genres",
                "folders",
                "playlists",
                "spotify",
                NAVIDROME_PLACE,
                AUDIOBOOKSHELF_PLACE,
                SUBWAVE_PLACE,
                JELLYFIN_PLACE,
                PLEX_PLACE,
                IMMICH_PLACE,
                "cast",
                "search"
            ]
        );
        // A complete saved order from before Navidrome keeps every place where it was.
        let before: Vec<String> = HOME_PLACES
            .iter()
            .filter(|(k, _)| *k != NAVIDROME_PLACE && *k != AUDIOBOOKSHELF_PLACE)
            .rev()
            .map(|(k, _)| (*k).to_owned())
            .collect();
        s.home_order = before.clone();
        let keys: Vec<String> = s
            .home_places()
            .iter()
            .map(|(k, _)| (*k).to_owned())
            .collect();
        assert_eq!(keys[..before.len()], before[..]);
        assert_eq!(
            keys[before.len()..],
            [NAVIDROME_PLACE, AUDIOBOOKSHELF_PLACE]
        );
        assert_eq!(moved(&[1, 2, 3, 4], 0, 2), [2, 3, 1, 4]);
        assert_eq!(moved(&[1, 2, 3, 4], 3, 0), [4, 1, 2, 3]);
    }

    #[test]
    fn home_shows_its_own_places_unless_hidden_and_music_lists_once_pinned() {
        let mut s = Settings::default();
        assert!(s.home_place_shown("radio", false, false, false));
        assert!(!s.home_place_shown("albums", false, false, false));
        assert!(
            !s.home_place_shown("audiobooks", false, false, false),
            "no books, no Audiobooks"
        );
        assert!(
            !s.home_place_shown("videos", false, false, false),
            "no films, no Videos"
        );
        assert!(s.home_place_shown("videos", false, true, false));
        assert!(
            !s.home_place_shown(NAVIDROME_PLACE, false, false, false),
            "no account, no Navidrome"
        );
        assert!(s.home_place_shown(NAVIDROME_PLACE, false, false, true));
        s.show_on_home(NAVIDROME_PLACE, false);
        assert!(!s.home_place_shown(NAVIDROME_PLACE, false, false, true));
        s.show_on_home(NAVIDROME_PLACE, true);
        s.pin_home("albums", true);
        s.show_on_home("radio", false);
        assert!(s.home_place_shown("albums", false, false, false));
        assert!(!s.home_place_shown("radio", false, false, false));
    }

    #[test]
    fn audiobookshelf_stands_on_home_for_its_own_account_only() {
        let mut s = Settings::default();
        let abs = Accounts {
            audiobookshelf: true,
            ..Accounts::default()
        };
        assert!(!s.home_place_shown(AUDIOBOOKSHELF_PLACE, false, false, false));
        assert!(
            !s.home_place_shown(AUDIOBOOKSHELF_PLACE, false, false, true),
            "a Navidrome account is not an Audiobookshelf one"
        );
        assert!(s.home_place_shown(AUDIOBOOKSHELF_PLACE, false, false, abs));
        assert!(!s.home_place_shown(NAVIDROME_PLACE, false, false, abs));
        s.show_on_home(AUDIOBOOKSHELF_PLACE, false);
        assert!(!s.home_place_shown(AUDIOBOOKSHELF_PLACE, false, false, abs));
    }
}
