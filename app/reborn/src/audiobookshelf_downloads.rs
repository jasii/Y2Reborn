//! Audiobookshelf books on the player: the download worker and what it says, the Downloaded
//! list and the book pages read from the player's own record (they work without Wi-Fi), the
//! book's folder as the library knows it, and the start of a downloaded book.
//!
//! A downloaded book plays through the library like any book in the Audiobooks folder; the
//! manifest (`reborn_platform::audiobookshelf_sync`) ties its folder to the server's item, so
//! what is heard goes back to the right book (`audiobookshelf_local`).
use crate::*;
use reborn_core::audiobookshelf_episode::is_episode;
use reborn_core::audiobookshelf_play as play;
use reborn_core::{books, AbsRead, BookStart};
use reborn_platform::audiobookshelf::Client;
use reborn_platform::audiobookshelf_account::Location;
use reborn_platform::audiobookshelf_sync::{
    self as sync, Command, Config, Downloaded, Event, Handle, Job, Phase,
};
use reborn_ui::audiobookshelf_browse::{
    AbsBook, AbsBookPage, AbsChapter, AbsData, AbsDelivered, AbsDownloads, AbsProgress,
};

/// What the worker is set up with: a change sets it up again (a refreshed token does not).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Setup {
    url: String,
    alt_url: Option<String>,
    /// Typed addresses and headers (a change sets the worker up again).
    net: reborn_platform::endpoints::Endpoints,
    user_id: String,
    root: PathBuf,
}

pub(crate) struct Downloads {
    handle: Option<Handle>,
    setup: Option<Setup>,
    library: Option<String>,
    primed: Option<(String, bool)>,
    client: Option<(Client, reborn_platform::audiobookshelf::Credentials)>,
    /// Every book of the manifest (whole or not).
    books: Vec<Downloaded>,
    /// The ids of the jobs waiting or running.
    queue: Vec<String>,
    status: sync::Status,
}

impl Downloads {
    pub(crate) fn start() -> Downloads {
        Downloads {
            handle: Handle::spawn(),
            setup: None,
            library: None,
            primed: None,
            client: None,
            books: Vec::new(),
            queue: Vec::new(),
            status: sync::Status::default(),
        }
    }

    /// Every book of the manifest (whole or not).
    pub(crate) fn books(&self) -> &[Downloaded] {
        &self.books
    }

    pub(crate) fn whole(&self, item: &str) -> Option<&Downloaded> {
        self.books
            .iter()
            .find(|d| d.item == item && d.book.complete)
    }
}

/// Whole seconds of a length.
fn seconds(value: f64) -> u32 {
    if value.is_finite() && value > 0. {
        value.round().min(f64::from(u32::MAX)) as u32
    } else {
        0
    }
}

/// The cover of a downloaded book, from its folder: it shows without Wi-Fi.
pub(crate) fn local_cover(what: &str) -> Option<PathBuf> {
    let id = what.strip_prefix("item:")?;
    let file = sync::folder_of(id)?.join(sync::COVER_FILE);
    file.is_file().then_some(file)
}

impl Runtime {
    pub(crate) fn defer_abs_retries(&self, defer: bool) {
        if let Some(worker) = &self.audiobookshelf.downloads.handle {
            worker.defer_retries(defer);
        }
    }

    // ------------------------------------------------------------ the worker

    /// A download runs or waits: Wi-Fi and the player stay awake for it.
    pub(crate) fn abs_downloading(&self) -> bool {
        self.audiobookshelf
            .downloads
            .handle
            .as_ref()
            .is_some_and(Handle::active)
    }

    /// The storage new books go to: the one the setting names, or Internal Storage when that
    /// card is not there (the books on it stay known).
    fn abs_download_root(&self) -> PathBuf {
        let settings = &self.audiobookshelf.state.settings;
        let sd = self
            .model
            .sources
            .iter()
            .find(|s| s.online && matches!(s.kind, reborn_core::MediaSource::SdCard(_)));
        match (settings.download_location, sd) {
            (Location::Sd, Some(card)) => card.root.clone(),
            _ => self.model.settings.music_directory.clone(),
        }
    }

    /// Once per tick: the worker follows the account and the location, then its news.
    pub(crate) fn abs_downloads_tick(&mut self) {
        self.abs_downloads_configure();
        let online = self.abs_online();
        if let Some(library) = self.ui.abs.library().filter(|l| !l.podcasts) {
            let downloads = &mut self.audiobookshelf.downloads;
            if downloads
                .primed
                .as_ref()
                .is_none_or(|(id, was)| id != &library.id || *was != online)
                && downloads
                    .books
                    .iter()
                    .any(|d| d.book.complete && d.book.library_id == library.id)
            {
                let id = library.id.clone();
                downloads.primed = Some((id.clone(), online));
                self.audiobookshelf_browse(
                    id,
                    AbsRead::Shelf(reborn_ui::audiobookshelf_browse::CONTINUE_LISTENING.into()),
                );
                if online {
                    self.abs_refresh_groups();
                }
            }
        }
        let Some(handle) = &self.audiobookshelf.downloads.handle else {
            return;
        };
        let events: Vec<Event> = handle.events.try_iter().collect();
        self.ui.abs.playing_download = self.abs_local_item();
        let library = self.ui.abs.library().map(|l| l.id.as_str());
        if self.audiobookshelf.downloads.library.as_deref() != library {
            self.audiobookshelf.downloads.library = library.map(str::to_owned);
            self.abs_deliver_downloaded();
        } else if events.is_empty() {
            return;
        }
        let mut rescan = false;
        for event in events {
            match event {
                Event::Status(status) => self.audiobookshelf.downloads.status = status,
                Event::Index(books, queue) => {
                    let downloads = &mut self.audiobookshelf.downloads;
                    downloads.books = books;
                    downloads.queue = queue;
                    if !self.abs_online() {
                        self.abs_invalidate_offline();
                    }
                    self.abs_deliver_downloaded();
                    self.abs_update_listening();
                }
                Event::Changed => rescan = true,
                Event::Notice(text) => self.ui.flash(text),
            }
            self.dirty.mark_render();
        }
        if rescan {
            self.navidrome.rescan_wanted = true;
        }
        self.abs_downloads_publish();
    }

    fn abs_downloads_configure(&mut self) {
        // Save token rotation from the download worker, including while it is idle.
        if let Some((client, previous)) = &self.audiobookshelf.downloads.client {
            if let Some(change) = client.refreshed_since(previous.clone()) {
                self.abs_keep_refresh(Some(change));
            }
        }
        let credentials = self.audiobookshelf.state.credentials.clone();
        let now = credentials.as_ref().map(|c| Setup {
            url: c.url.clone(),
            alt_url: c.alt_url.clone(),
            net: c.net.clone(),
            user_id: c.user_id.clone(),
            root: self.audiobookshelf.storage.media(&self.abs_download_root()),
        });
        if self.audiobookshelf.downloads.setup == now {
            if let Some(((client, previous), current)) = self
                .audiobookshelf
                .downloads
                .client
                .as_mut()
                .zip(credentials.as_ref())
            {
                if current.access != previous.access || current.refresh != previous.refresh {
                    client.adopt_tokens(current);
                    previous.clone_from(current);
                }
            }
            return;
        }
        self.audiobookshelf.downloads.client = None;
        let config = credentials
            .as_ref()
            .zip(now.as_ref())
            .and_then(|(c, setup)| {
                let client = Client::from_credentials(c).ok()?;
                self.audiobookshelf.downloads.client = Some((client.clone(), c.clone()));
                Some(Box::new(Config {
                    client,
                    root: setup.root.clone(),
                    manifest: self.audiobookshelf.storage.root.join(sync::MANIFEST),
                }))
            });
        let downloads = &mut self.audiobookshelf.downloads;
        if config.is_none() {
            downloads.books.clear();
            downloads.queue.clear();
            downloads.status = sync::Status::default();
        }
        if let Some(handle) = &downloads.handle {
            handle.send(Command::Configure(config));
        }
        downloads.setup = now;
    }

    /// What the pages say of the downloads.
    fn abs_downloads_publish(&mut self) {
        let downloads = &self.audiobookshelf.downloads;
        let status = &downloads.status;
        let view = AbsDownloads {
            ids: downloads
                .books
                .iter()
                .filter(|d| d.book.complete)
                .map(|d| d.item.clone())
                .collect(),
            queue: downloads.queue.clone(),
            running: matches!(status.phase, Phase::Downloading)
                .then(|| (status.item.clone(), status.percent())),
            line: status.line(),
        };
        if self.ui.abs.set_downloads(view) {
            self.dirty.mark_render();
        }
    }

    // -------------------------------------------------------------- requests

    pub(crate) fn abs_downloads_handle(&self) -> Result<&Handle, String> {
        self.audiobookshelf
            .downloads
            .handle
            .as_ref()
            .ok_or_else(|| "The download worker isn't running".to_owned())
    }

    /// Every item whole on the player or queued for download.
    pub(crate) fn abs_held(&self) -> std::collections::HashSet<String> {
        let downloads = &self.audiobookshelf.downloads;
        let whole = downloads.books.iter().filter(|d| d.book.complete);
        whole
            .map(|d| d.item.clone())
            .chain(downloads.queue.iter().cloned())
            .collect()
    }

    /// Queue episodes for download and take others off the player, for the automatic download.
    /// Whether the worker took it all.
    pub(crate) fn abs_auto_send(&mut self, jobs: Vec<Job>, remove: &[String]) -> bool {
        let Ok(handle) = self.abs_downloads_handle() else {
            return false;
        };
        let wake = !jobs.is_empty();
        let mut sent = jobs.is_empty() || handle.send(Command::Enqueue(jobs));
        for item in remove {
            sent &= handle.send(Command::Remove(item.clone()));
        }
        if wake {
            // A radio the idle power-down switched off comes back for the download.
            self.wifi_idle_restore();
        }
        sent
    }

    /// Download a book to the player.
    pub(crate) fn abs_download(&mut self, item: String, title: String) -> Result<(), String> {
        self.abs_podcasts_claim(&item);
        if self.audiobookshelf.state.credentials.is_none() {
            return Err("Sign in to Audiobookshelf first".into());
        }
        let wants_card = self.audiobookshelf.state.settings.download_location == Location::Sd;
        if wants_card && self.abs_download_root() == self.model.settings.music_directory {
            return Err("Insert the SD card to download there".into());
        }
        if self.audiobookshelf.downloads.whole(&item).is_some() {
            return Err("This book is on the player already".into());
        }
        let said = if title.is_empty() {
            "Downloading the book".to_owned()
        } else {
            format!("Downloading {title}")
        };
        if !self
            .abs_downloads_handle()?
            .send(Command::Enqueue(vec![Job {
                item: item.clone(),
                title,
            }]))
        {
            return Err("The download worker isn't running".into());
        }
        // A radio the idle power-down switched off comes back for the download.
        self.wifi_idle_restore();
        if self.abs_online() && !is_episode(&item) {
            if let Some(library) = self.ui.abs.library().map(|l| l.id.clone()) {
                self.audiobookshelf_browse(library, AbsRead::Bookmarks(item));
                self.abs_refresh_groups();
            }
        }
        self.ui.flash(said);
        Ok(())
    }

    /// Take a downloaded book off the player, or drop its download.
    pub(crate) fn abs_remove_download(&mut self, item: String) -> Result<(), String> {
        let playing = self
            .model
            .book
            .as_ref()
            .and_then(|b| b.parts.first())
            .and_then(|p| sync::item_of_file(p));
        if playing.as_deref() == Some(item.as_str()) {
            return Err("Stop this book before removing its download".into());
        }
        let running = self.audiobookshelf.downloads.status.item == item;
        let handle = self.abs_downloads_handle()?;
        if !handle.send(Command::Remove(item)) {
            return Err("The download worker isn't running".into());
        }
        if running {
            handle.abort();
        }
        self.ui.flash("Removed from this player");
        Ok(())
    }

    pub(crate) fn abs_cancel_downloads(&mut self) -> Result<(), String> {
        let handle = self.abs_downloads_handle()?;
        if !handle.send(Command::CancelAll) {
            return Err("The download worker isn't running".into());
        }
        handle.abort();
        self.ui.flash("Downloads cancelled");
        Ok(())
    }

    /// A book ended: the next ones of its series or playlist come to the player when the
    /// setting asks for them.
    pub(crate) fn abs_keep_next(&mut self, item: &str) {
        let count = usize::from(self.audiobookshelf.state.settings.keep_next);
        if count == 0 || is_episode(item) {
            return;
        }
        if let Ok(handle) = self.abs_downloads_handle() {
            handle.send(Command::KeepNext {
                item: item.to_owned(),
                count,
            });
        }
    }

    // --------------------------------------------------- pages from the player

    pub(crate) fn abs_book_of(&self, d: &Downloaded) -> AbsBook {
        let book = &d.book;
        let progress = self.abs_play.progress.get(&d.item).map(|p| {
            let percent = if p.finished {
                100
            } else if book.seconds > 0. {
                (p.seconds / book.seconds * 100.).round().clamp(0., 100.) as u8
            } else {
                0
            };
            AbsProgress {
                // No server id offline, and nothing to take off Continue Listening.
                id: String::new(),
                percent,
                seconds: seconds(p.seconds),
                finished: p.finished,
                hidden: true,
                updated_ms: p.updated_ms,
            }
        });
        AbsBook {
            id: d.item.clone(),
            title: book.title.clone(),
            author: book.author.clone(),
            author_id: book.author_id.clone(),
            series_id: book.series_id.clone(),
            narrator: book.narrator.clone(),
            series: book.series.clone(),
            sequence: book.sequence.clone(),
            seconds: seconds(book.seconds),
            progress,
            downloaded: true,
            ..AbsBook::default()
        }
    }

    /// The Downloaded list: the books whole on the player, by author and title.
    fn abs_downloaded_books(&self) -> Vec<AbsBook> {
        let mut list: Vec<AbsBook> = self
            .audiobookshelf
            .downloads
            .books
            .iter()
            .filter(|d| {
                d.book.complete
                    && !is_episode(&d.item)
                    && self
                        .ui
                        .abs
                        .library()
                        .is_some_and(|l| l.id == d.book.library_id)
            })
            .map(|d| self.abs_listening_place(self.abs_book_of(d), &d.book.library_id))
            .collect();
        list.sort_by_key(|b| (b.author.to_lowercase(), b.title.to_lowercase()));
        list
    }

    /// Give the Downloaded page its books.
    pub(crate) fn abs_deliver_downloaded(&mut self) {
        if let Some(library) = self.ui.abs.library().filter(|l| l.podcasts) {
            let mut episodes: Vec<_> = self
                .audiobookshelf
                .downloads
                .books
                .iter()
                .filter(|d| d.book.complete && d.book.library_id == library.id)
                .filter_map(|d| {
                    let (show, id) = reborn_core::audiobookshelf_episode::split_item(&d.item);
                    let id = id?;
                    let mut book = self.abs_book_of(d);
                    self.audiobookshelf.bookmarks.apply(&mut book);
                    Some(reborn_ui::audiobookshelf_browse::AbsEpisode {
                        id: id.into(),
                        show_id: show.into(),
                        show: book.author,
                        title: book.title,
                        seconds: book.seconds,
                        published: None,
                        progress: book.progress,
                    })
                })
                .collect();
            episodes.sort_by_cached_key(|e| (e.show.to_lowercase(), e.title.to_lowercase()));
            self.ui.abs.saved_count = Some(episodes.len());
            self.abs_show(AbsDelivered {
                read: AbsRead::Downloaded,
                next: episodes.len() as u32,
                data: AbsData::Episodes(episodes),
                more: false,
            });
            return;
        }
        let books = self.abs_downloaded_books();
        self.ui.abs.saved_count = Some(books.len());
        let next = books.len() as u32;
        self.abs_show(AbsDelivered {
            read: AbsRead::Downloaded,
            data: AbsData::Books(books),
            more: false,
            next,
        });
    }

    /// A book's page from the player's own record, for a book that is on the player.
    pub(crate) fn abs_deliver_local_page(&mut self, item: &str) -> bool {
        let Some(d) = self.audiobookshelf.downloads.whole(item) else {
            return false;
        };
        let page = AbsBookPage {
            book: self.abs_listening_place(self.abs_book_of(d), &d.book.library_id),
            subtitle: String::new(),
            author_id: Some(crate::audiobookshelf_browse::offline::key(
                &d.book.author_id,
                &d.book.author,
            )),
            series_id: Some(crate::audiobookshelf_browse::offline::key(
                &d.book.series_id,
                &d.book.series,
            )),
            chapters: d
                .book
                .chapters
                .iter()
                .map(|c| AbsChapter {
                    title: c.title.clone(),
                    start: seconds(c.start),
                    end: seconds(c.end),
                })
                .collect(),
        };
        self.abs_show(AbsDelivered {
            read: AbsRead::Book(item.to_owned()),
            data: AbsData::Book(Box::new(page)),
            more: false,
            next: 0,
        });
        true
    }

    // -------------------------------------------------------------- starting

    /// The key the library knows a downloaded book by: the book whose files are in its folder.
    pub(crate) fn abs_local_key(&self, item: &str) -> Option<String> {
        self.audiobookshelf.downloads.whole(item)?;
        let folder = sync::folder_of(item)?;
        let tracks = &self.model.library.tracks;
        books::books(tracks)
            .into_iter()
            .find(|b| {
                b.parts
                    .iter()
                    .any(|&i| tracks[i].path.parent() == Some(folder.as_path()))
            })
            .map(|b| b.key)
    }

    /// Playback can start before the library scanner has published a new book.
    pub(crate) fn abs_start_manifest(
        &mut self,
        item: &str,
        start: BookStart,
    ) -> Result<(), String> {
        let d = self
            .audiobookshelf
            .downloads
            .whole(item)
            .ok_or("Download unavailable")?;
        let book = &d.book;
        let key = format!("download:{item}");
        if self.model.book.as_ref().is_some_and(|b| b.key == key)
            && !matches!(
                self.model.playback,
                PlaybackState::Stopped | PlaybackState::Error
            )
        {
            return self.abs_jump(start);
        }
        let source = self
            .model
            .sources
            .iter()
            .filter(|s| s.online && book.root.starts_with(&s.root))
            .max_by_key(|s| s.root.components().count())
            .map(|s| s.id.clone())
            .unwrap_or_else(|| "internal".into());
        let mut queue = Vec::new();
        let mut lengths = Vec::new();
        let mut titles = Vec::new();
        for (i, file) in book.files.iter().enumerate() {
            let path = book.file_path(i).ok_or("Download unavailable")?;
            let duration_ms = (file.seconds * 1000.) as u64;
            lengths.push(duration_ms);
            titles.push(file.name.clone());
            queue.push(Track {
                source_id: source.clone(),
                filename: file.name.clone(),
                title: book.title.clone(),
                artist: book.author.clone(),
                album: book.title.clone(),
                duration_ms,
                online: true,
                size: file.size,
                path,
                ..Default::default()
            });
        }
        if queue.is_empty() {
            return Err("Download unavailable".into());
        }
        let chapters: Vec<_> = book
            .chapters
            .iter()
            .map(|c| play::AbsChapter {
                title: c.title.clone(),
                start: c.start,
                end: c.end,
            })
            .collect();
        let spans = play::chapter_spans(&lengths, &titles, &chapters);
        let place = match start {
            BookStart::Beginning => (0, 0),
            BookStart::Chapter(n) => spans.get(n).map_or((0, 0), |c| (c.part, c.start_ms)),
            BookStart::At(s) => play::locate(&lengths, u64::from(s) * 1000),
            BookStart::Resume => {
                let p = self.abs_resume_point(d);
                play::locate(
                    &lengths,
                    p.filter(|p| !p.finished)
                        .map_or(0, |p| u64::from(p.seconds) * 1000),
                )
            }
        };
        let listening = books::Listening {
            key,
            title: book.title.clone(),
            author: book.author.clone(),
            parts: queue.iter().map(|t| t.path.clone()).collect(),
            part_ms: lengths,
            chapters: spans,
            speed: self.abs_play.progress.get(item).map_or(1., |p| p.speed),
        };
        self.save_book();
        self.abs_end_session(false);
        self.model.replace_queue(queue, place.0)?;
        self.model.set_source(listening.title.clone(), None);
        self.model.position_ms = place.1;
        self.model.book = Some(listening);
        self.paused_at = None;
        self.load()
    }

    /// Play a downloaded book from its files. A place the server has that is newer than the
    /// player's own (the book was listened to elsewhere) is where it resumes.
    pub(crate) fn abs_start_local(
        &mut self,
        item: &str,
        key: &str,
        start: BookStart,
    ) -> Result<(), String> {
        if self.model.book.as_ref().is_some_and(|b| b.key == key)
            && !matches!(
                self.model.playback,
                PlaybackState::Stopped | PlaybackState::Error
            )
        {
            return self.abs_jump(start);
        }
        let start = if start == BookStart::Resume {
            match self
                .audiobookshelf
                .downloads
                .whole(item)
                .and_then(|d| self.abs_resume_point(d))
            {
                Some(p) if p.finished => BookStart::Beginning,
                Some(p) if p.updated_ms > 0 => BookStart::At(p.seconds),
                _ => start,
            }
        } else {
            start
        };
        self.start_book(key, start)
    }

    // The local shelf may still refer to a previous scan, especially on first boot.
    fn abs_resume_point(&self, d: &Downloaded) -> Option<AbsProgress> {
        let saved = self
            .abs_listening_place(self.abs_book_of(d), &d.book.library_id)
            .progress;
        let visible = self
            .ui
            .abs
            .find_book(&d.item)
            .and_then(|b| b.progress.clone());
        saved
            .into_iter()
            .chain(visible)
            .max_by_key(|p| p.updated_ms)
    }

    /// The server is not there (offline, unreachable): a book on the player reads from the
    /// player.
    pub(crate) fn abs_read_local(&mut self, read: &AbsRead) -> bool {
        match read {
            AbsRead::Downloaded => {
                self.abs_deliver_downloaded();
                true
            }
            AbsRead::Book(id) => {
                let ready = self.abs_deliver_local_page(id);
                if ready && !is_episode(id) && !self.abs_online() {
                    self.ui.abs.refresh_on_connect(read);
                }
                ready
            }
            _ => false,
        }
    }

    /// Whether the player can read this page without the server.
    pub(crate) fn abs_reads_local(&self, read: &AbsRead) -> bool {
        match read {
            AbsRead::Downloaded => true,
            // An episode is no item of the server: its page is the player's own.
            AbsRead::Book(id) => {
                (is_episode(id) || !self.abs_online())
                    && self.audiobookshelf.downloads.whole(id).is_some()
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lengths_round_to_whole_seconds_and_never_wrap() {
        assert_eq!(seconds(59.6), 60);
        assert_eq!(seconds(-3.), 0);
        assert_eq!(seconds(f64::NAN), 0);
        assert_eq!(seconds(1e20), u32::MAX);
    }

    #[test]
    fn only_an_item_cover_comes_from_a_folder() {
        assert_eq!(local_cover("author:au_1"), None);
        assert_eq!(local_cover("nothing"), None);
        assert_eq!(local_cover("item:not-on-the-player"), None);
    }
}
