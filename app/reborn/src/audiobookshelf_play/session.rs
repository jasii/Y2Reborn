//! The accounting of one play session: how long the listener has listened since the server was
//! last told, when the next report is due and what a failed one does. No clocks of its own and no
//! network, so it is tested with made-up times.

use reborn_platform::audiobookshelf::SyncPoint;
use std::time::{Duration, Instant};

/// A report every this long while a book plays.
pub(super) const EVERY: Duration = Duration::from_secs(15);
/// A report that did not get through is tried again this long after.
pub(super) const RETRY: Duration = Duration::from_secs(5);
/// A paused book gives up on a report after this many failures (the place is on the player
/// anyway and goes with the next session).
pub(super) const GIVE_UP: u8 = 3;

#[derive(Debug)]
pub(super) struct Session {
    pub id: String,
    pub item: String,
    /// Seconds in the book.
    pub duration: f64,
    /// Seconds into the whole book, as last seen.
    pub at: f64,
    /// Seconds listened that the server has not been told.
    pub listened: f64,
    /// Seconds in the report on its way.
    pub inflight: Option<f64>,
    /// A report is owed (the last one failed or there was no network).
    pub owed: bool,
    pub failures: u8,
    pub last_sync: Instant,
    /// The chapter the listener was in at the last look.
    pub chapter: Option<usize>,
}

/// The worker resolves any outstanding sync before it sends the close.
pub(super) struct Closing {
    pub point: SyncPoint,
    pending: f64,
}

impl Closing {
    pub fn after_sync(mut self, accepted: bool) -> SyncPoint {
        if !accepted {
            self.point.time_listened += self.pending;
        }
        self.point
    }
}

impl Session {
    pub fn new(id: String, item: String, duration: f64, listened: f64, now: Instant) -> Session {
        Session {
            id,
            item,
            duration,
            at: 0.,
            listened,
            inflight: None,
            owed: false,
            failures: 0,
            last_sync: now,
            chapter: None,
        }
    }

    /// A report is due: a place worth telling (`edge`: a pause, a chapter change), the regular
    /// beat of a playing book, or a retry. Never while one is on its way.
    pub fn due(&self, now: Instant, playing: bool, edge: bool) -> bool {
        if self.inflight.is_some() {
            return false;
        }
        let since = now.saturating_duration_since(self.last_sync);
        edge || (playing && since >= EVERY) || (self.owed && since >= RETRY)
    }

    /// The report to send now.
    pub fn point(&mut self, now: Instant) -> SyncPoint {
        let time_listened = self.listened;
        self.inflight = Some(time_listened);
        self.listened = 0.;
        self.owed = false;
        self.last_sync = now;
        SyncPoint {
            time_listened,
            current_time: self.at,
        }
    }

    /// There is no network: the report waits, and is asked for again after a while.
    pub fn defer(&mut self, now: Instant) {
        self.owed = true;
        self.last_sync = now;
    }

    pub fn acked(&mut self) {
        self.inflight = None;
        self.failures = 0;
    }

    /// The report did not get through: its seconds go back to what is owed.
    pub fn failed(&mut self, playing: bool) {
        self.listened += self.inflight.take().unwrap_or(0.);
        self.failures = self.failures.saturating_add(1);
        self.owed = playing || self.failures < GIVE_UP;
    }

    pub fn closing(&self) -> Closing {
        Closing {
            point: SyncPoint {
                time_listened: self.listened,
                current_time: self.at,
            },
            pending: self.inflight.unwrap_or(0.),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(now: Instant) -> Session {
        Session::new("s1".into(), "li_1".into(), 3600., 0., now)
    }

    #[test]
    fn a_playing_book_reports_every_fifteen_seconds_and_not_before() {
        let start = Instant::now();
        let mut s = session(start);
        s.listened = 14.;
        assert!(!s.due(start + Duration::from_secs(14), true, false));
        assert!(s.due(start + Duration::from_secs(15), true, false));
        assert!(!s.due(start + Duration::from_secs(60), false, false));
    }

    #[test]
    fn a_pause_or_a_chapter_change_reports_at_once_and_a_report_moves_what_was_listened() {
        let start = Instant::now();
        let mut s = session(start);
        s.listened = 7.5;
        s.at = 120.;
        assert!(s.due(start + Duration::from_secs(2), false, true));
        let point = s.point(start + Duration::from_secs(2));
        assert_eq!((point.time_listened, point.current_time), (7.5, 120.));
        assert_eq!(s.listened, 0.);
        assert!(s.inflight.is_some());
        // One at a time.
        assert!(!s.due(start + Duration::from_secs(3), true, true));
        s.acked();
        assert!(s.inflight.is_none() && !s.owed);
    }

    #[test]
    fn a_failed_report_gives_its_seconds_back_and_is_retried_while_playing() {
        let start = Instant::now();
        let mut s = session(start);
        s.listened = 15.;
        s.point(start);
        s.listened = 3.;
        s.failed(true);
        assert_eq!(s.listened, 18.);
        assert!(s.owed && s.inflight.is_none());
        assert!(!s.due(start + Duration::from_secs(4), false, false));
        assert!(s.due(start + Duration::from_secs(5), false, false));
        assert_eq!(s.closing().after_sync(false).time_listened, 18.);
    }

    #[test]
    fn a_paused_book_gives_up_after_three_failures() {
        let start = Instant::now();
        let mut s = session(start);
        for tries in 1..=3u8 {
            s.listened = 1.;
            s.point(start);
            s.failed(false);
            assert_eq!(s.owed, tries < GIVE_UP, "after {tries}");
        }
        assert!(s.inflight.is_none() && !s.owed);
    }

    #[test]
    fn no_network_defers_the_report_without_losing_the_seconds() {
        let start = Instant::now();
        let mut s = session(start);
        s.listened = 9.;
        s.defer(start + Duration::from_secs(15));
        assert!(s.owed && s.listened == 9.);
        assert!(!s.due(start + Duration::from_secs(17), false, false));
        assert!(s.due(start + Duration::from_secs(20), false, false));
    }

    #[test]
    fn closing_only_repeats_an_outstanding_report_if_it_failed() {
        let mut s = session(Instant::now());
        s.listened = 4.;
        s.at = 99.;
        s.point(Instant::now());
        s.listened = 2.;
        let accepted = s.closing().after_sync(true);
        assert_eq!((accepted.time_listened, accepted.current_time), (2., 99.));
        let last = s.closing().after_sync(false);
        assert_eq!((last.time_listened, last.current_time), (6., 99.));
    }
}
