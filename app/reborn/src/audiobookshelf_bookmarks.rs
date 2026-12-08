//! Audiobookshelf bookmarks, the application's side: a bookmark made on the player is written to
//! the queue file first and sent when the network allows, so one made without Wi-Fi reaches the
//! server on the next connection. Renaming and deleting go straight to the server (a bookmark
//! still waiting is changed in the queue instead).
use crate::audiobookshelf_browse::Call;
use crate::*;
use reborn_platform::audiobookshelf::{Client, Error};
use reborn_platform::audiobookshelf_bookmarks::{Queue, Waiting, FILE};
use reborn_ui::audiobookshelf_browse::{AbsBookmark, AbsData, AbsDelivered};
use std::time::{Duration, Instant};

/// How long a bookmark that could not be sent waits before the next try.
const RETRY_AFTER: Duration = Duration::from_secs(30);

/// One bookmark call to the server.
#[derive(Clone, Debug)]
pub(crate) enum BookmarkCall {
    Add {
        item: String,
        time: u32,
        title: String,
    },
    Rename {
        item: String,
        time: u32,
        title: String,
    },
    Delete {
        item: String,
        time: u32,
    },
}

impl BookmarkCall {
    /// Run the call; an added or renamed bookmark's answer is not needed.
    pub(crate) fn carry_out(self, client: &Client) -> Result<(), Error> {
        match self {
            BookmarkCall::Add { item, time, title } => {
                client.add_bookmark(&item, time, &title).map(|_| ())
            }
            BookmarkCall::Rename { item, time, title } => {
                client.rename_bookmark(&item, time, &title).map(|_| ())
            }
            BookmarkCall::Delete { item, time } => client.delete_bookmark(&item, time),
        }
    }
}

/// The bookmarks waiting to be sent, and the one on its way.
pub(crate) struct Bookmarks {
    queue: Queue,
    file: PathBuf,
    sending: Option<(String, u32)>,
    not_before: Option<Instant>,
}

impl Bookmarks {
    pub(crate) fn load(root: &Path) -> Bookmarks {
        let file = root.join(FILE);
        Bookmarks {
            queue: Queue::load(&file),
            file,
            sending: None,
            not_before: None,
        }
    }

    /// Signing out: nothing waits for the next account.
    pub(crate) fn clear(&mut self) {
        self.queue = Queue::default();
        self.sending = None;
        self.not_before = None;
        let _ = std::fs::remove_file(&self.file);
    }

    /// Write the queue; why it could not be.
    fn save(&self) -> Result<(), String> {
        self.queue
            .save(&self.file)
            .map_err(|e| format!("Couldn't save the bookmark queue: {e}"))
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(0))
}

/// Whether the server refused the bookmark for good; anything else (the network, the server
/// being down, a sign-in to renew) is tried again later.
fn refused(error: &Error) -> bool {
    match error {
        Error::NotFound | Error::NotAuthorized | Error::InvalidUrl => true,
        Error::Http(code) => (400..500).contains(code) && !matches!(code, 408 | 429),
        _ => false,
    }
}

impl Runtime {
    /// The listener added, renamed or deleted a bookmark.
    pub(crate) fn abs_bookmark_request(&mut self, call: BookmarkCall) -> Result<(), String> {
        let queue = &mut self.audiobookshelf.bookmarks;
        match call {
            BookmarkCall::Add { item, time, title } => {
                let dropped = queue.queue.push(Waiting {
                    item,
                    time,
                    title,
                    created_ms: now_ms(),
                });
                let saved = queue.save();
                if dropped {
                    self.ui
                        .flash("Too many bookmarks waiting: the oldest was dropped");
                }
                if let Err(why) = saved {
                    self.ui.flash(why);
                }
                self.abs_bookmarks_flush();
                Ok(())
            }
            BookmarkCall::Rename { item, time, title }
                if queue.queue.rename(&item, time, &title) =>
            {
                queue.save()
            }
            BookmarkCall::Delete { item, time } if queue.queue.remove(&item, time) => queue.save(),
            other => self.abs_send(Call::Bookmark(other)),
        }
    }

    /// Send the next waiting bookmark when the network is there; the answer sends the one after.
    pub(crate) fn abs_bookmarks_flush(&mut self) {
        let b = &self.audiobookshelf.bookmarks;
        if b.sending.is_some() || b.not_before.is_some_and(|at| Instant::now() < at) {
            return;
        }
        let Some(next) = b.queue.first().cloned() else {
            return;
        };
        if !self.abs_online() || self.audiobookshelf.state.credentials.is_none() {
            return;
        }
        let call = Call::Bookmark(BookmarkCall::Add {
            item: next.item.clone(),
            time: next.time,
            title: next.title,
        });
        if self.abs_send(call).is_ok() {
            self.audiobookshelf.bookmarks.sending = Some((next.item, next.time));
        }
    }

    /// A bookmark of the queue was sent, or could not be.
    pub(crate) fn abs_bookmark_added(&mut self, item: &str, time: u32, result: Result<(), Error>) {
        let b = &mut self.audiobookshelf.bookmarks;
        b.sending = None;
        match result {
            Ok(()) => {
                b.queue.remove(item, time);
                b.not_before = None;
                let saved = b.save();
                self.ui.abs.set_bookmark_waiting(item, time, false);
                if let Err(why) = saved {
                    self.ui.flash(why);
                }
            }
            Err(error) => {
                if refused(&error) {
                    b.queue.remove(item, time);
                    let saved = b.save();
                    self.ui.flash(format!("Bookmark not saved: {error}"));
                    if let Err(why) = saved {
                        self.ui.flash(why);
                    }
                } else {
                    b.not_before = Some(Instant::now() + RETRY_AFTER);
                }
            }
        }
        self.abs_bookmarks_flush();
    }

    /// A bookmarks page that was read also lists what still waits to be sent.
    pub(crate) fn abs_bookmarks_merge(&self, delivered: &mut AbsDelivered) {
        let reborn_core::AbsRead::Bookmarks(item) = &delivered.read else {
            return;
        };
        let AbsData::Bookmarks(list) = &mut delivered.data else {
            return;
        };
        for w in self.audiobookshelf.bookmarks.queue.of(item) {
            if !list.iter().any(|b| b.time == w.time) {
                list.push(AbsBookmark {
                    time: w.time,
                    title: w.title.clone(),
                    created: w.created_ms,
                    waiting: true,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_refusal_drops_a_bookmark_and_every_other_trouble_is_tried_again() {
        let down = Error::Unreachable {
            address: "https://abs.example.com".into(),
        };
        let curl = |code| Error::Curl {
            code,
            detail: String::new(),
        };
        for error in [
            down,
            curl(56),
            curl(52),
            curl(55),
            curl(18),
            Error::Io("disk".into()),
            Error::BadResponse("html".into()),
            Error::Http(500),
            Error::Http(502),
            Error::Http(408),
            Error::Http(429),
            Error::SignInAgain,
            Error::RateLimited { retry_in: 3 },
        ] {
            assert!(!refused(&error), "{error:?}");
        }
        for error in [
            Error::Http(400),
            Error::Http(409),
            Error::NotFound,
            Error::NotAuthorized,
            Error::InvalidUrl,
        ] {
            assert!(refused(&error), "{error:?}");
        }
    }
}
