//! A book of the Audiobookshelf server in the player: its files as queue entries, its chapters
//! as the player's chapter spans, and where it resumes.
//!
//! Nothing here touches the network. The application reads a play session and hands its tracks
//! and chapters to these functions; the player then treats the files as the parts of any book
//! (`books::Listening`), so Next and Previous Chapter, speed, the sleep timer and the rewind
//! on resume work as they do for a book on the card.

use crate::books::Span;
use crate::Track;
use std::path::PathBuf;

/// `Track::source_id` of an audio file on the Audiobookshelf server.
pub const ABS_SOURCE: &str = "audiobookshelf";

/// The first part of a cover's address; the application fetches what
/// follows it (`item:ID` or `author:ID`) from the server.
pub const COVER_PREFIX: &str = "audiobookshelf:";

/// The thumbnail key and address of a cover (`what`: `item:ID` or `author:ID`).
pub fn cover_address(what: &str) -> (u64, String) {
    let address = format!("{COVER_PREFIX}{what}");
    (crate::logo_key(&address), address)
}

/// What a book's key starts with: the server's item id follows.
pub const ABS_BOOK_KEY: &str = "abs:";

/// One audio file of a book, as a play session lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct AbsPart {
    /// The server's id of the book.
    pub item: String,
    /// The file's address on the server, as the stream asks for it.
    pub address: String,
    pub title: String,
    pub author: String,
    /// The book's own title.
    pub book: String,
    /// The file's extension without the dot.
    pub ext: String,
    pub seconds: f64,
    pub size: u64,
    /// The file's place among the book's files, counting from 1.
    pub index: u32,
}

/// One chapter of a book, in seconds from its start.
#[derive(Clone, Debug, PartialEq)]
pub struct AbsChapter {
    pub title: String,
    pub start: f64,
    pub end: f64,
}

/// A place in a book and when it was written down (milliseconds since the Unix epoch).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stamped {
    pub seconds: f64,
    pub updated_ms: i64,
}

/// The key a book is listened to under (`Listening::key`).
pub fn book_key(item: &str) -> String {
    format!("{ABS_BOOK_KEY}{item}")
}

/// The server's id of the book a `Listening::key` names.
pub fn item_of_key(key: &str) -> Option<&str> {
    key.strip_prefix(ABS_BOOK_KEY).filter(|id| !id.is_empty())
}

/// The item a file address belongs to (`/api/items/ID/file/INO`).
pub fn item_of_address(address: &str) -> Option<&str> {
    let rest = address.strip_prefix("/api/items/")?;
    rest.split('/').next().filter(|id| !id.is_empty())
}

impl Track {
    /// A file of an Audiobookshelf book: `path` holds the file's address on the server, `codec`
    /// the extension. The id is negative and made from the address, so it never meets a library
    /// row's; the queue keeps such a track whole (`queue::stored`).
    pub fn audiobookshelf(part: &AbsPart) -> Self {
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        for byte in part.address.bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        Self {
            id: -(((hash >> 1) | 2) as i64),
            source_id: ABS_SOURCE.into(),
            audiobookshelf_item_id: (!part.item.is_empty()
                && item_of_address(&part.address) != Some(part.item.as_str()))
            .then(|| part.item.clone().into_boxed_str()),
            path: PathBuf::from(&part.address),
            filename: format!("{}.{}", part.index, part.ext),
            size: part.size.max(1),
            title: part.title.clone(),
            artist: part.author.clone(),
            album: part.book.clone(),
            album_artist: part.author.clone(),
            track: part.index,
            duration_ms: (part.seconds.max(0.) * 1000.).round() as u64,
            codec: part.ext.to_ascii_lowercase(),
            online: true,
            book: true,
            ..Default::default()
        }
    }

    /// A file on the Audiobookshelf server, played over Wi-Fi or from the stream cache.
    pub fn is_audiobookshelf(&self) -> bool {
        self.source_id == ABS_SOURCE
    }

    /// A file on a server (Navidrome or Audiobookshelf): on no storage of the player.
    pub fn is_streamed(&self) -> bool {
        self.is_navidrome() || self.is_audiobookshelf()
    }

    /// The Audiobookshelf item an Audiobookshelf file belongs to.
    pub fn audiobookshelf_item(&self) -> Option<&str> {
        if !self.is_audiobookshelf() {
            return None;
        }
        self.audiobookshelf_item_id
            .as_deref()
            .or_else(|| item_of_address(self.path.to_str()?))
    }
}

/// Lengths of the parts in milliseconds, from a session's seconds.
pub fn part_lengths(parts: &[AbsPart]) -> Vec<u64> {
    parts
        .iter()
        .map(|p| (p.seconds.max(0.) * 1000.).round() as u64)
        .collect()
}

/// Where each part starts in the whole book.
pub fn offsets(part_ms: &[u64]) -> Vec<u64> {
    let mut at = 0;
    part_ms
        .iter()
        .map(|len| {
            let start = at;
            at += len;
            start
        })
        .collect()
}

/// The part and the position in it of `book_ms` into the whole book. A place at or past the end
/// is the end of the last part.
pub fn locate(part_ms: &[u64], book_ms: u64) -> (usize, u64) {
    let starts = offsets(part_ms);
    let Some(last) = part_ms.len().checked_sub(1) else {
        return (0, 0);
    };
    let part = starts
        .iter()
        .rposition(|&start| start <= book_ms)
        .unwrap_or(0)
        .min(last);
    (part, (book_ms - starts[part]).min(part_ms[part]))
}

/// How far into the whole book `position_ms` of `part` is.
pub fn book_ms(part_ms: &[u64], part: usize, position_ms: u64) -> u64 {
    let before: u64 = part_ms.iter().take(part).sum();
    before + position_ms
}

fn ms(seconds: f64) -> u64 {
    (seconds.max(0.) * 1000.).round() as u64
}

/// The player's chapters of a book. Each starts in the part that holds its start; a chapter that
/// runs on into the next files is continued there from 0, so any place in the book is in a
/// chapter. A book without chapters has one per file, named after it.
pub fn chapter_spans(
    part_ms: &[u64],
    part_titles: &[String],
    chapters: &[AbsChapter],
) -> Vec<Span> {
    let starts = offsets(part_ms);
    if chapters.is_empty() {
        return part_titles
            .iter()
            .enumerate()
            .map(|(part, title)| Span {
                part,
                start_ms: 0,
                end_ms: 0,
                title: title.clone(),
            })
            .collect();
    }
    let mut out = Vec::new();
    for (n, chapter) in chapters.iter().enumerate() {
        let title = if chapter.title.trim().is_empty() {
            format!("Chapter {}", n + 1)
        } else {
            chapter.title.trim().to_owned()
        };
        let (from, to) = (ms(chapter.start), ms(chapter.end));
        let (first, at) = locate(part_ms, from);
        let part_end = starts[first] + part_ms[first];
        let runs_on = to > part_end + 500;
        out.push(Span {
            part: first,
            start_ms: at,
            end_ms: if runs_on || to == 0 || to + 500 >= part_end {
                0
            } else {
                to - starts[first]
            },
            title: title.clone(),
        });
        if !runs_on {
            continue;
        }
        for part in first + 1..part_ms.len() {
            if starts[part] + 500 >= to {
                break;
            }
            let end = starts[part] + part_ms[part];
            out.push(Span {
                part,
                start_ms: 0,
                end_ms: if to + 500 >= end {
                    0
                } else {
                    to - starts[part]
                },
                title: title.clone(),
            });
        }
    }
    out
}

/// Where a book continues, in seconds: the newer of the server's place and the one written on
/// the player. The server's wins a tie, and a book whose place is its end starts over.
pub fn resume_seconds(
    server: Option<Stamped>,
    local: Option<Stamped>,
    duration: f64,
) -> Option<Stamped> {
    let newest = match (server, local) {
        (Some(s), Some(l)) if l.updated_ms > s.updated_ms => Some(l),
        (Some(s), _) => Some(s),
        (None, l) => l,
    };
    newest.map(|at| {
        if duration > 0. && at.seconds + 1. >= duration {
            Stamped { seconds: 0., ..at }
        } else {
            Stamped {
                seconds: at.seconds.max(0.),
                ..at
            }
        }
    })
}

/// A pause shorter than this continues in place, without a rewind (as for a book on the card).
const REWIND_AFTER_SECONDS: i64 = 30;

/// Where listening continues, in milliseconds into the book: a little before the place when it
/// was left a while ago (`books::rewind_ms`). A place with no known time is not rewound.
pub fn continue_ms(place: Stamped, now_ms: i64) -> u64 {
    let at = (place.seconds.max(0.) * 1000.).round() as u64;
    if place.updated_ms <= 0 {
        return at;
    }
    let paused = now_ms.saturating_sub(place.updated_ms).max(0) / 1000;
    if paused < REWIND_AFTER_SECONDS {
        return at;
    }
    at.saturating_sub(crate::books::rewind_ms(paused))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(index: u32, seconds: f64) -> AbsPart {
        AbsPart {
            item: "li_1".into(),
            address: format!("/api/items/li_1/file/ino_{index}"),
            title: format!("File {index}"),
            author: "A. Writer".into(),
            book: "The Book".into(),
            ext: "MP3".into(),
            seconds,
            size: 1000,
            index,
        }
    }

    fn chapter(title: &str, start: f64, end: f64) -> AbsChapter {
        AbsChapter {
            title: title.into(),
            start,
            end,
        }
    }

    #[test]
    fn a_file_becomes_a_book_track_that_is_streamed_and_not_a_library_row() {
        let track = Track::audiobookshelf(&part(2, 90.5));
        assert!(track.is_audiobookshelf() && track.is_streamed() && !track.is_navidrome());
        assert!(track.book && track.id < 0 && track.online);
        assert_eq!(track.duration_ms, 90_500);
        assert_eq!(track.codec, "mp3");
        assert_eq!(track.audiobookshelf_item(), Some("li_1"));
        assert_ne!(track.id, Track::audiobookshelf(&part(3, 1.)).id);
        assert_eq!(track.id, Track::audiobookshelf(&part(2, 5.)).id);
    }

    #[test]
    fn session_urls_keep_the_book_id_through_a_restart() {
        let mut file = part(2, 90.5);
        let direct = Track::audiobookshelf(&file);
        assert!(direct.audiobookshelf_item_id.is_none());
        file.address = "/public/session/x/track/2".into();
        let track = Track::audiobookshelf(&file);
        assert_eq!(track.audiobookshelf_item(), Some("li_1"));
        let saved = serde_json::to_vec(&track).unwrap();
        let restored: Track = serde_json::from_slice(&saved).unwrap();
        assert_eq!(restored.audiobookshelf_item(), Some("li_1"));
        assert_eq!(restored.path, track.path);
    }

    #[test]
    fn a_book_key_names_the_item_and_nothing_else_does() {
        assert_eq!(item_of_key(&book_key("li_9")), Some("li_9"));
        assert_eq!(item_of_key("/Audiobooks/A/B"), None);
        assert_eq!(item_of_key("abs:"), None);
        assert_eq!(item_of_address("/api/items/li_1/file/9"), Some("li_1"));
        assert_eq!(item_of_address("/public/session/x/track/1"), None);
    }

    #[test]
    fn a_place_in_the_book_is_found_in_its_file_and_back() {
        let lengths = [10_000, 20_000, 5_000];
        assert_eq!(offsets(&lengths), [0, 10_000, 30_000]);
        assert_eq!(locate(&lengths, 0), (0, 0));
        assert_eq!(locate(&lengths, 9_999), (0, 9_999));
        assert_eq!(locate(&lengths, 10_000), (1, 0));
        assert_eq!(locate(&lengths, 31_500), (2, 1_500));
        assert_eq!(locate(&lengths, 99_000), (2, 5_000));
        assert_eq!(locate(&[], 5), (0, 0));
        assert_eq!(book_ms(&lengths, 2, 1_500), 31_500);
        assert_eq!(book_ms(&lengths, 0, 7), 7);
    }

    #[test]
    fn chapters_start_in_the_file_that_holds_them_and_run_on_into_the_next() {
        let lengths = [100_000, 100_000];
        let titles = ["a".to_owned(), "b".to_owned()];
        let spans = chapter_spans(
            &lengths,
            &titles,
            &[
                chapter("One", 0., 60.),
                chapter("Two", 60., 140.),
                chapter("Three", 140., 200.),
            ],
        );
        let shown: Vec<(usize, u64, u64, &str)> = spans
            .iter()
            .map(|s| (s.part, s.start_ms, s.end_ms, s.title.as_str()))
            .collect();
        assert_eq!(
            shown,
            [
                (0, 0, 60_000, "One"),
                (0, 60_000, 0, "Two"),
                (1, 0, 40_000, "Two"),
                (1, 40_000, 0, "Three"),
            ]
        );
    }

    #[test]
    fn a_book_without_chapters_has_one_per_file_and_blank_titles_are_numbered() {
        let titles = ["a.mp3".to_owned(), "b.mp3".to_owned()];
        let plain = chapter_spans(&[1000, 1000], &titles, &[]);
        assert_eq!(plain.len(), 2);
        assert_eq!((plain[1].part, plain[1].title.as_str()), (1, "b.mp3"));
        let numbered = chapter_spans(&[100_000], &titles[..1], &[chapter(" ", 0., 50.)]);
        assert_eq!(numbered[0].title, "Chapter 1");
    }

    #[test]
    fn the_newer_place_wins_and_the_servers_wins_a_tie() {
        let server = Stamped {
            seconds: 100.,
            updated_ms: 5_000,
        };
        let local = Stamped {
            seconds: 300.,
            updated_ms: 9_000,
        };
        assert_eq!(resume_seconds(Some(server), Some(local), 1e4), Some(local));
        let older = Stamped {
            updated_ms: 1_000,
            ..local
        };
        assert_eq!(resume_seconds(Some(server), Some(older), 1e4), Some(server));
        let tie = Stamped {
            updated_ms: 5_000,
            ..local
        };
        assert_eq!(resume_seconds(Some(server), Some(tie), 1e4), Some(server));
        assert_eq!(resume_seconds(None, Some(local), 1e4), Some(local));
        assert_eq!(resume_seconds(None, None, 1e4), None);
    }

    #[test]
    fn a_book_left_at_its_end_starts_over() {
        let done = Stamped {
            seconds: 999.5,
            updated_ms: 1,
        };
        let at = resume_seconds(Some(done), None, 1000.);
        assert_eq!(at.map(|s| s.seconds), Some(0.));
        let unknown = resume_seconds(Some(done), None, 0.);
        assert_eq!(unknown.map(|s| s.seconds), Some(999.5));
    }

    #[test]
    fn a_book_continues_a_little_before_its_place_after_a_pause() {
        let at = |updated_ms| Stamped {
            seconds: 100.,
            updated_ms,
        };
        let now = 1_000_000_000;
        assert_eq!(continue_ms(at(now - 10_000), now), 100_000);
        assert_eq!(continue_ms(at(now - 60_000), now), 95_000);
        assert_eq!(continue_ms(at(now - 3_600_000), now), 85_000);
        assert_eq!(continue_ms(at(now - 200_000_000), now), 70_000);
        assert_eq!(continue_ms(at(0), now), 100_000);
        let near_start = Stamped {
            seconds: 2.,
            updated_ms: 1,
        };
        assert_eq!(continue_ms(near_start, now), 0);
    }
}
