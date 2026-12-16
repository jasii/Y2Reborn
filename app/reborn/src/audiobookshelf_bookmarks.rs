//! A per-account journal for manual progress changes and bookmark edits.
use crate::audiobookshelf_browse::Call;
use crate::*;
use reborn_platform::audiobookshelf::{Client, Error};
use reborn_platform::audiobookshelf_bookmarks::{Queue, FILE};
use reborn_ui::audiobookshelf_browse::{AbsBook, AbsBookmark, AbsData, AbsDelivered};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Serialize, Deserialize)]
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
    pub(crate) fn carry_out(self, client: &Client) -> Result<(), Error> {
        match self {
            Self::Add { item, time, title } => client.add_bookmark(&item, time, &title).map(|_| ()),
            Self::Rename { item, time, title } => {
                client.rename_bookmark(&item, time, &title).map(|_| ())
            }
            Self::Delete { item, time } => client.delete_bookmark(&item, time),
        }
    }
    fn target(&self) -> (&str, u32) {
        match self {
            Self::Add { item, time, .. }
            | Self::Rename { item, time, .. }
            | Self::Delete { item, time } => (item, *time),
        }
    }
    fn apply(&self, list: &mut Vec<AbsBookmark>, waiting: bool) {
        let (_, time) = self.target();
        let created = list
            .iter()
            .find(|b| b.time == time)
            .map_or_else(now_ms, |b| b.created);
        list.retain(|b| b.time != time);
        if let Self::Add { title, .. } | Self::Rename { title, .. } = self {
            list.push(AbsBookmark {
                title: title.clone(),
                time,
                created,
                waiting,
            });
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
enum Change {
    Bookmark(BookmarkCall),
    Finish(String, bool),
    Hide(String),
}
impl Change {
    fn call(&self, journal: &Journal) -> Call {
        match self {
            Self::Bookmark(b) => Call::Bookmark(b.clone()),
            Self::Finish(item, finished) => Call::Finish {
                item: item.clone(),
                finished: *finished,
                since: journal.finished.get(item).map(|v| v.0),
            },
            Self::Hide(progress) => Call::Hide {
                progress: progress.clone(),
                since: journal.hidden.get(progress).copied(),
            },
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Journal {
    pending: VecDeque<Change>,
    lists: HashMap<String, Vec<AbsBookmark>>,
    finished: HashMap<String, (i64, bool)>,
    hidden: HashMap<String, i64>,
}
impl Journal {
    fn overlay(&self, item: &str, list: &mut Vec<AbsBookmark>) {
        for change in &self.pending {
            if let Change::Bookmark(call) = change {
                if call.target().0 == item {
                    call.apply(list, true);
                }
            }
        }
    }
    fn enqueue(&mut self, change: Change, sending: bool) {
        // Keep an in-flight request until its reply. Only the final unsent toggle matters.
        let mut first = sending;
        self.pending.retain(|old| {
            if std::mem::take(&mut first) {
                return true;
            }
            !matches!(
                (old, &change),
                (Change::Finish(a, _), Change::Finish(b, _))
                    | (Change::Hide(a), Change::Hide(b)) if a == b
            )
        });
        self.update(change);
    }
    fn update(&mut self, change: Change) {
        match &change {
            Change::Finish(id, value) => {
                self.finished.insert(id.clone(), (now_ms(), *value));
            }
            Change::Hide(id) => {
                self.hidden.insert(id.clone(), now_ms());
            }
            Change::Bookmark(b) => {
                b.apply(self.lists.entry(b.target().0.into()).or_default(), true)
            }
        }
        self.pending.push_back(change);
    }
}

pub(crate) struct Bookmarks {
    journal: Journal,
    file: PathBuf,
    sending: bool,
    not_before: Option<Instant>,
}
impl Bookmarks {
    pub(crate) fn load(root: &Path) -> Self {
        let file = root.join("state/audiobookshelf-edits.json");
        let journal = std::fs::read(&file)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_else(|| {
                let mut j = Journal::default();
                for old in Queue::load(&root.join(FILE)).all() {
                    j.update(Change::Bookmark(BookmarkCall::Add {
                        item: old.item.clone(),
                        time: old.time,
                        title: old.title.clone(),
                    }));
                }
                j
            });
        Self {
            journal,
            file,
            sending: false,
            not_before: None,
        }
    }
    fn save(&self) -> Result<(), String> {
        let bytes = serde_json::to_vec(&self.journal).map_err(|e| e.to_string())?;
        reborn_core::atomic_write(&self.file, &bytes)
            .map_err(|e| format!("Couldn't save edits: {e}"))
    }
    pub(crate) fn apply(&self, book: &mut AbsBook) {
        if let Some(&(when, finished)) = self.journal.finished.get(&book.id) {
            let p = book.progress.get_or_insert_with(Default::default);
            if p.updated_ms <= when {
                p.updated_ms = when;
                p.finished = finished;
                if finished || p.percent >= 100 {
                    p.seconds = if finished { book.seconds } else { 0 };
                    p.percent = if finished { 100 } else { 0 };
                }
            }
        }
        if let Some(p) = &mut book.progress {
            if self
                .journal
                .hidden
                .get(&p.id)
                .is_some_and(|t| *t >= p.updated_ms)
            {
                p.hidden = true;
            }
        }
    }
    pub(crate) fn saved(&self, item: &str) -> Vec<AbsBookmark> {
        self.journal.lists.get(item).cloned().unwrap_or_default()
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
        Error::Http(code) => (400..500).contains(code) && !matches!(code, 401 | 408 | 429),
        _ => false,
    }
}

impl Runtime {
    pub(crate) fn abs_bookmark_request(&mut self, b: BookmarkCall) -> Result<(), String> {
        self.abs_change(Change::Bookmark(b))
    }

    pub(crate) fn abs_manual(&mut self, call: Call) -> Result<(), String> {
        self.abs_change(match call {
            Call::Finish { item, finished, .. } => Change::Finish(item, finished),
            Call::Hide { progress, .. } => Change::Hide(progress),
            _ => return Err("Unsupported progress action".into()),
        })
    }
    fn abs_change(&mut self, change: Change) -> Result<(), String> {
        let b = &mut self.audiobookshelf.bookmarks;
        b.journal.enqueue(change, b.sending);
        b.save()?;
        self.abs_update_listening();
        self.abs_deliver_downloaded();
        self.abs_bookmarks_flush();
        Ok(())
    }
    pub(crate) fn abs_bookmarks_flush(&mut self) {
        let b = &self.audiobookshelf.bookmarks;
        if b.sending
            || b.not_before.is_some_and(|at| Instant::now() < at)
            || !self.ui.online()
            || self.audiobookshelf.availability.reason.is_some()
        {
            return;
        }
        let Some(next) = b.journal.pending.front() else {
            return;
        };
        let Some(c) = self.audiobookshelf.state.credentials.clone() else {
            return;
        };
        if self.audiobookshelf.browser.send(c, next.call(&b.journal)) {
            self.audiobookshelf.bookmarks.sending = true;
        }
    }
    pub(crate) fn abs_change_reply(&mut self, result: Result<bool, Error>) {
        let b = &mut self.audiobookshelf.bookmarks;
        b.sending = false;
        let mut refresh = false;
        if !matches!(result, Ok(false)) {
            if let Err(error) = result {
                if !refused(&error) {
                    b.not_before = Some(Instant::now() + Duration::from_secs(30));
                    return;
                }
                self.ui.flash(format!("Edit rejected: {error}"));
            } else {
                self.ui.flash("Kept newer server progress");
            }
            match b.journal.pending.front() {
                Some(Change::Finish(id, _)) => {
                    if !b
                        .journal
                        .pending
                        .iter()
                        .skip(1)
                        .any(|op| matches!(op,Change::Finish(key,_) if key==id))
                    {
                        b.journal.finished.remove(id);
                    }
                }
                Some(Change::Hide(id)) => {
                    b.journal.hidden.remove(id);
                }
                Some(Change::Bookmark(call)) => {
                    let (id, time) = call.target();
                    if let Some(rows) = b.journal.lists.get_mut(id) {
                        rows.retain(|r| r.time != time);
                        for op in b.journal.pending.iter().skip(1) {
                            if let Change::Bookmark(other) = op {
                                if other.target() == (id, time) {
                                    other.apply(rows, true);
                                }
                            }
                        }
                    }
                }
                None => {}
            }
            self.ui.abs.invalidate_pages();
        }
        if let Some(Change::Bookmark(call)) = b.journal.pending.pop_front() {
            let (item, time) = call.target();
            let waiting = b
                .journal
                .pending
                .iter()
                .any(|c| matches!(c,Change::Bookmark(op) if op.target()==(item,time)));
            if !waiting {
                self.ui.abs.set_bookmark_waiting(item, time, false);
                if let Some(row) = b
                    .journal
                    .lists
                    .get_mut(item)
                    .and_then(|v| v.iter_mut().find(|b| b.time == time))
                {
                    row.waiting = false;
                }
            }
        } else {
            refresh = true;
        }
        b.not_before = None;
        if let Err(why) = b.save() {
            self.ui.flash(why);
        }
        if refresh {
            self.abs_refresh_listening();
        }
    }

    pub(crate) fn abs_bookmarks_merge(&mut self, page: &mut AbsDelivered) {
        let reborn_core::AbsRead::Bookmarks(item) = &page.read else {
            return;
        };
        let AbsData::Bookmarks(rows) = &mut page.data else {
            return;
        };
        let b = &mut self.audiobookshelf.bookmarks;
        b.journal.overlay(item, rows);
        if b.journal.lists.get(item) != Some(rows) {
            b.journal.lists.insert(item.clone(), rows.clone());
            if let Err(e) = b.save() {
                self.ui.flash(e);
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_latest_unsent_completion_is_replayed_with_timestamp() {
        let mut j = Journal::default();
        j.enqueue(Change::Finish("one".into(), true), false);
        j.enqueue(Change::Finish("one".into(), false), false);
        assert_eq!(j.pending.len(), 1);
        assert!(matches!(
            j.pending[0].call(&j),
            Call::Finish {
                finished: false,
                since: Some(_),
                ..
            }
        ));
        j.enqueue(Change::Finish("one".into(), true), true);
        assert_eq!(j.pending.len(), 2);
    }

    #[test]
    fn edits_survive_restart_and_overlay_stale_replies() {
        let root = std::env::temp_dir().join(format!("abs-edits-{}", std::process::id()));
        std::fs::create_dir_all(root.join("state")).unwrap();
        let mut b = Bookmarks::load(&root);
        b.journal.update(Change::Bookmark(BookmarkCall::Add {
            item: "a".into(),
            time: 10,
            title: "One".into(),
        }));
        b.journal.update(Change::Bookmark(BookmarkCall::Rename {
            item: "a".into(),
            time: 10,
            title: "Two".into(),
        }));
        b.journal.update(Change::Finish("a".into(), true));
        b.save().unwrap();
        let mut b = Bookmarks::load(&root);
        assert_eq!(b.saved("a")[0].title, "Two");
        let mut book = AbsBook {
            id: "a".into(),
            seconds: 70,
            ..Default::default()
        };
        b.apply(&mut book);
        assert_eq!(book.progress.unwrap().seconds, 70);
        let mut stale = b.saved("a");
        b.journal.update(Change::Bookmark(BookmarkCall::Delete {
            item: "a".into(),
            time: 10,
        }));
        b.journal.overlay("a", &mut stale);
        assert!(stale.is_empty());
        let _ = std::fs::remove_dir_all(root);
    }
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
            Error::Http(401),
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
