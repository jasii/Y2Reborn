//! Playlists and collections of the Audiobookshelf server, as the requests and the player name
//! them.

/// A list the listener makes on the server: a playlist is the listener's own, a collection is
/// shared by the library.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AbsListKind {
    Playlist,
    Collection,
}

impl AbsListKind {
    /// The word a page says ("Add to Playlist").
    pub fn word(self) -> &'static str {
        match self {
            Self::Playlist => "Playlist",
            Self::Collection => "Collection",
        }
    }

    /// The word in a page's filter.
    pub fn key(self) -> &'static str {
        match self {
            Self::Playlist => "playlist",
            Self::Collection => "collection",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            "playlist" => Some(Self::Playlist),
            "collection" => Some(Self::Collection),
            _ => None,
        }
    }
}

/// One list of the server: which kind and its id.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AbsListRef {
    pub kind: AbsListKind,
    pub id: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kind_is_found_again_from_its_key() {
        for kind in [AbsListKind::Playlist, AbsListKind::Collection] {
            assert_eq!(AbsListKind::from_key(kind.key()), Some(kind));
        }
        assert_eq!(AbsListKind::from_key("series"), None);
        assert_eq!(AbsListKind::Playlist.word(), "Playlist");
    }
}
