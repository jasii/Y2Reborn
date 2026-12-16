//! Smart continue: when a book of the Audiobookshelf server ends, the next one plays. The next
//! book of its series comes first (or of the playlist or collection the listener plays from),
//! else a playlist or collection that holds the book. The book that ended may be streamed or
//! on the player; the server picks the next either way, and without the server the next
//! downloaded book of the series follows.
//!
//! The player has stopped by the time the choice is made: the book ended inside
//! `finish_book_part`, which stops it after telling the server. The tick starts the next book
//! only if nothing else was started since.
use crate::*;
use reborn_core::audiobookshelf_play as play;
use reborn_core::{AbsListRef, BookStart};
use reborn_platform::audiobookshelf::{Client, Credentials, Error};
use reborn_platform::audiobookshelf_continue as choose;
use reborn_platform::audiobookshelf_sync::Next;
use std::sync::mpsc::{channel, Receiver};

/// What a choice of the next book comes back with: the answer and the tokens as it left them.
type Chosen = (Result<Option<Next>, Error>, Credentials);

#[derive(Default)]
pub(crate) struct AbsContinue {
    /// The playlist or collection the listener plays from, and the book that is playing from it.
    context: Option<(AbsListRef, String)>,
    /// A book ended: the next is chosen once the player has stopped.
    ended: Option<Ended>,
    /// The server is being asked what follows.
    asking: Option<(Ended, Receiver<Chosen>)>,
    /// Questions whose book was replaced meanwhile: their answers are not used, but the tokens
    /// they refreshed are kept.
    superseded: Vec<Receiver<Chosen>>,
    /// The books played one after the other by smart continue, so a list that holds a book
    /// twice does not go round for ever.
    chain: Vec<String>,
    members: Vec<String>,
}

/// The longest run of books continued one after the other.
const CHAIN_MAX: usize = 200;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Ended {
    /// The server's id of the book.
    item: String,
    /// The key of the book as the player holds it.
    key: String,
}

impl AbsContinue {
    /// A book is played from a playlist or collection.
    pub(crate) fn play_from(&mut self, list: AbsListRef, item: &str) {
        self.context = Some((list, item.to_owned()));
    }

    /// The list `item` was played from, if it was.
    fn context_of(&self, item: &str) -> Option<AbsListRef> {
        self.context
            .as_ref()
            .filter(|(_, playing)| playing == item)
            .map(|(list, _)| list.clone())
    }

    /// The question on its way is no longer wanted.
    fn supersede(&mut self) {
        if let Some((_, inbox)) = self.asking.take() {
            self.superseded.push(inbox);
        }
    }

    /// The tokens of the superseded questions that were answered; the ones still out are kept.
    fn take_refreshed(&mut self) -> Vec<Credentials> {
        let mut tokens = Vec::new();
        self.superseded.retain(|inbox| match inbox.try_recv() {
            Ok((_, credentials)) => {
                tokens.push(credentials);
                false
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => true,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => false,
        });
        tokens
    }

    /// The books played in the run that `item` ends: a book that does not follow the last of
    /// the run starts a new one.
    fn played(&mut self, item: &str) -> Vec<String> {
        if self.chain.last().map(String::as_str) != Some(item) || self.chain.len() >= CHAIN_MAX {
            self.chain = vec![item.to_owned()];
        }
        self.chain.clone()
    }

    /// Nothing is remembered (sign out).
    pub(crate) fn forget(&mut self) {
        *self = AbsContinue::default();
    }
}

impl Runtime {
    /// Play a book of a playlist or collection: the books of that list follow it.
    pub(crate) fn abs_play_from(
        &mut self,
        list: AbsListRef,
        item: String,
        start: BookStart,
    ) -> Result<(), String> {
        let read = match list.kind {
            reborn_core::AbsListKind::Playlist => reborn_core::AbsRead::Playlist(list.id.clone()),
            reborn_core::AbsListKind::Collection => {
                reborn_core::AbsRead::Collection(list.id.clone())
            }
        };
        self.abs_continue.members =
            match self.ui.abs.entry(&read.key()).and_then(|e| e.data.as_ref()) {
                Some(reborn_ui::audiobookshelf_browse::AbsData::Books(rows)) => rows
                    .iter()
                    .filter(|b| b.id == item || !b.progress.as_ref().is_some_and(|p| p.finished))
                    .map(|b| b.id.clone())
                    .collect(),
                _ => Vec::new(),
            };
        self.abs_continue.play_from(list, &item);
        let started = self.start_book(&play::book_key(&item), start);
        if started.is_err() {
            self.abs_continue.context = None;
        }
        started
    }

    /// A book of the server ended (streamed or on the player): choose what follows when the
    /// listener wants that.
    pub(crate) fn abs_continue_ended(&mut self, item: &str, key: &str) {
        if !self.audiobookshelf.state.settings.smart_continue {
            return;
        }
        self.abs_continue.supersede();
        self.abs_continue.ended = Some(Ended {
            item: item.to_owned(),
            key: key.to_owned(),
        });
    }

    /// Once per tick: the choice, and the start of the book it names.
    pub(crate) fn abs_continue_tick(&mut self) {
        for credentials in self.abs_continue.take_refreshed() {
            self.audiobookshelf_keep_tokens(credentials);
        }
        if let Some(chosen) = self.abs_continue_answer() {
            self.abs_continue_finish(chosen.0, chosen.1);
        }
        let Some(ended) = self.abs_continue.ended.take() else {
            return;
        };
        if !self.abs_continue_still_stopped(&ended) {
            return;
        }
        let credentials = self.audiobookshelf.state.credentials.clone();
        let Some(credentials) = credentials.filter(|_| self.abs_online()) else {
            self.abs_continue_finish(ended, Err(Error::Cancelled));
            return;
        };
        let context = self.abs_continue.context_of(&ended.item);
        let played = self.abs_continue.played(&ended.item);
        let (sender, receiver) = channel();
        let item = ended.item.clone();
        let spawned = std::thread::Builder::new()
            .name("audiobookshelf-continue".into())
            .spawn(move || {
                let client = Client::from_credentials(&credentials);
                let answer = match &client {
                    Ok(client) => choose::next_book(client, &item, context.as_ref(), &played),
                    Err(error) => Err(error.clone()),
                };
                let credentials = client.map_or(credentials, |c| c.credentials());
                let _ = sender.send((answer, credentials));
            });
        if spawned.is_ok() {
            self.abs_continue.asking = Some((ended, receiver));
        }
    }

    /// The book that ended is still the one loaded and stopped: the listener did not start
    /// another meanwhile.
    fn abs_continue_still_stopped(&self, ended: &Ended) -> bool {
        self.model.playback == PlaybackState::Stopped
            && self.model.book.as_ref().is_some_and(|b| b.key == ended.key)
    }

    fn abs_continue_answer(&mut self) -> Option<(Ended, Result<Option<Next>, Error>)> {
        let (ended, inbox) = self.abs_continue.asking.as_ref()?;
        let (answer, credentials) = inbox.try_recv().ok()?;
        let ended = ended.clone();
        self.abs_continue.asking = None;
        self.audiobookshelf_keep_tokens(credentials);
        Some((ended, answer))
    }

    fn abs_continue_finish(&mut self, ended: Ended, answer: Result<Option<Next>, Error>) {
        if !self.abs_continue_still_stopped(&ended) {
            return;
        }
        let next = match answer {
            Ok(next) => next.map(|n| n.item),
            // The server could not say: a downloaded book can still go on.
            Err(_) => {
                let downloads = &self.audiobookshelf.downloads;
                if self.abs_continue.context_of(&ended.item).is_some() {
                    let played = self.abs_continue.played(&ended.item);
                    self.abs_continue
                        .members
                        .iter()
                        .skip_while(|id| **id != ended.item)
                        .skip(1)
                        .find(|id| downloads.whole(id).is_some() && !played.contains(id))
                        .cloned()
                } else {
                    choose::next_on_player(downloads.books(), &ended.item)
                }
            }
        };
        if let Some(item) = next.as_deref() {
            self.abs_continue.chain.push(item.to_owned());
            if let Some((_, playing)) = self.abs_continue.context.as_mut() {
                if *playing == ended.item {
                    *playing = item.to_owned();
                }
            }
        }
        self.abs_continue_start(next);
    }

    fn abs_continue_start(&mut self, next: Option<String>) {
        let Some(item) = next else {
            return;
        };
        // The next book may already be downloaded and open its sink here.
        match self.with_model_action(|rt| rt.abs_play_request(&item, BookStart::Resume)) {
            Ok(()) => self.dirty.mark_both(),
            Err(why) => {
                self.ui.flash(why);
                self.dirty.mark_render();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(id: &str) -> AbsListRef {
        AbsListRef {
            kind: reborn_core::AbsListKind::Playlist,
            id: id.into(),
        }
    }

    #[test]
    fn the_list_is_the_playing_books_only() {
        let mut state = AbsContinue::default();
        assert_eq!(state.context_of("b1"), None);
        state.play_from(list("p"), "b1");
        assert_eq!(state.context_of("b1"), Some(list("p")));
        // A book started another way is not of the list.
        assert_eq!(state.context_of("b9"), None);
        state.forget();
        assert_eq!(state.context_of("b1"), None);
    }

    fn credentials(access: &str) -> Credentials {
        Credentials {
            url: "https://abs.example".into(),
            alt_url: None,
            user: "joe".into(),
            user_id: "u1".into(),
            access: access.into(),
            refresh: "r".into(),
            net: Default::default(),
        }
    }

    #[test]
    fn a_question_replaced_meanwhile_still_gives_its_refreshed_tokens() {
        let mut state = AbsContinue::default();
        let (sender, receiver) = channel();
        state.asking = Some((
            Ended {
                item: "b1".into(),
                key: "abs:b1".into(),
            },
            receiver,
        ));
        state.supersede();
        assert!(state.asking.is_none());
        // Not answered yet: kept, nothing to save.
        assert!(state.take_refreshed().is_empty());
        sender.send((Ok(None), credentials("NEW"))).expect("answer");
        let tokens = state.take_refreshed();
        assert_eq!(tokens.len(), 1);
        assert_eq!(tokens[0].access, "NEW");
        assert!(state.superseded.is_empty());
    }

    #[test]
    fn a_run_of_books_is_remembered_until_another_book_is_played() {
        let mut state = AbsContinue::default();
        assert_eq!(state.played("a"), ["a"]);
        state.chain.push("b".into());
        assert_eq!(state.played("b"), ["a", "b"]);
        // Another book than the last of the run starts a new run.
        assert_eq!(state.played("z"), ["z"]);
    }
}
