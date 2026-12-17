//! The sleep timer: playback pauses after the chosen minutes (the volume
//! fading out over the last seconds) or when the chapter or song playing ends.
//! It lives only in memory: a restart ends it.
use crate::Runtime;
use reborn_core::{PlaybackState, SleepChoice, SleepItem, SleepTimer};
use reborn_observability::Level;
use serde_json::json;
use std::time::{Duration, Instant};

/// Linear amplitude, independent of the volume control's decibel curve.
fn sleep_level(left: Duration, fade: Duration) -> u64 {
    if left >= fade {
        1000
    } else {
        (left.as_secs_f64() / fade.as_secs_f64() * 1000.).round() as u64
    }
}

/// Whether moving from `before` to `now` played out the queue: the entry that ended was the
/// last one (a chapter change inside it is not its end).
fn ended_the_queue(before: SleepItem, now: SleepItem, queue: &[reborn_core::QueueEntryId]) -> bool {
    before.0.is_some() && before.0 != now.0 && before.0.as_ref() == queue.last()
}

impl Runtime {
    pub(crate) fn set_sleep_timer(&mut self, choice: SleepChoice) {
        self.model.sleep_grace = None;
        self.end_sleep_fade();
        let item = self.model.sleep_item();
        self.model.sleep_timer = match choice {
            SleepChoice::Off => None,
            SleepChoice::Minutes(m) => Some(SleepTimer {
                choice,
                until: Some(Instant::now() + Duration::from_secs(u64::from(m) * 60)),
                item,
            }),
            SleepChoice::EndOfItem | SleepChoice::EndOfQueue => Some(SleepTimer {
                choice,
                until: None,
                item,
            }),
        };
        // Y2Reborn #208: a report could not say whether a timer was set, which, or when it ended.
        self.log_sleep_timer("set", choice);
        self.dirty.mark_render();
    }

    /// One `sleep_timer` event: what the listener chose, or what ended the timer.
    fn log_sleep_timer(&self, event: &'static str, choice: SleepChoice) {
        let choice = match choice {
            SleepChoice::Off => "off".to_owned(),
            SleepChoice::Minutes(m) => format!("{m} min"),
            SleepChoice::EndOfItem => "end of item".to_owned(),
            SleepChoice::EndOfQueue => "end of queue".to_owned(),
        };
        self.log.emit(
            Level::Info,
            "sleep_timer",
            event,
            "Sleep timer",
            None,
            json!({"choice": choice, "position_ms": self.model.position_ms}),
        );
    }

    /// The listener moved to another song or chapter: an "end of song" timer
    /// follows it while they listen and ends when they start afresh.
    pub(crate) fn sleep_timer_follows_listener(&mut self, before: SleepItem, was_playing: bool) {
        let Some(timer) = self.model.sleep_timer else {
            return;
        };
        let now = self.model.sleep_item();
        self.model.sleep_timer = timer.after_listener_moved(before, now, was_playing);
        if self.model.sleep_timer.is_none() {
            self.log_sleep_timer("ended", timer.choice);
            self.ui.flash("Sleep timer off");
        }
        if self.model.sleep_timer != Some(timer) {
            self.dirty.mark_render();
        }
    }

    /// Restore the live stream without changing the listener’s saved volume.
    fn end_sleep_fade(&mut self) {
        if std::mem::take(&mut self.sleep_fading) {
            self.playback.set_sleep_level(1000);
        }
    }

    /// Whether a timed sleep fades now or within a second: the fade steps with every pass of the
    /// main loop, so dark playback keeps its quick passes then.
    pub(crate) fn sleep_fade_near(&self) -> bool {
        let seconds = self.model.settings.sleep_fade.seconds();
        seconds > 0
            && !self.casting()
            && matches!(
                self.model.playback,
                PlaybackState::Playing | PlaybackState::Buffering
            )
            && self
                .model
                .sleep_timer
                .and_then(|timer| timer.until)
                .is_some_and(|until| {
                    until.saturating_duration_since(Instant::now())
                        < Duration::from_secs(seconds + 1)
                })
    }

    /// Check the live route as well as the queue. A Bluetooth loss can be
    /// visible before the player has switched its output back to the jack.
    fn sleep_grace_minutes(&self) -> Option<u16> {
        let minutes = self.model.grace_minutes(Instant::now())?;
        if self.sleep_prepared
            || self.lost_peer.is_some()
            || self.jack_pending.is_some()
            || self.pending_reconfiguration.is_some()
            || self.ui.video_output.is_some()
        {
            return None;
        }
        if let reborn_core::AudioOutput::Bluetooth(address) = &self.model.output {
            if !self
                .bt_state
                .devices
                .iter()
                .any(|d| d.connected && d.address.eq_ignore_ascii_case(address))
            {
                return None;
            }
        }
        Some(minutes)
    }

    pub(crate) fn resume_sleep_timer(&mut self) -> Result<(), String> {
        let minutes = self.sleep_grace_minutes();
        self.model.sleep_grace = None;
        let Some(minutes) = minutes else {
            return Ok(());
        };
        // Continue the actual pause point, even if books normally rewind on Play.
        self.paused_at = None;
        if self.casting() {
            self.cast_play()?;
        } else if !self.resume_in_place() {
            self.load()?;
        }
        if matches!(
            self.model.playback,
            PlaybackState::Playing | PlaybackState::Buffering
        ) {
            self.set_sleep_timer(SleepChoice::Minutes(minutes));
            if !self.model.screen_off {
                self.ui.flash(format!("Timer restarted for {minutes} min"));
            }
        }
        Ok(())
    }

    /// Every pass of the main loop: fade, pause when due.
    pub(crate) fn sleep_timer_tick(&mut self) {
        let Some(timer) = self.model.sleep_timer else {
            if self.model.sleep_grace.is_some() && self.sleep_grace_minutes().is_none() {
                self.model.sleep_grace = None;
                self.dirty.mark_render();
            }
            self.sleep_time_shown = None;
            self.end_sleep_fade();
            return;
        };
        let now = Instant::now();
        let shown = timer
            .seconds_left(now)
            .map(|s| if s <= 60 { (0, s) } else { (s.div_ceil(60), 0) });
        if shown != self.sleep_time_shown {
            self.sleep_time_shown = shown;
            if !self.model.screen_off {
                self.dirty.mark_render();
            }
        }
        let playing = matches!(
            self.model.playback,
            PlaybackState::Playing | PlaybackState::Buffering
        );
        if let Some(until) = timer.until {
            let left = until.saturating_duration_since(now);
            let fade = Duration::from_secs(self.model.settings.sleep_fade.seconds());
            if left.is_zero() {
                self.model.sleep_timer = None;
                self.log_sleep_timer(if playing { "paused" } else { "ended" }, timer.choice);
                if playing {
                    self.pause();
                    self.model.sleep_grace =
                        reborn_core::SleepGrace::after_pause(timer, &self.model, Instant::now());
                    self.ui.flash("Sleep timer paused playback");
                }
                self.end_sleep_fade();
                self.dirty.mark_both();
            } else if playing && left < fade && !self.casting() {
                self.playback.set_sleep_level(sleep_level(left, fade));
                self.sleep_fading = true;
            } else if left >= fade || self.casting() {
                self.end_sleep_fade();
            }
            return;
        }
        if self.model.playback == PlaybackState::Stopped {
            self.model.sleep_timer = None;
            self.log_sleep_timer("ended", timer.choice);
            self.dirty.mark_render();
            return;
        }
        if !playing || self.model.sleep_item() == timer.item {
            return;
        }
        // End of Queue: only the last entry's end pauses; before it the timer moves on.
        if timer.choice == SleepChoice::EndOfQueue
            && !ended_the_queue(
                timer.item,
                self.model.sleep_item(),
                &self.model.queue_entry_ids,
            )
        {
            self.model.sleep_timer = Some(SleepTimer {
                item: self.model.sleep_item(),
                ..timer
            });
            return;
        }
        // The chapter or song ended: pause, ready to start the next one from
        // its beginning.
        self.model.sleep_timer = None;
        self.log_sleep_timer("paused", timer.choice);
        let start = self
            .model
            .book_part()
            .and_then(|(book, part)| {
                let at = book.chapter_at(part, self.model.position_ms)?;
                book.chapter_span(at).map(|(start, _)| start)
            })
            .unwrap_or(0);
        self.pause();
        self.release_hold();
        self.model.position_ms = start;
        self.ui.flash("Sleep timer paused playback");
        self.dirty.mark_both();
        self.checkpoint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_last_entry_ending_ends_the_queue() {
        use reborn_core::QueueEntryId as E;
        let queue = [E(1), E(2), E(3)];
        let at = |id| (Some(E(id)), None);
        assert!(
            !ended_the_queue(at(1), at(2), &queue),
            "the next song: go on"
        );
        assert!(
            ended_the_queue(at(3), at(1), &queue),
            "Repeat All wrapped: pause"
        );
        assert!(
            !ended_the_queue((Some(E(3)), Some(1)), (Some(E(3)), Some(2)), &queue),
            "a chapter inside the last part is not its end"
        );
    }

    #[test]
    fn sleep_gain_is_linear_over_the_selected_interval() {
        let fade = Duration::from_secs(reborn_core::SleepFade::default().seconds());
        assert_eq!(fade, Duration::from_secs(30));
        assert_eq!(sleep_level(Duration::from_secs(60), fade), 1000);
        assert_eq!(sleep_level(Duration::from_secs(15), fade), 500);
        assert_eq!(sleep_level(Duration::from_secs(3), fade), 100);
        assert_eq!(sleep_level(Duration::ZERO, fade), 0);
        assert_eq!(sleep_level(Duration::from_secs(1), Duration::ZERO), 1000);
    }
}
