//! Decide whether a status belongs to this movie before touching the playback clock.
use super::{compatible_duration, AirPlayReply, AirPlayVideo, PlaybackInfo, Timeline};

pub(super) struct Monitor {
    pub missed: u8,
    pub suspect: bool,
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
            suspect: false,
            missed: 0,
        }
    }

    fn missed_poll(&mut self, epoch: u64) -> AirPlayReply {
        self.missed += 1;
        if self.missed < 4 {
            AirPlayReply::PollMissed { epoch }
        } else if self.suspect {
            AirPlayReply::Stopped { epoch }
        } else {
            AirPlayReply::Disconnected(epoch)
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
        let Ok(info) = result else {
            return self.missed_poll(epoch);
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
            return self.missed_poll(epoch);
        }
        self.suspect = false;
        if info.stopped {
            return AirPlayReply::Stopped { epoch };
        }
        if info.ended {
            return AirPlayReply::Ended(epoch);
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
            return self.missed_poll(epoch);
        }
        if self.missed > 0 && !matches {
            return self.missed_poll(epoch);
        }
        self.missed = 0;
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
