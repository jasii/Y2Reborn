use super::{Duration, Event, Instant, Item, Load, Loss, MediaStatus, PlayerState, Session};

#[derive(Clone, Copy)]
pub(super) struct PendingSeek {
    pub(super) request: u64,
    pub(super) autoplay: bool,
    target: u64,
    sent: Instant,
}

impl Session {
    pub(super) fn single_video(&self) -> bool {
        self.queue.len() == 1
            && self
                .queue
                .front()
                .is_some_and(|i| !i.media.live && i.media.is_video())
    }

    pub(crate) fn skip_seconds(&mut self, delta: i32) -> Result<(), Loss> {
        let from = self.replacement_position();
        self.seek(from.saturating_add_signed(i64::from(delta) * 1000))
    }

    pub(super) fn replacement_position(&self) -> u64 {
        self.want_seek
            .or_else(|| self.pending_seek.as_ref().map(|s| s.target))
            .unwrap_or_else(|| self.position_ms())
    }

    pub(super) fn limit_video_seek(&self, ms: u64) -> u64 {
        if self.single_video() {
            if let Some(duration) = self
                .queue
                .front()
                .map(|i| i.media.duration_ms)
                .filter(|d| *d > 0)
            {
                // Seeking right to the end can make Cast immediately finish the movie.
                return ms.min(duration.saturating_sub(1000));
            }
        }
        ms
    }

    pub(super) fn track_pending_seek(&mut self, request: u64, target: u64) {
        if self.queue.front().is_some_and(|i| !i.media.live) {
            self.pending_seek = Some(PendingSeek {
                request,
                target,
                autoplay: self.autoplay,
                sent: Instant::now(),
            });
        }
    }

    /// Ignore a poll from before the seek and buffering updates without a reliable
    /// clock. A broadcast near the target can confirm a seek with a lost reply.
    pub(super) fn awaiting_pending_seek(
        &mut self,
        status: &MediaStatus,
        state: PlayerState,
    ) -> bool {
        let Some(seek) = &self.pending_seek else {
            return false;
        };
        let near = status
            .current_time
            .is_some_and(|s| ((s * 1000.0) as u64).abs_diff(seek.target) <= 5000);
        if state == PlayerState::Buffering || status.current_time.is_none() || !near {
            return true;
        }
        self.pending_seek = None;
        false
    }

    /// A rejected seek can leave the media idle while the Cast app is fine.
    /// Reload once in that app, preserving the most recent requested position.
    /// load() clears the seek so a failing reload follows normal error handling.
    pub(super) fn retry_pending_seek(&mut self) -> Result<(), Loss> {
        let (Some(seek), Some(current)) = (self.pending_seek.take(), self.queue.front().cloned())
        else {
            return Ok(());
        };
        self.reload_seek(
            current,
            self.want_seek.unwrap_or(seek.target),
            seek.autoplay,
        )
    }

    pub(super) fn reload_seek(
        &mut self,
        current: Item,
        start_ms: u64,
        autoplay: bool,
    ) -> Result<(), Loss> {
        let rate = self.desired_rate;
        let next = self.queue.get(1).cloned();
        self.load(Load {
            current,
            next,
            start_ms,
            autoplay,
        })?;
        self.restore_rate = rate;
        if !self.single_video() {
            self.seek_reload = Some(start_ms);
        }
        Ok(())
    }

    pub(super) fn media_failed(&mut self, events: &mut Vec<Event>, message: String) {
        let Some(entry) = self.queue.front().map(|item| item.entry) else {
            return;
        };
        if let Some(position_ms) = self.seek_reload.take() {
            let position_ms = self.want_seek.unwrap_or(position_ms);
            self.clear_media();
            events.push(Event::SeekFailed { entry, position_ms });
        } else {
            self.clear_media();
            events.push(Event::Failed { entry, message });
        }
    }

    pub(super) fn expire_pending_seek(&mut self, now: Instant) -> Result<(), Loss> {
        if self
            .pending_seek
            .as_ref()
            .is_some_and(|s| now.duration_since(s.sent) >= Duration::from_secs(10))
        {
            self.pending_seek = None;
            if self.want_seek.is_some() {
                self.flush_wants()?;
            } else {
                let request = self.next_request();
                self.send_app(super::msg::NS_MEDIA, super::msg::get_status(request))?;
            }
        }
        Ok(())
    }
}
