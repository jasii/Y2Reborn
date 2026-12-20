//! The Audiobookshelf browse pages' side of the application: the worker that reads the server
//! for them, the covers it fetches and the record building that turns the server's answers
//! into what the pages show.
//!
//! The browse worker serializes calls, with a separate queue for cover downloads. Each
//! call is named by a [`Key`]; an answer to an older call than the newest about the same thing
//! is dropped. Every answer carries the account's tokens as the call left them (a refresh
//! changes them) and the tick saves any change.
use crate::audiobookshelf_bookmarks::BookmarkCall;
use crate::audiobookshelf_lists::ListCall;
use crate::*;
use reborn_core::audiobookshelf_episode::split_item;
use reborn_core::{AbsRead, AbsSort, ABS_BATCH};
use reborn_platform::audiobookshelf::{
    AuthorSort, Client, Credentials, Error, Filter, ItemSort, ItemsQuery, LibraryItem,
    MediaProgress, MediaType, Paging, PodcastEpisode, ProgressUpdate, SearchItem, Series,
    SeriesSort, Shelf,
};
use reborn_ui::audiobookshelf_browse::{
    AbsAuthor, AbsAuthorPage, AbsBook, AbsBookPage, AbsBookmark, AbsChapter, AbsData, AbsDelivered,
    AbsEpisode, AbsFound, AbsGroup, AbsLibrary, AbsName, AbsProgress, AbsSeries,
};
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{channel, Receiver, Sender};

#[path = "audiobookshelf_catalog.rs"]
pub(crate) mod catalog;
mod listening;
pub(crate) mod offline;
mod refresh;

/// The size covers are asked for.
const COVER_SIZE: u32 = 256;

/// Covers on disk, under the player's cache folder.
pub(crate) const COVER_DIR: &str = "audiobookshelf-covers";

/// What a search asks for of each kind.
const SEARCH_LIMIT: u32 = 12;

/// How many of the newest episodes Latest Episodes lists.
const EPISODES: u32 = 50;

/// One call to the server.
#[derive(Clone, Debug)]
pub(crate) enum Call {
    Probe,
    Browse {
        downloaded: Vec<AbsBook>,
        library: String,
        read: AbsRead,
    },
    Finish {
        item: String,
        finished: bool,
        since: Option<i64>,
    },
    Hide {
        progress: String,
        since: Option<i64>,
    },
    Bookmark(BookmarkCall),
    List(ListCall),
    /// Save a cover to `dest`; `key` is the thumbnail it becomes.
    Cover {
        key: u64,
        path: String,
        dest: PathBuf,
    },
}

/// What a call is about: a newer call about the same thing makes an older answer stale.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Key {
    Catalog,
    Probe,
    Browse(String, AbsRead),
    Finish(String),
    Hide(String),
    /// A bookmark of the queue on its way to the server.
    BookmarkAdd(String, u32),
    Bookmark(String, u32),
    /// A change of a playlist or a collection.
    List(String),
    Cover(u64),
}

impl Call {
    fn key(&self) -> Key {
        match self {
            Call::Probe => Key::Probe,
            Call::Browse { library, read, .. } => Key::Browse(library.clone(), read.clone()),
            Call::Finish { item, .. } => Key::Finish(item.clone()),
            Call::Hide { progress, .. } => Key::Hide(progress.clone()),
            Call::Bookmark(BookmarkCall::Add { item, time, .. }) => {
                Key::BookmarkAdd(item.clone(), *time)
            }
            Call::Bookmark(
                BookmarkCall::Rename { item, time, .. } | BookmarkCall::Delete { item, time },
            ) => Key::Bookmark(item.clone(), *time),
            Call::List(call) => Key::List(call.key()),
            Call::Cover { key, .. } => Key::Cover(*key),
        }
    }
}

pub(crate) enum Answer {
    Offline,
    Browsed(AbsDelivered),
    Preview(AbsDelivered),
    LocalShelf(AbsDelivered),
    Superseded,
    Saved(AbsDelivered),
    Done,
    /// The cover is on disk (`true`) or could not be fetched.
    Cover(bool),
}

enum Work {
    Warm {
        credentials: Box<Credentials>,
        library: String,
        reply: Sender<AbsDelivered>,
    },
    Network(bool),
    Request(Box<Job>),
    Clear,
}

struct Job {
    sequence: u64,
    credentials: Credentials,
    call: Call,
}

pub(crate) struct Reply {
    /// Fixed operation name only. Never record request URLs, tokens or book IDs.
    failed_endpoint: Option<&'static str>,
    sequence: u64,
    key: Key,
    /// A reply from the disk cache must never restore an old token.
    refresh: Option<(String, Credentials)>,
    result: Result<Answer, Error>,
}

/// The newest call about each thing; an answer is used only if it is that one.
#[derive(Default)]
struct Pending {
    last: u64,
    newest: HashMap<Key, u64>,
    retired: u64,
}

impl Pending {
    fn issue(&mut self, key: Key) -> u64 {
        self.last += 1;
        self.newest.insert(key, self.last);
        self.last
    }

    /// Whether an answer is the newest about its key; it is then used up.
    fn accept(&mut self, key: &Key, sequence: u64) -> bool {
        if *key == Key::Catalog {
            return sequence > self.retired;
        }
        if self.newest.get(key) == Some(&sequence) {
            self.newest.remove(key);
            true
        } else {
            false
        }
    }

    fn forget(&mut self) {
        self.newest.clear();
        self.retired = self.last;
    }
}

/// The worker and what the application tracks about its calls.
pub(crate) struct Browser {
    covers: Option<Sender<Job>>,
    jobs: Option<Sender<Work>>,
    online: bool,
    selection: Option<reborn_ui::ServiceSelection>,
    showing_offline: bool,
    retry: refresh::PageRetry,
    refreshed: Receiver<(String, Credentials)>,
    replies: Receiver<Reply>,
    pending: Pending,
    listening: Option<(String, Vec<AbsBook>)>,
    warm: listening::Warm,
    positions: HashMap<String, usize>,
    saved: Option<Sender<offline::Projection>>,
    fetching: HashSet<u64>,
    pub(crate) retries: crate::artwork::CoverRetries,
    settled: HashSet<u64>,
}

impl Browser {
    pub(crate) fn start(root: &Path) -> Browser {
        let path = root.join("cache/audiobookshelf.sqlite");

        let (refresh, refreshed) = channel();
        let (jobs, queue) = channel::<Work>();
        let (replies_tx, replies) = channel::<Reply>();
        let saved = offline::worker(replies_tx.clone());
        // Slow or obsolete thumbnails must not queue ahead of a catalog read.
        let (covers, images) = channel::<Job>();
        let finished = replies_tx.clone();
        let covers = std::thread::Builder::new()
            .name("audiobookshelf-covers".into())
            .spawn(move || {
                for job in images {
                    if finished.send(run(job, None, true, &finished)).is_err() {
                        break;
                    }
                }
            })
            .ok()
            .map(|_| covers);
        let jobs = std::thread::Builder::new()
            .name("audiobookshelf-browse".into())
            .spawn(move || {
                let mut cache = catalog::Catalog::new(path, refresh);
                let mut online = false;
                let mut catalog_sequence = 0;
                loop {
                    let work = if cache.syncing() && online {
                        match queue.recv_timeout(Duration::from_millis(150)) {
                            Ok(work) => work,
                            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                            Err(_) => {
                                if let Err(error) = cache.step() {
                                    let _ = replies_tx.send(Reply {
                                        failed_endpoint: None,
                                        key: Key::Catalog,
                                        sequence: catalog_sequence,
                                        refresh: None,
                                        result: Err(error),
                                    });
                                }
                                continue;
                            }
                        }
                    } else {
                        let Ok(work) = queue.recv() else { break };
                        work
                    };
                    match work {
                        Work::Network(connected) => online = connected,
                        Work::Clear => cache.clear(),
                        Work::Warm {
                            credentials,
                            library,
                            reply,
                        } => {
                            let read = AbsRead::Shelf(
                                reborn_ui::audiobookshelf_browse::CONTINUE_LISTENING.into(),
                            );
                            if let Some(snapshot) = Client::from_credentials(&credentials)
                                .ok()
                                .and_then(|client| cache.snapshot(&client, &library, &read))
                            {
                                let _ = reply.send(snapshot);
                            }
                        }
                        Work::Request(job) => {
                            catalog_sequence = job.sequence;
                            let reply = run(*job, Some(&mut cache), online, &replies_tx);
                            if replies_tx.send(reply).is_err() {
                                break;
                            }
                        }
                    }
                }
            })
            .ok()
            .map(|_| jobs);
        Browser {
            covers,
            online: false,
            selection: None,
            showing_offline: false,
            retry: Default::default(),
            refreshed,
            jobs,
            replies,
            pending: Pending::default(),
            listening: None,
            warm: Default::default(),
            saved,
            positions: HashMap::new(),
            fetching: HashSet::new(),
            retries: Default::default(),
            settled: HashSet::new(),
        }
    }

    /// Queue a call; whether the worker took it.
    pub(crate) fn send(&mut self, credentials: Credentials, call: Call) -> bool {
        let key = call.key();
        if self.pending.share(&key) {
            return true;
        }
        self.retry.supersede(&key);
        let sequence = self.pending.issue(key.clone());
        let job = Job {
            sequence,
            credentials,
            call,
        };
        if matches!(job.call, Call::Cover { .. }) {
            if let Some(covers) = &self.covers {
                return covers.send(job).is_ok();
            }
        }
        let sent = self
            .jobs
            .as_ref()
            .is_some_and(|jobs| jobs.send(Work::Request(Box::new(job))).is_ok());
        if !sent {
            self.pending.newest.remove(&key);
        }
        sent
    }

    /// Wake a paused scan when Wi-Fi returns, without polling while offline.
    fn set_online(&mut self, online: bool) {
        if self.online != online {
            self.online = online;
            if let Some(jobs) = &self.jobs {
                let _ = jobs.send(Work::Network(online));
            }
        }
    }

    pub(crate) fn clear_catalog(&mut self) {
        if let Some(jobs) = &self.jobs {
            let _ = jobs.send(Work::Clear);
        }
    }

    /// Every answer still on the way is stale (sign out, another account).
    pub(crate) fn forget(&mut self) {
        self.pending.forget();
        self.retry = Default::default();
        self.listening = None;
        self.warm = Default::default();
        self.positions.clear();
        self.selection = None;
        self.clear_catalog();
    }

    /// A cover that does not decode is not asked for again.
    pub(crate) fn settle(&mut self, thumb: u64) {
        self.settled.insert(thumb);
    }

    /// The file of a cover the screen wants (`cache` is the player's cache folder, `what` is
    /// `item:ID` or `author:ID`), fetched from the server first when it is not on disk. `None`
    /// until it is (the screen asks again) and for a cover that cannot be had.
    pub(crate) fn cover(
        &mut self,
        credentials: Option<Credentials>,
        cache: &Path,
        thumb: u64,
        what: &str,
    ) -> Option<PathBuf> {
        let file = cache.join(COVER_DIR).join(format!("{thumb:016x}.img"));
        if file.exists() {
            return Some(file);
        }
        if self.retries.waiting(thumb)
            || self.settled.contains(&thumb)
            || self.fetching.len() >= 8
            || self.fetching.contains(&thumb)
        {
            return None;
        }
        let path = cover_path(what)?;
        let credentials = credentials?;
        let call = Call::Cover {
            key: thumb,
            path,
            dest: file,
        };
        if self.send(credentials, call) {
            self.fetching.insert(thumb);
        } else {
            self.retries.defer(thumb);
        }
        None
    }
}

/// The server's address of a cover (`item:ID` or `author:ID`).
fn cover_path(what: &str) -> Option<String> {
    match what.split_once(':')? {
        ("item", id) => Some(Client::cover_path(id, Some(COVER_SIZE))),
        ("author", id) => Some(Client::author_image_path(id, Some(COVER_SIZE))),
        _ => None,
    }
}

fn run(
    job: Job,
    cache: Option<&mut catalog::Catalog>,
    online: bool,
    replies: &Sender<Reply>,
) -> Reply {
    let Job {
        sequence,
        credentials,
        call,
    } = job;
    let key = call.key();
    let client = match Client::from_credentials(&credentials) {
        Ok(client) => client,
        Err(error) => {
            return Reply {
                failed_endpoint: None,
                sequence,
                key,
                refresh: None,
                result: Err(error),
            }
        }
    };
    let mut failed_endpoint = None;
    let result = match (&call, cache) {
        (
            Call::Browse {
                library,
                read,
                downloaded,
            },
            Some(cache),
        ) if listening::is(read) => {
            let cached = cache.snapshot(&client, library, read);
            if online {
                if let Some(page) = cached {
                    let _ = replies.send(Reply {
                        failed_endpoint: None,
                        sequence,
                        key: key.clone(),
                        refresh: None,
                        result: Ok(Answer::Preview(page)),
                    });
                }
                listening::fetch(&client, library, read, downloaded)
                    .map_err(|(endpoint, error)| {
                        failed_endpoint = Some(endpoint);
                        error
                    })
                    .map(|page| {
                        cache.save_snapshot(&client, library, &page);
                        Answer::Browsed(page)
                    })
            } else {
                Ok(Answer::LocalShelf(cached.unwrap_or_else(|| {
                    whole_page(read, AbsData::Books(Vec::new()))
                })))
            }
        }
        (
            Call::Browse {
                library,
                read,
                downloaded,
            },
            Some(cache),
        ) if offline::group_list(read).is_some() => {
            let list = offline::group_list(read).unwrap_or_else(|| read.clone());
            if online {
                let page = read_page(&client, library, read);
                if let Ok(page) = &page {
                    if read == &list {
                        cache.save_snapshot(&client, library, page);
                    } else if let (
                        AbsRead::Playlist(id) | AbsRead::Collection(id),
                        AbsData::Books(books),
                        Some(mut saved),
                    ) = (read, &page.data, cache.snapshot(&client, library, &list))
                    {
                        if let AbsData::Groups(rows) = &mut saved.data {
                            if let Some(row) = rows.iter_mut().find(|row| row.id == *id) {
                                row.members = books.iter().map(|book| book.id.clone()).collect();
                                row.books = books.len() as u32;
                                row.seconds = books.iter().map(|book| book.seconds).sum();
                                cache.save_snapshot(&client, library, &saved);
                            }
                        }
                    }
                }
                page.map(Answer::Browsed)
            } else {
                let groups = match cache
                    .snapshot(&client, library, &list)
                    .map(|page| page.data)
                {
                    Some(AbsData::Groups(rows)) => rows,
                    _ => Vec::new(),
                };
                Ok(Answer::Browsed(whole_page(
                    read,
                    offline::groups(read, groups, downloaded),
                )))
            }
        }
        (Call::Browse { library, read, .. }, Some(cache)) if catalog::supported(read) => {
            cache.read(&client, library, read, online)
        }
        _ => carry_out(&client, call),
    };
    let after = client.credentials();
    Reply {
        failed_endpoint,
        sequence,
        key,
        refresh: (credentials.access != after.access).then_some((credentials.access, after)),
        result,
    }
}

fn carry_out(client: &Client, call: Call) -> Result<Answer, Error> {
    match call {
        Call::Probe => client.authorize().map(|_| Answer::Done),
        Call::Browse { library, read, .. } => {
            read_page(client, &library, &read).map(Answer::Browsed)
        }
        Call::Finish {
            item,
            finished,
            since,
        } => {
            let (show, episode) = split_item(&item);
            if let Some(at) = since {
                if client
                    .progress(show, episode)?
                    .is_some_and(|p| p.last_update > at)
                {
                    return Ok(Answer::Superseded);
                }
            }
            client
                .update_progress(show, episode, &ProgressUpdate::finished(finished))
                .map(|()| Answer::Done)
        }
        Call::Hide { progress, since } => {
            if let Some(at) = since {
                if client
                    .me()?
                    .media_progress
                    .iter()
                    .any(|p| p.id == progress && p.last_update > at)
                {
                    return Ok(Answer::Superseded);
                }
            }
            client
                .hide_from_continue_listening(&progress)
                .map(|()| Answer::Done)
        }
        Call::Bookmark(call) => call.carry_out(client).map(|()| Answer::Done),
        Call::List(call) => call.carry_out(client).map(|()| Answer::Done),
        Call::Cover { path, dest, .. } => {
            let saved = client
                .fetch_image(&path)
                .ok()
                .filter(|bytes| !bytes.is_empty())
                .is_some_and(|bytes| save_cover(&dest, &bytes));
            Ok(Answer::Cover(saved))
        }
    }
}

/// Write a cover through a temporary file, so a half-written one is never read.
fn save_cover(dest: &Path, bytes: &[u8]) -> bool {
    let Some(dir) = dest.parent() else {
        return false;
    };
    let temporary = dest.with_extension("part");
    std::fs::create_dir_all(dir).is_ok()
        && std::fs::write(&temporary, bytes).is_ok()
        && std::fs::rename(&temporary, dest).is_ok()
}

// ------------------------------------------------------------------ records

/// How far the listener is in each item: `(item, episode)` to progress.
type Progresses = HashMap<(String, Option<String>), MediaProgress>;

fn progresses(client: &Client) -> Progresses {
    client
        .browsing_progress()
        .map(|rows| {
            rows.into_iter()
                .map(|p| ((p.library_item_id.clone(), p.episode_id.clone()), p))
                .collect()
        })
        .unwrap_or_default()
}

/// Whole seconds of a length.
pub(crate) fn whole(seconds: f64) -> u32 {
    if seconds.is_finite() && seconds > 0. {
        seconds.round().min(f64::from(u32::MAX)) as u32
    } else {
        0
    }
}

fn progress_record(p: &MediaProgress) -> AbsProgress {
    let percent = if p.is_finished {
        100
    } else {
        (p.progress * 100.).round().clamp(0., 100.) as u8
    };
    AbsProgress {
        id: p.id.clone(),
        percent,
        seconds: whole(p.current_time),
        finished: p.is_finished,
        hidden: p.hide_from_continue_listening,
        updated_ms: p.last_update,
    }
}

/// A book or podcast as a row shows it; `series` is the series the page lists it under.
pub(crate) fn book_record(
    item: &LibraryItem,
    progress: &Progresses,
    series: Option<&str>,
) -> AbsBook {
    let metadata = &item.media.metadata;
    let podcast = item.media_type == MediaType::Podcast;
    let place = series
        .and_then(|id| metadata.series.iter().find(|s| s.id == id))
        .or_else(|| metadata.series.first());
    let narrator = metadata
        .narrator_name
        .clone()
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| metadata.narrators.join(", "));
    let sequence = place
        .and_then(|s| s.sequence.clone())
        .or_else(|| item.series_sequence.clone())
        .unwrap_or_default();
    let series_name = place
        .map(|s| s.name.clone())
        .or_else(|| metadata.series_name.clone())
        .unwrap_or_default();
    AbsBook {
        series_count: None,
        author_id: metadata
            .authors
            .first()
            .map(|a| a.id.clone())
            .unwrap_or_default(),
        series_id: place.map(|s| s.id.clone()).unwrap_or_default(),
        first_book: None,
        id: item.id.clone(),
        title: item.title().to_owned(),
        author: item.author(),
        narrator,
        series: series_name,
        sequence,
        seconds: whole(item.duration()),
        progress: progress
            .get(&(item.id.clone(), None))
            .filter(|_| !podcast)
            .map(progress_record),
        downloaded: false,
        podcast,
        episodes: item
            .media
            .num_episodes
            .unwrap_or(item.media.episodes.len() as u32),
    }
}

fn episode_record(
    show: &LibraryItem,
    episode: &PodcastEpisode,
    progress: &Progresses,
) -> AbsEpisode {
    AbsEpisode {
        id: episode.id.clone(),
        show_id: show.id.clone(),
        title: episode.title.clone(),
        show: show.title().to_owned(),
        seconds: whole(episode.length()),
        published: episode.published_at.map(|ms| ms / 1000),
        progress: progress
            .get(&(show.id.clone(), Some(episode.id.clone())))
            .map(progress_record),
    }
}

/// The place in a series a sequence names: "2", "2.5"; text sorts after the numbers.
fn sequence_order(sequence: &str) -> (bool, f64) {
    match sequence.trim().parse::<f64>() {
        Ok(number) if number.is_finite() => (false, number),
        _ => (true, 0.),
    }
}

/// Books in the order of their series.
pub(crate) fn in_series_order(books: &mut [AbsBook]) {
    books.sort_by(|a, b| {
        let (a_text, a_number) = sequence_order(&a.sequence);
        let (b_text, b_number) = sequence_order(&b.sequence);
        a_text
            .cmp(&b_text)
            .then(a_number.total_cmp(&b_number))
            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
    });
}

// Audiobookshelf returns series members in sequence order.
fn first_book(items: &[LibraryItem]) -> Option<Box<str>> {
    items
        .iter()
        .find(|item| !item.id.is_empty())
        .map(|item| item.id.as_str().into())
}

fn series_record(series: &Series) -> AbsSeries {
    AbsSeries {
        id: series.id.clone(),
        name: series.name.clone(),
        books: series.books.len() as u32,
        first_book: first_book(&series.books),
        seconds: whole(series.total_duration),
    }
}

/// A collapsed row is a link to the series, never to its representative book.
/// Series detail, downloaded books and other shelves still return real books.
fn catalog_books(items: &[LibraryItem], progress: &Progresses, read: &AbsRead) -> Vec<AbsBook> {
    if !matches!(
        read,
        AbsRead::Books {
            collapse_series: true,
            ..
        }
    ) {
        return books_of(items, progress, None);
    }
    items
        .iter()
        .map(|item| {
            if let Some(series) = item
                .collapsed_series
                .as_ref()
                .filter(|s| !s.id.is_empty() && !s.name.trim().is_empty())
            {
                let count = if series.num_books == 0 {
                    series.library_item_ids.len() as u32
                } else {
                    series.num_books
                };
                return AbsBook {
                    id: series.id.clone(),
                    title: series.name.clone(),
                    series_count: Some(count),
                    first_book: Some(
                        series
                            .library_item_ids
                            .iter()
                            .find(|id| !id.is_empty())
                            .unwrap_or(&item.id)
                            .as_str()
                            .into(),
                    ),
                    ..Default::default()
                };
            }
            book_record(item, progress, None)
        })
        .collect()
}

fn books_of(items: &[LibraryItem], progress: &Progresses, series: Option<&str>) -> Vec<AbsBook> {
    items
        .iter()
        .map(|item| book_record(item, progress, series))
        .collect()
}

fn found_books(items: &[SearchItem], progress: &Progresses) -> Vec<AbsBook> {
    items
        .iter()
        .map(|found| book_record(&found.library_item, progress, None))
        .collect()
}

/// A read the server answers whole, in one go.
fn whole_page(read: &AbsRead, data: AbsData) -> AbsDelivered {
    let next = match &data {
        AbsData::Books(books) => books.len() as u32,
        _ => 0,
    };
    AbsDelivered {
        read: read.clone(),
        data,
        more: false,
        next,
    }
}

// -------------------------------------------------------------------- reads

/// What a shelf of the library's start page holds.
fn shelf_data(shelf: Option<&Shelf>, progress: &Progresses) -> AbsData {
    match shelf {
        Some(Shelf::Books(items) | Shelf::Podcasts(items)) => {
            AbsData::Books(books_of(items, progress, None))
        }
        Some(Shelf::Series(series)) => AbsData::Series(series.iter().map(series_record).collect()),
        Some(Shelf::Authors(authors)) => AbsData::Authors(
            authors
                .iter()
                .map(|a| AbsAuthor {
                    id: a.id.clone(),
                    name: a.name.clone(),
                    books: a.num_books.unwrap_or(0),
                })
                .collect(),
        ),
        Some(Shelf::Episodes(items)) => AbsData::Episodes(
            items
                .iter()
                .filter_map(|show| {
                    Some(episode_record(
                        show,
                        show.recent_episode.as_ref()?,
                        progress,
                    ))
                })
                .collect(),
        ),
        Some(Shelf::Unknown) | None => AbsData::Books(Vec::new()),
    }
}

/// How the Books list sorts on the server.
fn sort_of(sort: AbsSort) -> (ItemSort, bool) {
    match sort {
        AbsSort::Title => (ItemSort::Title, false),
        AbsSort::Author => (ItemSort::AuthorNameLastFirst, false),
        AbsSort::Added => (ItemSort::AddedAt, true),
        AbsSort::Duration => (ItemSort::Duration, true),
    }
}

/// One batch of books or podcasts.
fn batch(
    client: &Client,
    library: &str,
    read: &AbsRead,
    offset: u32,
    sort: (ItemSort, bool),
    podcasts: bool,
) -> Result<AbsDelivered, Error> {
    let query = ItemsQuery {
        paging: Paging {
            limit: Some(ABS_BATCH),
            page: Some(offset / ABS_BATCH),
            descending: sort.1,
        },
        sort: Some(sort.0),
        collapse_series: matches!(
            read,
            AbsRead::Books {
                collapse_series: true,
                ..
            }
        ),
        episode_counts: podcasts,
        ..ItemsQuery::default()
    };
    let page = client.items(library, &query)?;
    let progress = if podcasts {
        Progresses::new()
    } else {
        progresses(client)
    };
    let next = offset + page.results.len() as u32;
    Ok(AbsDelivered {
        read: read.clone(),
        more: next < page.total && !page.results.is_empty(),
        next,
        data: AbsData::Books(catalog_books(&page.results, &progress, read)),
    })
}

fn book_page(client: &Client, id: &str) -> Result<AbsData, Error> {
    let item = client.item(id)?;
    let mut progress = Progresses::new();
    if let Some(p) = client.progress(id, None)? {
        progress.insert((id.to_owned(), None), p);
    }
    let chapters = item
        .media
        .chapters
        .iter()
        .map(|c| AbsChapter {
            title: c.title.clone(),
            start: whole(c.start),
            end: whole(c.end),
        })
        .collect();
    Ok(AbsData::Book(Box::new(AbsBookPage {
        book: book_record(&item, &progress, None),
        subtitle: item.media.metadata.subtitle.clone().unwrap_or_default(),
        author_id: item.media.metadata.authors.first().map(|a| a.id.clone()),
        series_id: item.media.metadata.series.first().map(|s| s.id.clone()),
        chapters,
    })))
}

/// A book's bookmarks, from the user's record.
fn bookmarks_page(client: &Client, id: &str) -> Result<AbsData, Error> {
    let me = client.me()?;
    Ok(AbsData::Bookmarks(
        me.bookmarks
            .iter()
            .filter(|b| b.library_item_id == id)
            .map(|b| AbsBookmark {
                time: whole(b.time),
                title: b.title.clone(),
                created: b.created_at,
                waiting: false,
            })
            .collect(),
    ))
}

fn podcast_page(client: &Client, id: &str) -> Result<AbsData, Error> {
    let show = client.item(id)?;
    let progress = progresses(client);
    let mut episodes: Vec<&PodcastEpisode> = show.media.episodes.iter().collect();
    episodes.sort_by_key(|e| std::cmp::Reverse(e.published_at.unwrap_or(0)));
    Ok(AbsData::Episodes(
        episodes
            .into_iter()
            .map(|e| episode_record(&show, e, &progress))
            .collect(),
    ))
}

fn author_page(client: &Client, id: &str) -> Result<AbsData, Error> {
    let author = client.author(id)?;
    let progress = progresses(client);
    Ok(AbsData::Author(AbsAuthorPage {
        series: author
            .series
            .iter()
            .map(|s| AbsSeries {
                id: s.id.clone(),
                name: s.name.clone(),
                books: s.items.len() as u32,
                first_book: first_book(&s.items),
                seconds: whole(s.items.iter().map(LibraryItem::duration).sum()),
            })
            .collect(),
        books: books_of(&author.library_items, &progress, None),
    }))
}

/// An omitted series limit can become LIMIT 0. Each result includes all of
/// its books, so retain only the display records between requests.
fn series_pages<T, R>(
    limit: u32,
    mut fetch: impl FnMut(Paging) -> Result<reborn_platform::audiobookshelf::Page<T>, Error>,
    record: impl Fn(&T) -> R,
) -> Result<Vec<R>, Error> {
    let mut rows = Vec::new();
    for index in 0.. {
        let page = fetch(Paging {
            limit: Some(limit),
            page: Some(index),
            descending: false,
        })?;
        let count = page.results.len();
        if (index > 0 && page.page != index) || (count == 0 && rows.len() < page.total as usize) {
            return Err(Error::BadResponse(
                "Incomplete series results. Try again.".into(),
            ));
        }
        rows.extend(page.results.iter().map(&record));
        if page.total > 0 {
            if rows.len() >= page.total as usize {
                break;
            }
        } else if count < limit as usize {
            break;
        }
    }
    Ok(rows)
}

fn series_page(client: &Client, library: &str, id: &str) -> Result<AbsData, Error> {
    let progress = progresses(client);
    let mut books = series_pages(
        ABS_BATCH,
        |paging| {
            client.items(
                library,
                &ItemsQuery {
                    paging,
                    filter: Some(Filter::Series(id.to_owned())),
                    ..ItemsQuery::default()
                },
            )
        },
        |item| book_record(item, &progress, Some(id)),
    )?;
    in_series_order(&mut books);
    Ok(AbsData::Books(books))
}

fn narrator_page(client: &Client, library: &str, name: &str) -> Result<AbsData, Error> {
    let query = ItemsQuery {
        sort: Some(ItemSort::Title),
        filter: Some(Filter::Narrator(name.to_owned())),
        ..ItemsQuery::default()
    };
    let page = client.items(library, &query)?;
    Ok(AbsData::Books(books_of(
        &page.results,
        &progresses(client),
        None,
    )))
}

fn group_record(id: &str, name: &str, items: &[LibraryItem]) -> AbsGroup {
    AbsGroup {
        id: id.to_owned(),
        name: name.to_owned(),
        books: items.len() as u32,
        seconds: whole(items.iter().map(LibraryItem::duration).sum()),
        members: items.iter().map(|b| b.id.clone()).collect(),
    }
}

fn search_page(client: &Client, library: &str, query: &str) -> Result<AbsData, Error> {
    if query.trim().is_empty() {
        return Ok(AbsData::Found(AbsFound::default()));
    }
    let found = client.search(library, query, SEARCH_LIMIT)?;
    let progress = progresses(client);
    let shows: HashMap<&str, &LibraryItem> = found
        .podcast
        .iter()
        .map(|s| (s.library_item.id.as_str(), &s.library_item))
        .collect();
    Ok(AbsData::Found(AbsFound {
        books: found_books(&found.book, &progress),
        podcasts: found_books(&found.podcast, &progress),
        authors: found
            .authors
            .iter()
            .map(|a| AbsAuthor {
                id: a.id.clone(),
                name: a.name.clone(),
                books: a.num_books.unwrap_or(0),
            })
            .collect(),
        series: found.series.iter().map(series_record).collect(),
        narrators: found
            .narrators
            .iter()
            .map(|n| AbsName {
                name: n.name.clone(),
                books: n.num_books.or(n.num_items).unwrap_or(0),
            })
            .collect(),
        episodes: found
            .episodes
            .iter()
            .filter_map(|e| {
                let show = shows.get(e.library_item.id.as_str()).copied()?;
                Some(episode_record(
                    show,
                    e.library_item.recent_episode.as_ref()?,
                    &progress,
                ))
            })
            .chain(
                found
                    .episodes
                    .iter()
                    .filter(|e| !shows.contains_key(e.library_item.id.as_str()))
                    .filter_map(|e| {
                        let item = &e.library_item;
                        Some(episode_record(
                            item,
                            item.recent_episode.as_ref()?,
                            &progress,
                        ))
                    }),
            )
            .collect(),
    }))
}

/// Read one page of a library.
fn read_page(client: &Client, library: &str, read: &AbsRead) -> Result<AbsDelivered, Error> {
    Ok(match read {
        AbsRead::Books { sort, offset, .. } => {
            batch(client, library, read, *offset, sort_of(*sort), false)?
        }
        AbsRead::Podcasts { offset } => batch(
            client,
            library,
            read,
            *offset,
            (ItemSort::Title, false),
            true,
        )?,
        other => whole_page(
            read,
            match other {
                // Read from the player, never from the server.
                AbsRead::Downloaded => AbsData::Books(Vec::new()),
                AbsRead::Shelf(id) => {
                    let shelf = client.personalized_shelf(library, id)?;
                    shelf_data(shelf.as_ref(), &progresses(client))
                }
                AbsRead::Authors => {
                    let page =
                        client.authors(library, Paging::default(), Some(AuthorSort::Name))?;
                    AbsData::Authors(
                        page.results
                            .iter()
                            .map(|a| AbsAuthor {
                                id: a.id.clone(),
                                name: a.name.clone(),
                                books: a.num_books.unwrap_or(0),
                            })
                            .collect(),
                    )
                }
                AbsRead::Narrators => {
                    let mut names: Vec<AbsName> = client
                        .narrators(library)?
                        .iter()
                        .map(|n| AbsName {
                            name: n.name.clone(),
                            books: n.num_books.unwrap_or(0),
                        })
                        .collect();
                    names.sort_by_key(|n| n.name.to_lowercase());
                    AbsData::Narrators(names)
                }
                AbsRead::SeriesList => AbsData::Series(series_pages(
                    25,
                    |paging| client.series(library, paging, Some(SeriesSort::Name), None),
                    series_record,
                )?),
                AbsRead::Collections => {
                    let page = client.collections(library, Paging::default())?;
                    AbsData::Groups(
                        page.results
                            .iter()
                            .map(|c| group_record(&c.id, &c.name, &c.books))
                            .collect(),
                    )
                }
                AbsRead::Playlists => AbsData::Groups(
                    client
                        .playlists(library)?
                        .iter()
                        .map(|p| {
                            // A playlist of episodes is for the podcast pages, a later step.
                            let books: Vec<LibraryItem> = p
                                .items
                                .iter()
                                .filter(|i| i.episode_id.is_none())
                                .map(|i| i.library_item.clone())
                                .collect();
                            group_record(&p.id, &p.name, &books)
                        })
                        .collect(),
                ),
                AbsRead::Episodes => {
                    let recent = client.recent_episodes(library, EPISODES, 0)?;
                    let progress = progresses(client);
                    AbsData::Episodes(
                        recent
                            .episodes
                            .iter()
                            .map(|r| AbsEpisode {
                                id: r.episode.id.clone(),
                                show_id: r.episode.library_item_id.clone().unwrap_or_default(),
                                title: r.episode.title.clone(),
                                show: r.podcast.metadata.title.clone(),
                                seconds: whole(r.episode.length()),
                                published: r.episode.published_at.map(|ms| ms / 1000),
                                progress: r
                                    .episode
                                    .library_item_id
                                    .clone()
                                    .and_then(|item| {
                                        progress.get(&(item, Some(r.episode.id.clone())))
                                    })
                                    .map(progress_record),
                            })
                            .collect(),
                    )
                }
                AbsRead::Author(id) => author_page(client, id)?,
                AbsRead::Narrator(name) => narrator_page(client, library, name)?,
                AbsRead::Series(id) => series_page(client, library, id)?,
                AbsRead::Collection(id) => {
                    let progress = progresses(client);
                    AbsData::Books(books_of(&client.collection(id)?.books, &progress, None))
                }
                AbsRead::Playlist(id) => {
                    let progress = progresses(client);
                    let playlist = client.playlist(id)?;
                    // Episodes in a playlist belong to a later step; the books are listed.
                    let books: Vec<LibraryItem> = playlist
                        .items
                        .into_iter()
                        .filter(|i| i.episode_id.is_none())
                        .map(|i| i.library_item)
                        .collect();
                    AbsData::Books(books_of(&books, &progress, None))
                }
                AbsRead::Podcast(id) => podcast_page(client, id)?,
                AbsRead::Book(id) => book_page(client, id)?,
                AbsRead::Bookmarks(id) => bookmarks_page(client, id)?,
                AbsRead::Stats => crate::audiobookshelf_stats::stats_page(client)?,
                AbsRead::Search(query) => search_page(client, library, query)?,
                AbsRead::Books { .. } | AbsRead::Podcasts { .. } => AbsData::Books(Vec::new()),
            },
        ),
    })
}

// ------------------------------------------------------------------ runtime

impl crate::audiobookshelf::Audiobookshelf {
    /// The file of a cover a screen wants; `None` until it is on disk (the screen asks again).
    pub(crate) fn cover(
        &mut self,
        online: bool,
        cache: &Path,
        thumb: u64,
        what: &str,
    ) -> Option<PathBuf> {
        let credentials = self.state.credentials.clone().filter(|_| online);
        self.browser.cover(credentials, cache, thumb, what)
    }
}

impl Runtime {
    /// The libraries the browse pages show, from the account.
    pub(crate) fn audiobookshelf_libraries(&mut self) {
        let libraries: Vec<AbsLibrary> = self
            .audiobookshelf
            .state
            .visible_libraries()
            .into_iter()
            .map(|l| AbsLibrary {
                id: l.id.clone(),
                name: l.name.clone(),
                podcasts: l.podcasts,
            })
            .collect();
        if self.ui.abs.libraries() != libraries.as_slice() {
            self.ui.abs.set_libraries(libraries);
            self.dirty.mark_render();
        }
    }

    pub(crate) fn abs_send(&mut self, call: Call) -> Result<(), String> {
        let credentials = self
            .audiobookshelf
            .state
            .credentials
            .clone()
            .ok_or("Sign in first")?;
        let online = self.abs_online();
        self.audiobookshelf.browser.set_online(online);
        if !online
            && !matches!(
                &call,
                Call::Browse { read, .. }
                    if catalog::supported(read) || listening::is(read)
                        || offline::group_list(read).is_some()
            )
        {
            return Err(crate::audiobookshelf::OFFLINE.into());
        }
        if self.audiobookshelf.browser.send(credentials, call) {
            Ok(())
        } else {
            Err(crate::audiobookshelf::NO_WORKER.into())
        }
    }

    /// A browse page asks for a read.
    pub(crate) fn abs_refresh_groups(&mut self) {
        if self.abs_online() {
            if let Some(library) = self.ui.abs.library().map(|l| l.id.clone()) {
                self.audiobookshelf_browse(library.clone(), AbsRead::Playlists);
                self.audiobookshelf_browse(library, AbsRead::Collections);
            }
        }
    }

    pub(crate) fn audiobookshelf_browse(&mut self, library: String, read: AbsRead) {
        // Downloaded books read from the player; so does a book's page when the server is out
        // of reach.
        if self.abs_reads_local(&read) && self.abs_read_local(&read) {
            return;
        }
        if let AbsRead::Book(id) = &read {
            // Open saved chapters immediately while refreshing the server details.
            self.abs_deliver_local_page(id);
        }
        if (!self.abs_online() || offline::local(&read)) && self.abs_offline_page(&library, &read) {
            return;
        }
        if let AbsRead::Bookmarks(item) = &read {
            let rows = self.audiobookshelf.bookmarks.saved(item);
            if !rows.is_empty() || !self.abs_online() {
                self.ui
                    .abs
                    .apply(whole_page(&read, AbsData::Bookmarks(rows)));
            }
            if !self.abs_online() {
                self.ui.abs.refresh_on_connect(&read);
                return;
            }
        }
        let downloaded = if !self.abs_online() && offline::group_list(&read).is_some() {
            self.abs_saved_rows(&library)
        } else if listening::is(&read) {
            if self.abs_online() {
                // Do not queue the first paint behind catalog sync or other server requests.
                if self
                    .audiobookshelf
                    .browser
                    .listening
                    .as_ref()
                    .is_some_and(|(id, _)| id == &library)
                {
                    self.abs_render_listening(&library);
                    if self
                        .audiobookshelf
                        .browser
                        .warm
                        .recent(&library, Instant::now())
                    {
                        return;
                    }
                }
                self.abs_listening_downloads(&library).collect()
            } else {
                self.abs_render_listening(&library);
                Vec::new()
            }
        } else {
            Vec::new()
        };
        let call = Call::Browse {
            downloaded,
            library,
            read: read.clone(),
        };
        if let Err(why) = self.abs_send(call) {
            self.ui.abs.fail(&read, why);
        }
    }

    /// Mark a book finished or not (the pages already say so), or take one off Continue
    /// Listening.
    pub(crate) fn audiobookshelf_progress(&mut self, call: Call) -> Result<(), String> {
        self.abs_manual(call)
    }

    pub(crate) fn abs_show(&mut self, mut page: AbsDelivered) {
        let visible = self
            .ui
            .abs_read(&self.model)
            .is_some_and(|r| r.key() == page.read.key());
        if visible && self.audiobookshelf.browser.selection.is_none() {
            self.audiobookshelf.browser.selection = self.ui.service_selection(&self.model);
        }
        page.data.visit_books(&mut |book| {
            if let Some(place) = self
                .abs_play
                .progress
                .get(&book.id)
                .filter(|p| p.updated_ms > book.progress.as_ref().map_or(0, |p| p.updated_ms))
            {
                let p = book.progress.get_or_insert_with(|| AbsProgress {
                    hidden: true,
                    ..Default::default()
                });
                p.seconds = whole(place.seconds);
                p.percent = if place.finished {
                    100
                } else {
                    (place.seconds * 100. / f64::from(book.seconds.max(1)))
                        .round()
                        .clamp(0., 100.) as u8
                };
                p.finished = place.finished;
                p.updated_ms = place.updated_ms;
            }
            self.audiobookshelf.bookmarks.apply(book);
        });
        self.ui.abs.apply(page);
        if visible {
            self.ui.restore_service_selection(
                &mut self.model,
                &mut self.audiobookshelf.browser.selection,
            );
        }
    }

    pub(crate) fn abs_invalidate_offline(&mut self) {
        self.audiobookshelf
            .browser
            .pending
            .newest
            .retain(|key, _| !matches!(key, Key::Browse(..)));
        if self.ui.abs_read(&self.model).is_some() {
            if let Some(anchor) = self.ui.service_selection(&self.model) {
                self.audiobookshelf.browser.selection = Some(anchor);
            }
        }
        self.ui.abs.invalidate_pages();
        self.dirty.mark_render();
    }

    /// Answers from the browse worker.
    pub(crate) fn audiobookshelf_browse_tick(&mut self) {
        self.abs_warm_listening();
        self.abs_retry_visible();
        if self.ui.online() && self.audiobookshelf.availability.due() {
            if let Some(c) = self.audiobookshelf.state.credentials.clone() {
                self.audiobookshelf.browser.send(c, Call::Probe);
            }
        }
        let offline = !self.abs_online();
        if self.audiobookshelf.browser.showing_offline != offline {
            self.audiobookshelf.browser.showing_offline = offline;
            if offline {
                self.audiobookshelf.browser.warm.fresh = None;
                self.audiobookshelf.browser.retry = Default::default();
                self.abs_invalidate_offline();
            }
        }
        self.audiobookshelf.browser.set_online(self.abs_online());
        while let Ok(refresh) = self.audiobookshelf.browser.refreshed.try_recv() {
            self.abs_keep_refresh(Some(refresh));
        }
        let replies: Vec<Reply> = self.audiobookshelf.browser.replies.try_iter().collect();
        for reply in replies {
            let Reply {
                failed_endpoint,
                sequence,
                key,
                refresh,
                result,
            } = reply;
            if let Key::Cover(thumb) = &key {
                self.audiobookshelf.browser.fetching.remove(thumb);
            }
            if let Ok(Answer::Preview(page)) = result {
                let Key::Browse(library, _) = &key else {
                    continue;
                };
                if self.audiobookshelf.browser.pending.newest.get(&key) == Some(&sequence) {
                    self.abs_listening_received(library, page);
                }
                continue;
            }
            if !self.audiobookshelf.browser.pending.accept(&key, sequence) {
                continue;
            }
            self.abs_keep_refresh(refresh);
            if let Key::Browse(library, _) = &key {
                if self.ui.abs.library().is_none_or(|l| l.id != *library) {
                    continue;
                }
            }
            self.abs_observe_reply(&key, sequence, &result, failed_endpoint);
            match (key, result) {
                (Key::Browse(library, read), Ok(Answer::Browsed(mut delivered))) => {
                    if listening::is(&read) {
                        self.audiobookshelf.browser.warm.fresh =
                            Some((library.clone(), Instant::now()));
                        self.abs_listening_received(&library, delivered);
                        continue;
                    }
                    self.abs_bookmarks_merge(&mut delivered);
                    let next = catalog::prefetch(&delivered);
                    self.abs_show(delivered);
                    if !self.abs_online() && offline::group_list(&read).is_some() {
                        self.ui.abs.refresh_on_connect(&read);
                    }
                    // Keep filling the open list without requiring another wheel event.
                    // Leaving the page returns the remaining sync to the idle worker.
                    if let Some(next) = next.filter(|_| {
                        self.ui.abs.library().is_some_and(|l| l.id == library)
                            && self.ui.abs_read(&self.model) == Some(read.at(0))
                    }) {
                        self.ui.abs.asking(&next);
                        self.audiobookshelf_browse(library, next);
                    }
                }
                (Key::Browse(_, read), Ok(Answer::Saved(page))) => {
                    self.abs_show(page);
                    if !offline::local(&read) {
                        self.ui.abs.refresh_on_connect(&read);
                    }
                }
                (Key::Browse(library, read), Ok(Answer::LocalShelf(page))) => {
                    if self.ui.abs.library().is_some_and(|l| l.id == library) {
                        self.abs_listening_received(&library, page);
                        // Wi-Fi may already have returned while the worker was busy.
                        self.ui.abs.refresh_on_connect(&read);
                    }
                }
                (Key::Browse(_, read), Ok(Answer::Offline)) => {
                    self.ui
                        .abs
                        .fail(&read, crate::audiobookshelf::OFFLINE.into());
                }
                (Key::Browse(_, read), Err(error)) => {
                    if listening::is(&read) && !self.abs_online() {
                        self.abs_update_listening();
                    } else {
                        // Only replace an empty page or show an error on a failed next batch.
                        let cached = self
                            .ui
                            .abs
                            .entry(&read.key())
                            .is_some_and(|e| e.data.is_some());
                        if (read.offset() != 0 || !cached) && !self.abs_read_local(&read) {
                            self.ui.abs.fail(&read, error.to_string());
                        }
                    }
                }
                // The next frame asks again and finds the file.
                (Key::Cover(_), Ok(Answer::Cover(true))) => {}
                (
                    Key::Finish(_) | Key::Hide(_) | Key::Bookmark(_, _) | Key::BookmarkAdd(_, _),
                    result,
                ) => {
                    self.abs_change_reply(result.map(|a| matches!(a, Answer::Superseded)));
                }
                (Key::Cover(thumb), _) => {
                    self.audiobookshelf.browser.retries.defer(thumb);
                    self.ui.mark_cover_missing(thumb);
                }
                (Key::List(_), Ok(_)) => self.abs_refresh_groups(),
                (Key::List(_), Err(error)) => {
                    self.ui.flash(error.to_string());
                }
                _ => {}
            }
            self.dirty.mark_render();
        }
    }

    /// Tokens a call refreshed are saved, for the account that is still signed in.
    pub(crate) fn audiobookshelf_keep_tokens(&mut self, credentials: Credentials) {
        let a = &mut self.audiobookshelf;
        let Some(now) = a.state.credentials.as_mut() else {
            return;
        };
        if now.user_id == credentials.user_id
            && now.url == credentials.url
            && (now.access != credentials.access || now.refresh != credentials.refresh)
        {
            now.access = credentials.access;
            now.refresh = credentials.refresh;
            let _ = a.state.save(&a.path);
        }
    }

    pub(crate) fn abs_keep_refresh(&mut self, refreshed: Option<(String, Credentials)>) {
        if let Some((before, credentials)) = refreshed {
            if self
                .audiobookshelf
                .state
                .credentials
                .as_ref()
                .is_some_and(|c| c.access == before)
            {
                self.audiobookshelf_keep_tokens(credentials);
            }
        }
    }

    /// The covers go with the account.
    pub(crate) fn audiobookshelf_forget_covers(&mut self) {
        self.invalidate_artwork();
        self.audiobookshelf.browser.forget();
        self.audiobookshelf.browser.settled.clear();
        self.audiobookshelf.browser.retries.clear();
        let _ = std::fs::remove_dir_all(self.root.join("cache").join(COVER_DIR));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn book(title: &str, sequence: &str) -> AbsBook {
        AbsBook {
            title: title.into(),
            sequence: sequence.into(),
            ..AbsBook::default()
        }
    }

    #[test]
    fn the_series_index_requests_a_positive_limit_and_reads_all_pages() {
        let mut requests = Vec::new();
        let rows = series_pages(
            2,
            |paging| {
                requests.push((paging.limit, paging.page));
                let reply = match paging.page {
                    Some(0) => {
                        r#"{"results":[{"id":"a","name":"Alpha",
                    "books":[{"id":"first"},{"id":"second"}]},
                    {"id":"b","name":"Bravo"}],"total":3,"limit":"2","page":"0"}"#
                    }
                    Some(1) => {
                        r#"{"results":[{"id":"c","name":"Cradle"}],
                    "total":3,"limit":"2","page":"1"}"#
                    }
                    _ => panic!("unexpected page"),
                };
                Ok(serde_json::from_str(reply).unwrap())
            },
            series_record,
        )
        .unwrap();
        assert_eq!(requests, [(Some(2), Some(0)), (Some(2), Some(1))]);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].books, 2);
        assert_eq!(rows[0].first_book.as_deref(), Some("first"));
        assert_eq!(rows[1].first_book, None);
        assert_eq!(rows[2].name, "Cradle");
    }

    #[test]
    fn a_missing_series_page_is_not_a_complete_empty_catalog() {
        let fetch = |_| {
            Ok(reborn_platform::audiobookshelf::Page {
                total: 7,
                ..Default::default()
            })
        };
        assert!(series_pages(25, fetch, series_record).is_err());
    }

    #[test]
    fn a_series_reads_in_the_order_of_its_numbers_then_its_text() {
        let mut books = vec![
            book("Ten", "10"),
            book("Extra", "Bonus"),
            book("Two and a half", "2.5"),
            book("Two", "2"),
            book("Loose", ""),
        ];
        in_series_order(&mut books);
        let titles: Vec<&str> = books.iter().map(|b| b.title.as_str()).collect();
        assert_eq!(titles, ["Two", "Two and a half", "Ten", "Extra", "Loose"]);
    }

    #[test]
    fn covers_are_asked_for_by_item_or_author() {
        assert!(cover_path("item:li_1").is_some_and(|p| p.contains("li_1")));
        assert!(cover_path("author:au_1").is_some_and(|p| p.contains("au_1")));
        assert_eq!(cover_path("other:x"), None);
        assert_eq!(cover_path("nothing"), None);
    }

    #[test]
    fn lengths_round_to_whole_seconds_and_never_wrap() {
        assert_eq!(whole(59.6), 60);
        assert_eq!(whole(-3.), 0);
        assert_eq!(whole(f64::NAN), 0);
        assert_eq!(whole(1e20), u32::MAX);
    }

    #[test]
    fn progress_reads_as_a_percent_and_finished_as_all() {
        let begun = MediaProgress {
            id: "mp".into(),
            progress: 0.456,
            current_time: 100.4,
            ..MediaProgress::default()
        };
        let record = progress_record(&begun);
        assert_eq!((record.percent, record.seconds), (46, 100));
        let done = MediaProgress {
            is_finished: true,
            progress: 0.5,
            ..MediaProgress::default()
        };
        assert_eq!(progress_record(&done).percent, 100);
    }
}
