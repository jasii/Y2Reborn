//! A failed page refresh does not establish an account-wide outage.
use super::*;

impl Pending {
    pub(super) fn share(&self, key: &Key) -> bool {
        (matches!(key, Key::Probe) || matches!(key, Key::Browse(_, r) if listening::is(r)))
            && self.newest.contains_key(key)
    }
}

#[derive(Default)]
pub(super) struct PageRetry {
    due: Option<(Instant, Key)>,
    sent: Option<u64>,
}

impl PageRetry {
    fn schedule(&mut self, key: &Key, sequence: u64, now: Instant) {
        if self.sent != Some(sequence) {
            self.due = Some((now + Duration::from_secs(5), key.clone()));
        }
    }

    pub(super) fn supersede(&mut self, key: &Key) {
        if self.due.as_ref().is_some_and(|(_, pending)| pending == key) {
            self.due = None;
        }
    }

    fn take_due(&mut self, now: Instant) -> Option<Key> {
        self.due
            .take_if(|(when, _)| *when <= now)
            .map(|(_, key)| key)
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Action {
    Ignore,
    Online,
    SignIn,
    Unavailable,
    Verify,
    Retry,
}

fn action(key: &Key, result: &Result<Answer, Error>, visible: bool, cached: bool) -> Action {
    if matches!(key, Key::Cover(_)) {
        return Action::Ignore;
    }
    match result {
        Ok(_) if key == &Key::Probe => Action::Online,
        Err(Error::WrongCredentials | Error::SignInAgain | Error::Http(401)) => Action::SignIn,
        Err(
            Error::Unreachable { .. }
            | Error::Timeout { .. }
            | Error::Tls { .. }
            | Error::Http(500..=599)
            | Error::Curl { .. },
        ) => match key {
            Key::Probe => Action::Unavailable,
            Key::Browse(_, read) if visible && read.offset() == 0 => {
                if cached {
                    Action::Retry
                } else {
                    Action::Verify
                }
            }
            _ => Action::Ignore,
        },
        _ => Action::Ignore,
    }
}

impl Runtime {
    pub(super) fn abs_observe_reply(
        &mut self,
        key: &Key,
        sequence: u64,
        result: &Result<Answer, Error>,
        failed_endpoint: Option<&'static str>,
    ) {
        let (visible, cached) = if let (Key::Browse(_, read), Err(_)) = (key, result) {
            (
                self.ui.abs_read(&self.model).as_ref() == Some(read),
                self.ui
                    .abs
                    .entry(&read.key())
                    .is_some_and(|entry| entry.data.is_some()),
            )
        } else {
            (false, false)
        };
        let decision = action(key, result, visible, cached);
        if let Err(error) = result {
            if !matches!(key, Key::Cover(_)) {
                self.log.emit(
                    Level::Warn,
                    "audiobookshelf",
                    "request_failed",
                    "Audiobookshelf request failed",
                    None,
                    json!({"action":format!("{decision:?}"),"cached":cached,"visible":visible,
                    "endpoint":failed_endpoint,
                    "reason":match error {
                        Error::Http(status)=>format!("HTTP {status}"),
                        Error::Curl{code,..}=>format!("curl {code}"),
                        Error::Timeout{..}=>"timeout".into(),
                        Error::Unreachable{..}=>"unreachable".into(),
                        Error::Tls{..}=>"TLS".into(),
                        Error::BadResponse(_)=>"invalid response".into(),
                        Error::TooLarge=>"response too large".into(),
                        _=>"other".into(),
                    }}),
                );
            }
        }
        match decision {
            Action::Ignore => return,
            Action::Online => self.audiobookshelf.availability = Default::default(),
            Action::SignIn => self.audiobookshelf.availability.failed(true),
            Action::Unavailable => self.audiobookshelf.availability.failed(false),
            Action::Verify => {
                if self.abs_online() {
                    let _ = self.abs_send(Call::Probe);
                }
                return;
            }
            Action::Retry => {
                if self.abs_online() {
                    self.audiobookshelf
                        .browser
                        .retry
                        .schedule(key, sequence, Instant::now());
                }
                return;
            }
        }
        if self.ui.audiobookshelf.unavailable != self.audiobookshelf.availability.reason {
            self.audiobookshelf_view();
        }
    }

    pub(super) fn abs_retry_visible(&mut self) {
        let Some(Key::Browse(library, read)) =
            self.audiobookshelf.browser.retry.take_due(Instant::now())
        else {
            return;
        };
        if !self.abs_online()
            || self.ui.abs.library().is_none_or(|l| l.id != library)
            || self.ui.abs_read(&self.model).as_ref() != Some(&read)
        {
            return;
        }
        let key = Key::Browse(library.clone(), read.clone());
        if self
            .audiobookshelf
            .browser
            .pending
            .newest
            .contains_key(&key)
        {
            return;
        }
        self.audiobookshelf_browse(library, read);
        let browser = &mut self.audiobookshelf.browser;
        browser.retry.sent = browser.pending.newest.get(&key).copied();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn shelf(library: &str) -> Key {
        Key::Browse(
            library.into(),
            AbsRead::Shelf(reborn_ui::audiobookshelf_browse::CONTINUE_LISTENING.into()),
        )
    }

    #[test]
    fn one_page_or_background_failure_cannot_disable_the_account() {
        let failure = Err(Error::Timeout {
            address: "test".into(),
        });
        let book = shelf("a");
        assert_eq!(action(&book, &failure, true, true), Action::Retry);
        assert_eq!(action(&book, &failure, true, false), Action::Verify);
        assert_eq!(action(&book, &failure, false, false), Action::Ignore);
        assert_eq!(
            action(&Key::Catalog, &failure, false, false),
            Action::Ignore
        );
        assert_eq!(
            action(&Key::Probe, &failure, false, false),
            Action::Unavailable
        );
        assert_eq!(
            action(
                &book,
                &Err(Error::BadResponse("invalid".into())),
                true,
                true
            ),
            Action::Ignore
        );
        assert_eq!(
            action(&book, &Err(Error::Http(401)), true, true),
            Action::SignIn
        );
        assert_eq!(
            action(&Key::Probe, &Ok(Answer::Done), false, false),
            Action::Online
        );
    }

    #[test]
    fn shelf_requests_share_only_an_active_read_for_the_same_library() {
        let mut pending = Pending::default();
        let key = shelf("a");
        let id = pending.issue(key.clone());
        assert!(pending.share(&key));
        assert!(!pending.share(&shelf("b")));
        assert!(pending.accept(&key, id));
        assert!(!pending.share(&key));
        pending.issue(key.clone());
        pending.forget();
        assert!(!pending.share(&key));
    }

    #[test]
    fn page_retry_is_bounded_and_a_new_read_cancels_it() {
        let mut retry = PageRetry::default();
        let key = shelf("a");
        let now = Instant::now();
        retry.schedule(&key, 1, now);
        assert_eq!(retry.take_due(now), None);
        assert_eq!(
            retry.take_due(now + Duration::from_secs(5)),
            Some(key.clone())
        );
        retry.sent = Some(2);
        retry.schedule(&key, 2, now);
        assert_eq!(retry.take_due(now + Duration::from_secs(10)), None);
        retry.schedule(&key, 3, now);
        retry.supersede(&key);
        assert_eq!(retry.take_due(now + Duration::from_secs(10)), None);
    }
}
