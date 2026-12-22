//! Idle receiver sessions may keep Wi-Fi up through a short pause, never through the night.
use crate::*;

fn presenting(ui: &Ui) -> bool {
    let slide = &ui.immich.slideshow;
    (ui.cast_video.active && !ui.cast_video.paused)
        || (ui.plex.remote.active && !ui.plex.remote.paused)
        || (ui.jf.remote.active && !ui.jf.remote.paused)
        || (slide.active && slide.auto_advance && !slide.paused)
}

fn expired(since: &mut Option<Instant>, idle: bool, now: Instant, minutes: u16) -> bool {
    if !idle || minutes == 0 {
        *since = None;
        return false;
    }
    now.duration_since(*since.get_or_insert(now)) >= Duration::from_secs(u64::from(minutes) * 60)
}

impl Runtime {
    pub(super) fn standby_tick(&mut self, playing: bool) {
        let now = Instant::now();
        let defer = self.model.screen_off
            && !playing
            && !self.model.platform.battery.cable
            && self.dark_since.is_some_and(|at| {
                at.elapsed().as_secs() >= reborn_core::platform::WIFI_IDLE_OFF_SECS
            })
            && !self.any_casting_active()
            && !self.web_setup.is_running();
        self.defer_navidrome_retries(defer);
        self.defer_abs_retries(defer);
        let idle = self.model.screen_off
            && self.any_casting_active()
            && !playing
            && !presenting(&self.ui)
            && !self.video_cast.playing_video()
            && !self.playback.has_pending_start()
            && self.pending_reconfiguration.is_none()
            && !self.airplay_pin.video_pending()
            && self.model.platform.busy.is_none()
            && !self.model.platform.battery.cable;
        if self
            .cast_idle_since
            .is_some_and(|since| since < self.last_activity)
        {
            self.cast_idle_since = None;
        }
        if expired(
            &mut self.cast_idle_since,
            idle,
            now,
            self.model.settings.standby.cast_minutes,
        ) {
            self.cast_idle_since = None;
            if self.immich.has_photo_host() {
                self.immich_detach(true);
            }
            self.set_cast_target(reborn_core::CastTarget::ThisPlayer);
            self.checkpoint();
        }

        if self.model.screen != Screen::Battery
            || self.model.navigation.filter != "standby"
            || self.model.screen_off
        {
            self.sleep_stats_read = None;
            return;
        }
        if self
            .sleep_stats_read
            .is_none_or(|at| at.elapsed() >= Duration::from_secs(60))
        {
            self.sleep_stats_read = Some(now);
            let (current, previous, id) = power::sleep_stats();
            self.ui.sleep_stats = current;
            self.ui.previous_sleep_stats = previous;
            if !self.watch.read_history {
                if let Some(id) = id {
                    self.ui.previous_playback_hold =
                        crate::playback_watch::previous_hold(&self.root.join("logs"), &id);
                    self.watch.read_history = true;
                }
            }
            self.dirty.mark_render();
        }
        let blocker = if self.model.playback == PlaybackState::Buffering {
            Some("Buffering")
        } else if playing {
            Some("Playback")
        } else if self.any_casting_active() {
            Some("Casting")
        } else if self.navidrome_syncing() {
            Some("Downloads")
        } else if self.web_setup.is_running() {
            Some("Web Setup")
        } else if self.ui.wifi_ssh.enabled || reborn_platform::wifi_ssh::ssh_connected() {
            Some("Remote access")
        } else if self.model.library.scanning || self.query.is_some() {
            Some("Library")
        } else if self.model.platform.battery.cable {
            Some("USB power")
        } else if self.model.platform.busy.is_some()
            || self.playback.has_pending_start()
            || self.pending_reconfiguration.is_some()
        {
            Some("Busy")
        } else if self
            .headset_paused
            .is_some_and(|at| at.elapsed() < self.model.settings.standby.headset_hold())
        {
            Some("Headphones")
        } else {
            None
        };
        if blocker != self.ui.standby_blocker {
            self.ui.standby_blocker = blocker;
            self.dirty.mark_render();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resumed_playback_restarts_the_full_idle_wait() {
        let now = Instant::now();
        let later = now + Duration::from_secs(900);
        let mut since = None;
        assert!(!expired(&mut since, true, now, 15));
        assert!(!expired(&mut since, false, later, 15));
        assert!(!expired(&mut since, true, later, 15));
        assert!(expired(
            &mut since,
            true,
            later + Duration::from_secs(900),
            15
        ));
        assert!(!expired(&mut since, true, later, 0));
    }
    #[test]
    fn active_video_and_slides_prevent_receiver_timeout() {
        let mut ui = Ui::default();
        ui.cast_video.active = true;
        ui.cast_video.paused = false;
        assert!(presenting(&ui));
        ui.cast_video.paused = true;
        assert!(!presenting(&ui));
        ui.immich.slideshow.active = true;
        ui.immich.slideshow.auto_advance = true;
        assert!(presenting(&ui));
        ui.immich.slideshow.paused = true;
        assert!(!presenting(&ui));
    }
}
