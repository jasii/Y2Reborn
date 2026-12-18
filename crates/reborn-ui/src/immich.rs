//! Immich photo browsing, slideshow, charging screensaver, and Chromecast/AirPlay casting.

use crate::navidrome_browse::Load;
use crate::{Action, AppModel, Effect, Screen, Ui};
use reborn_core::video_cast::{
    CastTarget, ImmichAlbum, ImmichAsset, ImmichCastMode, ImmichRead, ImmichRequest,
    ImmichScreensaverAlbum,
};
use std::collections::HashMap;

pub const COVER_PREFIX: &str = "immich:";

/// The Slide Duration slider's range, in seconds (1 s steps).
pub const SLIDE_MIN_SECS: u16 = 2;
pub const SLIDE_MAX_SECS: u16 = 60;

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
    /// True for an auto-advancing slideshow, false for viewing a single photo.
    pub auto_advance: bool,
    /// When this slideshow last took Now Playing (`immich_began`).
    pub seq: u64,
}

pub const RECENT_PAGE_SIZE: usize = 50;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ListPageState {
    pub more: bool,
    pub asking: bool,
    pub page: u32,
    pub error: Option<String>,
}

pub struct ImmichState {
    pub(crate) positions: crate::service_focus::Positions,
    pub signed_in: bool,
    pub target: Option<CastTarget>,
    pub video_target: Option<String>,
    pub loading_photo: bool,
    /// True once the user explicitly picks "This Y2" or a cast device, so discovery won't
    /// override their choice.
    pub target_chosen: bool,
    pub(crate) photo_hint_seen: bool,
    pub targets: Load<Vec<CastTarget>>,
    pub albums: Load<Vec<ImmichAlbum>>,
    pub(crate) albums_pending: bool,
    pub lists: HashMap<String, Load<Vec<ImmichAsset>>>,
    pub slideshow: SlideshowState,
    pub pages: HashMap<String, ListPageState>,
    pub(crate) photo_counts: HashMap<String, usize>,
}

impl Default for ImmichState {
    fn default() -> Self {
        Self {
            positions: Default::default(),
            signed_in: false,
            target: None,
            video_target: None,
            loading_photo: false,
            target_chosen: false,
            photo_hint_seen: false,
            targets: Load::Loading,
            albums: Load::Loading,
            albums_pending: false,
            lists: HashMap::new(),
            slideshow: SlideshowState::default(),
            pages: HashMap::new(),
            photo_counts: HashMap::new(),
        }
    }
}

pub(crate) fn list_key(read: &ImmichRead) -> String {
    match read {
        ImmichRead::Recent => "recent".into(),
        ImmichRead::ListPage { list, .. } => list.clone(),
        ImmichRead::Favorites => "favorites".into(),
        ImmichRead::Videos => "videos".into(),
        ImmichRead::Albums => "albums".into(),
        ImmichRead::Album(id) => format!("album:{id}"),
    }
}

impl ImmichState {
    pub fn favorite_updated(&mut self, id: &str, value: bool) {
        for (key, list) in &mut self.lists {
            if let Load::Ready(items) = list {
                for asset in items.iter_mut().filter(|a| a.id == id) {
                    asset.is_favorite = value;
                }
                if key == "favorites" && !value {
                    items.retain(|a| a.id != id);
                    self.photo_counts
                        .insert(key.clone(), items.iter().filter(|a| !a.is_video).count());
                }
            }
        }
    }
    pub fn apply_albums(&mut self, result: Result<Vec<ImmichAlbum>, String>) {
        self.albums_pending = false;
        self.albums = match result {
            Ok(list) => Load::Ready(list),
            Err(why) => Load::Failed(why),
        };
    }

    pub fn apply_assets(&mut self, key: &str, result: Result<Vec<ImmichAsset>, String>) {
        if matches!(key, "recent" | "favorites" | "videos") {
            self.pages.insert(
                key.to_owned(),
                ListPageState {
                    more: result
                        .as_ref()
                        .is_ok_and(|list| list.len() >= RECENT_PAGE_SIZE),
                    asking: false,
                    page: 1,
                    error: None,
                },
            );
        }
        if let Ok(assets) = &result {
            self.photo_counts.insert(
                key.to_owned(),
                assets.iter().filter(|a| !a.is_video).count(),
            );
        }
        self.lists.insert(
            key.to_owned(),
            match result {
                Ok(list) => Load::Ready(list),
                Err(why) => Load::Failed(why),
            },
        );
    }

    pub fn apply_list_page(
        &mut self,
        key: &str,
        page: u32,
        result: Result<Vec<ImmichAsset>, String>,
    ) {
        let state = self.pages.entry(key.to_owned()).or_default();
        state.asking = false;
        match result {
            Ok(batch) => {
                state.more = batch.len() >= RECENT_PAGE_SIZE;
                state.page = page;
                state.error = None;
                if let Some(Load::Ready(existing)) = self.lists.get_mut(key) {
                    let mut seen: std::collections::HashSet<_> =
                        existing.iter().map(|a| a.id.as_str()).collect();
                    let added: Vec<_> = batch
                        .iter()
                        .filter(|a| seen.insert(&a.id))
                        .cloned()
                        .collect();
                    let count = self
                        .photo_counts
                        .entry(key.to_owned())
                        .or_insert_with(|| existing.iter().filter(|a| !a.is_video).count());
                    *count += added.iter().filter(|a| !a.is_video).count();
                    existing.extend(added);
                }
            }
            Err(why) => {
                state.error = Some(why);
            }
        }
    }

    /// The next page of a paged Immich list (`recent`, `favorites`, `videos`) when focus nears
    /// the loaded end.
    pub fn next_page(&mut self, m: &AppModel) -> Option<ImmichRead> {
        if m.screen != Screen::ImmichList {
            return None;
        }
        let key = m.navigation.filter.split('\u{1f}').next().unwrap_or("");
        if !matches!(key, "recent" | "favorites" | "videos") {
            return None;
        }
        let len = match self.lists.get(key) {
            Some(Load::Ready(list)) => list.len(),
            _ => return None,
        };
        let state = self.pages.get_mut(key)?;
        if !state.more || state.asking || state.error.is_some() || m.navigation.focus + 10 < len {
            return None;
        }
        state.asking = true;
        Some(ImmichRead::ListPage {
            list: key.to_owned(),
            page: state.page + 1,
        })
    }

    pub fn apply_targets(&mut self, result: Result<Vec<CastTarget>, String>) {
        match result {
            Ok(list) => {
                // Discovery alone never grants permission to display a personal photo.
                self.targets = Load::Ready(list);
            }
            Err(why) => {
                self.targets = Load::Failed(why);
            }
        }
    }
}

impl Ui {
    pub fn end_immich_viewer(&mut self, m: &mut AppModel) {
        self.immich.slideshow.active = false;
        if m.screen == Screen::ImmichViewer && m.navigation.modal.is_none() {
            Self::back(m);
        }
    }

    pub fn immich_slide_secs(&self) -> u64 {
        if self.immich.slideshow.interval_secs == 0 {
            10
        } else {
            self.immich.slideshow.interval_secs
        }
    }

    pub(crate) fn immich_ask(&mut self, read: ImmichRead) -> Effect {
        match &read {
            ImmichRead::Albums => {
                if self.immich.albums_pending {
                    return Effect::None;
                }
                self.immich.albums_pending = true;
                self.immich.albums = Load::Loading;
            }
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
            "im_show_current" => {
                if self.immich.slideshow.active {
                    Self::go(m, Screen::ImmichViewer, "");
                }
                return Effect::None;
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
                return self.start_immich_slideshow(m, assets, 0, true);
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
            "im_ss_interval" => {
                let secs = self
                    .immich_slide_secs()
                    .clamp(u64::from(SLIDE_MIN_SECS), u64::from(SLIDE_MAX_SECS));
                self.slide_draft = Some(secs as u16);
                Self::open_modal(m, reborn_core::Modal::SlideDuration);
                return Effect::None;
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
        if let Some((value, id)) = key.strip_prefix("im_fav:").and_then(|s| s.split_once(':')) {
            return Effect::Immich(ImmichRequest::Favorite {
                asset_id: id.into(),
                value: value == "true",
            });
        }
        if let Some(rest) = key
            .strip_prefix("im_photo:")
            .or_else(|| key.strip_prefix("im_slide:"))
        {
            let (lkey, idx_str) = rest.split_once('\u{1f}').unwrap_or(("recent", "0"));
            let idx = idx_str.parse::<usize>().unwrap_or(0);
            let Some(Load::Ready(assets)) = self.immich.lists.get(lkey) else {
                return Effect::None;
            };
            let Some(chosen) = assets.get(idx).cloned() else {
                return Effect::None;
            };
            if chosen.is_video {
                return self.cast_immich_video(m, &chosen);
            }
            let photos: Vec<ImmichAsset> = assets.iter().filter(|a| !a.is_video).cloned().collect();
            let photo_idx = photos.iter().position(|a| a.id == chosen.id).unwrap_or(0);
            return self.start_immich_slideshow(m, photos, photo_idx, key.starts_with("im_slide:"));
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
        auto_advance: bool,
    ) -> Effect {
        let (target_name, target_id) = match &self.immich.target {
            Some(t) => (t.name.clone(), t.id.clone()),
            None => ("This Y2".to_owned(), String::new()),
        };
        let interval_secs = self.immich_slide_secs();
        let seq = if auto_advance || !target_id.is_empty() {
            self.immich_began();
            self.immich.slideshow.seq
        } else {
            self.immich.slideshow.seq
        };
        self.immich.slideshow = SlideshowState {
            active: true,
            paused: false,
            index: start_index.min(assets.len().saturating_sub(1)),
            assets,
            target_name,
            target_id: target_id.clone(),
            interval_secs,
            auto_advance,
            seq,
        };
        Self::go(m, Screen::ImmichViewer, "");
        Effect::Immich(ImmichRequest::StartSlideshow {
            target_id,
            auto_advance,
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

/// Only the chronological server feeds use month jumps. Albums can have custom order.
pub(crate) fn timeline(m: &AppModel) -> bool {
    m.screen == Screen::ImmichList
        && matches!(
            m.navigation.filter.split('\u{1f}').next(),
            Some("recent" | "favorites" | "videos")
        )
}

fn month(asset: &ImmichAsset) -> Option<&str> {
    let key = asset.date.get(..7)?;
    (key.as_bytes()[4] == b'-'
        && key[..4].parse::<u16>().is_ok()
        && matches!(key[5..].parse::<u8>(), Ok(1..=12)))
    .then_some(key)
}

impl ImmichState {
    pub(crate) fn date_step(&self, m: &AppModel, forward: bool) -> Option<usize> {
        let key = m.navigation.filter.split('\u{1f}').next()?;
        let Load::Ready(assets) = self.lists.get(key)? else {
            return None;
        };
        let banner = usize::from(*self.photo_counts.get(key)? > 0);
        let at = m.navigation.focus.checked_sub(banner)?;
        let current = month(assets.get(at)?)?;
        // Server order is newest first. Search the loaded pages only.
        let first = assets.partition_point(|a| month(a).is_some_and(|d| d > current));
        let target = if forward {
            assets
                .partition_point(|a| month(a).is_some_and(|d| d >= current))
                .min(assets.len() - 1)
        } else if first == at && first > 0 {
            let previous = month(&assets[first - 1])?;
            assets[..first].partition_point(|a| month(a).is_some_and(|d| d > previous))
        } else {
            first
        };
        (if forward { target > at } else { target < at }).then_some(target + banner)
    }
    pub(crate) fn date_label(&self, m: &AppModel) -> Option<String> {
        let key = m.navigation.filter.split('\u{1f}').next()?;
        let Load::Ready(assets) = self.lists.get(key)? else {
            return None;
        };
        let at = m
            .navigation
            .focus
            .checked_sub(usize::from(*self.photo_counts.get(key)? > 0))?;
        let date = month(assets.get(at)?)?;
        let names = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ];
        Some(format!(
            "{} {}",
            names[date[5..].parse::<usize>().ok()? - 1],
            &date[..4]
        ))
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
    fn discovery_never_selects_a_screen_for_private_photos() {
        let mut ui = Ui::default();
        let tv = CastTarget {
            id: "cc:tv".into(),
            name: "TV".into(),
            client: "Chromecast".into(),
            kind: CastTargetKind::Chromecast,
            supports_volume: true,
        };
        ui.immich.apply_targets(Ok(vec![tv.clone()]));
        assert!(ui.immich.target.is_none());
        ui.immich.target = Some(tv);
        ui.immich.apply_targets(Ok(vec![]));
        assert_eq!(
            ui.immich.target.as_ref().map(|t| t.id.as_str()),
            Some("cc:tv")
        );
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

    #[test]
    fn recent_photos_pages_by_fifty_as_focus_nears_end() {
        let mut ui = Ui::default();
        let mut m = AppModel {
            screen: Screen::ImmichList,
            ..Default::default()
        };
        m.navigation.filter = "recent\u{1f}Recent Photos".into();

        let make_batch = |offset: usize, count: usize| -> Vec<ImmichAsset> {
            (0..count)
                .map(|i| ImmichAsset {
                    id: format!("p{}", offset + i),
                    title: format!("Photo {}", offset + i),
                    date: String::new(),
                    is_video: false,
                    is_favorite: false,
                })
                .collect()
        };

        ui.immich.apply_assets("recent", Ok(make_batch(0, 50)));
        m.navigation.focus = 10;
        assert_eq!(ui.immich.next_page(&m), None, "far from end");

        m.navigation.focus = 42;
        assert_eq!(
            ui.immich.next_page(&m),
            Some(ImmichRead::ListPage {
                list: "recent".into(),
                page: 2
            })
        );
        assert_eq!(ui.immich.next_page(&m), None, "already asking");

        ui.immich
            .apply_list_page("recent", 2, Ok(make_batch(50, 20)));
        assert_eq!(
            match ui.immich.lists.get("recent") {
                Some(Load::Ready(list)) => list.len(),
                _ => 0,
            },
            70
        );
        m.navigation.focus = 68;
        assert_eq!(
            ui.immich.next_page(&m),
            None,
            "last batch under 50 means no more pages"
        );
    }

    #[test]
    fn slide_duration_lives_in_settings_and_slideshow_long_press_menu() {
        let mut ui = Ui::default();
        let mut m = AppModel {
            screen: Screen::ImmichRoot,
            ..Default::default()
        };
        ui.immich.signed_in = true;

        ui.app_menu_action(&mut m, "menu:settings");
        let root = crate::pages::page(&ui, &m, &[]);
        let dur = root
            .rows
            .iter()
            .find(|r| r.key == "im_ss_interval")
            .expect("Slide Duration on ImmichRoot");
        assert_eq!(dur.secondary, "10s");

        // Select opens the slider; the wheel moves a draft; Select applies, Back discards.
        ui.immich_select(&mut m, "im_ss_interval");
        assert_eq!(m.navigation.modal, Some(reborn_core::Modal::SlideDuration));
        ui.action(&mut m, &[], Action::WheelClockwise(1));
        ui.action(&mut m, &[], Action::WheelClockwise(1));
        assert_eq!(ui.immich_slide_secs(), 10, "draft only until Select");
        ui.action(&mut m, &[], Action::Select);
        assert!(m.navigation.modal.is_none());
        assert_eq!(ui.immich_slide_secs(), 12);
        ui.immich_select(&mut m, "im_ss_interval");
        ui.action(&mut m, &[], Action::WheelCounterClockwise(1));
        ui.action(&mut m, &[], Action::Back);
        assert!(m.navigation.modal.is_none());
        assert_eq!(ui.immich_slide_secs(), 12, "Back discards");
        for _ in 0..100 {
            ui.immich_select(&mut m, "im_ss_interval");
            ui.action(&mut m, &[], Action::WheelCounterClockwise(1));
            ui.action(&mut m, &[], Action::Select);
        }
        assert_eq!(ui.immich_slide_secs(), u64::from(SLIDE_MIN_SECS));
        ui.immich.slideshow.interval_secs = 10;

        // Long press during slideshow opens context menu with Pause, Slide Duration, Stop.
        m.screen = Screen::ImmichViewer;
        ui.immich.slideshow.active = true;
        ui.immich.slideshow.target_id = "cc:tv".into();
        ui.action(&mut m, &[], Action::ContextMenu);
        assert_eq!(m.navigation.modal, Some(reborn_core::Modal::ContextMenu));
        let keys: Vec<String> = ui
            .modal_rows_public(&m, &[])
            .into_iter()
            .map(|r| r.key)
            .collect();
        assert_eq!(keys, ["im_ss_pause", "im_ss_interval", "im_ss_stop"]);

        // Slide Duration opens the slider over the slideshow; Select applies and closes it.
        m.navigation.modal_focus = 1;
        ui.action(&mut m, &[], Action::Select);
        assert_eq!(m.navigation.modal, Some(reborn_core::Modal::SlideDuration));
        ui.action(&mut m, &[], Action::WheelClockwise(1));
        ui.action(&mut m, &[], Action::Select);
        assert_eq!(ui.immich_slide_secs(), 11);
        assert!(m.navigation.modal.is_none());

        // Stop Casting closes the menu and stops.
        ui.action(&mut m, &[], Action::ContextMenu);
        m.navigation.modal_focus = 2;
        assert_eq!(
            ui.action(&mut m, &[], Action::Select),
            Effect::Immich(ImmichRequest::SlideshowStop)
        );
        assert!(m.navigation.modal.is_none());
        assert!(!ui.immich.slideshow.active);
    }

    #[test]
    fn timeline_keeps_photo_identity_and_jumps_by_month() {
        let mut ui = Ui::default();
        let mut m = AppModel::default();
        Ui::go(&mut m, Screen::ImmichList, "recent");
        let assets = |months: &[&str]| {
            months
                .iter()
                .map(|id| ImmichAsset {
                    id: id.to_string(),
                    date: format!("2026-{id}"),
                    ..Default::default()
                })
                .collect()
        };
        ui.immich
            .apply_assets("recent", Ok(assets(&["06-03", "06-02", "05-01"])));
        m.navigation.focus = 2;
        ui.normalize(&mut m, &[]);
        assert_eq!(ui.immich.date_label(&m).as_deref(), Some("Jun 2026"));
        assert_eq!(ui.letter_step(&m, &[], true), Some(3));
        assert_eq!(ui.letter_step(&m, &[], false), Some(1));
        ui.immich
            .apply_assets("recent", Ok(assets(&["07-04", "06-03", "06-02", "05-01"])));
        ui.normalize(&mut m, &[]);
        assert_eq!(m.navigation.focus, 3);
    }
}
