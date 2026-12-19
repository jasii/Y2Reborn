//! Selecting on the radio, settings, Bluetooth and Wi-Fi screens, and playing what is chosen.
use crate::*;
use reborn_core::platform::NetworkSecurity;

/// A network the user typed a password for: its keyboard reopens with it after a wrong password.
pub(crate) struct TypedJoin {
    pub ssid: String,
    pub password: String,
    pub hidden: bool,
}

/// Outcome of one input step on a wheel-driven range slider (Brightness or Audiobook Speed).
pub(crate) enum RangeAction {
    Value(u16),
    Commit,
    Cancel,
    Other,
}

/// Shared click-wheel range-slider controller: wheel / Up / Down step by `step` clamped to
/// `min..=max`, Select commits, Back cancels, and any other action exits to the screen.
pub(crate) fn range_slider_input(
    action: Action,
    current: u16,
    min: u16,
    max: u16,
    step: u16,
) -> RangeAction {
    let delta = match action {
        Action::WheelClockwise(_) | Action::NavigateDown => i32::from(step),
        Action::WheelCounterClockwise(_) | Action::NavigateUp => -i32::from(step),
        Action::Select => return RangeAction::Commit,
        Action::Back => return RangeAction::Cancel,
        _ => return RangeAction::Other,
    };
    let next = (i32::from(current) + delta).clamp(i32::from(min), i32::from(max)) as u16;
    RangeAction::Value(next)
}

impl Ui {
    /// The Brightness card while it is adjusted: the wheel moves it in 5 % steps, Select or Back
    /// ends (Y2Linux #74: Select only cycled 20 % steps). `None` leaves the action to the screen.
    pub(crate) fn brightness_input(&mut self, m: &AppModel, action: Action) -> Option<Effect> {
        if !self.adjusting_brightness {
            return None;
        }
        let quick = m.navigation.modal == Some(Modal::QuickMenu);
        if !quick && (m.screen != Screen::SettingsDisplay || m.navigation.modal.is_some()) {
            self.adjusting_brightness = false;
            return None;
        }
        match range_slider_input(
            action,
            u16::from(m.settings.brightness),
            u16::from(reborn_core::BRIGHTNESS_MIN),
            100,
            u16::from(reborn_core::BRIGHTNESS_STEP),
        ) {
            RangeAction::Value(level) => Some(Effect::SetBrightness(level as u8)),
            RangeAction::Commit | RangeAction::Cancel => {
                self.adjusting_brightness = false;
                Some(Effect::None)
            }
            RangeAction::Other => {
                self.adjusting_brightness = false;
                None
            }
        }
    }

    /// The Audiobook Playback Speed slider (`Modal::BookSpeed`): reuses the same wheel range
    /// controller (`0.5×–2×` in `0.05×` steps), applying once on Select and discarding on Back.
    pub(crate) fn book_speed_input(&mut self, m: &mut AppModel, action: Action) -> Option<Effect> {
        if m.navigation.modal != Some(Modal::BookSpeed) {
            self.speed_draft = None;
            return None;
        }
        let Some((book, _)) = m.book_part() else {
            self.speed_draft = None;
            Self::close_modal(m);
            return None;
        };
        let current = self
            .speed_draft
            .unwrap_or_else(|| reborn_core::books::speed_percent(book.speed));
        match range_slider_input(
            action,
            current,
            reborn_core::books::MIN_SPEED_PERCENT,
            reborn_core::books::MAX_SPEED_PERCENT,
            reborn_core::books::SPEED_STEP_PERCENT,
        ) {
            RangeAction::Value(pct) => {
                self.speed_draft = Some(pct);
                Some(Effect::None)
            }
            RangeAction::Commit => {
                let pct = self.speed_draft.take().unwrap_or(current);
                Self::close_modal(m);
                Some(Effect::SetBookSpeed(pct))
            }
            RangeAction::Cancel => {
                self.speed_draft = None;
                Self::close_modal(m);
                Some(Effect::None)
            }
            RangeAction::Other => {
                self.speed_draft = None;
                Self::close_modal(m);
                None
            }
        }
    }

    /// The Immich Slide Duration slider (`Modal::SlideDuration`): the wheel moves a draft in 1 s
    /// steps, Select applies it to the slideshow, Back discards it.
    pub(crate) fn slide_duration_input(
        &mut self,
        m: &mut AppModel,
        action: Action,
    ) -> Option<Effect> {
        if m.navigation.modal != Some(Modal::SlideDuration) {
            self.slide_draft = None;
            return None;
        }
        let current = self.slide_draft.unwrap_or_else(|| {
            self.immich_slide_secs().clamp(
                u64::from(crate::immich::SLIDE_MIN_SECS),
                u64::from(crate::immich::SLIDE_MAX_SECS),
            ) as u16
        });
        match range_slider_input(
            action,
            current,
            crate::immich::SLIDE_MIN_SECS,
            crate::immich::SLIDE_MAX_SECS,
            1,
        ) {
            RangeAction::Value(secs) => {
                self.slide_draft = Some(secs);
                Some(Effect::None)
            }
            RangeAction::Commit => {
                let secs = self.slide_draft.take().unwrap_or(current);
                self.immich.slideshow.interval_secs = u64::from(secs);
                Self::close_modal(m);
                Some(Effect::None)
            }
            RangeAction::Cancel => {
                self.slide_draft = None;
                Self::close_modal(m);
                Some(Effect::None)
            }
            RangeAction::Other => {
                self.slide_draft = None;
                Self::close_modal(m);
                None
            }
        }
    }

    pub(crate) fn radio_select(&mut self, m: &mut AppModel, key: &str) -> Effect {
        let list = |m: &mut AppModel, ui: &mut Self, title: &str, request: RadioRequest| {
            ui.radio.title = title.into();
            ui.radio.stations.clear();
            ui.radio.loading = true;
            ui.radio.error = None;
            ui.radio.last_request = Some(request.clone());
            Self::go(m, Screen::RadioStations, title);
            Effect::Radio(request)
        };
        let categories = |m: &mut AppModel, ui: &mut Self, genres: bool| {
            ui.radio.categories.clear();
            ui.radio.genres = genres;
            ui.radio.loading = true;
            ui.radio.error = None;
            let request = if genres {
                RadioRequest::Genres
            } else {
                RadioRequest::Countries
            };
            ui.radio.last_request = Some(request.clone());
            Self::go(
                m,
                Screen::RadioCategories,
                if genres { "Genres" } else { "Countries" },
            );
            Effect::Radio(request)
        };
        match key {
            "radio_internet" => {
                Self::go(m, Screen::Radio, crate::RADIO_INTERNET);
                Effect::None
            }
            "radio_fm" => list(m, self, "FM Radio", RadioRequest::Fm),
            "radio_fm_scan" => {
                self.radio.fm = crate::FmView::Scanning { progress: 0 };
                self.radio.last_request = Some(RadioRequest::Fm);
                if m.screen != Screen::RadioStations {
                    Self::go(m, Screen::RadioStations, "FM Radio");
                }
                Effect::Radio(RadioRequest::FmScan)
            }
            "radio_fm_cancel" => Effect::Radio(RadioRequest::FmCancel),
            "radio_fm_hide" => {
                Self::back(m);
                self.flash("FM Radio is hidden. Settings › Customize › Browsing brings it back.");
                Effect::Radio(RadioRequest::FmShow(false))
            }
            "radio_recent" => list(m, self, "Recently Played", RadioRequest::Recent),
            "radio_favorites" => list(m, self, "Favorites", RadioRequest::Favorites),
            "radio_own" => list(m, self, "My Stations", RadioRequest::Own),
            "radio_popular" => list(m, self, "Popular", RadioRequest::Popular),
            "radio_countries" => categories(m, self, false),
            "radio_genres" => categories(m, self, true),
            "radio_retry" => match self.radio.last_request.clone() {
                Some(request) => {
                    self.radio.loading = true;
                    self.radio.error = None;
                    Effect::Radio(request)
                }
                None => Effect::None,
            },
            "radio_wifi" => {
                Self::go(m, Screen::Wifi, "");
                Effect::None
            }
            "radio_now" => {
                Self::go(m, Screen::NowPlaying, "");
                Effect::None
            }
            "radio_info_play" => match self.radio.info.clone() {
                Some(station) => {
                    Self::go(m, Screen::NowPlaying, "");
                    Effect::Radio(RadioRequest::PlayStation(Box::new(station)))
                }
                None => Effect::None,
            },
            "radio_info_favorite" => match self.radio.info.clone() {
                Some(station) => {
                    Effect::Radio(RadioRequest::ToggleFavoriteStation(Box::new(station)))
                }
                None => Effect::None,
            },
            "subwave_like" => Effect::Radio(RadioRequest::SubWaveLike),
            "subwave_lyrics" => {
                Self::go(m, Screen::SubWaveLyrics, "");
                self.station_lyrics.view.follow();
                Effect::None
            }
            "subwave_request" => {
                self.keyboard = Some(keyboard::Keyboard::new(
                    keyboard::Purpose::SubWaveRequest,
                    "",
                ));
                Effect::None
            }
            "subwave_name" => {
                self.keyboard = Some(keyboard::Keyboard::new(
                    keyboard::Purpose::SubWaveName,
                    self.subwave.name.clone(),
                ));
                Effect::None
            }
            "subwave_stations" => {
                Self::go(m, Screen::SubWaveStations, "");
                Effect::None
            }
            k if k.starts_with("subwave_play:") => {
                let idx = k["subwave_play:".len()..].parse::<usize>().ok();
                let Some(station) = idx
                    .and_then(|i| self.radio.subwave_stations.get(i))
                    .cloned()
                else {
                    return Effect::None;
                };
                self.radio.now = Some(station.clone());
                if m.screen == Screen::SubWaveStations {
                    Self::back(m);
                }
                if m.screen != Screen::SubWave {
                    Self::go(m, Screen::SubWave, "");
                }
                Effect::Radio(RadioRequest::PlayStation(Box::new(station)))
            }
            "radio_back" => {
                Self::back(m);
                Effect::None
            }
            k => {
                if let Some(i) = k
                    .strip_prefix("station:")
                    .and_then(|i| i.parse::<usize>().ok())
                {
                    if i < self.radio.stations.len() {
                        Self::go(m, Screen::NowPlaying, "");
                        return Effect::Radio(RadioRequest::Play(i));
                    }
                }
                if let Some(category) = k
                    .strip_prefix("category:")
                    .and_then(|i| i.parse::<usize>().ok())
                    .and_then(|i| self.radio.categories.get(i).cloned())
                {
                    let request = if self.radio.genres {
                        RadioRequest::Genre(category.id.clone())
                    } else {
                        RadioRequest::Country {
                            code: category.id.clone(),
                            name: category.name.clone(),
                        }
                    };
                    return list(m, self, &category.name, request);
                }
                Effect::None
            }
        }
    }

    /// Settings rows that change a value in place: one Select, one step.
    pub(crate) fn setting(&mut self, m: &mut AppModel, key: &str) -> Option<Effect> {
        Some(match key {
            crate::fast_scrolling::START
            | crate::fast_scrolling::STAY
            | crate::fast_scrolling::ALBUM_VIEWS => crate::fast_scrolling::select(self, m, key)?,
            "output" => {
                Self::open_modal(m, Modal::OutputPicker);
                Effect::None
            }
            "codec_preference" => {
                Self::open_modal(m, Modal::CodecPicker);
                Effect::None
            }
            "ldac_quality" => {
                let q = m.platform.snapshot.bluetooth_quality;
                if !q.ldac_supported {
                    return None;
                }
                Effect::Platform(PlatformTask::LdacQuality(q.requested_quality?.next()))
            }
            "aac_quality" => {
                let q = m.platform.snapshot.bluetooth_quality;
                if !q.aac_supported {
                    return None;
                }
                Effect::Platform(PlatformTask::AacQuality(q.requested_aac?.next()))
            }
            "sbc_abr" | "aac_abr" | "ldac_abr" => auto_rate(m, key)?,
            "screen_off" => Effect::ScreenSleep,
            "eq_enabled" => Effect::SetEqEnabled(!m.settings.eq_enabled),
            "eq_reset" => Effect::ResetEq,
            "replay_gain" => Effect::SetReplayGain(match m.settings.replay_gain {
                reborn_core::ReplayGainMode::Off => reborn_core::ReplayGainMode::Track,
                _ => reborn_core::ReplayGainMode::Off,
            }),
            k if k.starts_with("crossfade_set:") => {
                Effect::SetCrossfade(k["crossfade_set:".len()..].parse().ok()?)
            }
            k if k.starts_with("balance_set:") => {
                Effect::SetBalance(k["balance_set:".len()..].parse().ok()?)
            }
            k if k.starts_with("theme_set:") => {
                let id = &k["theme_set:".len()..];
                // A skin that can't be used says why, in full (Y2Linux #161).
                if let Some(skin) = self.themes.iter().find(|s| s.id == id) {
                    if let Some(problem) = &skin.problem {
                        let text = format!("This skin can't be used: {problem}");
                        self.more_about = None;
                        Self::go(m, Screen::ValueDetail, format!("{}\u{1f}{text}", skin.name));
                        return Some(Effect::None);
                    }
                }
                Effect::SetTheme(id.to_owned())
            }
            k if k.starts_with("timeout_set:") => {
                Effect::SetScreenTimeout(k["timeout_set:".len()..].parse().ok()?)
            }
            k if k.starts_with("tz_set:") => Effect::SetTimeZone(k["tz_set:".len()..].into()),
            "tz_auto" => Effect::SetTimeZoneAuto(!m.settings.zone_auto()),
            k if k.starts_with("home_pin:") => {
                let key = &k["home_pin:".len()..];
                let pinned = m.settings.home_pins.iter().any(|p| p == key);
                Effect::SetHomePin(key.into(), !pinned)
            }
            k if k.starts_with("home_show:") => {
                let key = &k["home_show:".len()..];
                Effect::SetHomeShown(key.into(), !m.settings.home_shows(key))
            }
            "cast_stop_video" => {
                if self.cast_video.active {
                    self.cast_video.active = false;
                    self.jf.remote.active = false;
                    self.plex.remote.active = false;
                    return Some(Effect::Video(reborn_core::video_player::VideoCommand::Stop));
                }
                if self.jf.remote.active {
                    let eff = self.jf_cmd(reborn_core::video_cast::TransportCommand::Stop);
                    self.jf.remote.active = false;
                    return Some(eff);
                }
                if self.plex.remote.active {
                    let eff = self.px_cmd(reborn_core::video_cast::TransportCommand::Stop);
                    self.plex.remote.active = false;
                    return Some(eff);
                }
                if self.immich.slideshow.active || self.immich.video_target.is_some() {
                    self.immich.slideshow.active = false;
                    return Some(Effect::Immich(
                        reborn_core::video_cast::ImmichRequest::SlideshowStop,
                    ));
                }
                Effect::None
            }
            "cast_links" => Effect::CastLinks,
            k if k.starts_with("cc_photos:") => {
                Effect::ChromecastPhotos(k["cc_photos:".len()..].to_owned())
            }
            k if k.starts_with("cast_photo:") => {
                Effect::CastPhotoMode(k["cast_photo:".len()..].to_owned())
            }
            "cast_audio_mode" => Effect::CastAudioMode,
            "cast_probe" => Effect::CastProbe(0),
            "cast_mp3" => Effect::CastProbe(1),
            "cast_m4a" => Effect::CastProbe(2),
            "cast_flac" => Effect::CastProbe(3),
            "cast_m4b" => Effect::CastProbe(4),
            "cast_aac" => Effect::CastProbe(5),
            "cast_direct" => Effect::CastDirectBook,
            "cast_refresh" => Effect::RefreshCast,
            "cast_set:this" => {
                self.sync_cast_target(None);
                Effect::SetCastTarget(reborn_core::CastTarget::ThisPlayer)
            }
            k if k.starts_with("cast_set:") => {
                let id = &k["cast_set:".len()..];
                // Selecting the checked video receiver must not reroute audio and stop the film.
                if self
                    .video_output
                    .as_ref()
                    .is_some_and(|device| device.id == id)
                {
                    return Some(Effect::None);
                }
                let entry = self.cast.devices.iter().find(|e| e.device.id == id)?;
                if !entry.found {
                    return Some(match self.cast.phase {
                        CastPhase::Searching => {
                            self.flash("Still looking for this device…");
                            Effect::None
                        }
                        CastPhase::Offline => {
                            self.flash("Waiting for Wi-Fi…");
                            Effect::None
                        }
                        _ => Effect::RefreshCast,
                    });
                }
                let device = entry.device.clone();
                self.sync_cast_target(Some(&device));
                Effect::SetCastTarget(reborn_core::CastTarget::of(device))
            }
            "output_set:wired" => Effect::Output(AudioOutput::Wired),
            k if k.starts_with("output_set:") => Effect::BluetoothDevice {
                path: k["output_set:".len()..].into(),
                operation: "output".into(),
            },
            k if k.starts_with("hp_level_set:") => {
                Effect::SetHpLevel(reborn_core::HpLevel::from_key(&k["hp_level_set:".len()..])?)
            }
            k if k.starts_with("dac_filter_set:") => Effect::SetDacFilter(
                reborn_core::DacFilter::from_key(&k["dac_filter_set:".len()..])?,
            ),
            k if k.starts_with("eq_preset:") => {
                let name = &k["eq_preset:".len()..];
                let (_, _, gains) = pages::EQ_PRESETS.iter().find(|(_, key, _)| *key == name)?;
                Effect::SetEqPreset(*gains)
            }
            "shuffle" => Effect::SetShuffle(m.settings.shuffle_mode().next()),
            crate::skin::STORAGE_USAGE_LAYOUT => {
                Self::go(m, Screen::Storage, pages::STORAGE_USAGE);
                Effect::None
            }
            "repeat" => Effect::SetRepeat(next_repeat(m.settings.repeat)),
            "gapless" => Effect::SetGapless(!m.settings.gapless_enabled),
            "scrobble_log" => Effect::SetScrobbleLog(!m.settings.scrobble_log),
            "sd_disk" => Effect::Platform(PlatformTask::SdDisk(!m.platform.snapshot.sd_disk?)),
            "update_notifications" => Effect::SetUpdateNotices(!m.settings.update_notifications),
            "whats_new_after_update" => {
                Effect::SetWhatsNewAfterUpdate(!m.settings.whats_new_after_update)
            }
            "lastfm_scrobble" => Effect::SetLastFmScrobble(!m.settings.lastfm_scrobble),
            "lastfm_now_playing" => Effect::SetLastFmNowPlaying(!m.settings.lastfm_now_playing),
            "lastfm_connect" => Effect::LastFm(reborn_core::LastFmRequest::Connect),
            "lastfm_cancel" => Effect::LastFm(reborn_core::LastFmRequest::Cancel),
            "lastfm_send" => Effect::LastFm(reborn_core::LastFmRequest::SendNow),
            "lastfm_disconnect" => Effect::LastFm(reborn_core::LastFmRequest::Disconnect),
            "navidrome_sign_in" => {
                self.keyboard = Some(keyboard::Keyboard::new(
                    keyboard::Purpose::NavidromeServer { next: true },
                    "",
                ));
                Effect::None
            }
            "navidrome_server" => {
                self.keyboard = Some(keyboard::Keyboard::new(
                    keyboard::Purpose::NavidromeServer { next: false },
                    &self.navidrome.server,
                ));
                Effect::None
            }
            "navidrome_user" => {
                let purpose = keyboard::Purpose::NavidromeUser {
                    url: self.navidrome.server.clone(),
                };
                self.keyboard = Some(keyboard::Keyboard::new(purpose, &self.navidrome.user));
                Effect::None
            }
            "navidrome_test" => Effect::Navidrome(reborn_core::NavidromeRequest::TestConnection),
            "navidrome_quality" => Effect::Navidrome(reborn_core::NavidromeRequest::NextQuality),
            "navidrome_sync_format" => {
                Effect::Navidrome(reborn_core::NavidromeRequest::NextSyncFormat)
            }
            "navidrome_auto_refresh" => {
                Effect::Navidrome(reborn_core::NavidromeRequest::ToggleAutoRefresh)
            }
            "navidrome_downloaded_only" => {
                Effect::Navidrome(reborn_core::NavidromeRequest::ToggleDownloadedOnly)
            }
            "navidrome_send_plays" => {
                Effect::Navidrome(reborn_core::NavidromeRequest::ToggleSendPlays)
            }
            "navidrome_cache_size" => {
                Effect::Navidrome(reborn_core::NavidromeRequest::NextCacheSize)
            }
            "navidrome_clear_cache" => Effect::Navidrome(reborn_core::NavidromeRequest::ClearCache),
            "audiobookshelf_sign_in" => {
                self.keyboard = Some(keyboard::Keyboard::new(
                    keyboard::Purpose::AudiobookshelfServer { next: true },
                    "",
                ));
                Effect::None
            }
            "audiobookshelf_server" => {
                self.keyboard = Some(keyboard::Keyboard::new(
                    keyboard::Purpose::AudiobookshelfServer { next: false },
                    &self.audiobookshelf.server,
                ));
                Effect::None
            }
            "audiobookshelf_alt_server" => {
                self.keyboard = Some(keyboard::Keyboard::new(
                    keyboard::Purpose::AudiobookshelfAltServer,
                    &self.audiobookshelf.alt_server,
                ));
                Effect::None
            }
            "audiobookshelf_libraries" => {
                Self::go(m, Screen::Audiobookshelf, crate::ABS_LIBRARIES);
                Effect::None
            }
            "audiobookshelf_test" => {
                Effect::Audiobookshelf(reborn_core::AudiobookshelfRequest::TestConnection)
            }
            "audiobookshelf_cache_size" => {
                Effect::Audiobookshelf(reborn_core::AudiobookshelfRequest::NextCacheSize)
            }
            "audiobookshelf_location" => {
                Effect::Audiobookshelf(reborn_core::AudiobookshelfRequest::NextLocation)
            }
            "audiobookshelf_keep_next" => {
                Effect::Audiobookshelf(reborn_core::AudiobookshelfRequest::NextKeepNext)
            }
            "audiobookshelf_collapse_series" => {
                Effect::Audiobookshelf(reborn_core::AudiobookshelfRequest::ToggleCollapseSeries)
            }
            "audiobookshelf_downloaded_only" => {
                Effect::Audiobookshelf(reborn_core::AudiobookshelfRequest::ToggleDownloadedOnly)
            }
            "audiobookshelf_smart_continue" => {
                Effect::Audiobookshelf(reborn_core::AudiobookshelfRequest::ToggleSmartContinue)
            }
            "audiobookshelf_auto_podcasts" => {
                Effect::Audiobookshelf(reborn_core::AudiobookshelfRequest::ToggleAutoPodcasts)
            }
            "audiobookshelf_clear_cache" => {
                Effect::Audiobookshelf(reborn_core::AudiobookshelfRequest::ClearCache)
            }
            k if k.starts_with("abs_library:") => {
                Effect::Audiobookshelf(reborn_core::AudiobookshelfRequest::ToggleLibrary(
                    k.trim_start_matches("abs_library:").to_owned(),
                ))
            }
            "lastfm_password" => {
                self.keyboard = Some(keyboard::Keyboard::new(keyboard::Purpose::LastFmUser, ""));
                Effect::None
            }
            "sw_add_station" => {
                self.keyboard = Some(keyboard::Keyboard::new(
                    keyboard::Purpose::SubWaveStationName,
                    "",
                ));
                Effect::None
            }
            k if k.starts_with("svc_") => self.service_setup_select(m, k),
            k if k.starts_with("set:") => crate::customize::chosen(m, k)?,
            "wrap_around" => Effect::SetWrapAround(m.settings.wrap_around.next()),
            "home_audiobooks" => Effect::SetAudiobooksOnHome(!m.settings.audiobooks_on_home),
            "audiobook_series" => Effect::SetAudiobookSeries(!m.settings.audiobook_series),
            "smooth_scrolling" => Effect::SetSmoothScrolling(!m.settings.smooth_scrolling),
            k if k.starts_with("btn_") => self.button_select(m, k)?,
            "haptics" => Effect::SetHaptics(m.settings.haptics.next()),
            "wheel_click" => Effect::SetWheelClick(m.settings.wheel_click.next()),
            "wifi_share" => {
                Self::go(m, Screen::SettingsLibrary, crate::SHARE);
                Effect::None
            }
            "battery_saver" => {
                Self::go(m, Screen::SettingsDisplay, crate::BATTERY_SAVER);
                Effect::None
            }
            k if k.starts_with("saver_set:") => Effect::SetBatterySaver(
                reborn_core::BatterySaver::from_key(&k["saver_set:".len()..])?,
            ),
            "share_stop" => {
                Self::back(m);
                Effect::None
            }
            "fm_radio" => Effect::Radio(reborn_core::RadioRequest::FmShow(!m.settings.fm_radio)),
            "speaker" => Effect::SetSpeaker(!m.settings.speaker),
            "album_view" => Effect::SetAlbumView(m.settings.album_view.next()),
            "album_order" => Effect::SetAlbumOrder(m.settings.album_order.next()),
            "artists_list" => Effect::SetArtistsList(m.settings.artists_list.next()),
            "crossfade" => Effect::SetCrossfade(match m.settings.crossfade_ms {
                0 => 3_000,
                3_000 => 6_000,
                6_000 => 10_000,
                _ => 0,
            }),
            "brightness" => {
                self.adjusting_brightness = true;
                Effect::None
            }
            "timeout" => Effect::SetScreenTimeout(match m.settings.screen_timeout_seconds {
                15 => 30,
                30 => 60,
                60 => 120,
                120 => 300,
                300 => 0,
                _ => 15,
            }),
            "scan_library" => Effect::ScanLibrary,
            "wifi_power" => Effect::WifiPower,
            "wifi_scan" => Effect::WifiScan,
            "wifi_other" => {
                self.keyboard = Some(keyboard::Keyboard::new(keyboard::Purpose::WifiName, ""));
                Effect::None
            }
            "device_name" => {
                let name = self.bluetooth.name.clone().unwrap_or_default();
                self.keyboard = Some(keyboard::Keyboard::new(
                    keyboard::Purpose::DeviceName,
                    &name,
                ));
                Effect::None
            }
            "more_restore" => {
                let effect = self.restorable(m)?;
                self.more_about = None;
                Self::back(m);
                self.flash("Back to how it came.");
                effect
            }
            "bt_power" => Effect::BluetoothPower,
            "bt_scan" => Effect::BluetoothScan,
            _ => return None,
        })
    }

    pub(crate) fn play_track(&mut self, m: &mut AppModel, tracks: &[Track], key: &str) -> Effect {
        let Some(index) = key
            .strip_prefix("track:")
            .and_then(|value| value.parse().ok())
        else {
            return Effect::None;
        };
        let Some(track) = tracks.get::<usize>(index) else {
            return Effect::None;
        };
        // A film in a format the player cannot show (HEVC, AV1, …): say so, play nothing.
        if track.is_video() && !track.video_playable() {
            self.flash(crate::views_videos::unplayable_message(track));
            return Effect::None;
        }
        // A film plays with the Videos list as its collection: Next and
        // Previous go to the film below and above, not to a song (#128).
        let effect = if m.screen == Screen::Videos {
            Effect::PlayCollection {
                selected: index,
                members: self.filtered_indices(m, tracks),
                shuffle: ShuffleMode::Off,
                source: source_label(m),
                origin: page_origin(m),
            }
        } else {
            self.play_effect(m, tracks, index)
        };
        Self::go(m, Screen::NowPlaying, "");
        effect
    }

    pub(crate) fn filtered_indices(&self, m: &AppModel, tracks: &[Track]) -> Vec<usize> {
        if matches!(
            m.screen,
            Screen::Album | Screen::Search | Screen::Tracks | Screen::Folders
        ) {
            // The page's own order (album, search results, Songs A to Z, a
            // folder's own songs by file name), not library order: Next
            // plays the row below (Y2Reborn #21).
            // The search: every song found, also those See All would show
            // (Play All; a picked song plays alone, `play_effect`).
            let mut c = self.catalog.borrow_mut();
            self.ensure_catalog(&mut c, m, tracks);
            if m.screen == Screen::Search {
                return c.search_songs.clone();
            }
            return c.rows.iter().filter_map(catalog::Row::track).collect();
        }
        if m.screen == Screen::Artist {
            // The artist's songs album by album as the page lists them
            // (Customize > Browsing > Artist's Albums), each album in its own
            // order. Library order put the albums A to Z and a guest's
            // "feat." song after all the others.
            let mut c = self.catalog.borrow_mut();
            self.ensure_catalog(&mut c, m, tracks);
            let albums: Vec<(&str, &str)> = c
                .rows
                .iter()
                .filter_map(|row| {
                    let catalog::Row::Item(item) = row else {
                        return None;
                    };
                    album_parts(&item.key).map(|(artist, album, _)| (artist, album))
                })
                .collect();
            let mut songs: Vec<usize> = (0..tracks.len())
                .filter(|&i| track_matches(&tracks[i], &m.navigation.filter))
                .collect();
            songs.sort_by_cached_key(|&i| {
                let t = &tracks[i];
                let album = (t.album_artist.as_str(), t.album.as_str());
                (
                    albums.iter().position(|a| *a == album),
                    catalog::album_order(t),
                )
            });
            return songs;
        }
        if m.screen == Screen::Videos {
            // Next and Previous go to the films that play.
            return crate::views_videos::films(tracks)
                .into_iter()
                .filter(|&i| tracks[i].video_playable())
                .collect();
        }
        tracks
            .iter()
            .enumerate()
            .filter(|(_, track)| track_matches(track, &m.navigation.filter))
            .map(|(index, _)| index)
            .collect()
    }
    pub(crate) fn play_effect(&self, m: &AppModel, tracks: &[Track], selected: usize) -> Effect {
        // A song picked among search results plays alone, not with every
        // song found: that is what Play All is for (Y2Reborn #79).
        let search = m.screen == Screen::Search;
        let members = if search {
            vec![selected]
        } else {
            self.filtered_indices(m, tracks)
        };
        if search || members.len() > 1 || !m.navigation.filter.is_empty() {
            Effect::PlayCollection {
                selected,
                members,
                shuffle: ShuffleMode::Off,
                source: source_label(m),
                origin: page_origin(m),
            }
        } else {
            Effect::Play(selected)
        }
    }

    pub(crate) fn bluetooth_select(&mut self, m: &mut AppModel, key: &str) -> Effect {
        let Some(device) = self.device(Some(key)) else {
            return Effect::None;
        };
        if device.connected && device.saved_pairing() {
            // Connected devices offer their actions instead of disconnecting
            // on a single press.
            m.navigation.context_target = Some(m.navigation.focus);
            m.navigation.context_key = Some(key.into());
            Self::open_modal(m, Modal::ContextMenu);
            return Effect::None;
        }
        let (path, name, operation) = (
            device.path.clone(),
            device.name.clone(),
            device.operation().to_owned(),
        );
        if matches!(operation.as_str(), "pair" | "connect") {
            self.bt_busy = Some((path.clone(), name, operation.clone(), Instant::now()));
        }
        Effect::BluetoothDevice { path, operation }
    }

    pub(crate) fn wifi_select(&mut self, m: &mut AppModel, key: &str) -> Effect {
        if let Some(id) = key.strip_prefix("saved:") {
            let joined = self.wifi.networks.iter().any(|n| {
                n.saved_id.map(|v| v.to_string()).as_deref() == Some(id)
                    && self.wifi.status.network() == Some(n.ssid.as_str())
            });
            if joined {
                m.navigation.context_target = Some(m.navigation.focus);
                m.navigation.context_key = Some(key.into());
                Self::open_modal(m, Modal::ContextMenu);
                return Effect::None;
            }
            // Its password failed: ask for the new one instead of trying it again.
            if let Some(ssid) = self.wifi_failed_ssid(id) {
                self.open_wifi_keyboard(ssid, "", false);
                return Effect::None;
            }
            return id.parse().map(Effect::WifiSaved).unwrap_or(Effect::None);
        }
        let Some(ssid) = key.strip_prefix("ssid:") else {
            return Effect::None;
        };
        match self
            .wifi
            .networks
            .iter()
            .find(|n| n.ssid == ssid)
            .map(|n| n.security)
        {
            Some(NetworkSecurity::Open) => Effect::WifiConnect {
                ssid: ssid.into(),
                password: String::new(),
                hidden: false,
            },
            Some(NetworkSecurity::Password) => {
                self.open_wifi_keyboard(ssid.to_owned(), "", false);
                Effect::None
            }
            Some(NetworkSecurity::Unsupported(_)) | None => Effect::None,
        }
    }

    pub(crate) fn open_wifi_keyboard(&mut self, ssid: String, text: &str, hidden: bool) {
        self.keyboard = Some(keyboard::Keyboard::new(
            keyboard::Purpose::WifiPassword { ssid, hidden },
            text,
        ));
    }

    /// Ask for the code the AirPlay 2 receiver `name` shows; `note` says why again.
    pub fn open_airplay_pin(&mut self, name: String, note: &str) {
        let mut keyboard = keyboard::Keyboard::new(keyboard::Purpose::AirPlayPin { name }, "");
        keyboard.note = note.into();
        self.keyboard = Some(keyboard);
    }

    /// The name of saved network `id` when its password failed.
    pub(crate) fn wifi_failed_ssid(&self, id: &str) -> Option<String> {
        let ssid = &self
            .wifi
            .networks
            .iter()
            .find(|n| n.saved_id.map(|v| v.to_string()).as_deref() == Some(id))?
            .ssid;
        let failed =
            self.wifi.problem == Some(WifiProblem::WrongPassword)
                && self.wifi.problem_network.as_deref() == Some(ssid.as_str())
                || self.wifi.join.as_ref().is_some_and(|j| {
                    j.ssid == *ssid && j.outcome == WifiJoinOutcome::WrongPassword
                });
        failed.then(|| ssid.clone())
    }

    /// Say how a join ended, once (called after each Wi-Fi observation). A
    /// wrong typed password reopens the keyboard with it and says so.
    pub fn wifi_join_changed(&mut self) {
        let Some(join) = self.wifi.join.clone() else {
            return;
        };
        if join.outcome == WifiJoinOutcome::Checking || join.attempt <= self.wifi_join_seen {
            return;
        }
        self.wifi_join_seen = join.attempt;
        let typed = self.wifi_typed.take().filter(|t| t.ssid == join.ssid);
        match join.outcome {
            WifiJoinOutcome::JoinedUnsaved => {
                self.flash("Connected, but Wi-Fi settings were not saved")
            }
            WifiJoinOutcome::Joined => self.flash(format!("Connected to {}", join.ssid)),
            WifiJoinOutcome::WrongPassword => match typed {
                Some(typed) => {
                    self.open_wifi_keyboard(join.ssid.clone(), &typed.password, typed.hidden);
                    if let Some(k) = self.keyboard.as_mut() {
                        k.note = "Wrong password".into();
                    }
                }
                None => self.flash(format!(
                    "Wrong password for {}. Select it to enter the new one",
                    join.ssid
                )),
            },
            WifiJoinOutcome::NotFound => self.flash(format!(
                "{} is not in range. Move closer and try again",
                join.ssid
            )),
            WifiJoinOutcome::Failed | WifiJoinOutcome::Checking => {
                self.flash(format!("Couldn't connect to {}. Try again", join.ssid))
            }
        }
    }
}

/// The service menu's Auto Rate rows (SBC, AAC, LDAC): switch the codec's adaptive rate, once the
/// platform reports it (SBC: Y2Linux #99).
fn auto_rate(m: &AppModel, key: &str) -> Option<Effect> {
    let q = m.platform.snapshot.bluetooth_quality;
    let task = match key {
        "sbc_abr" if q.sbc_abr_supported => PlatformTask::SbcAbr(!q.requested_sbc_abr?),
        "aac_abr" if q.aac_abr_supported => PlatformTask::AacAbr(!q.requested_aac_abr?),
        "ldac_abr" if q.abr_supported => PlatformTask::LdacAbr(!q.requested_abr?),
        _ => return None,
    };
    Some(Effect::Platform(task))
}

impl Ui {
    fn service_setup_select(&mut self, m: &mut AppModel, key: &str) -> Effect {
        use reborn_core::{NetService, ServiceSetupRequest};
        let Some((prefix, rest)) = key.split_once(':') else {
            return Effect::None;
        };
        let (slug, extra) = rest.split_once('\u{1f}').unwrap_or((rest, ""));
        let Some(service) = NetService::from_name(slug) else {
            return Effect::None;
        };
        let view = self.net_views[service.index()].clone();
        match prefix {
            "svc_signin" => {
                self.keyboard = Some(keyboard::Keyboard::new(
                    keyboard::Purpose::ServicePrimary {
                        service,
                        next: true,
                    },
                    &view.primary,
                ));
                Effect::None
            }
            "svc_pri" => {
                self.keyboard = Some(keyboard::Keyboard::new(
                    keyboard::Purpose::ServicePrimary {
                        service,
                        next: false,
                    },
                    &view.primary,
                ));
                Effect::None
            }
            "svc_bak" => {
                self.keyboard = Some(keyboard::Keyboard::new(
                    keyboard::Purpose::ServiceBackup(service),
                    &view.backup,
                ));
                Effect::None
            }
            "svc_lurl" => {
                self.keyboard = Some(keyboard::Keyboard::new(
                    keyboard::Purpose::ServiceLocalUrl(service),
                    &view.local_url,
                ));
                Effect::None
            }
            "svc_lssid" => {
                self.keyboard = Some(keyboard::Keyboard::new(
                    keyboard::Purpose::ServiceLocalSsid(service),
                    &view.local_ssid,
                ));
                Effect::None
            }
            "svc_sw" => Effect::ServiceSetup(ServiceSetupRequest::ToggleAutoSwitch(service)),
            "svc_wifi" => Effect::ServiceSetup(ServiceSetupRequest::UseCurrentWifi(service)),
            "svc_test" => {
                self.net_views[service.index()].test_status = "Testing…".into();
                Effect::ServiceSetup(ServiceSetupRequest::TestConnection(service))
            }
            "svc_hdrs" => {
                let screen = match service {
                    NetService::Jellyfin => Screen::JellyfinAccount,
                    NetService::Plex => Screen::PlexAccount,
                    NetService::Immich => Screen::ImmichAccount,
                    NetService::Navidrome => Screen::Navidrome,
                    NetService::Audiobookshelf => Screen::Audiobookshelf,
                };
                Self::go(m, screen, "headers");
                Effect::None
            }
            "svc_hdr_add" => {
                self.keyboard = Some(keyboard::Keyboard::new(
                    keyboard::Purpose::ServiceHeaderName(service),
                    "",
                ));
                Effect::None
            }
            "svc_hdr_del" if !extra.is_empty() => {
                Effect::ServiceSetup(ServiceSetupRequest::RemoveHeader {
                    service,
                    name: extra.to_owned(),
                })
            }
            _ => Effect::None,
        }
    }

    /// Keep the per-app cast target selectors (Jellyfin, Plex, Immich) aligned with the
    /// unified Cast screen selection (`None` for "This Player").
    pub fn sync_cast_target(&mut self, device: Option<&reborn_core::CastDevice>) {
        let target = device.map(|dev| {
            let (prefix, kind, supports_volume) = match dev.kind {
                reborn_core::CastKind::Chromecast => (
                    "cc:",
                    reborn_core::video_cast::CastTargetKind::Chromecast,
                    true,
                ),
                reborn_core::CastKind::AirPlay1 | reborn_core::CastKind::AirPlay2 => (
                    "ap:",
                    reborn_core::video_cast::CastTargetKind::AirPlay,
                    false,
                ),
            };
            reborn_core::video_cast::CastTarget {
                id: format!("{prefix}{}", dev.id),
                name: dev.name.clone(),
                client: dev.kind.label().to_owned(),
                kind,
                supports_volume,
            }
        });
        self.jf.target = target.clone();
        self.plex.target = target.clone();
        self.immich.target = target;
        self.immich.target_chosen = true;
    }
}

#[cfg(test)]
mod service_setup_tests {
    use super::*;
    use reborn_core::{NetService, ServiceSetupRequest};

    #[test]
    fn signed_out_jellyfin_and_subwave_show_on_device_sign_in_and_add_station() {
        let mut ui = Ui::default();
        let mut m = AppModel {
            screen: Screen::JellyfinAccount,
            ..Default::default()
        };
        let page = crate::pages::page(&ui, &m, &[]);
        assert!(page.rows.iter().any(|r| r.key == "svc_signin:jellyfin"));
        assert!(page.rows.iter().any(|r| r.key == "web_setup"));

        let eff = ui.setting(&mut m, "svc_signin:jellyfin");
        assert_eq!(eff, Some(Effect::None));
        assert!(matches!(
            ui.keyboard.as_ref().map(|k| &k.purpose),
            Some(keyboard::Purpose::ServicePrimary {
                service: NetService::Jellyfin,
                next: true
            })
        ));

        m.screen = Screen::SubWaveAccount;
        let page = crate::pages::page(&ui, &m, &[]);
        assert!(page.rows.iter().any(|r| r.key == "sw_add_station"));
        ui.setting(&mut m, "sw_add_station");
        assert!(matches!(
            ui.keyboard.as_ref().map(|k| &k.purpose),
            Some(keyboard::Purpose::SubWaveStationName)
        ));
    }

    #[test]
    fn signed_in_service_shows_networking_rows_and_emits_setup_requests() {
        let mut ui = Ui::default();
        let mut m = AppModel {
            screen: Screen::ImmichAccount,
            ..Default::default()
        };
        ui.immich.signed_in = true;
        ui.net_views[NetService::Immich.index()] = crate::ServiceNetView {
            primary: "https://im.example".into(),
            backup: "https://bak.example".into(),
            auto_switch: true,
            local_url: "http://10.0.0.5:2283".into(),
            local_ssid: "Home".into(),
            headers: vec!["CF-Access".into()],
            test_status: String::new(),
        };
        let page = crate::pages::page(&ui, &m, &[]);
        for key in [
            "svc_pri:immich",
            "svc_bak:immich",
            "svc_hdrs:immich",
            "svc_test:immich",
            "svc_sw:immich",
            "svc_lurl:immich",
            "svc_lssid:immich",
            "svc_wifi:immich",
        ] {
            assert!(page.rows.iter().any(|r| r.key == key), "missing {key}");
        }

        assert_eq!(
            ui.setting(&mut m, "svc_sw:immich"),
            Some(Effect::ServiceSetup(ServiceSetupRequest::ToggleAutoSwitch(
                NetService::Immich
            )))
        );
        assert_eq!(
            ui.setting(&mut m, "svc_wifi:immich"),
            Some(Effect::ServiceSetup(ServiceSetupRequest::UseCurrentWifi(
                NetService::Immich
            )))
        );
        assert_eq!(
            ui.setting(&mut m, "svc_test:immich"),
            Some(Effect::ServiceSetup(ServiceSetupRequest::TestConnection(
                NetService::Immich
            )))
        );

        ui.setting(&mut m, "svc_hdrs:immich");
        assert_eq!(m.navigation.filter, "headers");
        let hdr_page = crate::pages::page(&ui, &m, &[]);
        assert!(hdr_page
            .rows
            .iter()
            .any(|r| r.key == "svc_hdr_del:immich\u{1f}CF-Access"));
        assert!(hdr_page.rows.iter().any(|r| r.key == "svc_hdr_add:immich"));
    }
}

#[cfg(test)]
mod unified_cast_tests {
    use super::*;
    use reborn_core::{CastDevice, CastKind, CastTarget};

    #[test]
    fn home_cast_row_opens_cast_screen_and_cast_set_syncs_app_targets() {
        let mut ui = Ui::default();
        let mut m = AppModel {
            screen: Screen::Home,
            ..Default::default()
        };

        let home = crate::pages::page(&ui, &m, &[]);
        assert!(home.rows.iter().any(|r| r.key == "cast"));
        assert_eq!(crate::route("cast"), Some(Screen::Cast));

        let dev = CastDevice {
            id: "living-room".into(),
            name: "Living Room TV".into(),
            kind: CastKind::Chromecast,
        };
        ui.cast.devices = vec![CastEntry {
            device: dev.clone(),
            found: true,
        }];
        m.screen = Screen::Cast;
        let eff = ui.setting(&mut m, "cast_set:living-room");
        assert_eq!(eff, Some(Effect::SetCastTarget(CastTarget::of(dev))));
        assert_eq!(
            ui.jf.target.as_ref().map(|t| t.id.as_str()),
            Some("cc:living-room")
        );
        assert_eq!(
            ui.plex.target.as_ref().map(|t| t.id.as_str()),
            Some("cc:living-room")
        );
        assert_eq!(
            ui.immich.target.as_ref().map(|t| t.id.as_str()),
            Some("cc:living-room")
        );
        assert!(ui.immich.target_chosen);

        ui.cast_video.active = true;
        ui.cast_video.service = reborn_core::video_player::VideoService::Plex;
        ui.cast_video.title = "Inception".into();
        ui.cast_video.target_name = "Living Room TV".into();
        let cast_page = crate::pages::page(&ui, &m, &[]);
        let stop_row = cast_page
            .rows
            .iter()
            .find(|r| r.key == "cast_stop_video")
            .expect("Stop Casting row should appear when cast_video is active");
        assert_eq!(stop_row.secondary, "Plex · Living Room TV");

        m.screen = Screen::Home;
        let home_active = crate::pages::page(&ui, &m, &[]);
        let home_cast = home_active
            .rows
            .iter()
            .find(|r| r.key == "cast")
            .expect("Cast row on Home");
        assert_eq!(home_cast.secondary, "Plex: Inception · Living Room TV");

        // Even if the user hid Cast from Home, active casting still surfaces on Home.
        m.settings.show_on_home("cast", false);
        let home_hidden_active = crate::pages::page(&ui, &m, &[]);
        assert_eq!(
            home_hidden_active
                .rows
                .iter()
                .find(|r| r.key == "cast")
                .map(|r| r.secondary.as_str()),
            Some("Plex: Inception · Living Room TV")
        );
        m.settings.show_on_home("cast", true);
        m.screen = Screen::Cast;

        let eff = ui.setting(&mut m, "cast_set:this");
        assert_eq!(eff, Some(Effect::SetCastTarget(CastTarget::ThisPlayer)));
        assert!(ui.jf.target.is_none());
        assert!(ui.plex.target.is_none());
        assert!(ui.immich.target.is_none());
    }

    #[test]
    fn immich_slideshow_takes_over_now_playing_and_home_even_without_casting() {
        let mut ui = Ui::default();
        let mut m = AppModel {
            screen: Screen::Home,
            ..Default::default()
        };

        ui.music_started();
        ui.immich_began();
        ui.immich.slideshow = crate::immich::SlideshowState {
            active: true,
            paused: false,
            assets: vec![reborn_core::video_cast::ImmichAsset {
                id: "asset-1".into(),
                title: "Sunset".into(),
                date: String::new(),
                is_video: false,
                is_favorite: false,
            }],
            index: 0,
            target_name: "This Y2".into(),
            target_id: String::new(),
            interval_secs: 10,
            auto_advance: true,
            seq: ui.immich.slideshow.seq,
        };

        assert!(ui.immich_takeover(&m));
        let home = crate::pages::page(&ui, &m, &[]);
        let np_row = home.rows.iter().find(|r| r.key == "now_playing").unwrap();
        assert_eq!(np_row.secondary, "Immich: Sunset · This Y2");
        let cast_row = home.rows.iter().find(|r| r.key == "cast").unwrap();
        assert_eq!(cast_row.secondary, "");

        m.screen = Screen::NowPlaying;
        let np_page = crate::pages::page(&ui, &m, &[]);
        assert!(np_page.rows.iter().any(|r| r.key == "im_ss_pause"));
        assert!(np_page.rows.iter().any(|r| r.key == "im_ss_stop"));

        m.replace_queue(vec![reborn_core::Track::default()], 0)
            .unwrap();
        ui.music_started();
        assert!(!ui.immich_takeover(&m));
    }

    #[test]
    fn active_cast_movie_takes_global_transport_controls() {
        let mut ui = Ui::default();
        let mut m = AppModel {
            screen: Screen::Home,
            ..Default::default()
        };
        m.replace_queue(vec![reborn_core::Track::default()], 0)
            .unwrap();
        ui.music_started();

        ui.cast_video.active = true;
        ui.cast_video.service = reborn_core::video_player::VideoService::Plex;
        ui.cast_video.target_id = "cc:office-tv".into();
        ui.cast_video.target_name = "Office TV".into();
        ui.video_began();

        assert!(ui.video_takeover(&m));
        assert!(matches!(
            ui.action(&mut m, &[], Action::PlayPause),
            Effect::Video(reborn_core::video_player::VideoCommand::Transport(
                reborn_core::video_cast::TransportCommand::PlayPause
            ))
        ));
    }

    #[test]
    fn immich_on_device_viewer_draws_full_screen_video_texture_and_uses_wheel_for_slides() {
        let mut ui = Ui::default();
        let mut m = AppModel {
            screen: Screen::ImmichViewer,
            ..Default::default()
        };
        ui.immich.slideshow = crate::immich::SlideshowState {
            active: true,
            paused: false,
            assets: vec![reborn_core::video_cast::ImmichAsset {
                id: "asset-1".into(),
                title: "Mountain".into(),
                date: String::new(),
                is_video: false,
                is_favorite: false,
            }],
            index: 0,
            target_name: "This Y2".into(),
            target_id: String::new(),
            interval_secs: 10,
            auto_advance: false,
            seq: 1,
        };
        ui.video = crate::views_videos::VideoPicture {
            width: 480,
            height: 360,
            subtitle: String::new(),
        };

        let quads = ui.draw(&m, &[], false);
        assert!(quads
            .iter()
            .any(|q| { q.tex == reborn_graphics::Tex::Video && q.w == 480. && q.h == 360. }));

        assert_eq!(
            ui.action(&mut m, &[], Action::WheelClockwise(1)),
            Effect::Immich(reborn_core::video_cast::ImmichRequest::SlideshowNext)
        );
        assert_eq!(
            ui.action(&mut m, &[], Action::Select),
            Effect::Immich(reborn_core::video_cast::ImmichRequest::SlideshowTogglePause)
        );
    }
}
