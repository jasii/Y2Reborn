//! Immich photo browsing, slideshow, charging screensaver, and Chromecast/AirPlay casting.

use crate::navidrome_browse::Load;
use crate::{Action, AppModel, Effect, Screen, Ui};
use reborn_core::video_cast::{
    CastTarget, ImmichAlbum, ImmichAsset, ImmichCastMode, ImmichRead, ImmichRequest,
    ImmichScreensaverAlbum,
};
use std::collections::HashMap;

pub const COVER_PREFIX: &str = "immich:";

/// The thumbnail key and address for an Immich asset (`immich:<asset_id>`).
pub fn cover_address(asset_id: &str) -> (u64, String) {
    let address = format!("{COVER_PREFIX}{asset_id}");
    (reborn_core::logo_key(&address), address)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SlideshowState {
    pub active: bool,
    pub paused: bool,
    pub assets: Vec<ImmichAsset>,
    pub index: usize,
    pub target_name: String,
    pub target_id: String,
    pub interval_secs: u64,
    /// When this slideshow last took Now Playing (`immich_began`).
    pub seq: u64,
}

pub struct ImmichState {
    pub signed_in: bool,
    pub target: Option<CastTarget>,
    /// True once the user explicitly picks "This Y2" or a cast device, so discovery won't
    /// override their choice.
    pub target_chosen: bool,
    pub targets: Load<Vec<CastTarget>>,
    pub albums: Load<Vec<ImmichAlbum>>,
    pub lists: HashMap<String, Load<Vec<ImmichAsset>>>,
    pub slideshow: SlideshowState,
}

impl Default for ImmichState {
    fn default() -> Self {
        Self {
            signed_in: false,
            target: None,
            target_chosen: false,
            targets: Load::Loading,
            albums: Load::Loading,
            lists: HashMap::new(),
            slideshow: SlideshowState::default(),
        }
    }
}

pub(crate) fn list_key(read: &ImmichRead) -> String {
    match read {
        ImmichRead::Recent => "recent".into(),
        ImmichRead::Favorites => "favorites".into(),
        ImmichRead::Videos => "videos".into(),
        ImmichRead::Albums => "albums".into(),
        ImmichRead::Album(id) => format!("album:{id}"),
    }
}

impl ImmichState {
    pub fn apply_albums(&mut self, result: Result<Vec<ImmichAlbum>, String>) {
        self.albums = match result {
            Ok(list) => Load::Ready(list),
            Err(why) => Load::Failed(why),
        };
    }

    pub fn apply_assets(&mut self, key: &str, result: Result<Vec<ImmichAsset>, String>) {
        self.lists.insert(
            key.to_owned(),
            match result {
                Ok(list) => Load::Ready(list),
                Err(why) => Load::Failed(why),
            },
        );
    }

    pub fn apply_targets(&mut self, result: Result<Vec<CastTarget>, String>) {
        match result {
            Ok(list) => {
                if !self.target_chosen && self.target.is_none() {
                    self.target = list.first().cloned();
                }
                self.targets = Load::Ready(list);
            }
            Err(why) => {
                self.targets = Load::Failed(why);
            }
        }
    }
}

impl Ui {
    pub(crate) fn immich_ask(&mut self, read: ImmichRead) -> Effect {
        match &read {
            ImmichRead::Albums => self.immich.albums = Load::Loading,
            _ => {
                self.immich.lists.insert(list_key(&read), Load::Loading);
            }
        }
        Effect::Immich(ImmichRequest::Browse(read))
    }

    pub(crate) fn immich_select(&mut self, m: &mut AppModel, key: &str) -> Effect {
        match key {
            "im_retry" => return self.immich_retry(m),
            "im_recent" => {
                Self::go(m, Screen::ImmichList, "recent\u{1f}Recent Photos");
                return self.immich_ask(ImmichRead::Recent);
            }
            "im_favorites" => {
                Self::go(m, Screen::ImmichList, "favorites\u{1f}Favorites");
                return self.immich_ask(ImmichRead::Favorites);
            }
            "im_albums" => {
                Self::go(m, Screen::ImmichList, "albums\u{1f}Albums");
                return self.immich_ask(ImmichRead::Albums);
            }
            "im_videos" => {
                Self::go(m, Screen::ImmichList, "videos\u{1f}Videos");
                return self.immich_ask(ImmichRead::Videos);
            }
            "im_targets" => {
                Self::go(m, Screen::ImmichTargets, "");
                return Effect::None;
            }
            "im_cast_mode" => {
                let next = m.settings.immich_cast_mode.next();
                m.settings.immich_cast_mode = next;
                self.flash(match next {
                    ImmichCastMode::Relay => "Relay: key stays on Y2",
                    ImmichCastMode::Direct => "Direct: faster, puts key in TV URL",
                });
                return Effect::SetImmichCastMode(next);
            }
            "im_screensaver" => {
                if m.settings.immich_charging_screensaver {
                    m.settings.immich_charging_screensaver = false;
                    self.flash("Charging screensaver off");
                    return Effect::SetImmichScreensaver {
                        enabled: false,
                        album: m.settings.immich_screensaver_album.clone(),
                    };
                }
                Self::go(m, Screen::ImmichList, "ss_albums\u{1f}Screensaver Album");
                return self.immich_ask(ImmichRead::Albums);
            }
            "im_screensaver_order" => {
                let next = m.settings.immich_screensaver_order.next();
                m.settings.immich_screensaver_order = next;
                self.flash(format!("Screensaver order: {}", next.label()));
                return Effect::SetImmichScreensaverOrder(next);
            }
            "im_slideshow_here" => {
                let list_key = m
                    .navigation
                    .filter
                    .split('\u{1f}')
                    .next()
                    .unwrap_or("recent")
                    .to_owned();
                let assets: Vec<ImmichAsset> = match self.immich.lists.get(&list_key) {
                    Some(Load::Ready(list)) => {
                        list.iter().filter(|a| !a.is_video).cloned().collect()
                    }
                    _ => Vec::new(),
                };
                if assets.is_empty() {
                    self.flash("No photos loaded");
                    return Effect::None;
                }
                return self.start_immich_slideshow(m, assets, 0);
            }
            "im_ss_pause" => {
                self.immich.slideshow.paused = !self.immich.slideshow.paused;
                return Effect::Immich(ImmichRequest::SlideshowTogglePause);
            }
            "im_ss_next" => return Effect::Immich(ImmichRequest::SlideshowNext),
            "im_ss_prev" => return Effect::Immich(ImmichRequest::SlideshowPrev),
            "im_ss_stop" => {
                self.immich.slideshow.active = false;
                if m.screen == Screen::ImmichViewer {
                    Self::back(m);
                }
                return Effect::Immich(ImmichRequest::SlideshowStop);
            }
            "im_target_clear" => {
                self.immich.target = None;
                self.immich.target_chosen = true;
                Self::back(m);
                return Effect::None;
            }
            _ => {}
        }
        if let Some(id) = key.strip_prefix("im_target:") {
            if let Load::Ready(list) = &self.immich.targets {
                if let Some(t) = list.iter().find(|t| t.id == id).cloned() {
                    self.immich.target = Some(t);
                    self.immich.target_chosen = true;
                    Self::back(m);
                    return Effect::None;
                }
            }
        }
        if let Some(rest) = key.strip_prefix("im_ss_album:") {
            let (id, name) = rest.split_once('\u{1f}').unwrap_or((rest, "Album"));
            let album = ImmichScreensaverAlbum {
                id: id.to_owned(),
                name: name.to_owned(),
            };
            m.settings.immich_charging_screensaver = true;
            m.settings.immich_screensaver_album = Some(album.clone());
            Self::back(m);
            self.flash(format!("Screensaver: {name}"));
            return Effect::SetImmichScreensaver {
                enabled: true,
                album: Some(album),
            };
        }
        if let Some(rest) = key.strip_prefix("im_album:") {
            let (id, name) = rest.split_once('\u{1f}').unwrap_or((rest, "Album"));
            Self::go(m, Screen::ImmichList, format!("album:{id}\u{1f}{name}"));
            return self.immich_ask(ImmichRead::Album(id.to_owned()));
        }
        if let Some(rest) = key.strip_prefix("im_photo:") {
            let (lkey, idx_str) = rest.split_once('\u{1f}').unwrap_or(("recent", "0"));
            let idx = idx_str.parse::<usize>().unwrap_or(0);
            let assets = match self.immich.lists.get(lkey) {
                Some(Load::Ready(list)) => list.clone(),
                _ => Vec::new(),
            };
            let Some(chosen) = assets.get(idx).cloned() else {
                return Effect::None;
            };
            if chosen.is_video {
                return self.cast_immich_video(m, &chosen);
            }
            let photos: Vec<ImmichAsset> = assets.into_iter().filter(|a| !a.is_video).collect();
            let photo_idx = photos.iter().position(|a| a.id == chosen.id).unwrap_or(0);
            return self.start_immich_slideshow(m, photos, photo_idx);
        }
        Effect::None
    }

    /// Try the list on screen again: Albums, Recent Photos, Favorites or one album.
    fn immich_retry(&mut self, m: &AppModel) -> Effect {
        let key = m.navigation.filter.split('\u{1f}').next().unwrap_or("");
        let read = match key {
            "recent" => ImmichRead::Recent,
            "favorites" => ImmichRead::Favorites,
            "videos" => ImmichRead::Videos,
            "albums" | "ss_albums" => ImmichRead::Albums,
            _ => match key.strip_prefix("album:") {
                Some(id) => ImmichRead::Album(id.to_owned()),
                None => return Effect::None,
            },
        };
        self.immich_ask(read)
    }

    fn cast_immich_video(&mut self, m: &mut AppModel, asset: &ImmichAsset) -> Effect {
        self.immich.slideshow.active = false;
        let Some(target) = self.immich.target.clone() else {
            self.flash("Loading video…");
            return Effect::Immich(ImmichRequest::PlayLocalVideo {
                asset_id: asset.id.clone(),
                title: asset.title.clone(),
            });
        };
        self.flash(if m.settings.immich_cast_mode == ImmichCastMode::Relay {
            "Casting video (may stutter on weak Wi-Fi)"
        } else {
            "Casting video"
        });
        Effect::Immich(ImmichRequest::CastVideo {
            asset_id: asset.id.clone(),
            title: asset.title.clone(),
            target_id: target.id,
        })
    }

    fn start_immich_slideshow(
        &mut self,
        m: &mut AppModel,
        assets: Vec<ImmichAsset>,
        start_index: usize,
    ) -> Effect {
        let (target_name, target_id) = match &self.immich.target {
            Some(t) => (t.name.clone(), t.id.clone()),
            None => ("This Y2".to_owned(), String::new()),
        };
        let interval_secs = if self.immich.slideshow.interval_secs == 0 {
            10
        } else {
            self.immich.slideshow.interval_secs
        };
        self.immich_began();
        let seq = self.immich.slideshow.seq;
        self.immich.slideshow = SlideshowState {
            active: true,
            paused: false,
            assets: assets.clone(),
            index: start_index.min(assets.len().saturating_sub(1)),
            target_name,
            target_id: target_id.clone(),
            interval_secs,
            seq,
        };
        Self::go(m, Screen::ImmichViewer, "");
        Effect::Immich(ImmichRequest::StartSlideshow {
            assets,
            start_index,
            target_id,
            interval_secs,
        })
    }

    pub(crate) fn immich_viewer_action(&mut self, action: Action) -> Option<Effect> {
        let on_device = self.immich.slideshow.target_id.is_empty();
        match action {
            // When casting, the wheel moves focus over Pause/Next/Previous/Stop Casting.
            // When viewing full-screen on the device itself, wheel/select/d-pad control slides.
            Action::NextTrack => Some(Effect::Immich(ImmichRequest::SlideshowNext)),
            Action::PreviousTrack => Some(Effect::Immich(ImmichRequest::SlideshowPrev)),
            Action::PlayPause => {
                self.immich.slideshow.paused = !self.immich.slideshow.paused;
                Some(Effect::Immich(ImmichRequest::SlideshowTogglePause))
            }
            Action::Select if on_device => {
                self.immich.slideshow.paused = !self.immich.slideshow.paused;
                Some(Effect::Immich(ImmichRequest::SlideshowTogglePause))
            }
            Action::WheelClockwise(_) | Action::NavigateRight | Action::NavigateDown
                if on_device =>
            {
                Some(Effect::Immich(ImmichRequest::SlideshowNext))
            }
            Action::WheelCounterClockwise(_) | Action::NavigateLeft | Action::NavigateUp
                if on_device =>
            {
                Some(Effect::Immich(ImmichRequest::SlideshowPrev))
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reborn_core::video_cast::{CastTarget, CastTargetKind};

    #[test]
    fn casting_mode_toggles_between_relay_and_direct_and_videos_cast_individually() {
        let mut ui = Ui::default();
        let mut m = AppModel {
            screen: Screen::ImmichRoot,
            ..Default::default()
        };
        ui.immich.signed_in = true;
        ui.immich.target = Some(CastTarget {
            id: "cc:living".into(),
            name: "Living Room TV".into(),
            client: "Chromecast".into(),
            kind: CastTargetKind::Chromecast,
            supports_volume: false,
        });
        assert_eq!(m.settings.immich_cast_mode, ImmichCastMode::Relay);

        let eff = ui.immich_select(&mut m, "im_cast_mode");
        assert_eq!(eff, Effect::SetImmichCastMode(ImmichCastMode::Direct));
        assert_eq!(m.settings.immich_cast_mode, ImmichCastMode::Direct);

        let eff = ui.immich_select(&mut m, "im_videos");
        assert_eq!(
            eff,
            Effect::Immich(ImmichRequest::Browse(ImmichRead::Videos))
        );

        ui.immich.apply_assets(
            "videos",
            Ok(vec![ImmichAsset {
                id: "v1".into(),
                title: "Clip".into(),
                date: "2026-06-01".into(),
                is_favorite: false,
                is_video: true,
            }]),
        );
        let eff = ui.immich_select(&mut m, "im_photo:videos\u{1f}0");
        assert_eq!(
            eff,
            Effect::Immich(ImmichRequest::CastVideo {
                asset_id: "v1".into(),
                title: "Clip".into(),
                target_id: "cc:living".into(),
            })
        );
    }

    #[test]
    fn charging_screensaver_requires_album_selection_and_toggles_order() {
        let mut ui = Ui::default();
        let mut m = AppModel {
            screen: Screen::ImmichRoot,
            ..Default::default()
        };
        ui.immich.signed_in = true;
        assert!(!m.settings.immich_charging_screensaver);

        // Turning on opens album picker instead of enabling without an album.
        let eff = ui.immich_select(&mut m, "im_screensaver");
        assert_eq!(
            eff,
            Effect::Immich(ImmichRequest::Browse(ImmichRead::Albums))
        );
        assert_eq!(m.screen, Screen::ImmichList);
        assert!(!m.settings.immich_charging_screensaver);

        // Picking an album enables it and persists the album.
        let eff = ui.immich_select(&mut m, "im_ss_album:al1\u{1f}Harbour Summer");
        assert_eq!(
            eff,
            Effect::SetImmichScreensaver {
                enabled: true,
                album: Some(ImmichScreensaverAlbum {
                    id: "al1".into(),
                    name: "Harbour Summer".into(),
                }),
            }
        );
        assert!(m.settings.immich_charging_screensaver);
        assert_eq!(m.screen, Screen::ImmichRoot);

        // Order toggles between InOrder and Random.
        assert_eq!(
            m.settings.immich_screensaver_order,
            reborn_core::video_cast::ImmichScreensaverOrder::InOrder
        );
        let eff = ui.immich_select(&mut m, "im_screensaver_order");
        assert_eq!(
            eff,
            Effect::SetImmichScreensaverOrder(
                reborn_core::video_cast::ImmichScreensaverOrder::Random
            )
        );

        // Turning off disables without wiping the remembered album.
        let eff = ui.immich_select(&mut m, "im_screensaver");
        assert_eq!(
            eff,
            Effect::SetImmichScreensaver {
                enabled: false,
                album: Some(ImmichScreensaverAlbum {
                    id: "al1".into(),
                    name: "Harbour Summer".into(),
                }),
            }
        );
        assert!(!m.settings.immich_charging_screensaver);
    }

    #[test]
    fn photos_and_videos_can_be_viewed_on_device_without_a_cast_target() {
        let mut ui = Ui::default();
        let mut m = AppModel::default();
        ui.immich.signed_in = true;
        ui.immich.apply_assets(
            "recent",
            Ok(vec![ImmichAsset {
                id: "p1".into(),
                title: "Photo".into(),
                date: "2026-06-01".into(),
                is_favorite: false,
                is_video: false,
            }]),
        );
        let eff = ui.immich_select(&mut m, "im_photo:recent\u{1f}0");
        assert_eq!(m.screen, Screen::ImmichViewer);
        assert_eq!(ui.immich.slideshow.target_name, "This Y2");
        assert!(matches!(
            eff,
            Effect::Immich(ImmichRequest::StartSlideshow { ref target_id, .. })
                if target_id.is_empty()
        ));

        ui.immich.apply_assets(
            "videos",
            Ok(vec![ImmichAsset {
                id: "v1".into(),
                title: "Clip".into(),
                date: "2026-06-01".into(),
                is_favorite: false,
                is_video: true,
            }]),
        );
        let eff = ui.immich_select(&mut m, "im_photo:videos\u{1f}0");
        assert_eq!(
            eff,
            Effect::Immich(ImmichRequest::PlayLocalVideo {
                asset_id: "v1".into(),
                title: "Clip".into(),
            })
        );
    }
}
