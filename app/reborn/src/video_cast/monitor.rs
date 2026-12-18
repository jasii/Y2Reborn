//! Decide whether a status belongs to this movie before touching the playback clock.
use super::{compatible_duration, AirPlayReply, AirPlayVideo, PlaybackInfo, Timeline};

pub(super) struct Monitor {
    pub missed: u8,
    pub suspect: bool,
    pub loading: u8,
    pub duration: u64,
    previous: Option<u64>,
    startup: u8,
    seen_active: bool,
    empty: u8,
}

impl Monitor {
    pub fn new(duration: u64, previous: Option<u64>) -> Self {
        Self {
            duration,
            previous,
            startup: 6,
            seen_active: false,
            empty: 0,
            loading: 0,
            suspect: false,
            missed: 0,
        }
    }

    pub fn idle_start(&self, result: &Result<Option<PlaybackInfo>, String>) -> bool {
        if self.seen_active || self.suspect || self.missed != 0 || self.previous.is_some() {
            return false;
        }
        match result {
            Err(_) => false,
            Ok(None) => true,
            Ok(Some(s)) => {
                s.empty
                    && self.startup == 0
                    && !s.loading
                    && !s.active
                    && !s.stopped
                    && !s.failed
                    && !s.ended
            }
        }
    }

    fn missed_poll(&mut self, epoch: u64, reason: &str) -> AirPlayReply {
        self.missed += 1;
        if self.missed < 4 {
            AirPlayReply::PollMissed { epoch }
        } else if self.suspect {
            AirPlayReply::Stopped { epoch }
        } else {
            AirPlayReply::Disconnected(epoch, reason.to_owned())
        }
    }

    pub fn observe(
        &mut self,
        epoch: u64,
        client: &mut AirPlayVideo,
        timeline: &mut Timeline,
        result: Result<PlaybackInfo, String>,
    ) -> AirPlayReply {
        if !result.as_ref().is_ok_and(|s| s.empty) {
            self.empty = 0;
        }
        let info = match result {
            Ok(info) => info,
            Err(why) => {
                self.loading = 0;
                return self.missed_poll(epoch, &why);
            }
        };
        let matches = compatible_duration(self.duration, info.duration_ms);
        if info.duration_ms > 0 && !matches {
            // A session reused for a replacement can still report the outgoing movie.
            if self.startup > 0
                && self
                    .previous
                    .is_some_and(|old| old > 0 && compatible_duration(old, info.duration_ms))
            {
                self.startup -= 1;
                return AirPlayReply::Preparing(epoch);
            }
            if self.suspect {
                return AirPlayReply::Failed {
                    epoch,
                    why: "Another video is playing on AirPlay".into(),
                    fatal: true,
                };
            }
            self.suspect = true;
            return AirPlayReply::PollMissed { epoch };
        }
        if self.suspect && !(info.active && matches) {
            return self.missed_poll(epoch, "AirPlay status unavailable");
        }
        self.suspect = false;
        if info.failed {
            let why = match info.error_code {
                Some(code) => format!("AirPlay video error {code}"),
                None => "AirPlay could not play video".into(),
            };
            return AirPlayReply::Disconnected(epoch, why);
        }
        if info.stopped {
            return AirPlayReply::Stopped { epoch };
        }
        if info.ended {
            return AirPlayReply::Ended(epoch);
        }
        // A receiver still loading the item is answering. Keep its original
        // control connection alive and give remote streams up to a minute.
        if info.loading {
            self.loading += 1;
            if self.loading >= 20 {
                return AirPlayReply::Disconnected(epoch, "AirPlay buffering timed out".into());
            }
            return AirPlayReply::Preparing(epoch);
        }
        if !info.active {
            if timeline.buffering() {
                return AirPlayReply::Preparing(epoch);
            }
            if self.seen_active && info.empty && !timeline.pending() {
                self.empty += 1;
                return if self.empty >= 2 {
                    AirPlayReply::Stopped { epoch }
                } else {
                    AirPlayReply::Preparing(epoch)
                };
            }
            if self.startup > 0 && self.missed == 0 {
                self.startup -= 1;
                return AirPlayReply::Preparing(epoch);
            }
            return self.missed_poll(epoch, "AirPlay status unavailable");
        }
        if self.missed > 0 && !matches {
            return self.missed_poll(epoch, "AirPlay status unavailable");
        }
        self.missed = 0;
        self.loading = 0;
        self.seen_active = true;
        self.startup = 0;
        if self.duration == 0 {
            self.duration = info.duration_ms;
        }
        match timeline.observe(client, info) {
            Ok(Some(info)) => AirPlayReply::Info { epoch, info },
            Ok(None) => AirPlayReply::Preparing(epoch),
            Err(why) => {
                self.missed = 1;
                AirPlayReply::Failed {
                    epoch,
                    why,
                    fatal: false,
                }
            }
        }
    }
}

#[test]
fn only_idle_initial_status_permits_upgrade() {
    let mut m = Monitor::new(60000, None);
    let refused = Ok(None);
    assert!(m.idle_start(&refused));
    assert!(!m.idle_start(&Err("socket closed".into())));
    let empty = Ok(Some(PlaybackInfo {
        empty: true,
        ..Default::default()
    }));
    assert!(!m.idle_start(&empty));
    m.startup = 0;
    assert!(m.idle_start(&empty));
    m.seen_active = true;
    assert!(!m.idle_start(&refused));
    assert!(!m.idle_start(&empty));
}
