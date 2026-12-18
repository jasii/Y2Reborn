//! Warm Continue Watching on entry, off the transport and progress queue.
use super::*;
use std::cell::Cell;
use std::sync::mpsc::TryRecvError;

type Page = Result<Vec<MediaItem>, String>;

#[derive(Default)]
pub(super) struct Watching {
    // The page itself lives in PlexState. Drop both on sign-in or server change.
    fresh_until: Cell<Option<Instant>>,
    pending: Option<Receiver<Page>>,
    changed_during_read: Cell<bool>,
    visible: bool,
    pub(super) requested: bool,
}

impl Watching {
    pub(super) fn invalidate(&self) {
        self.fresh_until.set(None);
        self.changed_during_read.set(self.pending.is_some());
    }

    fn due(&mut self, visible: bool, now: Instant) -> bool {
        let entered = visible && !self.visible;
        self.visible = visible;
        let requested = std::mem::take(&mut self.requested);
        visible
            && (entered || requested)
            && self.pending.is_none()
            && self.fresh_until.get().is_none_or(|until| now >= until)
    }

    fn start(&mut self, client: Client) {
        let (tx, rx) = channel();
        self.changed_during_read.set(false);
        self.pending = Some(rx);
        // A slow hub must not delay a remote pause, seek or an unrelated page.
        let _ = std::thread::Builder::new()
            .name("plex-watching".into())
            .spawn(move || {
                let page = client
                    .continue_watching()
                    .map_err(|e| redact(&e.to_string()));
                let _ = tx.send(page);
            });
    }

    fn take(&mut self, now: Instant) -> Option<Page> {
        let page = match self.pending.as_ref()?.try_recv() {
            Ok(page) => page,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err("Plex worker stopped".into()),
        };
        self.pending = None;
        self.fresh_until.set(
            (page.is_ok() && !self.changed_during_read.get())
                .then_some(now + Duration::from_secs(60)),
        );
        Some(page)
    }
}

impl Runtime {
    pub(super) fn plex_watch_tick(&mut self) {
        let now = Instant::now();
        let on_list = self.model.screen == Screen::PlexList
            && self.model.navigation.filter.split('\u{1f}').next() == Some("continue");
        let watch = &mut self.plex.watching;
        if let Some(page) = watch.take(now) {
            let mut selection = on_list
                .then(|| self.ui.service_selection(&self.model))
                .flatten();
            self.ui.plex.apply_list(&PlexRead::ContinueWatching, page);
            self.ui
                .restore_service_selection(&mut self.model, &mut selection);
            self.dirty.mark_render();
        }
        let visible = !self.model.screen_off && (on_list || self.model.screen == Screen::PlexRoot);
        if visible && self.plex.probing {
            // Build the request from the winning client, not the old list of URLs.
            watch.visible = false;
            return;
        }
        if !watch.due(visible, now) {
            return;
        }
        // A failed identity probe can still leave a usable manually configured
        // server. Preserve explicit reads there, without speculative retries.
        if !self.ui.online() || (self.plex.probe_stale && !on_list) {
            if on_list {
                let msg = "Connect to Wi-Fi";
                self.ui
                    .plex
                    .apply_list(&PlexRead::ContinueWatching, Err(msg.into()));
                self.dirty.mark_render();
            }
            return;
        }
        if let Some(client) = self.plex.client.clone() {
            watch.start(client);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playback_changes_during_a_read_require_a_new_snapshot() {
        let now = Instant::now();
        let (tx, rx) = channel();
        let mut watch = Watching {
            pending: Some(rx),
            ..Default::default()
        };
        watch.invalidate();
        tx.send(Ok(vec![])).unwrap();
        assert!(watch.take(now).unwrap().is_ok());
        assert!(watch.due(true, now));
    }

    #[test]
    fn one_read_per_visit_and_no_background_polling() {
        let now = Instant::now();
        let later = now + Duration::from_secs(61);
        let mut watch = Watching::default();
        assert!(watch.due(true, now));
        let (tx, rx) = channel();
        watch.pending = Some(rx);
        watch.requested = true;
        assert!(!watch.due(true, now));
        tx.send(Ok(vec![])).unwrap();
        assert!(watch.take(now).unwrap().is_ok());
        assert!(!watch.due(false, now));
        assert!(!watch.due(true, now));
        assert!(!watch.due(true, later));
        watch.requested = true;
        assert!(watch.due(true, later));
        watch.fresh_until.set(Some(later));
        watch.invalidate();
        watch.requested = true;
        assert!(watch.due(true, now));
    }
}
