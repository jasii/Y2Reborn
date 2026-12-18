//! Continue Listening combines a server snapshot with places recorded on this player.
use super::*;
use reborn_core::audiobookshelf_episode::is_episode;
use reborn_ui::audiobookshelf_browse::CONTINUE_LISTENING;

/// Read only the saved shelf on entering the menu. Keep server requests
/// for actual visits so opening Books never waits behind personalized + me.
#[derive(Default)]
pub(super) struct Warm {
    library: Option<String>,
    reply: Option<Receiver<AbsDelivered>>,
    pub(super) fresh: Option<(String, Instant)>,
}

impl Warm {
    pub(super) fn recent(&self, library: &str, now: Instant) -> bool {
        self.fresh.as_ref().is_some_and(|(id, at)| {
            id == library && now.duration_since(*at) < Duration::from_secs(30)
        })
    }
}

impl Runtime {
    pub(super) fn abs_warm_listening(&mut self) {
        let browser = &mut self.audiobookshelf.browser;
        if let Some(reply) = &browser.warm.reply {
            let page = match reply.try_recv() {
                Err(std::sync::mpsc::TryRecvError::Empty) => return,
                result => result.ok(),
            };
            browser.warm.reply = None;
            if let (Some(page), Some(id)) = (page, browser.warm.library.clone()) {
                if browser.listening.as_ref().is_none_or(|(old, _)| *old != id) {
                    self.abs_listening_received(&id, page);
                }
            }
            return;
        }
        if self.model.screen != Screen::AudiobookshelfRoot || self.model.screen_off {
            return;
        }
        let Some(lib) = self.ui.abs.library().filter(|l| !l.podcasts) else {
            return;
        };
        if browser.warm.library.as_ref() == Some(&lib.id) {
            return;
        }
        let (Some(jobs), Some(credentials)) =
            (&browser.jobs, &self.audiobookshelf.state.credentials)
        else {
            return;
        };
        let (tx, rx) = channel();
        if jobs
            .send(Work::Warm {
                credentials: Box::new(credentials.clone()),
                library: lib.id.clone(),
                reply: tx,
            })
            .is_ok()
        {
            browser.warm.library = Some(lib.id.clone());
            browser.warm.reply = Some(rx);
        }
    }
}

pub(super) fn is(read: &AbsRead) -> bool {
    matches!(read, AbsRead::Shelf(id) if id == CONTINUE_LISTENING)
}

pub(super) fn fetch(
    client: &Client,
    library: &str,
    read: &AbsRead,
    downloaded: &[AbsBook],
) -> Result<AbsDelivered, (&'static str, Error)> {
    let shelf = client
        .personalized_shelf(library, CONTINUE_LISTENING)
        .map_err(|e| ("personalized", e))?;
    // A failed progress request must not replace a usable snapshot with missing positions.
    let progress: Progresses = client
        .browsing_progress()
        .map_err(|e| ("me", e))?
        .into_iter()
        .map(|p| ((p.library_item_id.clone(), p.episode_id.clone()), p))
        .collect();
    let mut books = match shelf {
        Some(Shelf::Books(items)) => books_of(&items, &progress, None),
        None => Vec::new(),
        Some(_) => {
            return Err((
                "personalized",
                Error::BadResponse("Expected a book shelf".into()),
            ))
        }
    };
    // The personalized shelf can be capped. Keep server places for downloads
    // beyond that limit, including completion and removal on another device.
    let ids: HashSet<_> = books.iter().map(|b| b.id.clone()).collect();
    for book in downloaded.iter().filter(|b| !ids.contains(&b.id)) {
        if let Some(p) = progress.get(&(book.id.clone(), None)) {
            books.push(AbsBook {
                progress: Some(progress_record(p)),
                ..book.clone()
            });
        }
    }
    Ok(whole_page(read, AbsData::Books(books)))
}

fn stamp(book: &AbsBook) -> i64 {
    book.progress.as_ref().map_or(0, |p| p.updated_ms)
}

fn merge(
    server: &[AbsBook],
    downloads: impl Iterator<Item = AbsBook>,
    online: bool,
) -> Vec<AbsBook> {
    let mut local: HashMap<_, _> = downloads.map(|b| (b.id.clone(), b)).collect();
    let mut rows = Vec::new();
    for book in server {
        let saved = local.remove(&book.id);
        // Supplemental records are only relevant while still downloaded.
        if saved.is_none() && (!online || book.downloaded) {
            continue;
        }
        let mut row = book.clone();
        if let Some(saved) = saved
            .filter(|b| b.progress.is_some() && (book.progress.is_none() || stamp(b) > stamp(book)))
        {
            row.progress = saved.progress;
        }
        rows.push(row);
    }
    rows.extend(local.into_values().filter(|b| b.progress.is_some()));
    rows.retain(|b| {
        b.progress.as_ref().is_none_or(|p| {
            // Local records have no server ID and use hidden to disable the remove action.
            !p.finished && (!p.hidden || p.id.is_empty()) && (p.seconds > 0 || p.percent > 0)
        })
    });
    rows.sort_by_key(|b| std::cmp::Reverse(stamp(b)));
    rows
}

impl Browser {
    fn listening_books(&self, library: &str) -> &[AbsBook] {
        self.listening
            .as_ref()
            .filter(|(id, _)| id == library)
            .map_or(&[], |(_, books)| books.as_slice())
    }
}

impl Runtime {
    pub(super) fn abs_listening_downloads<'a>(
        &'a self,
        library: &'a str,
    ) -> impl Iterator<Item = AbsBook> + 'a {
        self.audiobookshelf
            .downloads
            .books()
            .iter()
            .filter(move |d| {
                d.book.complete && d.book.library_id == library && !is_episode(&d.item)
            })
            .map(|d| self.abs_book_of(d))
    }

    /// Use the same resume position on the downloaded book's detail page.
    pub(crate) fn abs_listening_place(&self, mut book: AbsBook, library: &str) -> AbsBook {
        let browser = &self.audiobookshelf.browser;
        if let Some(newer) = browser
            .positions
            .get(&book.id)
            .and_then(|&i| browser.listening_books(library).get(i))
            .filter(|b| stamp(b) > stamp(&book))
        {
            book.progress.clone_from(&newer.progress);
        }
        self.audiobookshelf.bookmarks.apply(&mut book);
        book
    }

    pub(super) fn abs_listening_received(&mut self, library: &str, page: AbsDelivered) {
        if self.ui.abs.library().is_none_or(|l| l.id != library) {
            return;
        }
        if let AbsData::Books(books) = page.data {
            self.audiobookshelf.browser.positions = books
                .iter()
                .enumerate()
                .map(|(i, b)| (b.id.clone(), i))
                .collect();
            self.audiobookshelf.browser.listening = Some((library.into(), books));
            self.abs_render_listening(library);
            self.abs_deliver_downloaded();
        }
    }

    pub(crate) fn abs_refresh_listening(&mut self) {
        self.audiobookshelf.browser.warm.fresh = None;
        if let Some(library) = self.ui.abs.library().map(|l| l.id.clone()) {
            let read = AbsRead::Shelf(CONTINUE_LISTENING.into());
            if self.ui.abs.library().is_some_and(|l| !l.podcasts) {
                // A completed edit needs a snapshot newer than any in-flight read.
                self.audiobookshelf
                    .browser
                    .pending
                    .newest
                    .remove(&Key::Browse(library.clone(), read.clone()));
                self.audiobookshelf_browse(library, read);
            }
        }
    }

    pub(crate) fn abs_update_listening(&mut self) {
        if self
            .ui
            .abs
            .entry(&AbsRead::Shelf(CONTINUE_LISTENING.into()).key())
            .is_some()
        {
            if let Some(library) = self.ui.abs.library().map(|l| l.id.clone()) {
                self.abs_render_listening(&library);
            }
        }
    }

    pub(super) fn abs_render_listening(&mut self, library: &str) {
        let online = self.abs_online();
        let server = self.audiobookshelf.browser.listening_books(library);
        let mut rows = merge(server, self.abs_listening_downloads(library), online);
        for row in &mut rows {
            self.audiobookshelf.bookmarks.apply(row);
        }
        rows.retain(|r| {
            r.progress.as_ref().is_none_or(|p| {
                !p.finished && (!p.hidden || p.id.is_empty()) && (p.seconds > 0 || p.percent > 0)
            })
        });
        let read = AbsRead::Shelf(CONTINUE_LISTENING.into());
        self.abs_show(whole_page(&read, AbsData::Books(rows)));
        if !online {
            self.ui.abs.refresh_on_connect(&read);
        }
        self.dirty.mark_render();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_recent_server_results_in_the_same_library_skip_refresh() {
        let now = Instant::now();
        let warm = Warm {
            fresh: Some(("books".into(), now)),
            ..Default::default()
        };
        assert!(warm.recent("books", now));
        assert!(!warm.recent("other", now));
        assert!(!warm.recent("books", now + Duration::from_secs(30)));
        assert!(!Warm::default().recent("books", now));
    }

    fn book(id: &str, at: i64, local: bool) -> AbsBook {
        AbsBook {
            id: id.into(),
            downloaded: local,
            progress: Some(AbsProgress {
                id: if local {
                    String::new()
                } else {
                    format!("p-{id}")
                },
                hidden: local,
                updated_ms: at,
                seconds: at as u32,
                ..AbsProgress::default()
            }),
            ..AbsBook::default()
        }
    }

    #[test]
    fn offline_places_win_by_time_and_require_a_download() {
        let server = [
            book("remote", 60, false),
            book("ahead", 40, false),
            book("behind", 5, false),
        ];
        let mut saved = [
            book("ahead", 20, true),
            book("behind", 30, true),
            book("new", 50, true),
            book("unopened", 0, true),
        ];
        saved[3].progress = None;
        let offline = merge(&server, saved.clone().into_iter(), false);
        assert_eq!(
            offline
                .iter()
                .map(|b| (b.id.as_str(), stamp(b)))
                .collect::<Vec<_>>(),
            [("new", 50), ("ahead", 40), ("behind", 30)]
        );
        let online = merge(&server, saved.into_iter(), true);
        assert_eq!(online.len(), 4);
        assert_eq!(online[0].id, "remote");
    }

    #[test]
    fn completion_and_hidden_records_suppress_older_positions() {
        let mut server = [
            book("hidden", 30, false),
            book("done", 40, false),
            book("local", 5, false),
        ];
        server[0].progress.as_mut().unwrap().hidden = true;
        server[1].progress.as_mut().unwrap().finished = true;
        let mut saved = [
            book("hidden", 10, true),
            book("done", 10, true),
            book("local", 20, true),
        ];
        saved[2].progress.as_mut().unwrap().finished = true;
        assert!(merge(&server, saved.into_iter(), false).is_empty());
    }
}
