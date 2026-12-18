//! Jellyfin remote/cast UI state and interactions.

use crate::navidrome_browse::Load;
use crate::{Action, AppModel, Effect, Screen, Ui};
use reborn_core::video_cast::{
    CastTarget, JellyfinRead, JellyfinRequest, MediaItem, RecentList, RemoteState, TransportCommand,
};
use std::collections::HashMap;

/// UI state for Jellyfin browsing and remote control.
#[derive(Default)]
pub struct JellyfinState {
    pub(crate) positions: crate::service_focus::Positions,
    pub signed_in: bool,
    pub poster_scope: u64,
    pub target: Option<CastTarget>,
    pub continue_stale: bool,
    pub targets: Load<Vec<CastTarget>>,
    pub remote: RemoteState,
    pub entries: HashMap<String, Load<Vec<MediaItem>>>,
    pub items: HashMap<String, Load<MediaItem>>,
    pub scrub_mode: bool,
    /// Where each paged library list stands.
    pub pages: crate::media_paging::Paging,
}

/// The Customize list's filter on `Screen::JellyfinList`: which rows the main screen shows.
pub(crate) const CUSTOMIZE_KEY: &str = "customize";

#[allow(clippy::derivable_impls)]
impl Default for Load<Vec<CastTarget>> {
    fn default() -> Self {
        Self::Loading
    }
}

pub(crate) fn read_key(read: &JellyfinRead) -> String {
    match read {
        JellyfinRead::Root => "root".into(),
        JellyfinRead::ContinueWatching => "continue".into(),
        JellyfinRead::Libraries => "libraries".into(),
        JellyfinRead::Library(id) | JellyfinRead::LibraryPage { library: id, .. } => {
            format!("lib:{id}")
        }
        JellyfinRead::Series(id) => format!("series:{id}"),
        JellyfinRead::Season {
            series_id,
            season_id,
        } => format!("season:{series_id}:{season_id}"),
        JellyfinRead::Item(id) => format!("item:{id}"),
        JellyfinRead::Search(q) => format!("search:{q}"),
        JellyfinRead::SearchIn { library, query } => format!("search:{library}:{query}"),
        JellyfinRead::Sessions => "sessions".into(),
        JellyfinRead::Recent(list) => list.key().into(),
    }
}

/// The read behind a Jellyfin screen: what it asks the server for again on Try Again.
fn read_for(screen: Screen, filter: &str) -> Option<JellyfinRead> {
    let key = filter.split('\u{1f}').next()?;
    match screen {
        Screen::JellyfinTargets => return Some(JellyfinRead::Sessions),
        Screen::JellyfinItem => return Some(JellyfinRead::Item(key.to_owned())),
        _ => {}
    }
    let id = |prefix: &str| key.strip_prefix(prefix).map(str::to_owned);
    match key {
        "continue" => Some(JellyfinRead::ContinueWatching),
        "libraries" => Some(JellyfinRead::Libraries),
        _ => id("lib:")
            .map(JellyfinRead::Library)
            .or_else(|| id("series:").map(JellyfinRead::Series))
            .or_else(|| {
                let (series_id, season_id) = key.strip_prefix("season:")?.split_once(':')?;
                Some(JellyfinRead::Season {
                    series_id: series_id.to_owned(),
                    season_id: season_id.to_owned(),
                })
            })
            .or_else(|| RecentList::from_key(key).map(JellyfinRead::Recent)),
    }
}

impl JellyfinState {
    pub fn apply_list(&mut self, read: &JellyfinRead, result: Result<Vec<MediaItem>, String>) {
        let key = read_key(read);
        if key == "continue" {
            self.continue_stale = result.is_err();
        }
        match result {
            Ok(list) => {
                for item in &list {
                    self.items
                        .insert(item.id.clone(), Load::Ready(item.clone()));
                }
                self.entries.insert(key, Load::Ready(list));
            }
            Err(_)
                if key == "continue" && matches!(self.entries.get(&key), Some(Load::Ready(_))) => {}
            Err(why) => {
                self.entries.insert(key, Load::Failed(why));
            }
        }
    }

    /// A page of a library list: the first replaces the list, a later one is appended
    /// when it follows on from what is loaded.
    pub fn apply_page(
        &mut self,
        read: &JellyfinRead,
        result: Result<(Vec<MediaItem>, Option<usize>), String>,
    ) {
        let start = match read {
            JellyfinRead::LibraryPage { start, .. } => *start,
            _ => 0,
        };
        self.pages
            .apply(&mut self.entries, read_key(read), start, result);
    }

    /// The next library page to ask for: the list on screen has more on the server and
    /// focus is near its loaded end. Marks it asked for.
    pub fn next_page(&mut self, m: &AppModel) -> Option<JellyfinRead> {
        if m.screen != Screen::JellyfinList {
            return None;
        }
        let (library, start) = self.pages.next(&self.entries, m)?;
        Some(JellyfinRead::LibraryPage { library, start })
    }

    pub fn apply_item(&mut self, id: &str, result: Result<MediaItem, String>) {
        match result {
            Ok(item) => {
                self.items.insert(id.to_owned(), Load::Ready(item));
            }
            Err(why) => {
                self.items.insert(id.to_owned(), Load::Failed(why));
            }
        }
    }

    pub fn apply_sessions(
        &mut self,
        result: Result<Vec<CastTarget>, String>,
        active: Option<RemoteState>,
    ) {
        match result {
            Ok(list) => {
                if self.target.is_none() {
                    self.target = list.first().cloned();
                } else if let Some(cur) = &self.target {
                    if let Some(updated) = list.iter().find(|t| t.id == cur.id) {
                        self.target = Some(updated.clone());
                    }
                }
                self.targets = Load::Ready(list);
            }
            Err(why) => {
                self.targets = Load::Failed(why);
            }
        }
        if let Some(state) = active {
            self.remote = state;
        }
    }
}

impl Ui {
    pub(crate) fn jellyfin_ask(&mut self, read: JellyfinRead) -> Effect {
        match &read {
            JellyfinRead::ContinueWatching
                if matches!(self.jf.entries.get("continue"), Some(Load::Loading)) =>
            {
                return Effect::None
            }
            JellyfinRead::ContinueWatching
                if matches!(self.jf.entries.get("continue"), Some(Load::Ready(_))) => {}
            JellyfinRead::Sessions => self.jf.targets = Load::Loading,
            JellyfinRead::Item(id) => {
                self.jf.items.insert(id.clone(), Load::Loading);
            }
            // A library list stays for the session: going back in is instant.
            JellyfinRead::Library(_) => {
                let key = read_key(&read);
                if let Some(Load::Ready(_)) = self.jf.entries.get(&key) {
                    return Effect::None;
                }
                self.jf.pages.restart(&key);
                self.jf.entries.insert(key, Load::Loading);
            }
            _ => {
                self.jf.entries.insert(read_key(&read), Load::Loading);
            }
        }
        Effect::Jellyfin(JellyfinRequest::Browse(read))
    }

    pub(crate) fn jellyfin_select(&mut self, m: &mut AppModel, key: &str) -> Effect {
        match key {
            "jf_retry" => return self.jf_retry(m),
            "jf_continue" => {
                Self::go(m, Screen::JellyfinList, "continue\u{1f}Continue Watching");
                return self.jellyfin_ask(JellyfinRead::ContinueWatching);
            }
            "jf_libraries" => {
                Self::go(m, Screen::JellyfinList, "libraries\u{1f}Libraries");
                return self.jellyfin_ask(JellyfinRead::Libraries);
            }
            "jf_targets" => {
                Self::go(m, Screen::JellyfinTargets, "");
                return self.jellyfin_ask(JellyfinRead::Sessions);
            }
            "jf_remote"
                if self.cast_video.active
                    && crate::video_player::is_video_target(&self.jf.remote.target_id) =>
            {
                return self.video_select(m, "vp_show");
            }
            "jf_remote" => {
                Self::go(m, Screen::JellyfinRemote, "");
                return Effect::None;
            }
            "jf_customize" => {
                Self::go(
                    m,
                    Screen::JellyfinList,
                    format!("{CUSTOMIZE_KEY}\u{1f}Customize"),
                );
                return Effect::None;
            }
            "jf_view" => return Effect::SetJellyfinView(m.settings.jellyfin_view().next()),
            "jf_more" => {
                let key = m.navigation.filter.split('\u{1f}').next().unwrap_or("");
                self.jf.pages.retry(key);
                return Effect::None;
            }
            "jf_toggle_scrub" => {
                self.jf.scrub_mode = !self.jf.scrub_mode;
                return Effect::None;
            }
            "jf_play_pause" => return self.jf_cmd(TransportCommand::PlayPause),
            "jf_skip_fwd" => return self.jf_cmd(TransportCommand::SkipSeconds(30)),
            "jf_skip_back" => return self.jf_cmd(TransportCommand::SkipSeconds(-15)),
            "jf_stop" => {
                let eff = self.jf_cmd(TransportCommand::Stop);
                self.jf.remote.active = false;
                if m.screen == Screen::JellyfinRemote {
                    Self::back(m);
                }
                return eff;
            }
            "jf_target_clear" => {
                self.jf.target = None;
                Self::back(m);
                return Effect::None;
            }
            _ => {}
        }
        if let Some(id) = key.strip_prefix("jf_target:") {
            if let Load::Ready(list) = &self.jf.targets {
                if let Some(t) = list.iter().find(|t| t.id == id).cloned() {
                    self.jf.target = Some(t);
                    Self::back(m);
                    return Effect::None;
                }
            }
        }
        if let Some(row) = key.strip_prefix("jf_show:") {
            return Effect::ShowJellyfinRow(row.to_owned(), !m.settings.jellyfin_row_shown(row));
        }
        if let Some(list) = key
            .strip_prefix("jf_recent:")
            .and_then(RecentList::from_key)
        {
            Self::go(
                m,
                Screen::JellyfinList,
                format!("{}\u{1f}{}", list.key(), list.title()),
            );
            return self.jellyfin_ask(JellyfinRead::Recent(list));
        }
        if let Some(rest) = key.strip_prefix("jf_lib:") {
            let (id, title) = rest.split_once('\u{1f}').unwrap_or((rest, "Library"));
            Self::go(m, Screen::JellyfinList, format!("lib:{id}\u{1f}{title}"));
            return self.jellyfin_ask(JellyfinRead::Library(id.to_owned()));
        }
        if let Some(rest) = key.strip_prefix("jf_series:") {
            let (id, title) = rest.split_once('\u{1f}').unwrap_or((rest, "Series"));
            Self::go(m, Screen::JellyfinList, format!("series:{id}\u{1f}{title}"));
            return self.jellyfin_ask(JellyfinRead::Series(id.to_owned()));
        }
        if let Some(rest) = key.strip_prefix("jf_season:") {
            let mut parts = rest.splitn(3, '\u{1f}');
            let sid = parts.next().unwrap_or("");
            let seid = parts.next().unwrap_or("");
            let title = parts.next().unwrap_or("Season");
            Self::go(
                m,
                Screen::JellyfinList,
                format!("season:{sid}:{seid}\u{1f}{title}"),
            );
            return self.jellyfin_ask(JellyfinRead::Season {
                series_id: sid.to_owned(),
                season_id: seid.to_owned(),
            });
        }
        if let Some(rest) = key.strip_prefix("jf_item:") {
            let (id, title) = rest.split_once('\u{1f}').unwrap_or((rest, "Item"));
            Self::go(m, Screen::JellyfinItem, format!("{id}\u{1f}{title}"));
            return self.jellyfin_ask(JellyfinRead::Item(id.to_owned()));
        }
        if let Some(id) = key.strip_prefix("jf_resume:") {
            let ticks = match self.jf.items.get(id) {
                Some(Load::Ready(item)) => item.resume_ticks,
                _ => 0,
            };
            return self.jf_cast(m, id, ticks);
        }
        if let Some(id) = key.strip_prefix("jf_play:") {
            return self.jf_cast(m, id, 0);
        }
        Effect::None
    }

    /// Try the screen's read again: the list, item or sessions it stands on.
    fn jf_retry(&mut self, m: &AppModel) -> Effect {
        match read_for(m.screen, &m.navigation.filter) {
            Some(read) => self.jellyfin_ask(read),
            None => Effect::None,
        }
    }

    fn jf_cast(&mut self, m: &mut AppModel, item_id: &str, start_ticks: u64) -> Effect {
        let Some(target) = self.jf.target.clone() else {
            self.flash("Choose a device first");
            Self::go(m, Screen::JellyfinTargets, "");
            return self.jellyfin_ask(JellyfinRead::Sessions);
        };
        self.jf.remote.target_id = target.id.clone();
        self.jf.remote.target_name = target.name.clone();
        self.jf.remote.active = true;
        if let Some(Load::Ready(item)) = self.jf.items.get(item_id) {
            self.jf.remote.title = item.title.clone();
            self.jf.remote.subtitle = item.subtitle.clone();
            self.jf.remote.duration_ticks = item.duration_ticks;
            self.jf.remote.position_ticks = start_ticks;
            self.jf.remote.paused = false;
        }
        if crate::video_player::is_video_target(&target.id) {
            let item = match self.jf.items.get(item_id) {
                Some(Load::Ready(item)) => Some(item.clone()),
                _ => None,
            };
            let service = reborn_core::video_player::VideoService::Jellyfin;
            let start_ms = start_ticks / 10_000;
            self.start_video_cast(m, service, &target, item.as_ref(), item_id, start_ms);
        } else {
            Self::go(m, Screen::JellyfinRemote, "");
        }
        Effect::Jellyfin(JellyfinRequest::Cast {
            item_id: item_id.to_owned(),
            target_id: target.id,
            start_ticks,
        })
    }

    pub(crate) fn jf_cmd(&mut self, command: TransportCommand) -> Effect {
        let target_id = self.jf.target.as_ref().map(|t| t.id.clone()).or_else(|| {
            (!self.jf.remote.target_id.is_empty()).then(|| self.jf.remote.target_id.clone())
        });
        let Some(target_id) = target_id else {
            self.flash("No active cast target");
            return Effect::None;
        };
        match &command {
            TransportCommand::PlayPause => self.jf.remote.paused = !self.jf.remote.paused,
            TransportCommand::Pause => self.jf.remote.paused = true,
            TransportCommand::Play => self.jf.remote.paused = false,
            TransportCommand::SetVolume(v) => self.jf.remote.volume = *v,
            _ => {}
        }
        Effect::Jellyfin(JellyfinRequest::Command { target_id, command })
    }

    /// Handle hardware buttons on `Screen::JellyfinRemote` (wheel volume/scrub, skip, play/pause).
    pub(crate) fn jellyfin_remote_action(&mut self, action: Action) -> Option<Effect> {
        match action {
            Action::WheelClockwise(n) => {
                if self.jf.scrub_mode {
                    Some(self.preview_wheel(crate::scrub::Output::Jellyfin, i32::from(n)))
                } else {
                    let next = self
                        .jf
                        .remote
                        .volume
                        .saturating_add(n.saturating_mul(3))
                        .min(100);
                    Some(self.jf_cmd(TransportCommand::SetVolume(next)))
                }
            }
            Action::WheelCounterClockwise(n) => {
                if self.jf.scrub_mode {
                    Some(self.preview_wheel(crate::scrub::Output::Jellyfin, -i32::from(n)))
                } else {
                    let next = self.jf.remote.volume.saturating_sub(n.saturating_mul(3));
                    Some(self.jf_cmd(TransportCommand::SetVolume(next)))
                }
            }
            Action::NextTrack => Some(self.jf_cmd(TransportCommand::SkipSeconds(30))),
            Action::PreviousTrack => Some(self.jf_cmd(TransportCommand::SkipSeconds(-15))),
            Action::PlayPause => Some(self.jf_cmd(TransportCommand::PlayPause)),
            _ => None,
        }
    }
}

#[cfg(test)]
#[path = "jellyfin_tests.rs"]
mod tests;
