//! What the Audiobookshelf browse pages ask the application for: one read per page, named by a
//! key that is also the page's filter, so a screen can be opened again from its filter alone.

/// Books asked for at a time as the listener scrolls the Books list.
pub const ABS_BATCH: u32 = 100;

/// The sorts of the Books list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AbsSort {
    Title,
    Author,
    Added,
    Duration,
}

impl AbsSort {
    pub const ALL: [AbsSort; 4] = [
        AbsSort::Title,
        AbsSort::Author,
        AbsSort::Added,
        AbsSort::Duration,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Title => "Title",
            Self::Author => "Author",
            Self::Added => "Recently Added",
            Self::Duration => "Longest First",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Title => "title",
            Self::Author => "author",
            Self::Added => "added",
            Self::Duration => "duration",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.key() == key)
    }

    /// Whether the list reads A to Z by what its rows say (letters apply).
    pub fn alphabetical(self) -> bool {
        self == Self::Title
    }
}

/// One read of an Audiobookshelf library. Each is its own page of the browse screens, and the
/// application drops an answer once the same read was asked for again.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum AbsRead {
    /// One section of the library's shelves (`continue-listening`, `recently-added`, ...).
    Shelf(String),
    /// A batch of `ABS_BATCH` books from `offset`.
    Books {
        sort: AbsSort,
        offset: u32,
        collapse_series: bool,
    },
    /// A batch of `ABS_BATCH` podcasts from `offset`.
    Podcasts {
        offset: u32,
    },
    Authors,
    Narrators,
    SeriesList,
    Collections,
    Playlists,
    /// The newest episodes across the podcasts.
    Episodes,
    Author(String),
    Narrator(String),
    Series(String),
    Collection(String),
    Playlist(String),
    Podcast(String),
    Book(String),
    /// The bookmarks of a book.
    Bookmarks(String),
    Search(String),
    /// The listener's listening stats (`/api/me/listening-stats`).
    Stats,
    /// The books on the player: read from the player, not the server.
    Downloaded,
}

impl AbsRead {
    /// The page's filter, without the paging position and the name a title shows.
    pub fn key(&self) -> String {
        match self {
            Self::Shelf(id) => format!("shelf:{id}"),
            Self::Books {
                sort,
                collapse_series,
                ..
            } => {
                let list = if *collapse_series {
                    "grouped_books"
                } else {
                    "books"
                };
                format!("{list}:{}", sort.key())
            }
            Self::Podcasts { .. } => "podcasts".into(),
            Self::Authors => "authors".into(),
            Self::Narrators => "narrators".into(),
            Self::SeriesList => "series_list".into(),
            Self::Collections => "collections".into(),
            Self::Playlists => "playlists".into(),
            Self::Episodes => "episodes".into(),
            Self::Author(id) => format!("author:{id}"),
            Self::Narrator(name) => format!("narrator:{name}"),
            Self::Series(id) => format!("series:{id}"),
            Self::Collection(id) => format!("collection:{id}"),
            Self::Playlist(id) => format!("playlist:{id}"),
            Self::Podcast(id) => format!("podcast:{id}"),
            Self::Book(id) => format!("book:{id}"),
            Self::Bookmarks(id) => format!("bookmarks:{id}"),
            Self::Search(query) => format!("search:{query}"),
            Self::Stats => "stats".into(),
            Self::Downloaded => "downloaded".into(),
        }
    }

    /// The read a page's filter names (a name after `\u{1f}` is ignored); the first batch of a
    /// paged list.
    pub fn from_filter(filter: &str) -> Option<AbsRead> {
        let key = filter.split_once('\u{1f}').map_or(filter, |(key, _)| key);
        let (kind, arg) = key.split_once(':').unwrap_or((key, ""));
        let id = || arg.to_owned();
        Some(match kind {
            "shelf" => Self::Shelf(id()),
            "books" | "grouped_books" => Self::Books {
                collapse_series: kind == "grouped_books",
                sort: AbsSort::from_key(arg)?,
                offset: 0,
            },
            "podcasts" => Self::Podcasts { offset: 0 },
            "authors" => Self::Authors,
            "narrators" => Self::Narrators,
            "series_list" => Self::SeriesList,
            "collections" => Self::Collections,
            "playlists" => Self::Playlists,
            "episodes" => Self::Episodes,
            "author" => Self::Author(id()),
            "narrator" => Self::Narrator(id()),
            "series" => Self::Series(id()),
            "collection" => Self::Collection(id()),
            "playlist" => Self::Playlist(id()),
            "podcast" => Self::Podcast(id()),
            "book" => Self::Book(id()),
            "bookmarks" => Self::Bookmarks(id()),
            "search" => Self::Search(id()),
            "stats" => Self::Stats,
            "downloaded" => Self::Downloaded,
            _ => return None,
        })
    }

    /// The same read for the batch starting at `offset` (other reads are not paged).
    pub fn at(&self, offset: u32) -> AbsRead {
        match self {
            Self::Books {
                sort,
                collapse_series,
                ..
            } => Self::Books {
                collapse_series: *collapse_series,
                sort: *sort,
                offset,
            },
            Self::Podcasts { .. } => Self::Podcasts { offset },
            other => other.clone(),
        }
    }

    /// Where the batch of a paged read starts (0 for the others).
    pub fn offset(&self) -> u32 {
        match self {
            Self::Books { offset, .. } | Self::Podcasts { offset } => *offset,
            _ => 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_read_is_found_again_from_its_filter_with_or_without_the_title() {
        let reads = [
            AbsRead::Shelf("continue-listening".into()),
            AbsRead::Books {
                sort: AbsSort::Added,
                collapse_series: true,
                offset: 0,
            },
            AbsRead::Podcasts { offset: 0 },
            AbsRead::Authors,
            AbsRead::Narrators,
            AbsRead::SeriesList,
            AbsRead::Collections,
            AbsRead::Playlists,
            AbsRead::Episodes,
            AbsRead::Author("au_1".into()),
            AbsRead::Narrator("Ray Porter".into()),
            AbsRead::Series("se_1".into()),
            AbsRead::Collection("co_1".into()),
            AbsRead::Playlist("pl_1".into()),
            AbsRead::Podcast("li_9".into()),
            AbsRead::Book("li_1".into()),
            AbsRead::Bookmarks("li_1".into()),
            AbsRead::Search("dune: part".into()),
            AbsRead::Stats,
            AbsRead::Downloaded,
        ];
        for read in reads {
            let key = read.key();
            assert_eq!(AbsRead::from_filter(&key).as_ref(), Some(&read), "{key}");
            let named = format!("{key}\u{1f}The Title");
            assert_eq!(
                AbsRead::from_filter(&named).as_ref(),
                Some(&read),
                "{named}"
            );
        }
        assert_eq!(AbsRead::from_filter("libraries"), None);
        assert_eq!(AbsRead::from_filter("books:nonsense"), None);
    }

    #[test]
    fn a_batch_keeps_the_key_of_its_list_and_moves_the_offset() {
        let first = AbsRead::from_filter("books:title");
        let later = first.as_ref().map(|r| r.at(200));
        assert_eq!(later.as_ref().map(AbsRead::offset), Some(200));
        assert_eq!(
            later.as_ref().map(AbsRead::key),
            first.as_ref().map(AbsRead::key)
        );
        assert_eq!(AbsRead::Authors.at(300).offset(), 0);
    }
}
