//! Input: an action, the wheel and focus, selecting a row.
use crate::*;

/// A real spin (3 steps: at Normal six detents at a spin speed of 54 ms or less) shows the
/// fast-scroll letter; a quick but steady turn (2 steps, under 66 ms) moves rows. At 2 steps the
/// letter came after four quick detents, so rows could not be read through at speed; at 4 (ten
/// detents under 45 ms, 9.2.2) two users could not reach it however hard they spun (Y2Linux #64).
const LETTER_SCROLL_STEPS: i32 = 3;
/// Letter mode moves at most one letter per this long the same way (about seven a second):
/// recorded fast spins otherwise jumped 20 to 37 letters, the whole alphabet, in one spin.
const LETTER_PACE: std::time::Duration = std::time::Duration::from_millis(150);

impl Ui {
    fn active_media_transport(&mut self, m: &AppModel, action: Action) -> Option<Effect> {
        if self.video_takeover(m) {
            return self.video_player_action(m, action);
        }
        if self.immich_takeover(m) {
            return self.immich_viewer_action(action);
        }
        if self.plex.remote.active {
            return self.plex_remote_action(action);
        }
        if self.jf.remote.active {
            return self.jellyfin_remote_action(action);
        }
        None
    }

    pub fn action(&mut self, m: &mut AppModel, tracks: &[Track], action: Action) -> Effect {
        if let Some(effect) = self.scrub_action(m, action) {
            return effect;
        }
        if let Action::Command(command) = action {
            let effect = self.run_command(m, tracks, command);
            if matches!(effect, Effect::AdjustVolume(_)) {
                self.volume_wheel = false;
            }
            return effect;
        }
        if self.face_pick(m, action) {
            return Effect::None;
        }
        let before = (m.screen, m.navigation.filter.clone());
        if m.screen == Screen::NowPlaying && m.current().is_some_and(Track::is_video) {
            self.show_video_controls();
        }
        let mut effect = self
            .lyrics_action(m, action)
            .or_else(|| self.whats_new_action(m, action))
            .unwrap_or_else(|| self.action_inner(m, tracks, action));
        // A scroll towards the end of a Navidrome album list asks for the next batch.
        if effect == Effect::None {
            if let Some(paging) = self.navidrome_paging(m).or_else(|| self.abs_paging(m)) {
                effect = paging;
            }
        }
        if matches!(effect, Effect::AdjustVolume(_)) {
            self.volume_wheel = matches!(
                action,
                Action::WheelClockwise(_) | Action::WheelCounterClockwise(_)
            );
        }
        // Cover Flow and the album page hand the centre cover to each other.
        if m.settings.album_view == reborn_core::AlbumView::CoverFlow && !self.motion_fixed {
            let kind = match (before.0, m.screen) {
                (Screen::Albums, Screen::Album) => Some(flow::TransitionKind::Open),
                (Screen::Album, Screen::Albums) => Some(flow::TransitionKind::Close),
                _ => None,
            };
            if let Some(kind) = kind {
                self.transition.set(Some(flow::Transition {
                    kind,
                    start: Instant::now(),
                }));
            }
        }
        effect
    }

    pub(crate) fn action_inner(
        &mut self,
        m: &mut AppModel,
        tracks: &[Track],
        action: Action,
    ) -> Effect {
        if !m.screen_off {
            self.normalize(m, tracks);
        }
        // The one-step update owns the screen until it restarts the player
        // or ends; Select is its Cancel while the download runs.
        if self.update_run {
            return match action {
                Action::ScreenWake => Effect::ScreenWake,
                Action::ScreenSleep | Action::PowerShort => Effect::ScreenSleep,
                Action::VolumeUp => Effect::AdjustVolume(2),
                Action::VolumeDown => Effect::AdjustVolume(-2),
                Action::Select if update_cancellable(m) => Effect::CancelDownload,
                _ => Effect::None,
            };
        }
        // Installing/restoring the root must not compete with navigation,
        // shutdown or playback. The platform owns the resulting restart.
        if matches!(
            m.platform.busy,
            Some(PlatformTask::UpdateApply | PlatformTask::UpdateRollback)
        ) || m.platform.shutting_down.is_some()
        {
            return match action {
                Action::ScreenWake => Effect::ScreenWake,
                Action::VolumeUp => Effect::AdjustVolume(2),
                Action::VolumeDown => Effect::AdjustVolume(-2),
                _ => Effect::None,
            };
        }
        if m.screen == Screen::JellyfinRemote && m.navigation.modal.is_none() {
            if let Some(effect) = self.jellyfin_remote_action(action) {
                return effect;
            }
        }
        if m.screen == Screen::PlexRemote && m.navigation.modal.is_none() {
            if let Some(effect) = self.plex_remote_action(action) {
                return effect;
            }
        }
        if m.screen == Screen::NowPlaying && m.navigation.modal.is_none() && self.video_takeover(m)
        {
            if let Some(effect) = self.video_player_action(m, action) {
                return effect;
            }
        }
        if m.screen == Screen::PlezyRemote && m.navigation.modal.is_none() {
            if let Some(effect) = self.plezy_remote_action(m, action) {
                return effect;
            }
        }
        if (m.screen == Screen::ImmichViewer
            || (m.screen == Screen::NowPlaying && self.immich_takeover(m)))
            && m.navigation.modal.is_none()
        {
            if let Some(effect) = self.immich_viewer_action(action) {
                return effect;
            }
        }
        match action {
            Action::ScreenSleep => return Effect::ScreenSleep,
            Action::ScreenWake => return Effect::ScreenWake,
            Action::PowerShort if self.close_quick_menu(m) => return Effect::None,
            Action::PowerShort => {
                if matches!(
                    m.playback,
                    reborn_core::PlaybackState::Playing | reborn_core::PlaybackState::Buffering
                ) {
                    return Effect::ScreenSleep;
                }
                // As stock: the screen goes off at once and a wake returns to
                // where the person was (the Sleep page showed "Preparing to
                // Sleep…" to a press during the preparation; Y2Linux F48).
                return Effect::Platform(reborn_core::PlatformTask::SleepRequest);
            }
            Action::PowerHold => {
                self.power_held(m);
                return Effect::None;
            }
            Action::PowerHoldCancel => {
                self.power_hold = None;
                return Effect::None;
            }
            Action::PlayPause
            | Action::PreviousTrack
            | Action::NextTrack
            | Action::SeekBackward
            | Action::SeekForward
                if m.navigation.modal.is_none()
                    && self.keyboard.is_none()
                    && self.pairing.is_none() =>
            {
                if let Some(effect) = self.active_media_transport(m, action) {
                    return effect;
                }
                return match action {
                    Action::PlayPause => Effect::TogglePlayback,
                    Action::PreviousTrack => Effect::PreviousTrack,
                    Action::NextTrack => Effect::NextTrack,
                    Action::SeekBackward => Effect::Seek(-1),
                    Action::SeekForward => Effect::Seek(1),
                    _ => Effect::None,
                };
            }
            Action::PlayPause => return Effect::TogglePlayback,
            Action::ShowNowPlaying
                if !m.screen_off
                    && m.navigation.modal.is_none()
                    && self.keyboard.is_none()
                    && self.pairing.is_none() =>
            {
                Self::go(m, Screen::NowPlaying, "");
                return Effect::None;
            }
            Action::PreviousTrack => return Effect::PreviousTrack,
            Action::NextTrack => return Effect::NextTrack,
            Action::SeekBackward => return Effect::Seek(-1),
            Action::SeekForward => return Effect::Seek(1),
            Action::VolumeUp => return Effect::AdjustVolume(2),
            Action::VolumeDown => return Effect::AdjustVolume(-2),
            _ => {}
        }
        if m.screen_off {
            return Effect::None;
        }
        if let Some(effect) = self.overlay_action(m, action) {
            return effect;
        }
        if self.pairing.is_some() {
            return match action {
                Action::Select => {
                    self.pairing = None;
                    Effect::ConfirmPairing(self.pairing_focus == 0)
                }
                Action::WheelClockwise(_) | Action::NavigateDown => {
                    self.pairing_focus = 1;
                    Effect::None
                }
                Action::WheelCounterClockwise(_) | Action::NavigateUp => {
                    self.pairing_focus = 0;
                    Effect::None
                }
                Action::Back => {
                    self.pairing = None;
                    Effect::ConfirmPairing(false)
                }
                _ => Effect::None,
            };
        }
        if self.keyboard.is_some() {
            return self.entry(m, tracks, action);
        }
        if let Some(effect) = self.mode_input(m, action) {
            return effect;
        }
        // Up Next's song moving with the wheel; Select Songs.
        if let Some(effect) = self.list_mode_input(m, tracks, action) {
            return effect;
        }
        // A playlist's song moving with the wheel (it ends when its page is left).
        if let Some(effect) = self.moving_action(m, tracks, action) {
            return effect;
        }
        if m.screen == Screen::JellyfinRemote && m.navigation.modal.is_none() {
            if let Some(effect) = self.jellyfin_remote_action(action) {
                return effect;
            }
        }
        if m.screen == Screen::PlexRemote && m.navigation.modal.is_none() {
            if let Some(effect) = self.plex_remote_action(action) {
                return effect;
            }
        }
        if m.screen == Screen::NowPlaying && m.navigation.modal.is_none() && self.video_takeover(m)
        {
            if let Some(effect) = self.video_player_action(m, action) {
                return effect;
            }
        }
        if m.screen == Screen::PlezyRemote && m.navigation.modal.is_none() {
            if let Some(effect) = self.plezy_remote_action(m, action) {
                return effect;
            }
        }
        if (m.screen == Screen::ImmichViewer
            || (m.screen == Screen::NowPlaying && self.immich_takeover(m)))
            && m.navigation.modal.is_none()
        {
            if let Some(effect) = self.immich_viewer_action(action) {
                return effect;
            }
        }
        match action {
            Action::Home => {
                if m.navigation.modal.is_some() {
                    Self::back(m);
                } else {
                    Self::home(m);
                }
                return Effect::None;
            }
            Action::Back => {
                // The search's results: Back goes up one level, to typing
                // (#44); one section alone (See All) back to all of them.
                if m.screen == Screen::Search
                    && m.navigation.modal.is_none()
                    && catalog::search_parts(&m.navigation.filter).1.is_none()
                {
                    self.open_library_search(m, tracks);
                    return Effect::None;
                }
                Self::back(m);
                return Effect::None;
            }
            Action::ContextMenu => {
                if let Some(effect) = self.media_info_hold(m, tracks) {
                    return effect;
                }
                self.open_context(m, tracks);
                return Effect::None;
            }
            Action::WheelClockwise(steps) => return self.wheel(m, tracks, steps as i32),
            Action::WheelCounterClockwise(steps) => return self.wheel(m, tracks, -(steps as i32)),
            Action::NavigateUp => {
                self.move_focus(m, tracks, -1);
                return Effect::None;
            }
            Action::NavigateDown => {
                self.move_focus(m, tracks, 1);
                return Effect::None;
            }
            Action::NavigateLeft | Action::NavigateRight => return Effect::None,
            Action::Select => {}
            _ => return Effect::None,
        }
        if m.navigation.modal.is_some() {
            return self.modal_action(m, tracks);
        }
        if m.screen == Screen::NowPlaying && self.video_takeover(m) {
            Self::go(m, Screen::VideoOptions, "");
            return Effect::None;
        }
        if m.screen == Screen::NowPlaying && m.current().is_some() {
            // Select on Now Playing opens its options; the wheel is volume
            // (or seeks: Customize > Now Playing Wheel).
            Self::open_modal(m, Modal::ContextMenu);
            m.navigation.context_target = Some(0);
            return Effect::None;
        }
        if self.row_count(m, tracks) == 0 {
            return match m.screen {
                Screen::Queue => {
                    Self::home(m);
                    Effect::None
                }
                // Select presses the button the empty list shows. Nothing Played
                // Yet, no readable storage and a scan running show none.
                s if Self::is_catalog(s)
                    && views_library::empty_copy(m).2 == Some(views_library::SCAN_FOR_MUSIC) =>
                {
                    Effect::ScanLibrary
                }
                _ => Effect::None,
            };
        }
        let Some(row) = self
            .row_at(m, tracks, m.navigation.focus)
            .filter(|row| row.enabled)
        else {
            return Effect::None;
        };
        self.select_row(m, tracks, &row.key.clone())
    }

    pub(crate) fn open_context(&mut self, m: &mut AppModel, tracks: &[Track]) {
        if self.quick_menu_hold(m) || m.navigation.modal.is_some() {
            return;
        }
        if m.screen == Screen::HomeMenu {
            self.start_home_move(m);
            return;
        }
        if m.screen == Screen::ImmichViewer
            || (m.screen == Screen::NowPlaying && self.immich_takeover(m))
        {
            Self::open_modal(m, Modal::ContextMenu);
            m.navigation.context_target = Some(0);
            return;
        }
        if m.screen == Screen::NowPlaying && self.video_takeover(m) {
            Self::go(m, Screen::VideoOptions, "");
            return;
        }
        if m.screen == Screen::NowPlaying {
            if let Some(current) = m.current() {
                if current.is_spotify() {
                    m.navigation.context_key =
                        Some(format!("sp_now:{}", current.path.to_string_lossy()));
                }
                Self::open_modal(m, Modal::ContextMenu);
                m.navigation.context_target = Some(0);
            }
            return;
        }
        let Some(row) = self
            .row_at(m, tracks, m.navigation.focus)
            .filter(|row| row.enabled)
        else {
            return;
        };
        if row.key.starts_with("im_photo:") {
            self.immich.photo_hint_seen = true;
        }
        if m.screen == Screen::Cast {
            self.cast_tests = false;
            self.cc_photo_choices = false;
        }
        if self.open_install_id(m, &row.key, &row.secondary) {
            return;
        }
        // Settings v2: holding Select on a setting explains it.
        if self.open_more(m, &row.label, &row.key) {
            return;
        }
        m.navigation.context_target = Some(m.navigation.focus);
        m.navigation.context_key = Some(if row.key.starts_with("spotify_row:") {
            self.spotify_target(m, &row.key)
                .filter(|(_, _, r)| !r.uri.is_empty())
                .map(|(key, _, r)| format!("spotify_hit:{key}\u{1f}{}", r.uri))
                .unwrap_or(row.key)
        } else {
            row.key
        });
        let rows = self.context_rows(m, tracks);
        if rows.is_empty() {
            m.navigation.context_target = None;
            m.navigation.context_key = None;
        } else {
            Self::open_modal(m, Modal::ContextMenu);
            m.navigation.modal_focus = rows
                .iter()
                .position(|r| matches!(r.kind, crate::RowKind::Check(true)))
                .unwrap_or(0);
        }
    }

    /// Context-specific wheel policy. Only long library lists honour the
    /// input layer's acceleration suggestion; every other context moves
    /// exactly one row, item or value per detent.
    pub(crate) fn wheel(&mut self, m: &mut AppModel, tracks: &[Track], suggested: i32) -> Effect {
        let direction = suggested.signum();
        if m.navigation.modal.is_none() && m.screen == Screen::NowPlaying && m.current().is_some() {
            // The layout's Now Playing wheel (Customize > Buttons; #34): seeking moves through
            // the song as holding Previous/Next does, small steps first. A station has no place
            // to move to: its wheel stays the volume. (The router does the same for the wheel.)
            use reborn_core::buttons::{Command, Control, Gesture, Layer};
            let control = if direction > 0 {
                Control::WheelForward
            } else {
                Control::WheelBack
            };
            let command =
                m.settings
                    .buttons
                    .layout()
                    .resolve(Layer::NowPlaying, control, Gesture::Press);
            let station = m.current().is_some_and(Track::is_radio);
            return match command {
                Command::SeekForward | Command::SeekBack if !station => {
                    Effect::Seek(i64::from(direction))
                }
                Command::Nothing | Command::ScrollForward | Command::ScrollBack => Effect::None,
                Command::VolumeUp
                | Command::VolumeDown
                | Command::SeekForward
                | Command::SeekBack => Effect::AdjustVolume(WHEEL_VOLUME_STEP * direction as i8),
                other => self.run_command(m, tracks, other),
            };
        }
        // The country list (≈240) and Audiobooks (Y2Reborn #27: 200 books took minutes) scroll as
        // fast as a long library list.
        let accelerate = m.navigation.modal.is_none()
            && (Self::is_catalog(m.screen)
                || crate::immich::timeline(m)
                || Self::spotify_lettered(m)
                || Self::nd_lettered(m)
                || Self::video_library(m)
                || matches!(
                    m.screen,
                    Screen::TimeZone | Screen::Audiobooks | Screen::AudiobookshelfList
                ))
            && self.row_count(m, tracks) >= ACCELERATED_LIST_MINIMUM;
        let now = Instant::now();
        // #30: while the letter shows, each detent goes to the next or the
        // previous letter, and the letter stays Letters Stay (Fast Scrolling, #256) after
        // the last one: turning back after overshooting stays by letter.
        let stay = m.settings.fast_scroll.stay();
        let lettered = accelerate && self.fast_scroll_until.is_some_and(|until| now < until);
        if accelerate
            && Self::video_library(m)
            && (lettered || suggested.abs() >= LETTER_SCROLL_STEPS)
        {
            let pages = if m.screen == Screen::PlexList {
                &mut self.plex.pages
            } else {
                &mut self.jf.pages
            };
            pages.fast_until = Some(now + stay);
        }
        let forward = direction > 0;
        if lettered
            && (Self::lettered(m) || crate::immich::timeline(m))
            && self.letter_too_soon(now, forward)
        {
            // A fast spin's detents come 31 ms apart: one letter each crossed the alphabet in a
            // second. Within LETTER_PACE of the last letter the same way, a detent only keeps the
            // letter up; turning back jumps at once (Y2Linux #64, Y2Reborn #256).
            self.fast_scroll_until = Some(now + stay);
            return Effect::None;
        }
        if let Some(target) = lettered
            .then(|| self.letter_step(m, tracks, forward))
            .flatten()
        {
            self.fast_scroll_until = Some(now + stay);
            self.letter_step_at = Some((now, forward));
            // At an end one row at a time: a rested wheel wraps as always.
            let jump = target as i32 - m.navigation.focus as i32;
            self.move_focus(m, tracks, if jump == 0 { direction } else { jump });
            if jump != 0 {
                // Reborn #91: the letter's first row at the top, whichever way the wheel turned.
                let rows = self.row_count(m, tracks);
                let last_top = rows.saturating_sub(self.visible_count(m, tracks));
                m.navigation.scroll = m.navigation.focus.min(last_top);
            }
            return Effect::None;
        }
        // Albums without letters (#171) show no letter either: the row's own first letter would be
        // the album title's, jumbled in a list ordered by artist (Y2Reborn #288).
        if accelerate && !Self::albums_by_row(m) && suggested.abs() >= LETTER_SCROLL_STEPS {
            self.fast_scroll_until = Some(now + stay);
        }
        // Albums without letters (#171) browse cover by cover: a spin moves two at most.
        let suggested = if Self::albums_by_row(m) {
            suggested.clamp(-2, 2)
        } else {
            suggested
        };
        self.move_focus(m, tracks, if accelerate { suggested } else { direction });
        Effect::None
    }

    /// A letter jump the same way as the last one came less than `LETTER_PACE` ago.
    fn letter_too_soon(&self, now: Instant, forward: bool) -> bool {
        self.letter_step_at.is_some_and(|(at, way)| {
            way == forward && now.saturating_duration_since(at) < LETTER_PACE
        })
    }

    /// Where a letter jump from the focused row lands (#30), in a list that
    /// shows its letter (`row_letter`); None elsewhere.
    pub(crate) fn letter_step(
        &self,
        m: &AppModel,
        tracks: &[Track],
        forward: bool,
    ) -> Option<usize> {
        if crate::immich::timeline(m) {
            return self.immich.date_step(m, forward);
        }
        if !Self::lettered(m) {
            return None;
        }
        if m.screen == Screen::AudiobookshelfList {
            return self.abs_letter_step(m, forward);
        }
        if Self::spotify_lettered(m) {
            return self.spotify_letters(m)?.step(m.navigation.focus, forward);
        }
        if Self::nd_lettered(m) {
            return self.nd_letter_step(m, forward);
        }
        if Self::video_library(m) {
            return self.video_letters(m)?.step(m.navigation.focus, forward);
        }
        let mut c = self.catalog.borrow_mut();
        self.ensure_catalog(&mut c, m, tracks);
        let by_artist = m.settings.album_order == reborn_core::AlbumOrder::Artist;
        c.letter_jump(tracks, m.navigation.focus, forward, m.screen, by_artist)
    }

    /// The A to Z lists that show the letter while scrolling fast: Songs
    /// (a genre's keep the library's order), Artists, Albums (a genre's too;
    /// #56: by artist, the artist's letter) and Folders.
    pub(crate) fn lettered(m: &AppModel) -> bool {
        m.navigation.modal.is_none()
            && match m.screen {
                Screen::SpotifyList => Self::spotify_lettered(m),
                Screen::Albums => !Self::albums_by_row(m),
                Screen::Artists | Screen::Folders => true,
                Screen::Tracks => m.navigation.filter.is_empty(),
                Screen::AudiobookshelfList => Self::abs_lettered(m),
                Screen::PlexList | Screen::JellyfinList => Self::video_library(m),
                Screen::NavidromeArtists
                | Screen::NavidromeAlbumList
                | Screen::NavidromePlaylist => Self::nd_lettered(m),
                _ => false,
            }
    }

    /// Albums with Fast Scrolling's Letters in Album Views off (#171): no letters, a spin moves
    /// two albums at most, so Cover Flow and the album list are browsed by their covers.
    pub(crate) fn albums_by_row(m: &AppModel) -> bool {
        m.screen == Screen::Albums && !m.settings.fast_scroll.album_views
    }

    /// The letter row `index` files under in a lettered list (`initial`).
    pub(crate) fn row_letter(&self, m: &AppModel, tracks: &[Track], index: usize) -> Option<char> {
        if !Self::lettered(m) {
            return None;
        }
        if m.screen == Screen::AudiobookshelfList {
            return self.abs_letter(m, index);
        }
        if Self::nd_lettered(m) {
            return self.nd_letter(m, index);
        }
        if Self::spotify_lettered(m) {
            return self.spotify_letters(m)?.letter(index);
        }
        if Self::video_library(m) {
            return self.video_letters(m)?.letter(index);
        }
        let mut c = self.catalog.borrow_mut();
        self.ensure_catalog(&mut c, m, tracks);
        let by_artist = m.settings.album_order == reborn_core::AlbumOrder::Artist;
        c.letter(tracks, index, m.screen, by_artist)
    }

    pub(crate) fn move_focus(&mut self, m: &mut AppModel, tracks: &[Track], delta: i32) {
        if delta == 0 {
            return;
        }
        let modal = m.navigation.modal.is_some();
        let flat_count = self
            .abs_rows(m)
            .map(|list| list.selectable())
            .or_else(|| self.window(m).map(|rows| rows.selectable()));
        let rows = if modal {
            Some(self.modal_rows(m, tracks))
        } else if !Self::is_catalog(m.screen) && m.screen != Screen::Queue && flat_count.is_none() {
            Some(self.rows(m, tracks))
        } else {
            None
        };
        let count = rows
            .as_ref()
            .map(|r| r.len())
            .or(flat_count)
            .unwrap_or_else(|| self.row_count(m, tracks));
        if count == 0 {
            return;
        }
        // A scale (an equalizer band's dB) never jumps from one end to the other.
        let scale = matches!(
            m.navigation.modal,
            Some(Modal::EqBand(_) | Modal::SleepTimer)
        );
        let wraps = match m.settings.wrap_around {
            _ if scale => false,
            // The SubWave actions (Like, Lyrics, Request, name, Stations) stop at their ends.
            _ if !modal && m.screen == Screen::SubWave => false,
            WrapAround::Off => false,
            WrapAround::Menus => modal || !Self::is_long_list(m.screen),
            WrapAround::Everywhere => true,
        };
        // A long list wraps only from a single step taken at its end after a
        // rest; a short menu at once.
        let now = Instant::now();
        let rested = count < ACCELERATED_LIST_MINIMUM
            || self
                .last_step
                .is_none_or(|at| now.duration_since(at) >= WRAP_REST);
        self.last_step = Some(now);
        // Up Next's parts, for its headings below (before `focus` borrows).
        let up_next = (!modal && m.screen == Screen::Queue).then(|| self.up_next(m, tracks));
        let focus = if modal {
            &mut m.navigation.modal_focus
        } else {
            &mut m.navigation.focus
        };
        let last = count as i32 - 1;
        let target = *focus as i32 + delta;
        let at_end = (*focus == 0 && delta < 0) || (*focus as i32 == last && delta > 0);
        let wrap = wraps && rested && delta.abs() == 1 && at_end;
        let mut next = if wrap {
            if delta > 0 {
                0
            } else {
                last as usize
            }
        } else {
            target.clamp(0, last) as usize
        };
        if let Some(rows) = rows {
            let step = delta.signum();
            let mut skipped = 0;
            while !rows[next].enabled {
                let mut n = next as i32 + step;
                if wraps && rested && delta.abs() == 1 && (n < 0 || n > last) {
                    n = n.rem_euclid(count as i32);
                }
                skipped += 1;
                if n < 0 || n > last || skipped >= count {
                    return;
                }
                next = n as usize;
            }
        }
        if !modal && matches!(m.screen, Screen::Search | Screen::Queue) {
            // The search page's and Up Next's headings are not stops.
            let catalog = self.catalog.borrow();
            let heading = |i: usize| match &up_next {
                Some(layout) => layout.row(i).is_some_and(up_next::Row::heading),
                None => catalog
                    .rows
                    .get(i)
                    .is_some_and(|r| r.search_kind() == catalog::SearchKind::Heading),
            };
            // Past an end, a heading lets a wrapping list carry on from the other.
            let may_wrap = wraps && rested && delta.abs() == 1;
            let mut hops = 0;
            while heading(next) {
                let mut n = next as i32 + delta.signum();
                if may_wrap && (n < 0 || n > last) {
                    n = n.rem_euclid(count as i32);
                }
                hops += 1;
                if n < 0 || n > last || hops >= count {
                    next = *focus;
                    break;
                }
                next = n as usize;
            }
        }
        *focus = next;
        if !modal && self.native_search(m, tracks) {
            self.scroll_search(m, tracks);
        } else if !modal && self.native_header_page(m, tracks) {
            let (lead, count) = (self.header_lead(m, tracks), self.row_count(m, tracks));
            m.navigation.scroll =
                components::header_list_first(next, lead, count, m.navigation.scroll);
        } else if !modal {
            let visible = self.visible_count(m, tracks);
            if next < m.navigation.scroll {
                m.navigation.scroll = next;
            } else if next >= m.navigation.scroll + visible {
                m.navigation.scroll = next + 1 - visible;
            }
        }
    }

    pub(crate) fn select_row(&mut self, m: &mut AppModel, tracks: &[Track], key: &str) -> Effect {
        if key == "back" {
            Self::back(m);
            return Effect::None;
        }
        if key.starts_with(crate::views_books::SERIES) {
            Self::go(m, Screen::Audiobooks, key);
            return Effect::None;
        }
        if let Some(book) = key.strip_prefix("book:") {
            Self::go(m, Screen::Book, book);
            return Effect::LoadChapters(book.to_owned());
        }
        if m.screen == Screen::Book {
            let start = match key {
                "book_resume" => Some(reborn_core::BookStart::Resume),
                "book_restart" => Some(reborn_core::BookStart::Beginning),
                _ => key
                    .strip_prefix("chapter:")
                    .and_then(|n| n.parse().ok())
                    .map(reborn_core::BookStart::Chapter),
            };
            if let Some(start) = start {
                let book = m.navigation.filter.clone();
                Self::go(m, Screen::NowPlaying, "");
                return Effect::PlayBook(book, start);
            }
        }
        if key == "home" {
            Self::home(m);
            return Effect::None;
        }
        if let Some(effect) = self.app_menu_action(m, key) {
            return effect;
        }
        if let Some(screen) = pages::service_shortcut(key) {
            Self::go(m, screen, "");
            return Effect::None;
        }
        if matches!(
            key,
            "svc_search"
                | "spotify_search"
                | "nd_search"
                | "nd_search_again"
                | "abs_search"
                | "abs_search_again"
                | "radio_search"
        ) {
            return self.start_library_search(m, tracks);
        }
        if crate::audiobookshelf_select::is_abs_screen(m.screen) {
            return self.abs_select(m, key);
        }
        if crate::navidrome_browse::is_navidrome_screen(m.screen) {
            return self.navidrome_select(m, key);
        }
        if matches!(
            m.screen,
            Screen::JellyfinRoot
                | Screen::JellyfinList
                | Screen::JellyfinItem
                | Screen::JellyfinTargets
                | Screen::JellyfinRemote
                | Screen::JellyfinSearch
        ) {
            return self.jellyfin_select(m, key);
        }
        if m.screen == Screen::MediaInfo {
            return self.media_info_select(m, key);
        }
        if matches!(
            m.screen,
            Screen::PlexRoot
                | Screen::PlexList
                | Screen::PlexItem
                | Screen::PlexTargets
                | Screen::PlexRemote
                | Screen::PlexSearch
        ) {
            return self.plex_select(m, key);
        }
        if m.screen == Screen::VideoOptions || key.starts_with("vp_") {
            return self.video_select(m, key);
        }
        if matches!(m.screen, Screen::PlezyHosts | Screen::PlezyRemote) {
            return self.plezy_select(m, key);
        }
        if matches!(
            m.screen,
            Screen::ImmichRoot | Screen::ImmichList | Screen::ImmichViewer | Screen::ImmichTargets
        ) {
            return self.immich_select(m, key);
        }
        if key.starts_with("value:") {
            self.more_about = None;
            Self::go(m, Screen::ValueDetail, key.trim_start_matches("value:"));
            return Effect::None;
        }
        if m.screen == Screen::DiagnosticSection && m.navigation.filter == "mic" {
            use crate::diagnostics::Mic;
            if key != "mic_toggle" && !reborn_core::mic_developer_tools() {
                return Effect::None;
            }
            match key {
                "mic_digital" if !self.mic.running() => self.mic = Mic::Digital,
                "mic_record" if !self.mic.running() => self.mic = Mic::Record,
                "mic_left_play" | "mic_right_play" if self.mic == Mic::Recorded => {
                    self.mic = Mic::Listen(key == "mic_right_play")
                }
                "mic_transcribe" if self.mic == Mic::Recorded => self.mic = Mic::Transcribe,
                "mic_quick" if !self.mic.running() => self.mic = Mic::Quick,
                "mic_two" if self.mic == Mic::Recorded => self.mic = Mic::Benchmark(2),
                "mic_four" if self.mic == Mic::Recorded => self.mic = Mic::Benchmark(4),
                "mic_clear" => self.mic = Mic::Ready,
                "mic_toggle" => self.mic.toggle(),
                _ => return Effect::None,
            }
            self.mic_text.clear();
            m.navigation.focus = 0;
            return Effect::None;
        }
        if let Some(id) = key.strip_prefix("diag:") {
            if id == "mic" {
                self.mic = crate::diagnostics::Mic::Ready;
            }
            Self::go(m, Screen::DiagnosticSection, id);
            return Effect::None;
        }
        if key == "update_now" || key == "update_install" {
            if !update_charge_ok(m) {
                self.flash("Connect the charger or charge to half first");
                return Effect::None;
            }
            self.update_run = true;
            return Effect::Platform(if key == "update_now" {
                // The release this page showed, and no other (Y2Reborn #192).
                PlatformTask::UpdateStage(m.platform.snapshot.update.offered_sequence)
            } else {
                PlatformTask::UpdateApply
            });
        }
        if let Some(name) = key.strip_prefix("task:") {
            return Effect::Platform(platform_task(name));
        }
        if key == "report_toggle" {
            let on = m.platform.snapshot.reports.as_ref().and_then(|r| r.enabled) == Some(true);
            return Effect::Platform(PlatformTask::ReportEnable(!on));
        }
        if key == "whats_new" {
            return self.open_whats_new(m);
        }
        if key == "report_info" {
            Self::go(m, Screen::ErrorReports, "info");
            return Effect::None;
        }
        if key == "report_save" {
            Self::go(m, Screen::ErrorReports, "save");
            return Effect::None;
        }
        if let Some(destination) = key
            .strip_prefix("report_dest:")
            .and_then(reborn_core::platform::ReportDestination::from_argument)
        {
            // A saved report always has everything, so there is no topic to
            // choose. Back to the Error Reports page (not the picker): it shows
            // the progress, then where the file went.
            while !(m.screen == Screen::ErrorReports && m.navigation.filter.is_empty())
                && !m.navigation.history.is_empty()
            {
                Self::back(m);
            }
            return Effect::Platform(PlatformTask::ReportSave(destination));
        }
        if key == "report_send" {
            // Every report holds everything: no topic to choose. The page shows
            // the progress, then the result.
            return Effect::Platform(PlatformTask::ReportSend);
        }
        if let Some(index) = key
            .strip_prefix("eq_band:")
            .and_then(|s| s.parse::<usize>().ok())
        {
            let defaults = reborn_core::flat_eq_bands();
            let bands = if m.settings.eq_bands.is_empty() {
                &defaults
            } else {
                &m.settings.eq_bands
            };
            if let Some(band) = bands.get(index) {
                let focus = (band.gain_db.round().clamp(-12., 12.) as i32 + 12) as usize;
                Self::open_modal(m, Modal::EqBand(index));
                m.navigation.modal_focus = focus;
            }
            return Effect::None;
        }
        if let Some(name) = key.strip_prefix("confirm:") {
            if let Some(action) = confirm_action(name) {
                Self::open_modal(m, Modal::Confirm(action));
            }
            return Effect::None;
        }
        if key == "eq_custom" {
            Self::go(m, Screen::Equalizer, "custom");
            return Effect::None;
        }
        if key == "eq_profile_saved" {
            return Effect::None; // already playing; its file is gone
        }
        if key == "eq_profile" {
            // The list shows what is on the storage now (files arrive over MTP).
            Self::go(m, Screen::Equalizer, "profile");
            return Effect::ScanEqProfiles;
        }
        if let Some(index) = key
            .strip_prefix("eq_profile_file:")
            .and_then(|s| s.parse::<usize>().ok())
        {
            return self
                .eq_profiles
                .get(index)
                .map_or(Effect::None, |f| Effect::ImportEqProfile(f.path.clone()));
        }
        if m.screen == Screen::Battery && m.navigation.filter == "standby" {
            let p = &mut m.settings.standby;
            match key {
                "standby_off" => {
                    p.shutdown_hours = match p.shutdown_hours {
                        0 => 2,
                        2 => 4,
                        4 => 8,
                        8 => 24,
                        _ => 0,
                    }
                }
                "standby_cast" => {
                    p.cast_minutes = match p.cast_minutes {
                        0 => 5,
                        5 => 15,
                        15 => 30,
                        30 => 60,
                        _ => 0,
                    }
                }
                "standby_headset" => {
                    p.headset_minutes = match p.headset_minutes {
                        0 => 5,
                        5 => 15,
                        15 => 30,
                        _ => 0,
                    }
                }
                _ => return Effect::None,
            }
            return Effect::Checkpoint;
        }
        if key == "date_time" {
            // From the clock as it reads now.
            date_time::begin(self, m);
            Self::go(m, Screen::DateTime, "");
            return Effect::None;
        }
        if key.starts_with("date_") && date_time::network_time(m) {
            return Effect::None;
        }
        if let Some(field) = key.strip_prefix("date_field:").and_then(date_time::field) {
            let focus = date_time::picker(self, m, field).1;
            Self::open_modal(m, Modal::DateField(field));
            m.navigation.modal_focus = focus;
            return Effect::None;
        }
        if key == "date_set" {
            if m.platform.busy.is_some() {
                self.flash("Try again in a moment.");
                return Effect::None;
            }
            return match date_time::instant(self, m) {
                Ok(utc) => {
                    // Back to Display, whose row shows the clock it sets.
                    self.date_draft = None;
                    Self::back(m);
                    Effect::Platform(PlatformTask::SetClock(utc))
                }
                Err(why) => {
                    self.flash(why);
                    Effect::None
                }
            };
        }
        if key == "time_zone" {
            // Open at the choice in use.
            Self::go(m, Screen::TimeZone, "");
            m.navigation.focus = time_zone::focus(self, m);
            return Effect::None;
        }
        if let Some(code) = key.strip_prefix("tz_country:") {
            let Some((_, _, zones)) = reborn_core::clock::countries()
                .iter()
                .find(|(c, _, _)| *c == code)
            else {
                return Effect::None;
            };
            // One zone: chosen at once; several: the country's cities.
            if let Some(zone) = time_zone::single_zone(zones) {
                return Effect::SetTimeZone(zone.into());
            }
            Self::go(m, Screen::TimeZone, format!("country:{code}"));
            m.navigation.focus = time_zone::focus(self, m);
            return Effect::None;
        }
        if key == "version" {
            self.version_taps = self.version_taps.saturating_add(1);
            if self.version_taps >= VERSION_TAPS {
                self.version_taps = 0;
                Self::go(m, Screen::SettingsSystem, "");
            } else if self.version_taps >= 3 {
                self.flash(format!(
                    "{} more taps for the service menu",
                    VERSION_TAPS - self.version_taps
                ));
            }
            return Effect::None;
        }
        if let Some(choice) = play_options::header_choice(key) {
            return self.play_page(m, tracks, choice);
        }
        // Music's Recently Added, Recently Played and Most Played: Songs in their order.
        if let Some(filter) = key.strip_prefix("list:") {
            if play_options::list_title(filter).is_some() {
                Self::go(m, Screen::Tracks, filter);
            }
            return Effect::None;
        }
        if key == "playlists" {
            Self::go(m, Screen::Playlists, "");
            self.playlists.loading = !self.playlists.loaded;
            return Effect::Playlist(Box::new(reborn_core::PlaylistRequest::Refresh));
        }
        if matches!(m.screen, Screen::Playlists | Screen::Playlist) {
            return self.playlist_select(m, tracks, key);
        }
        if key == "search" || key == catalog::SEARCH_FIELD {
            return self.start_library_search(m, tracks);
        }
        if key == catalog::SEARCH_PLAY_ALL {
            return self.play_page(m, tracks, play_options::Choice::Play);
        }
        if let Some((screen, filter)) = pages::sub_page(key) {
            Self::go(m, screen, filter);
            m.navigation.focus = crate::customize::picker_focus(self, m, key);
            return Effect::None;
        }
        if key == reborn_core::SUBWAVE_PLACE {
            if self.radio.now.as_ref().is_some_and(|now| now.subwave) {
                Self::go(m, Screen::SubWave, "");
                return Effect::None;
            }
            let default = self
                .radio
                .subwave_default
                .as_deref()
                .and_then(|url| self.radio.subwave_stations.iter().find(|s| s.url == url))
                .cloned();
            if let Some(station) = default {
                self.radio.now = Some(station.clone());
                Self::go(m, Screen::SubWave, "");
                return Effect::Radio(reborn_core::RadioRequest::PlayStation(Box::new(station)));
            }
            Self::go(m, Screen::SubWaveStations, "");
            return Effect::None;
        }
        if key == "subwave_stations" && m.screen == Screen::SubWaveAccount {
            Self::go(m, Screen::SubWaveStations, "");
            return Effect::None;
        }
        if key == "web_setup_start" {
            return Effect::StartWebSetup;
        }
        if key == "web_setup_stop" {
            return Effect::StopWebSetup;
        }
        if key == "wifi_ssh_toggle" {
            return Effect::WifiSshToggle;
        }
        if key == "wifi_ssh_pw_toggle" {
            return Effect::WifiSshPasswordToggle;
        }
        if let Some(screen) = route(key) {
            if screen == Screen::Cast {
                self.open_cast(m);
                return Effect::None;
            }
            Self::go(m, screen, "");
            if screen == Screen::NavidromeRoot && !self.nd_online() && self.navidrome.signed_in {
                m.navigation.focus = self
                    .rows(m, tracks)
                    .iter()
                    .position(|r| r.key == "nd_synced")
                    .unwrap_or(0);
            }
            if screen == Screen::JellyfinRoot
                && self.jf.signed_in
                && self.online()
                && !matches!(
                    self.jf.entries.get("continue"),
                    Some(crate::navidrome_browse::Load::Loading)
                )
            {
                return self.jellyfin_ask(reborn_core::video_cast::JellyfinRead::ContinueWatching);
            }
            if screen == Screen::Balance {
                // 21 rows: open on the current balance, not Left +10 dB.
                m.navigation.focus =
                    (m.settings.balance + reborn_core::MAX_BALANCE).max(0) as usize;
            }
            // The picker lists what is installed now (skins arrive over MTP).
            return if screen == Screen::Theme {
                Effect::ScanThemes
            } else {
                Effect::None
            };
        }
        if let Some(effect) = self.setting(m, key) {
            self.keep_home_focus(m, tracks, &effect);
            return effect;
        }
        match m.screen {
            Screen::Artists => Self::go(m, Screen::Artist, key),
            Screen::Genres => Self::go(m, Screen::Albums, key),
            // A genre's albums start with all of its songs.
            Screen::Albums if key == "all_songs" => {
                Self::go(m, Screen::Tracks, m.navigation.filter.clone())
            }
            Screen::Albums => Self::go(m, Screen::Album, key),
            Screen::Folders if !key.starts_with("track:") => Self::go(m, Screen::Folders, key),
            // An album, or on a genre's album its whole tracklist (#50).
            Screen::Artist | Screen::Album if key.starts_with("album:") => {
                Self::go(m, Screen::Album, key)
            }
            // See All: that section alone, Back returns (#44).
            Screen::Search if key == catalog::SEARCH_FILTER => {
                self.search_filter = self.search_filter.next(&self.search_sources());
                let (query, _) = catalog::search_parts(&m.navigation.filter);
                let query = query.to_owned();
                return self.search_remote(&query, 1);
            }
            Screen::Search if key.starts_with("spotify_online:") => {
                let query = &key["spotify_online:".len()..];
                return self.spotify_open(
                    m,
                    format!("search:{query}"),
                    &format!("Spotify: {query}"),
                );
            }
            Screen::Search if key.starts_with("spotify_hit:") => {
                return self.spotify_select(m, key)
            }
            Screen::Search if key.starts_with("im_album:") => return self.immich_select(m, key),
            Screen::Search if key.starts_with("subwave_play:") || key.starts_with("station:") => {
                return self.radio_select(m, key)
            }
            Screen::Search if key.starts_with("nd_") => return self.navidrome_select(m, key),
            Screen::Search if key.starts_with("abs_") => return self.abs_select(m, key),
            Screen::Search if key.starts_with("jf_") => return self.jellyfin_select(m, key),
            Screen::Search if key.starts_with("px_") => return self.plex_select(m, key),
            Screen::Search if key.starts_with(catalog::SEARCH_SEE_ALL) => {
                let (query, _) = catalog::search_parts(&m.navigation.filter);
                let section = &key[catalog::SEARCH_SEE_ALL.len()..];
                let filter = format!("{query}\u{1f}{section}");
                Self::go(m, Screen::Search, filter);
            }
            Screen::Search if key.starts_with("playlist:") => {
                let path = key
                    .strip_prefix("playlist:")
                    .and_then(|i| i.parse::<usize>().ok())
                    .and_then(|i| self.playlists.lists.get(i))
                    .map(|p| p.path.to_string_lossy().into_owned());
                if let Some(path) = path {
                    Self::go(m, Screen::Playlist, path);
                }
            }
            Screen::Search if key.starts_with("artist:") => Self::go(m, Screen::Artist, key),
            Screen::Search if key.starts_with("album:") => Self::go(m, Screen::Album, key),
            Screen::Search => return self.play_track(m, tracks, key),
            Screen::Artist | Screen::Album | Screen::Tracks | Screen::Folders | Screen::Videos => {
                if key == "artist_albums" {
                    Self::go(m, Screen::Albums, m.navigation.filter.clone());
                    return Effect::None;
                }
                if key.starts_with("track:") {
                    return self.play_track(m, tracks, key);
                }
            }
            Screen::Queue => {
                // A song from the history plays now, before what was playing.
                if let Some(lib) = key.strip_prefix("hist:").and_then(|v| v.parse().ok()) {
                    Self::go(m, Screen::NowPlaying, "");
                    return Effect::PlayNow(lib);
                }
                if let Some(index) = self.queue_target(m, Some(key)) {
                    Self::go(m, Screen::NowPlaying, "");
                    if index == m.queue_position {
                        return Effect::None;
                    }
                    return Effect::PlayQueue(index);
                }
            }
            Screen::Spotify | Screen::SpotifyList => return self.spotify_select(m, key),
            Screen::Bluetooth => return self.bluetooth_select(m, key),
            Screen::Wifi => return self.wifi_select(m, key),
            Screen::Radio
            | Screen::RadioStations
            | Screen::RadioCategories
            | Screen::RadioInfo
            | Screen::SubWave
            | Screen::SubWaveRequest => return self.radio_select(m, key),
            _ => {}
        }
        Effect::None
    }
}
