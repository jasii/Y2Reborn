//! AirPlay 1 and 2 share a movie clock and absolute scrub commands.
use super::{AirPlayVideo, Instant, PlaybackInfo, TransportCommand, TICKS_PER_MS};

pub(super) struct Timeline {
    position: u64,
    at: Instant,
    pub(super) paused: bool,
    target: Option<u64>,
    sent: Option<u64>,
    retried: bool,
    stale: u8,
    acknowledged: bool,
    grace: u8,
}

impl Timeline {
    pub(super) fn new(position: u64) -> Self {
        Self {
            position,
            at: Instant::now(),
            paused: false,
            target: None,
            sent: None,
            retried: false,
            stale: 0,
            acknowledged: false,
            grace: 0,
        }
    }

    fn now(&self) -> u64 {
        if self.paused {
            self.position
        } else {
            self.position
                .saturating_add(self.at.elapsed().as_millis() as u64)
        }
    }

    pub(super) fn pending(&self) -> bool {
        self.target.is_some()
    }
    pub(super) fn in_flight(&self) -> bool {
        self.sent.is_some()
    }

    pub(super) fn set_paused(
        &mut self,
        client: &mut AirPlayVideo,
        paused: bool,
    ) -> Result<(), String> {
        client.set_rate(!paused)?;
        self.position = self.now();
        self.at = Instant::now();
        self.paused = paused;
        Ok(())
    }

    pub(super) fn request(&mut self, cmd: &TransportCommand, duration: u64) -> bool {
        let target = match cmd {
            TransportCommand::SeekTicks(ticks) => ticks / TICKS_PER_MS,
            TransportCommand::SkipSeconds(delta) => self
                .target
                .unwrap_or_else(|| self.now())
                .saturating_add_signed(i64::from(*delta) * 1000),
            _ => return false,
        };
        self.target = Some(if duration == 0 {
            target
        } else {
            target.min(duration.saturating_sub(1000))
        });
        self.retried = false;
        self.stale = 0;
        self.acknowledged = false;
        self.grace = 4;
        true
    }

    pub(super) fn send(&mut self, client: &mut AirPlayVideo) -> Result<(), String> {
        if let Some(target) = self.target {
            self.sent = Some(target);
            self.stale = 0;
            self.at = Instant::now();
            client.scrub(target)?;
        }
        Ok(())
    }

    pub(super) fn buffering(&mut self) -> bool {
        if self.pending() && self.grace > 0 {
            self.grace -= 1;
            return true;
        }
        false
    }

    /// A missing response does not imply the TV missed the scrub. Check its
    /// clock before resending, and only after the worker verifies the movie.
    pub(super) fn observe(
        &mut self,
        client: &mut AirPlayVideo,
        mut info: PlaybackInfo,
    ) -> Result<Option<PlaybackInfo>, String> {
        if !info.has_rate {
            info.paused = self.paused;
        }
        if !info.has_position {
            info.position_ms = self.position;
        }
        if let Some(target) = self.target {
            if self.sent != Some(target) {
                self.send(client)?;
                return Ok(None);
            }
            self.acknowledged |= info
                .seek_ack_ms
                .is_some_and(|ms| ms.abs_diff(target) <= 2500);
            if !info.has_position {
                if self.buffering() {
                    return Ok(None);
                }
                self.target = None;
                self.sent = None;
                return Err("AirPlay did not confirm the seek".into());
            }
            let elapsed = if self.paused {
                0
            } else {
                self.at.elapsed().as_millis() as u64
            };
            let reached = info.position_ms.saturating_add(2500) >= target
                && info.position_ms <= target.saturating_add(elapsed).saturating_add(2500);
            // An accepted command may still be settling. Wait for a second
            // fresh sample before resending. Never repeat an acknowledged seek.
            if !reached {
                self.stale += 1;
                let limit = if self.acknowledged { 3 } else { 2 };
                if self.stale < limit {
                    return Ok(None);
                }
            }
            if !reached && !self.retried && !self.acknowledged {
                self.retried = true;
                self.send(client)?;
                return Ok(None);
            }
            self.target = None;
            self.sent = None;
            if !reached {
                return Err("AirPlay could not seek to that position".into());
            }
            if self.paused != info.paused {
                client.set_rate(!self.paused)?;
                info.paused = self.paused;
            }
        }
        self.position = info.position_ms;
        self.at = Instant::now();
        self.paused = info.paused;
        Ok(Some(info))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rapid_skips_use_the_last_target_and_respect_movie_bounds() {
        let mut clock = Timeline::new(10_000);
        clock.paused = true;
        for (seconds, expected) in [
            (30, 40_000),
            (30, 70_000),
            (-15, 55_000),
            (30, 79_000),
            (-100, 0),
        ] {
            assert!(clock.request(&TransportCommand::SkipSeconds(seconds), 80_000));
            assert_eq!(clock.target, Some(expected));
        }
        clock.request(&TransportCommand::SeekTicks(1234 * TICKS_PER_MS), 0);
        assert_eq!(clock.target, Some(1234));
        for _ in 0..4 {
            assert!(clock.buffering());
        }
        assert!(!clock.buffering());
    }
}
