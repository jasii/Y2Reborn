//! The modal and context menus and the Now Playing entry points.
use crate::*;

impl Ui {
    pub(crate) fn modal_action(&mut self, m: &mut AppModel, tracks: &[Track]) -> Effect {
        let rows = self.modal_rows(m, tracks);
        let Some(row) = rows.get(m.navigation.modal_focus).filter(|r| r.enabled) else {
            return Effect::None;
        };
        let key = row.key.clone();
        if m.screen == Screen::Cast && m.navigation.modal == Some(Modal::ContextMenu) {
            if key == "cc_photos" {
                self.cc_photo_choices = !self.cc_photo_choices;
                return Effect::None;
            }
            if key.starts_with("cc_photos:") {
                self.cc_photo_choices = false;
                if let Some(index) = rows.iter().position(|row| row.key == "cc_photos") {
                    m.navigation.modal_focus = index;
                }
            }
            if key == "cast_tests" {
                self.cast_tests = !self.cast_tests;
                return Effect::None;
            }
            if key.starts_with("cast_set:") {
                Self::close_modal(m);
            }
            return self.setting(m, &key).unwrap_or(Effect::None);
        }
        match m.navigation.modal.clone() {
            Some(Modal::OutputPicker) => {
                Self::close_modal(m);
                match key.strip_prefix("output:") {
                    Some("wired") => Effect::Output(AudioOutput::Wired),
                    Some(path) => Effect::BluetoothDevice {
                        path: path.into(),
                        operation: "output".into(),
                    },
                    None => Effect::None,
                }
            }
            Some(Modal::CodecPicker) => {
                Self::close_modal(m);
                let preference = self
                    .bluetooth
                    .codec_choices
                    .iter()
                    .copied()
                    .find(|c| key == format!("codec:{}", c.label()));
                preference
                    .map(Effect::SetCodecPreference)
                    .unwrap_or(Effect::None)
            }
            Some(Modal::EqBand(index)) => {
                Self::close_modal(m);
                key.strip_prefix("eq_gain:")
                    .and_then(|s| s.parse::<i8>().ok())
                    .map(|gain_db| Effect::SetEqBandGain { index, gain_db })
                    .unwrap_or(Effect::None)
            }
            Some(Modal::SleepTimer) => {
                if key == "sleep_fade" {
                    return Effect::CycleSleepFade;
                }
                Self::close_modal(m);
                if key == "sleep_restart" {
                    return self.restart_sleep_timer(m);
                }
                match key.strip_prefix("sleep_set:") {
                    Some("off") => Effect::SetSleepTimer(reborn_core::SleepChoice::Off),
                    Some("end") => Effect::SetSleepTimer(reborn_core::SleepChoice::EndOfItem),
                    Some("queue") => Effect::SetSleepTimer(reborn_core::SleepChoice::EndOfQueue),
                    Some(n) => n
                        .parse()
                        .map(|n| Effect::SetSleepTimer(reborn_core::SleepChoice::Minutes(n)))
                        .unwrap_or(Effect::None),
                    None => Effect::None,
                }
            }
            Some(Modal::BookSpeed | Modal::SlideDuration) => Effect::None,
            Some(Modal::DateField(field)) => {
                Self::close_modal(m);
                if let Some(n) = key.strip_prefix("date_value:").and_then(|s| s.parse().ok()) {
                    date_time::choose(self, m, field, n);
                    // Time: the hour, then the minute.
                    if let Some(next) = date_time::then(field) {
                        let focus = date_time::picker(self, m, next).1;
                        Self::open_modal(m, Modal::DateField(next));
                        m.navigation.modal_focus = focus;
                    }
                }
                Effect::None
            }
            Some(Modal::Confirm(ConfirmAction::KeepButtons)) => {
                self.keep_buttons(m, key == "confirm")
            }
            Some(Modal::Confirm(confirm)) => {
                if key == "cancel" {
                    Self::close_modal(m);
                    return Effect::None;
                }
                let context = m.navigation.context_key.clone();
                Self::close_modal(m);
                match confirm {
                    ConfirmAction::ForgetBluetooth => context
                        .as_deref()
                        .and_then(|s| s.strip_prefix("bt_device:"))
                        .filter(|path| self.bluetooth.devices.iter().any(|d| d.path == *path))
                        .map(|path| Effect::BluetoothDevice {
                            path: path.into(),
                            operation: "forget".into(),
                        })
                        .unwrap_or(Effect::None),
                    ConfirmAction::ForgetWifi => context
                        .as_deref()
                        .and_then(|s| s.strip_prefix("saved:"))
                        .and_then(|s| s.parse().ok())
                        .map(Effect::WifiForget)
                        .unwrap_or(Effect::None),
                    ConfirmAction::ClearQueue => Effect::ClearQueue,
                    ConfirmAction::RebuildLibrary => Effect::RebuildLibrary,
                    ConfirmAction::ResetSettings => Effect::ResetSettings,
                    ConfirmAction::ForgetAllWifi => Effect::ForgetAllWifi,
                    ConfirmAction::ForgetAllBluetooth => Effect::ForgetAllBluetooth,
                    ConfirmAction::ClearCache => Effect::ClearCache,
                    ConfirmAction::NavidromeSignOut => {
                        Effect::Navidrome(reborn_core::NavidromeRequest::SignOut)
                    }
                    ConfirmAction::AudiobookshelfSignOut => {
                        Effect::Audiobookshelf(reborn_core::AudiobookshelfRequest::SignOut)
                    }
                    ConfirmAction::JellyfinSignOut => {
                        Effect::Jellyfin(reborn_core::video_cast::JellyfinRequest::Forget)
                    }
                    ConfirmAction::PlexSignOut => {
                        Effect::Plex(reborn_core::video_cast::PlexRequest::Forget)
                    }
                    ConfirmAction::ImmichSignOut => {
                        Effect::Immich(reborn_core::video_cast::ImmichRequest::Forget)
                    }
                    ConfirmAction::DeletePlaylist => match self.playlists.target.take() {
                        Some(path) => {
                            Effect::Playlist(Box::new(reborn_core::PlaylistRequest::Delete(path)))
                        }
                        None => Effect::None,
                    },
                    ConfirmAction::ClearPlaylist => match self.playlists.target.take() {
                        Some(path) => {
                            Effect::Playlist(Box::new(reborn_core::PlaylistRequest::Edit {
                                path,
                                edit: reborn_core::playlist::PlaylistEdit::Clear,
                                create: false,
                            }))
                        }
                        None => Effect::None,
                    },
                    ConfirmAction::PowerOff => Effect::PowerOff,
                    ConfirmAction::Reboot => Effect::Reboot,
                    ConfirmAction::Platform(task) => Effect::Platform(task),
                    ConfirmAction::ReportsQuestion => {
                        Effect::Platform(PlatformTask::ReportEnable(key == "confirm"))
                    }
                    ConfirmAction::LoudVolume => Effect::AllowLoudVolume,
                    ConfirmAction::KeepButtons => Effect::None,
                }
            }
            Some(Modal::ContextMenu) => self
                .lyrics_menu(m, &key)
                .unwrap_or_else(|| self.context_action(m, tracks, &key)),
            Some(Modal::PlaylistPicker) => self.picker_action(m, tracks, &key),
            Some(Modal::QuickMenu) => self.quick_menu_action(m, &key),
            None => Effect::None,
        }
    }

    /// A book's hold menu: Continue (or Play), Start Over, Mark as Finished
    /// (or Not Finished) and Forget Progress.
    pub(crate) fn book_context_rows(&self, m: &AppModel, tracks: &[Track], key: &str) -> Vec<Item> {
        let Some(book) = self.book(tracks, key) else {
            return vec![];
        };
        let saved = m.library.shelf.find(&book, tracks).map(|(_, p)| p.finished);
        let mut rows = vec![
            Item::new(
                if saved == Some(false) {
                    "Continue"
                } else {
                    "Play"
                },
                "book_menu_resume",
            ),
            Item::new("Start Over", "book_menu_restart"),
            Item::new(
                if saved == Some(true) {
                    "Mark as Not Finished"
                } else {
                    "Mark as Finished"
                },
                "book_menu_finish",
            ),
        ];
        if saved == Some(false) {
            rows.push(Item::new("Forget Progress", "book_menu_forget"));
        }
        rows
    }

    /// A Bluetooth device's menu row as the effect it asks for: connect or disconnect (or pair), use
    /// it for audio, or switch whether it connects by itself (Y2Reborn #78).
    fn device_effect(&self, menu_key: &str, source_key: &str) -> Effect {
        let Some(device) = self.device(Some(source_key)) else {
            return Effect::None;
        };
        let operation = match menu_key {
            "bt_output" if device.usable_audio() => "output",
            "bt_output" => return Effect::None,
            "bt_auto" if device.auto_connect => "auto_off",
            "bt_auto" => "auto_on",
            _ => device.operation(),
        };
        Effect::BluetoothDevice {
            path: device.path.clone(),
            operation: operation.into(),
        }
    }

    /// Now Playing's menu for a book; it stays open for the next press.
    /// Previous/Next Chapter move one chapter at any distance (Y2Linux #103: the buttons stop
    /// at 10 minutes).
    pub(crate) fn playing_book_effect(&mut self, m: &AppModel, menu_key: &str) -> Option<Effect> {
        let (book, part) = m.book_part()?;
        let forward = match menu_key {
            "book_chapter_next" => true,
            "book_chapter_previous" => false,
            _ => return None,
        };
        let Some(chapter) = book.chapter_step(part, m.position_ms, forward) else {
            self.flash("This is the last chapter");
            return Some(Effect::None);
        };
        let start = reborn_core::BookStart::Chapter(chapter);
        Some(Effect::PlayBook(book.key.clone(), start))
    }

    pub(crate) fn restart_sleep_timer(&mut self, m: &AppModel) -> Effect {
        if m.grace_minutes(Instant::now()).is_some() {
            return Effect::ResumeSleepTimer;
        }
        let Some(n) = m.sleep_timer.and_then(|t| t.restart_minutes()) else {
            if !m.screen_off {
                self.flash("Choose a timer in minutes first");
            }
            return Effect::None;
        };
        if !m.screen_off {
            self.flash(format!(
                "Timer restarted for {}",
                minutes_label(u64::from(n))
            ));
        }
        Effect::SetSleepTimer(reborn_core::SleepChoice::Minutes(n))
    }

    /// The Sleep Timer picker (#29), from Now Playing's menu or the Quick
    /// Menu: the wheel chooses, Select starts it, Back leaves the timer as it
    /// was. It opens on the timer set, else 30 min, so a quick Select never
    /// turns a running timer off.
    pub(crate) fn open_sleep_timer(m: &mut AppModel) {
        let now = m
            .sleep_timer
            .map_or(reborn_core::SleepChoice::Minutes(30), |t| t.choice);
        let focus = reborn_core::SleepChoice::all()
            .iter()
            .position(|c| *c == now)
            .unwrap_or(0);
        Self::open_modal(m, Modal::SleepTimer);
        m.navigation.modal_focus = focus;
    }

    pub(crate) fn context_action(
        &mut self,
        m: &mut AppModel,
        tracks: &[Track],
        menu_key: &str,
    ) -> Effect {
        let target = m.navigation.context_target.unwrap_or(0);
        let source_key = m
            .navigation
            .context_key
            .clone()
            .or_else(|| self.row_at(m, tracks, target).map(|r| r.key))
            .unwrap_or_default();
        if let Some(action) = menu_key.strip_prefix("spm:") {
            return self.spotify_menu_action(m, &source_key, action);
        }
        if source_key.starts_with("im_photo:") && menu_key.starts_with("im_") {
            Self::close_modal(m);
            return match menu_key {
                "im_open" => self.immich_select(m, &source_key),
                "im_slide" => {
                    self.immich_select(m, &source_key.replacen("im_photo:", "im_slide:", 1))
                }
                _ => self.immich_select(m, menu_key),
            };
        }
        if let Some(key) = menu_key.strip_prefix("transfer:") {
            Self::close_modal(m);
            return if key.starts_with("nd_") {
                self.navidrome_select(m, key)
            } else {
                self.abs_select(m, key)
            };
        }
        if let Some(effect) = self.choose_sort(m, menu_key) {
            return effect;
        }
        if menu_key == "im_ss_interval" {
            return self.immich_select(m, menu_key);
        }
        if matches!(menu_key, "im_ss_pause" | "im_ss_stop") {
            Self::close_modal(m);
            return self.immich_select(m, menu_key);
        }
        if menu_key == "nd_format" {
            return Effect::Navidrome(reborn_core::NavidromeRequest::NextSyncFormat);
        }
        if matches!(menu_key, "nd_favorite" | "nd_add" | "nd_remove") {
            return self.nd_edit_song(m, &source_key, menu_key);
        }
        if menu_key == "abs_go_book" {
            Self::close_modal(m);
            return self.abs_go_book(m);
        }
        if menu_key == "abs_add_bookmark" {
            return self.abs_bookmark_now(m);
        }
        if menu_key.starts_with("abs_") && crate::audiobookshelf_select::is_abs_screen(m.screen) {
            return self.abs_context_action(m, &source_key, menu_key);
        }
        if menu_key.starts_with("nd_") && crate::navidrome_browse::is_navidrome_screen(m.screen) {
            return self.navidrome_context_action(m, &source_key, menu_key);
        }
        if menu_key == "book_speed" {
            if let Some((book, _)) = m.book_part() {
                self.speed_draft = Some(reborn_core::books::speed_percent(book.speed));
                Self::open_modal(m, Modal::BookSpeed);
            }
            return Effect::None;
        }
        if menu_key == "sleep_timer" {
            Self::open_sleep_timer(m);
            return Effect::None;
        }
        if menu_key.starts_with("sel_") {
            return self.selection_effect(m, tracks, menu_key);
        }
        if menu_key.starts_with("group_") {
            return self.group_effect(m, tracks, &source_key, menu_key);
        }
        if let Some(choice) = play_options::choice(play_options::Family::Page, menu_key) {
            return self.play_page(m, tracks, choice);
        }
        if let Some(effect) = self.playing_book_effect(m, menu_key) {
            return effect;
        }
        if menu_key == "book_chapters" {
            Self::close_modal(m);
            if let Some(book) = m.book.as_ref().map(|b| b.key.clone()) {
                Self::go(m, Screen::Book, book.clone());
                return Effect::LoadChapters(book);
            }
            return Effect::None;
        }
        if let Some(action) = menu_key.strip_prefix("book_menu_") {
            let book = source_key
                .strip_prefix("book:")
                .map(str::to_owned)
                .unwrap_or_else(|| m.navigation.filter.clone());
            Self::close_modal(m);
            let finished = self
                .book(tracks, &book)
                .and_then(|b| m.library.shelf.find(&b, tracks).map(|(_, p)| p.finished))
                .unwrap_or(false);
            return match action {
                "resume" | "restart" => {
                    Self::go(m, Screen::NowPlaying, "");
                    Effect::PlayBook(
                        book,
                        if action == "resume" {
                            reborn_core::BookStart::Resume
                        } else {
                            reborn_core::BookStart::Beginning
                        },
                    )
                }
                "finish" => Effect::SetBookFinished(book, !finished),
                "forget" => Effect::ForgetBook(book),
                _ => Effect::None,
            };
        }
        let queue_target = self.queue_target(m, Some(&source_key));
        if matches!(menu_key, "go_album" | "go_artist") {
            let entry = if m.screen == Screen::NowPlaying {
                Some(m.queue_position)
            } else {
                queue_target
            };
            if let Some(index) = entry.filter(|&i| m.queue.get(i).is_some_and(Track::is_navidrome))
            {
                Self::close_modal(m);
                return self.navidrome_related(m, index, menu_key == "go_album");
            }
        }
        let track_index = if m.screen == Screen::NowPlaying {
            self.current_index(m, tracks)
        } else {
            self.menu_song(m, tracks, &source_key)
        };
        let station = source_key
            .strip_prefix("station:")
            .and_then(|value| value.parse::<usize>().ok());
        if matches!(m.screen, Screen::Playlists | Screen::Playlist)
            || source_key.starts_with("playlist:")
        {
            if let Some(effect) = self.playlist_context_action(m, tracks, &source_key, menu_key) {
                return effect;
            }
        }
        match menu_key {
            "add_playlist" => {
                Self::close_modal(m);
                if let Some(t) = track_index {
                    self.open_picker(m, vec![t]);
                }
                return Effect::None;
            }
            "fav_toggle" => {
                Self::close_modal(m);
                return match track_index {
                    Some(t) => self.toggle_favorite_track(m, tracks, t),
                    None => Effect::None,
                };
            }
            "save_queue" => {
                Self::close_modal(m);
                // Each song is looked up in Up Next's index: a pass over 120 000 songs for each
                // of 5 000 queued ones takes seconds.
                self.playlists.pending = m
                    .queue
                    .iter()
                    .filter_map(|q| self.library_index(tracks, q))
                    .collect();
                if self.playlists.pending.is_empty() {
                    self.flash("The queue has no songs to save");
                } else {
                    self.name_new_playlist(tracks);
                }
                return Effect::None;
            }
            _ => {}
        }
        match menu_key {
            "radio_play" if station.is_some() => {
                Self::close_modal(m);
                Self::go(m, Screen::NowPlaying, "");
                return Effect::Radio(RadioRequest::Play(station.unwrap_or(0)));
            }
            "radio_favorite" if station.is_some() => {
                Self::close_modal(m);
                return Effect::Radio(RadioRequest::ToggleFavorite(station.unwrap_or(0)));
            }
            "radio_remove" if station.is_some() => {
                Self::close_modal(m);
                return Effect::Radio(RadioRequest::RemoveStation(station.unwrap_or(0)));
            }
            "radio_favorite_current" => {
                Self::close_modal(m);
                return Effect::Radio(RadioRequest::ToggleFavoriteCurrent);
            }
            "subwave_open_current" => {
                Self::close_modal(m);
                Self::go(m, Screen::SubWave, "");
                return Effect::None;
            }
            k if k.starts_with("sw_menu_play:") => {
                let idx = k["sw_menu_play:".len()..].parse::<usize>().ok();
                Self::close_modal(m);
                if let Some(station) = idx
                    .and_then(|i| self.radio.subwave_stations.get(i))
                    .cloned()
                {
                    self.radio.now = Some(station.clone());
                    Self::back(m);
                    if m.screen != Screen::SubWave {
                        Self::go(m, Screen::SubWave, "");
                    }
                    return Effect::Radio(RadioRequest::PlayStation(Box::new(station)));
                }
                return Effect::None;
            }
            k if k.starts_with("sw_menu_default:") => {
                let idx = k["sw_menu_default:".len()..].parse::<usize>().ok();
                Self::close_modal(m);
                if let Some(station) = idx.and_then(|i| self.radio.subwave_stations.get(i)) {
                    let url = station.url.clone();
                    self.radio.subwave_default = Some(url.clone());
                    return Effect::Radio(RadioRequest::SubWaveSetDefault(url));
                }
                return Effect::None;
            }
            k if k.starts_with("sw_menu_remove:") => {
                let idx = k["sw_menu_remove:".len()..].parse::<usize>().ok();
                Self::close_modal(m);
                if let Some(station) = idx.and_then(|i| self.radio.subwave_stations.get(i)) {
                    return Effect::Radio(RadioRequest::SubWaveRemove(station.url.clone()));
                }
                return Effect::None;
            }
            "subwave_open" if station.is_some() => {
                // The screen is about the station on air: start it unless it already is.
                let chosen = station.and_then(|i| self.radio.stations.get(i)).cloned();
                let on_air = chosen.as_ref().zip(self.radio.now.as_ref());
                let playing = on_air.is_some_and(|(chosen, now)| chosen.key() == now.key());
                Self::close_modal(m);
                Self::go(m, Screen::SubWave, "");
                return match (playing, station) {
                    (false, Some(i)) => Effect::Radio(RadioRequest::Play(i)),
                    _ => Effect::None,
                };
            }
            "radio_info" | "radio_info_current" => {
                let shown = if menu_key == "radio_info" {
                    station.and_then(|i| self.radio.stations.get(i)).cloned()
                } else {
                    self.radio.now.clone()
                };
                Self::close_modal(m);
                if let Some(shown) = shown {
                    self.radio.info = Some(shown);
                    Self::go(m, Screen::RadioInfo, "");
                }
                return Effect::None;
            }
            "spotify_page" => {
                Self::close_modal(m);
                Self::go(m, Screen::Spotify, "");
                return Effect::None;
            }
            "radio_stop" => {
                Self::close_modal(m);
                return Effect::StopPlayback;
            }
            "bt_forget" => {
                m.navigation.modal = Some(Modal::Confirm(ConfirmAction::ForgetBluetooth));
                m.navigation.modal_focus = 0;
                return Effect::None;
            }
            "wifi_change_password" => {
                let ssid = m
                    .navigation
                    .context_key
                    .as_deref()
                    .and_then(|k| k.strip_prefix("saved:"))
                    .and_then(|id| {
                        self.wifi
                            .networks
                            .iter()
                            .find(|n| n.saved_id.map(|v| v.to_string()).as_deref() == Some(id))
                    })
                    .map(|n| n.ssid.clone());
                Self::close_modal(m);
                if let Some(ssid) = ssid {
                    // Joined like a new network: kept only if it connects,
                    // and then it replaces the old entry.
                    self.open_wifi_keyboard(ssid, "", false);
                }
                return Effect::None;
            }
            "wifi_forget" => {
                m.navigation.modal = Some(Modal::Confirm(ConfirmAction::ForgetWifi));
                m.navigation.modal_focus = 0;
                return Effect::None;
            }
            "clear_queue" => {
                m.navigation.modal = Some(Modal::Confirm(ConfirmAction::ClearQueue));
                m.navigation.modal_focus = 0;
                return Effect::None;
            }
            "bt_codec" => {
                Self::open_modal(m, Modal::CodecPicker);
                return Effect::None;
            }
            _ => {}
        }
        Self::close_modal(m);
        match menu_key {
            "bt_connect" | "bt_output" | "bt_auto" => self.device_effect(menu_key, &source_key),
            "wifi_connect" => source_key
                .strip_prefix("saved:")
                .and_then(|s| s.parse().ok())
                .map(Effect::WifiSaved)
                .unwrap_or(Effect::None),
            "wifi_disconnect" => Effect::WifiDisconnect,
            "play" => track_index.map(Effect::Play).unwrap_or(Effect::None),
            "play_next" => track_index.map(Effect::PlayNext).unwrap_or(Effect::None),
            "add_queue" => track_index.map(Effect::AddToQueue).unwrap_or(Effect::None),
            "vp_show" => self.video_select(m, "vp_show"),
            "show_queue" => {
                Self::go(m, Screen::Queue, "");
                self.open_up_next(m, tracks);
                Effect::None
            }
            "toggle_shuffle" => Effect::SetShuffle(m.settings.shuffle_mode().next()),
            "cycle_repeat" => Effect::SetRepeat(next_repeat(m.settings.repeat)),
            "go_album" => {
                if let Some(track) = track_index.and_then(|i| tracks.get(i)) {
                    Self::go(m, Screen::Album, album_filter(track));
                }
                Effect::None
            }
            "go_artist" => {
                if let Some(track) = track_index.and_then(|i| tracks.get(i)) {
                    Self::go(m, Screen::Artist, artist_filter(track));
                }
                Effect::None
            }
            "go_source" => self.go_to_origin(m, tracks),
            "track_info" => {
                Self::go(
                    m,
                    Screen::TrackInfo,
                    track_index.map(|i| i.to_string()).unwrap_or_default(),
                );
                Effect::None
            }
            "queue_play" => queue_target.map(Effect::PlayQueue).unwrap_or(Effect::None),
            "queue_remove" => queue_target
                .map(Effect::QueueRemove)
                .unwrap_or(Effect::None),
            "queue_up" | "queue_down" => queue_target
                .map(|index| Effect::QueueMove {
                    index,
                    delta: if menu_key == "queue_up" { -1 } else { 1 },
                })
                .unwrap_or(Effect::None),
            "queue_next" => Self::entry_of(m, &source_key)
                .map(|id| Effect::QueueEntriesNext(vec![id]))
                .unwrap_or(Effect::None),
            "queue_last" => Self::entry_of(m, &source_key)
                .map(|id| Effect::QueueEntriesLast(vec![id]))
                .unwrap_or(Effect::None),
            "queue_move" => {
                if let Some(id) = Self::entry_of(m, &source_key) {
                    self.start_moving(id);
                }
                Effect::None
            }
            "select_songs" => {
                self.start_selection(m, &source_key);
                Effect::None
            }
            "clear_queued" => Effect::ClearQueued,
            _ => Effect::None,
        }
    }

    /// The keyboard has the buttons: see `keyboard` and the router's keyboard
    /// mode. Playback buttons never reach here while it is open.
    pub(crate) fn entry(&mut self, m: &mut AppModel, tracks: &[Track], action: Action) -> Effect {
        use keyboard::{Outcome, Purpose};
        // A worker may have delivered the first match since the last edit.
        if matches!(
            action,
            Action::WheelClockwise(_) | Action::WheelCounterClockwise(_)
        ) && self.keyboard.as_ref().is_some_and(|k| {
            k.live() && !k.voice.active() && !k.voice_edit && !k.text.trim().is_empty()
        }) {
            let (_, found, _) = self.search_summary(m, tracks);
            if let Some(k) = self.keyboard.as_mut() {
                k.found = found;
            }
        }
        let Some(k) = self.keyboard.as_mut() else {
            return Effect::None;
        };
        let outcome = self
            .recent_queries
            .action(k, &self.search_filter, action)
            .unwrap_or_else(|| k.action(action));
        if matches!(outcome, Outcome::Done | Outcome::Browse) {
            self.recent_queries.save(k, &self.search_filter);
        }
        match outcome {
            Outcome::Stay => Effect::None,
            Outcome::Edited => {
                if k.purpose == Purpose::LibrarySearch && !k.voice_edit {
                    return self.search_typed(m, tracks);
                }
                Effect::None
            }
            Outcome::Browse => self.fold_search(m, tracks),
            Outcome::Cancel => {
                // Cancel or a held Back in the search leaves it, typed text
                // or not, to the screen it was opened from (#51).
                if self.keyboard.take().is_some_and(|k| k.live()) {
                    Self::leave_search(m);
                }
                Effect::None
            }
            Outcome::Done => {
                let text = k.text.trim().to_owned();
                match k.purpose.clone() {
                    purpose @ (Purpose::PlaylistNew | Purpose::PlaylistRename) => {
                        if text.is_empty() {
                            self.flash("Type a name for the playlist");
                            return Effect::None;
                        }
                        self.keyboard = None;
                        self.playlist_named(tracks, &purpose, text)
                    }
                    Purpose::DeviceName => {
                        // Empty puts back the standard name; the keyboard keeps to the limit.
                        if text.len() > keyboard::DEVICE_NAME_MAX_BYTES {
                            self.flash("Names take up to 32 bytes");
                            return Effect::None;
                        }
                        self.keyboard = None;
                        Effect::BluetoothName(text)
                    }
                    Purpose::PlexPin { uuid, .. } => {
                        if !(text.len() == 4 && text.bytes().all(|b| b.is_ascii_digit())) {
                            self.flash("The PIN is 4 digits");
                            return Effect::None;
                        }
                        k.text.clear();
                        self.keyboard = None;
                        Effect::Plex(reborn_core::video_cast::PlexRequest::SwitchUser {
                            uuid,
                            pin: Some(reborn_core::video_cast::PlexPin(text)),
                        })
                    }
                    Purpose::AirPlayPin { .. } => {
                        if text.len() < 4 {
                            self.flash("Type the code the device shows");
                            return Effect::None;
                        }
                        self.keyboard = None;
                        Effect::AirPlayPin(text)
                    }
                    Purpose::WifiName => {
                        // A name may start or end with a space: keep it as typed.
                        if text.is_empty() {
                            self.flash("Type the network's name");
                            return Effect::None;
                        }
                        if k.text.len() > 32 {
                            self.flash("Network names take up to 32 bytes");
                            return Effect::None;
                        }
                        let name = k.text.clone();
                        self.open_wifi_keyboard(name, "", true);
                        Effect::None
                    }
                    Purpose::WifiPassword { ssid, hidden } => {
                        // WPA passphrases keep their spaces. A hidden network may be open.
                        if k.text.len() < 8 && !(hidden && k.text.is_empty()) {
                            self.flash("Wi-Fi passwords have at least 8 characters");
                            return Effect::None;
                        }
                        let password = std::mem::take(&mut k.text);
                        self.keyboard = None;
                        self.wifi_typed = Some(crate::selects::TypedJoin {
                            ssid: ssid.clone(),
                            password: password.clone(),
                            hidden,
                        });
                        Effect::WifiConnect {
                            ssid,
                            password,
                            hidden,
                        }
                    }
                    Purpose::LastFmUser => {
                        if text.is_empty() {
                            self.flash("Type your Last.fm username");
                            return Effect::None;
                        }
                        self.keyboard = Some(keyboard::Keyboard::new(
                            Purpose::LastFmPassword { username: text },
                            "",
                        ));
                        Effect::None
                    }
                    Purpose::LastFmPassword { username } => {
                        if k.text.is_empty() {
                            self.flash("Type your Last.fm password");
                            return Effect::None;
                        }
                        let password = std::mem::take(&mut k.text);
                        self.keyboard = None;
                        Effect::LastFm(reborn_core::LastFmRequest::Login { username, password })
                    }
                    Purpose::NavidromeServer { next } => {
                        let url = text;
                        if !url.starts_with("http://") && !url.starts_with("https://") {
                            self.flash("Start with http:// or https://");
                            return Effect::None;
                        }
                        if next {
                            self.keyboard =
                                Some(keyboard::Keyboard::new(Purpose::NavidromeUser { url }, ""));
                            return Effect::None;
                        }
                        self.keyboard = None;
                        Effect::Navidrome(reborn_core::NavidromeRequest::SetServer(url))
                    }
                    Purpose::NavidromeUser { url } => {
                        let user = text;
                        if user.is_empty() {
                            self.flash("Type your Navidrome user name");
                            return Effect::None;
                        }
                        self.keyboard = Some(keyboard::Keyboard::new(
                            Purpose::NavidromePassword { url, user },
                            "",
                        ));
                        Effect::None
                    }
                    Purpose::NavidromePassword { url, user } => {
                        if k.text.is_empty() {
                            self.flash("Type your Navidrome password");
                            return Effect::None;
                        }
                        let password = std::mem::take(&mut k.text);
                        self.keyboard = None;
                        Effect::Navidrome(reborn_core::NavidromeRequest::SignIn {
                            url,
                            user,
                            password,
                        })
                    }
                    Purpose::AudiobookshelfServer { next } => {
                        let url = text;
                        if !url.starts_with("http://") && !url.starts_with("https://") {
                            self.flash("Start with http:// or https://");
                            return Effect::None;
                        }
                        if next {
                            self.keyboard = Some(keyboard::Keyboard::new(
                                Purpose::AudiobookshelfUser { url },
                                "",
                            ));
                            return Effect::None;
                        }
                        self.keyboard = None;
                        Effect::Audiobookshelf(reborn_core::AudiobookshelfRequest::SetServer(url))
                    }
                    Purpose::AudiobookshelfAltServer => {
                        if !text.is_empty()
                            && !text.starts_with("http://")
                            && !text.starts_with("https://")
                        {
                            self.flash("Start with http:// or https://");
                            return Effect::None;
                        }
                        self.keyboard = None;
                        Effect::Audiobookshelf(reborn_core::AudiobookshelfRequest::SetAltServer(
                            text,
                        ))
                    }
                    Purpose::AudiobookshelfUser { url } => {
                        if text.is_empty() {
                            self.flash("Type your Audiobookshelf user name");
                            return Effect::None;
                        }
                        self.keyboard = Some(keyboard::Keyboard::new(
                            Purpose::AudiobookshelfPassword { url, user: text },
                            "",
                        ));
                        Effect::None
                    }
                    Purpose::AudiobookshelfPassword { url, user } => {
                        if k.text.is_empty() {
                            self.flash("Type your Audiobookshelf password");
                            return Effect::None;
                        }
                        let password = std::mem::take(&mut k.text);
                        self.keyboard = None;
                        Effect::Audiobookshelf(reborn_core::AudiobookshelfRequest::SignIn {
                            url,
                            alt_url: None,
                            user,
                            password,
                        })
                    }
                    Purpose::ServicePrimary { service, next } => {
                        let url = text;
                        if !url.starts_with("http://") && !url.starts_with("https://") {
                            self.flash("Start with http:// or https://");
                            return Effect::None;
                        }
                        if next {
                            let next_purpose = match service {
                                reborn_core::NetService::Jellyfin => Purpose::JellyfinUser { url },
                                reborn_core::NetService::Plex => Purpose::PlexToken { url },
                                reborn_core::NetService::Immich => Purpose::ImmichApiKey { url },
                                reborn_core::NetService::Navidrome => {
                                    Purpose::NavidromeUser { url }
                                }
                                reborn_core::NetService::Audiobookshelf => {
                                    Purpose::AudiobookshelfUser { url }
                                }
                            };
                            self.keyboard = Some(keyboard::Keyboard::new(next_purpose, ""));
                            return Effect::None;
                        }
                        self.keyboard = None;
                        Effect::ServiceSetup(reborn_core::ServiceSetupRequest::SetPrimary(
                            service, url,
                        ))
                    }
                    Purpose::JellyfinUser { url } => {
                        if text.is_empty() {
                            self.flash("Type your Jellyfin username");
                            return Effect::None;
                        }
                        self.keyboard = Some(keyboard::Keyboard::new(
                            Purpose::JellyfinPassword { url, user: text },
                            "",
                        ));
                        Effect::None
                    }
                    Purpose::JellyfinPassword { url, user } => {
                        if k.text.is_empty() {
                            self.flash("Type your Jellyfin password");
                            return Effect::None;
                        }
                        let password = std::mem::take(&mut k.text);
                        self.keyboard = None;
                        self.flash("Signing in…");
                        Effect::ServiceSetup(reborn_core::ServiceSetupRequest::SignInJellyfin {
                            url,
                            user,
                            password,
                        })
                    }
                    Purpose::PlexToken { url } => {
                        let token = std::mem::take(&mut k.text);
                        let token = token.trim().to_owned();
                        if token.is_empty() {
                            self.flash("Type your X-Plex-Token");
                            return Effect::None;
                        }
                        self.keyboard = None;
                        self.flash("Signing in…");
                        Effect::ServiceSetup(reborn_core::ServiceSetupRequest::SignInPlex {
                            url,
                            token,
                        })
                    }
                    Purpose::ImmichApiKey { url } => {
                        let api_key = std::mem::take(&mut k.text);
                        let api_key = api_key.trim().to_owned();
                        if api_key.is_empty() {
                            self.flash("Type your Immich API key");
                            return Effect::None;
                        }
                        self.keyboard = None;
                        self.flash("Signing in…");
                        Effect::ServiceSetup(reborn_core::ServiceSetupRequest::SignInImmich {
                            url,
                            api_key,
                        })
                    }
                    Purpose::SubWaveStationName => {
                        self.keyboard = Some(keyboard::Keyboard::new(
                            Purpose::SubWaveStationUrl { name: text },
                            "",
                        ));
                        Effect::None
                    }
                    Purpose::SubWaveStationUrl { name } => {
                        let url = text;
                        if !url.starts_with("http://") && !url.starts_with("https://") {
                            self.flash("Start with http:// or https://");
                            return Effect::None;
                        }
                        self.keyboard = Some(keyboard::Keyboard::new(
                            Purpose::SubWaveStationPassword { name, url },
                            "",
                        ));
                        Effect::None
                    }
                    Purpose::SubWaveStationPassword { name, url } => {
                        let password = std::mem::take(&mut k.text);
                        self.keyboard = None;
                        Effect::ServiceSetup(reborn_core::ServiceSetupRequest::AddSubWave {
                            name,
                            url,
                            password,
                        })
                    }
                    Purpose::ServiceBackup(service) => {
                        if !text.is_empty()
                            && !text.starts_with("http://")
                            && !text.starts_with("https://")
                        {
                            self.flash("Start with http:// or https://");
                            return Effect::None;
                        }
                        self.keyboard = None;
                        Effect::ServiceSetup(reborn_core::ServiceSetupRequest::SetBackup(
                            service, text,
                        ))
                    }
                    Purpose::ServiceLocalUrl(service) => {
                        if !text.is_empty()
                            && !text.starts_with("http://")
                            && !text.starts_with("https://")
                        {
                            self.flash("Start with http:// or https://");
                            return Effect::None;
                        }
                        self.keyboard = None;
                        Effect::ServiceSetup(reborn_core::ServiceSetupRequest::SetLocalUrl(
                            service, text,
                        ))
                    }
                    Purpose::ServiceLocalSsid(service) => {
                        self.keyboard = None;
                        Effect::ServiceSetup(reborn_core::ServiceSetupRequest::SetLocalSsid(
                            service, text,
                        ))
                    }
                    Purpose::ServiceHeaderName(service) => {
                        if text.is_empty() {
                            self.flash("Type the header name");
                            return Effect::None;
                        }
                        self.keyboard = Some(keyboard::Keyboard::new(
                            Purpose::ServiceHeaderValue {
                                service,
                                name: text,
                            },
                            "",
                        ));
                        Effect::None
                    }
                    Purpose::ServiceHeaderValue { service, name } => {
                        let value = std::mem::take(&mut k.text);
                        if value.is_empty() {
                            self.flash("Type the header value");
                            return Effect::None;
                        }
                        self.keyboard = None;
                        Effect::ServiceSetup(reborn_core::ServiceSetupRequest::AddHeader {
                            service,
                            name,
                            value,
                        })
                    }
                    Purpose::RadioSearch => {
                        if text.chars().count() < 2 {
                            self.flash("Type at least two letters");
                            return Effect::None;
                        }
                        self.keyboard = None;
                        self.radio_query = text.clone();
                        let title = format!("“{text}”");
                        self.radio.title = title.clone();
                        self.radio.stations.clear();
                        self.radio.loading = true;
                        self.radio.error = None;
                        self.radio.last_request = Some(RadioRequest::Search(text.clone()));
                        Self::go(m, Screen::RadioStations, &title);
                        Effect::Radio(RadioRequest::Search(text))
                    }
                    Purpose::SubWaveRequest => {
                        if text.is_empty() {
                            self.flash("Type the song you want to hear");
                            return Effect::None;
                        }
                        if text.chars().count() > 280 {
                            self.flash("Requests take up to 280 characters");
                            return Effect::None;
                        }
                        self.keyboard = None;
                        self.subwave.sent = crate::RequestView {
                            text: text.clone(),
                            ..crate::RequestView::default()
                        };
                        if m.screen != Screen::SubWaveRequest {
                            Self::go(m, Screen::SubWaveRequest, "");
                        }
                        Effect::Radio(RadioRequest::SubWaveRequest(text))
                    }
                    Purpose::SubWaveName => {
                        if text.chars().count() > 40 {
                            self.flash("Names take up to 40 characters");
                            return Effect::None;
                        }
                        self.keyboard = None;
                        Effect::Radio(RadioRequest::SubWaveName(text))
                    }
                    Purpose::NavidromeRename(playlist) => {
                        let name = text.trim().to_owned();
                        if name.is_empty() {
                            self.flash("Type a playlist name");
                            return Effect::None;
                        }
                        self.keyboard = None;
                        Effect::Navidrome(reborn_core::NavidromeRequest::Edit(
                            reborn_core::NavidromeEdit::Rename { playlist, name },
                        ))
                    }
                    Purpose::NavidromeCreate(song) => {
                        let name = text.trim().to_owned();
                        if name.is_empty() {
                            self.flash("Type a playlist name");
                            return Effect::None;
                        }
                        self.keyboard = None;
                        Self::back(m);
                        Effect::Navidrome(reborn_core::NavidromeRequest::Edit(
                            reborn_core::NavidromeEdit::Create { song, name },
                        ))
                    }
                    Purpose::SpotifySearch => {
                        self.keyboard = None;
                        let query = text.trim();
                        if m.screen == Screen::SpotifyList
                            && m.navigation.filter.starts_with("search:")
                        {
                            Self::back(m);
                        }
                        if query.is_empty() {
                            return Effect::None;
                        }
                        self.spotify_open(
                            m,
                            format!("search:{query}"),
                            &format!("Spotify: {query}"),
                        )
                    }
                    Purpose::NavidromeSearch => self.navidrome_search(m, text),
                    purpose @ (Purpose::AudiobookshelfBookmark { .. }
                    | Purpose::AudiobookshelfBookmarkRename { .. }) => {
                        self.abs_bookmark_typed(&purpose, text)
                    }
                    purpose @ Purpose::AudiobookshelfNewList { .. } => {
                        self.abs_new_list_typed(m, &purpose, text)
                    }
                    Purpose::AudiobookshelfSearch => self.abs_search(m, text),
                    Purpose::LibrarySearch => {
                        if text.trim().is_empty() {
                            self.keyboard = None;
                            Self::leave_search(m);
                            return Effect::None;
                        }
                        self.fold_search(m, tracks)
                    }
                }
            }
        }
    }

    /// Now Playing's Go to row for the place the music was played from
    /// (#25, #60), while the song playing came from it (not one you queued)
    /// and that place is still there.
    pub(crate) fn origin_label(&self, m: &AppModel) -> Option<&'static str> {
        if m.current().is_some_and(Track::is_navidrome) {
            return None;
        }
        let origin = m.queue_origin.as_ref()?;
        if m.current_entry_id().is_none_or(|id| m.is_queued(id)) {
            return None;
        }
        Some(match origin.screen {
            Screen::Album => "Go to Album",
            Screen::Artist => "Go to Artist",
            Screen::Playlist
                if !self.playlists.loaded
                    || self
                        .playlists
                        .get(std::path::Path::new(&origin.filter))
                        .is_some() =>
            {
                "Go to Playlist"
            }
            Screen::Folders => "Go to Folder",
            Screen::Search => "Go to Search",
            Screen::Tracks if origin.filter.starts_with("genre:") => "Go to Genre",
            Screen::Tracks if origin.filter.is_empty() => "Go to Songs",
            _ => return None,
        })
    }

    /// Open the page the music was played from, the song playing focused.
    pub(crate) fn go_to_origin(&mut self, m: &mut AppModel, tracks: &[Track]) -> Effect {
        let Some(origin) = m.queue_origin.clone() else {
            return Effect::None;
        };
        let current = self.current_index(m, tracks);
        Self::go(m, origin.screen, origin.filter);
        if m.screen == Screen::Playlist && !self.playlists.loaded {
            // After a restart: the playlist shows once they are read.
            self.playlists.loading = true;
            return Effect::Playlist(Box::new(reborn_core::PlaylistRequest::Refresh));
        }
        let Some(current) = current else {
            return Effect::None;
        };
        let row = if m.screen == Screen::Playlist {
            let resolved = self
                .playlists
                .get(std::path::Path::new(&m.navigation.filter))
                .map(|p| self.resolved(tracks, p))
                .unwrap_or_default();
            self.with_playlist_rows(m, tracks, |rows| {
                rows.iter().position(|r| {
                    r.key
                        .strip_prefix("pl_entry:")
                        .and_then(|i| i.parse::<usize>().ok())
                        .is_some_and(|i| resolved.get(i).copied().flatten() == Some(current))
                })
            })
        } else if Self::is_catalog(m.screen) {
            let mut c = self.catalog.borrow_mut();
            self.ensure_catalog(&mut c, m, tracks);
            c.rows.iter().position(|r| r.track() == Some(current))
        } else {
            None
        };
        if let Some(row) = row {
            // From where the list opened: its top, or the row it remembers (Y2Reborn #284).
            let from = m.navigation.focus as i32;
            self.move_focus(m, tracks, row as i32 - from);
        }
        Effect::None
    }

    /// The library index of the song playing. Now Playing asks on every frame (its heart, a
    /// skin's `favorite`, the rows of its menu) and finding it can read the whole library, so
    /// the answer is kept until the song or the library changes.
    pub(crate) fn current_index(&self, m: &AppModel, tracks: &[Track]) -> Option<usize> {
        let current = m.current().filter(|t| !t.is_streamed() && !t.is_live())?;
        let stamp = crate::library_stamp(tracks);
        let mut cache = self.playing_index.borrow_mut();
        if let Some((seen, id, source, index)) = &*cache {
            if *seen == stamp && *id == current.id && *source == current.source_id {
                return *index;
            }
        }
        let index = tracks
            .iter()
            .position(|t| t.id == current.id && t.source_id == current.source_id);
        *cache = Some((stamp, current.id, current.source_id.clone(), index));
        index
    }

    /// The heart in a song's menu.
    pub(crate) fn favorite_row(
        &self,
        m: &AppModel,
        tracks: &[Track],
        index: Option<usize>,
    ) -> Item {
        let favorite = index.is_some_and(|i| self.is_favorite_track(m, tracks, i));
        Item::new(
            if favorite {
                "Remove from Favorites"
            } else {
                "Add to Favorites"
            },
            "fav_toggle",
        )
    }
}
