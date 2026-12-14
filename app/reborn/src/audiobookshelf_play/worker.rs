//! The thread that talks to the server for a playing book: opening a play session, the reports
//! that keep the server's place current and the session's end. One call at a time, in order, so
//! a report never overtakes the one before it.

use super::session::Closing;
use reborn_core::audiobookshelf_episode::split_item;
use reborn_core::audiobookshelf_play::{self as play, AbsChapter, AbsPart, Stamped};
use reborn_core::books::Span;
use reborn_core::BookStart;
use reborn_platform::audiobookshelf::{
    AudioTrack, Client, Credentials, DeviceInfo, Error, PlaySession, ProgressUpdate, SyncPoint,
};
use std::sync::mpsc::{channel, Receiver, Sender};

pub(super) enum Call {
    /// Open a session for a book and work out where it starts.
    Start {
        item: String,
        start: BookStart,
        /// Where the player last wrote the listener down.
        local: Option<Stamped>,
        device: DeviceInfo,
        now_ms: i64,
    },
    /// The session was lost (a restart, the server forgot it): a new one for the same book.
    Reopen {
        item: String,
        device: DeviceInfo,
    },
    Sync {
        session: String,
        point: SyncPoint,
    },
    /// End a session (if there is one); `finished` is a book to mark finished after it.
    Close {
        session: Option<String>,
        last: Option<Closing>,
        finished: Option<String>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Start,
    Reopen,
    Sync,
    Close,
}

impl Call {
    fn kind(&self) -> Kind {
        match self {
            Call::Start { .. } => Kind::Start,
            Call::Reopen { .. } => Kind::Reopen,
            Call::Sync { .. } => Kind::Sync,
            Call::Close { .. } => Kind::Close,
        }
    }

    fn session(&self) -> Option<String> {
        match self {
            Call::Sync { session, .. } => Some(session.clone()),
            Call::Close { session, .. } => session.clone(),
            _ => None,
        }
    }
}

/// A book ready to play.
pub(super) struct Started {
    pub session: String,
    pub item: String,
    pub title: String,
    pub author: String,
    pub parts: Vec<AbsPart>,
    pub chapters: Vec<AbsChapter>,
    pub duration: f64,
    /// Milliseconds into the whole book where it starts.
    pub at_ms: u64,
}

pub(super) enum Answer {
    Started(Box<Started>),
    Reopened { session: String, duration: f64 },
    Done,
}

pub(super) struct Job {
    pub sequence: u64,
    pub credentials: Credentials,
    pub call: Call,
}

pub(super) struct Reply {
    pub sequence: u64,
    pub kind: Kind,
    /// The session a report or a close was about.
    pub session: Option<String>,
    /// A token rotation and the access token it replaced.
    pub refreshed: Option<(String, Credentials)>,
    pub result: Result<Answer, Error>,
}

pub(super) struct Worker {
    jobs: Option<Sender<Job>>,
    pub replies: Receiver<Reply>,
}

impl Worker {
    pub fn start() -> Worker {
        let (jobs, queue) = channel::<Job>();
        let (replies_tx, replies) = channel::<Reply>();
        let jobs = std::thread::Builder::new()
            .name("audiobookshelf-play".into())
            .spawn(move || {
                // The UI can queue Close before it has read the preceding Sync reply.
                let mut synced = None;
                while let Ok(job) = queue.recv() {
                    let reply = run(job, synced.as_deref());
                    if reply.kind == Kind::Sync {
                        synced = reply.session.clone().filter(|_| reply.result.is_ok());
                    }
                    if replies_tx.send(reply).is_err() {
                        break;
                    }
                }
            })
            .ok()
            .map(|_| jobs);
        Worker { jobs, replies }
    }

    /// Queue a call; whether the worker took it.
    pub fn send(&self, job: Job) -> bool {
        self.jobs
            .as_ref()
            .is_some_and(|jobs| jobs.send(job).is_ok())
    }
}

fn run(job: Job, synced: Option<&str>) -> Reply {
    let Job {
        sequence,
        credentials,
        call,
    } = job;
    let (kind, session) = (call.kind(), call.session());
    let (refreshed, result) = match Client::from_credentials(&credentials) {
        Ok(client) => {
            let result = carry_out(&client, call, synced);
            (client.refreshed_since(credentials), result)
        }
        Err(error) => (None, Err(error)),
    };
    Reply {
        sequence,
        kind,
        session,
        refreshed,
        result,
    }
}

fn carry_out(client: &Client, call: Call, synced: Option<&str>) -> Result<Answer, Error> {
    match call {
        Call::Start {
            item,
            start,
            local,
            device,
            now_ms,
        } => {
            let (show, episode) = split_item(&item);
            let session = client.play(show, episode, &device)?;
            let server = client.progress(show, episode).ok().flatten();
            let server = server.map(|p| Stamped {
                seconds: if p.is_finished { 0. } else { p.current_time },
                updated_ms: p.last_update,
            });
            let id = session.id.clone();
            started(&item, session, start, server, local, now_ms)
                .map(Answer::Started)
                .inspect_err(|_| {
                    let _ = client.close_session(&id, None);
                })
        }
        Call::Reopen { item, device } => {
            let (show, episode) = split_item(&item);
            let session = client.play(show, episode, &device)?;
            Ok(Answer::Reopened {
                session: session.id,
                duration: session.duration,
            })
        }
        Call::Sync { session, point } => {
            client.sync_session(&session, point).map(|()| Answer::Done)
        }
        Call::Close {
            session,
            last,
            finished,
        } => {
            let closed = match &session {
                Some(session) => client.close_session(
                    session,
                    last.map(|closing| closing.after_sync(synced == Some(session.as_str()))),
                ),
                None => Ok(()),
            };
            if let Some(item) = finished {
                let (show, episode) = split_item(&item);
                client.update_progress(show, episode, &ProgressUpdate::finished(true))?;
            }
            closed.map(|()| Answer::Done)
        }
    }
}

/// A play session as a book the player can queue, and where it starts.
fn started(
    item: &str,
    session: PlaySession,
    start: BookStart,
    server: Option<Stamped>,
    local: Option<Stamped>,
    now_ms: i64,
) -> Result<Box<Started>, Error> {
    let title = session
        .display_title
        .clone()
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| item.to_owned());
    let author = session.display_author.clone().unwrap_or_default();
    let parts = parts_of(split_item(item).0, &title, &author, &session.audio_tracks);
    if parts.is_empty() {
        return Err(Error::BadResponse("the book has no audio files".into()));
    }
    let chapters: Vec<AbsChapter> = session
        .chapters
        .iter()
        .map(|c| AbsChapter {
            title: c.title.clone(),
            start: c.start,
            end: c.end,
        })
        .collect();
    let duration = if session.duration > 0. {
        session.duration
    } else {
        parts.iter().map(|p| p.seconds).sum()
    };
    let lengths = play::part_lengths(&parts);
    let titles: Vec<String> = parts.iter().map(|p| p.title.clone()).collect();
    let spans = play::chapter_spans(&lengths, &titles, &chapters);
    let fallback = Stamped {
        seconds: session.current_time,
        updated_ms: 0,
    };
    let at_ms = start_ms(
        start,
        &Places {
            server: server.or(Some(fallback)),
            local,
            duration,
        },
        &spans,
        &lengths,
        now_ms,
    );
    Ok(Box::new(Started {
        session: session.id,
        item: item.to_owned(),
        title,
        author,
        parts,
        chapters,
        duration,
        at_ms,
    }))
}

/// What is known of where the listener stands in the book.
pub(super) struct Places {
    pub server: Option<Stamped>,
    pub local: Option<Stamped>,
    pub duration: f64,
}

/// Milliseconds into the whole book where a start begins. A chapter is one of the player's
/// (`spans`), as the player's own Next and Previous Chapter count them.
pub(super) fn start_ms(
    start: BookStart,
    places: &Places,
    spans: &[Span],
    part_ms: &[u64],
    now_ms: i64,
) -> u64 {
    match start {
        BookStart::Beginning => 0,
        BookStart::At(seconds) => u64::from(seconds) * 1000,
        BookStart::Chapter(n) => spans
            .get(n)
            .and_then(|span| {
                let starts = play::offsets(part_ms);
                starts.get(span.part).map(|from| from + span.start_ms)
            })
            .unwrap_or(0),
        BookStart::Resume => play::resume_seconds(places.server, places.local, places.duration)
            .map_or(0, |place| play::continue_ms(place, now_ms)),
    }
}

/// The files of a play session as the player queues them.
pub(super) fn parts_of(
    item: &str,
    book: &str,
    author: &str,
    tracks: &[AudioTrack],
) -> Vec<AbsPart> {
    tracks
        .iter()
        .filter_map(|track| {
            let address = match (&track.ino, &track.content_url) {
                (Some(ino), _) if !ino.is_empty() => format!("/api/items/{item}/file/{ino}"),
                (_, Some(url)) if !url.is_empty() => url.clone(),
                _ => return None,
            };
            let title = track
                .title
                .clone()
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| format!("Part {}", track.index.max(1)));
            Some(AbsPart {
                item: item.to_owned(),
                address,
                title,
                author: author.to_owned(),
                book: book.to_owned(),
                ext: extension(track),
                seconds: track.duration.max(0.),
                size: track
                    .metadata
                    .as_ref()
                    .map_or(0, |m| u64::try_from(m.size).unwrap_or(0)),
                index: track.index.max(1),
            })
        })
        .collect()
}

/// The extension a file is cached under: its own, else what its type says.
fn extension(track: &AudioTrack) -> String {
    let own = track
        .metadata
        .as_ref()
        .map(|m| m.ext.trim_start_matches('.').to_ascii_lowercase())
        .filter(|ext| !ext.is_empty());
    let by_type = track.mime_type.as_deref().and_then(|mime| match mime {
        "audio/mpeg" | "audio/mp3" => Some("mp3"),
        "audio/mp4" | "audio/x-m4a" | "audio/x-m4b" | "audio/m4b" => Some("m4b"),
        "audio/flac" | "audio/x-flac" => Some("flac"),
        "audio/ogg" | "audio/vorbis" => Some("ogg"),
        "audio/opus" => Some("opus"),
        "audio/aac" => Some("aac"),
        _ => None,
    });
    own.or_else(|| by_type.map(str::to_owned))
        .or_else(|| track.codec.as_ref().map(|c| c.to_ascii_lowercase()))
        .unwrap_or_else(|| "mp3".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use reborn_platform::audiobookshelf::FileMetadata;

    fn track(index: u32, ino: Option<&str>, ext: &str) -> AudioTrack {
        AudioTrack {
            index,
            duration: 100.5,
            ino: ino.map(str::to_owned),
            content_url: Some(format!("/public/session/x/track/{index}")),
            metadata: Some(FileMetadata {
                ext: ext.into(),
                size: 4096,
                ..FileMetadata::default()
            }),
            ..AudioTrack::default()
        }
    }

    #[test]
    fn the_files_of_a_session_are_addressed_by_inode_and_named_by_their_extension() {
        let tracks = [track(1, Some("77"), ".MP3"), track(2, None, "")];
        let parts = parts_of("li_1", "The Book", "A. Writer", &tracks);
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].address, "/api/items/li_1/file/77");
        assert_eq!((parts[0].ext.as_str(), parts[0].size), ("mp3", 4096));
        assert_eq!(parts[1].address, "/public/session/x/track/2");
        assert_eq!(parts[1].ext, "mp3");
        assert_eq!(parts[1].title, "Part 2");
        assert_eq!(parts[0].seconds, 100.5);
    }

    #[test]
    fn a_file_with_no_address_is_left_out_and_the_type_names_a_missing_extension() {
        let mut nameless = track(1, None, "");
        nameless.content_url = None;
        assert!(parts_of("li_1", "B", "A", &[nameless]).is_empty());
        let mut typed = track(1, Some("1"), "");
        typed.mime_type = Some("audio/mp4".into());
        assert_eq!(parts_of("li_1", "B", "A", &[typed])[0].ext, "m4b");
    }

    fn spans() -> Vec<Span> {
        let span = |part, start_ms, title: &str| Span {
            part,
            start_ms,
            end_ms: 0,
            title: title.into(),
        };
        vec![
            span(0, 0, "One"),
            span(0, 6_000, "Two"),
            span(1, 0, "Three"),
        ]
    }

    #[test]
    fn a_start_is_the_beginning_a_chapter_of_the_player_or_the_place_the_listener_left() {
        let lengths = [10_000, 20_000];
        let places = Places {
            server: Some(Stamped {
                seconds: 12.,
                updated_ms: 1_000_000_000,
            }),
            local: None,
            duration: 30.,
        };
        let now = 1_000_000_000 + 600_000;
        let at = |start| start_ms(start, &places, &spans(), &lengths, now);
        assert_eq!(at(BookStart::Beginning), 0);
        assert_eq!(at(BookStart::Chapter(1)), 6_000);
        assert_eq!(at(BookStart::Chapter(2)), 10_000);
        assert_eq!(at(BookStart::Chapter(9)), 0);
        assert_eq!(at(BookStart::At(7)), 7_000);
        // Ten minutes away: fifteen seconds back, but not before the start.
        assert_eq!(at(BookStart::Resume), 0);
    }

    #[test]
    fn a_newer_place_on_the_player_beats_the_servers_and_an_unknown_one_is_not_rewound() {
        let lengths = [100_000];
        let places = Places {
            server: Some(Stamped {
                seconds: 10.,
                updated_ms: 5_000,
            }),
            local: Some(Stamped {
                seconds: 50.,
                updated_ms: 9_000,
            }),
            duration: 100.,
        };
        let resume = |places: &Places| start_ms(BookStart::Resume, places, &[], &lengths, 10_000);
        assert_eq!(resume(&places), 50_000);
        let unknown = Places {
            server: Some(Stamped {
                seconds: 33.,
                updated_ms: 0,
            }),
            local: None,
            duration: 100.,
        };
        assert_eq!(resume(&unknown), 33_000);
        let nothing = Places {
            server: None,
            local: None,
            duration: 100.,
        };
        assert_eq!(resume(&nothing), 0);
    }
}
