//! Plex Companion UI state and interactions, and the Plezy Remote state (`crate::plezy`).

use crate::navidrome_browse::Load;
use crate::{Action, AppModel, Effect, Screen, Ui};
use reborn_core::video_cast::{
    CastTarget, MediaItem, PlexHomeUser, PlexRead, PlexRecent, PlexRequest, PlezyHost, PlezyLink,
    RemoteState, TransportCommand, PLEX_SERVERS_ROW,
};
use std::collections::HashMap;

const TICKS_PER_MS: u64 = 10_000;

/// UI state for Plex browsing, Plex Companion remote control and Plezy Remote.
#[derive(Default)]
pub struct PlexState {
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
    pub plezy_hosts: Vec<PlezyHost>,
    pub plezy_link: PlezyLink,
    pub plezy_host: Option<PlezyHost>,
    /// The signed-in server's name, the active Home user and how the server is reached
    /// ("Local", "Remote", "Relay", "Checking…", "Unreachable" or empty).
    pub server_name: String,
    pub user_title: String,
    pub user_uuid: String,
    pub reach: String,
    /// The Switch User list; `None` until first asked for.
    pub users: Option<Load<Vec<PlexHomeUser>>>,
    /// Where each paged library list stands.
    pub pages: crate::media_paging::Paging,
}

/// The Switch User list's filter on `Screen::PlexList`.
pub(crate) const USERS_KEY: &str = "users";
/// The Customize list's filter on `Screen::PlexList`: which rows the main screen shows.
pub(crate) const CUSTOMIZE_KEY: &str = "customize";

pub(crate) fn read_key(read: &PlexRead) -> String {
    match read {
        PlexRead::Root => "root".into(),
        PlexRead::ContinueWatching => "continue".into(),
        PlexRead::Libraries => "libraries".into(),
        PlexRead::Library(id) | PlexRead::LibraryPage { library: id, .. } => format!("lib:{id}"),
        PlexRead::Children(id) => format!("children:{id}"),
        PlexRead::Item(id) => format!("item:{id}"),
        PlexRead::Search(q) => format!("search:{q}"),
        PlexRead::SearchIn { library, query } => format!("search:{library}:{query}"),
        PlexRead::Clients => "clients".into(),
        PlexRead::Recent(list) => list.key().into(),
        PlexRead::Servers => PLEX_SERVERS_ROW.into(),
        PlexRead::ServerLibraries(machine) => format!("srvlibs:{machine}"),
    }
}

/// The read behind a Plex screen: what it asks the server for again on Try Again.
fn read_for(screen: Screen, filter: &str) -> Option<PlexRead> {
    let key = filter.split('\u{1f}').next()?;
    match screen {
        Screen::PlexTargets => return Some(PlexRead::Clients),
        Screen::PlexItem => return Some(PlexRead::Item(key.to_owned())),
        _ => {}
    }
    let id = |prefix: &str| key.strip_prefix(prefix).map(str::to_owned);
    match key {
        "continue" => Some(PlexRead::ContinueWatching),
        "libraries" => Some(PlexRead::Libraries),
        PLEX_SERVERS_ROW => Some(PlexRead::Servers),
        _ => id("lib:")
            .map(PlexRead::Library)
            .or_else(|| id("children:").map(PlexRead::Children))
            .or_else(|| id("srvlibs:").map(PlexRead::ServerLibraries))
            .or_else(|| PlexRecent::from_key(key).map(PlexRead::Recent)),
    }
}

impl PlexState {
    pub fn apply_list(&mut self, read: &PlexRead, result: Result<Vec<MediaItem>, String>) {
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
                if matches!(read, PlexRead::ContinueWatching)
                    && matches!(self.entries.get(&key), Some(Load::Ready(_))) => {}
            Err(why) => {
                self.entries.insert(key, Load::Failed(why));
            }
        }
    }

    /// A page of a library list: the first replaces the list, a later one is appended
    /// when it follows on from what is loaded.
    pub fn apply_page(
        &mut self,
        read: &PlexRead,
        result: Result<(Vec<MediaItem>, Option<usize>), String>,
    ) {
        let start = match read {
            PlexRead::LibraryPage { start, .. } => *start,
            _ => 0,
        };
        self.pages
            .apply(&mut self.entries, read_key(read), start, result);
    }

    /// The next library page to ask for: the list on screen has more on the server and
    /// focus is near its loaded end. Marks it asked for.
    pub fn next_page(&mut self, m: &AppModel) -> Option<PlexRead> {
        if m.screen != Screen::PlexList {
            return None;
        }
        let (library, start) = self.pages.next(&self.entries, m)?;
        Some(PlexRead::LibraryPage { library, start })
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

    pub fn apply_users(&mut self, result: Result<Vec<PlexHomeUser>, String>) {
        self.users = Some(match result {
            Ok(list) => Load::Ready(list),
            Err(why) => Load::Failed(why),
        });
    }

    pub fn apply_clients(&mut self, result: Result<Vec<CastTarget>, String>) {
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
    }
}

impl Ui {
    pub(crate) fn plex_ask(&mut self, read: PlexRead) -> Effect {
        match &read {
            PlexRead::ContinueWatching
                if matches!(self.plex.entries.get("continue"), Some(Load::Ready(_))) => {}
            PlexRead::Clients => self.plex.targets = Load::Loading,
            PlexRead::Item(id) => {
                self.plex.items.insert(id.clone(), Load::Loading);
            }
            // A library list stays for the session: going back in is instant.
            PlexRead::Library(_) => {
                let key = read_key(&read);
                if let Some(Load::Ready(_)) = self.plex.entries.get(&key) {
                    return Effect::None;
                }
                self.plex.pages.restart(&key);
                self.plex.entries.insert(key, Load::Loading);
            }
            _ => {
                self.plex.entries.insert(read_key(&read), Load::Loading);
            }
        }
        Effect::Plex(PlexRequest::Browse(read))
    }

    pub(crate) fn plex_select(&mut self, m: &mut AppModel, key: &str) -> Effect {
        match key {
            "px_continue" => {
                Self::go(m, Screen::PlexList, "continue\u{1f}Continue Watching");
                return self.plex_ask(PlexRead::ContinueWatching);
            }
            "px_libraries" => {
                Self::go(m, Screen::PlexList, "libraries\u{1f}Libraries");
                return self.plex_ask(PlexRead::Libraries);
            }
            "px_targets" => {
                Self::go(m, Screen::PlexTargets, "");
                return self.plex_ask(PlexRead::Clients);
            }
            "px_servers" => {
                Self::go(
                    m,
                    Screen::PlexList,
                    format!("{PLEX_SERVERS_ROW}\u{1f}Servers"),
                );
                return self.plex_ask(PlexRead::Servers);
            }
            "px_customize" => {
                Self::go(
                    m,
                    Screen::PlexList,
                    format!("{CUSTOMIZE_KEY}\u{1f}Customize"),
                );
                return Effect::None;
            }
            "px_retry" => return self.px_retry(m),
            "pz_open" => return self.plezy_open(m),
            "px_reprobe" => return Effect::Plex(PlexRequest::Reprobe),
            "px_users" => {
                Self::go(m, Screen::PlexList, format!("{USERS_KEY}\u{1f}Switch User"));
                self.plex.users = Some(Load::Loading);
                return Effect::Plex(PlexRequest::Users);
            }
            "px_remote"
                if self.cast_video.active
                    && crate::video_player::is_video_target(&self.plex.remote.target_id) =>
            {
                return self.video_select(m, "vp_show");
            }
            "px_remote" => {
                Self::go(m, Screen::PlexRemote, "");
                return Effect::None;
            }
            "px_view" => return Effect::SetPlexView(m.settings.plex_view().next()),
            "px_more" => {
                let key = m.navigation.filter.split('\u{1f}').next().unwrap_or("");
                self.plex.pages.retry(key);
                return Effect::None;
            }
            "px_toggle_scrub" => {
                self.plex.scrub_mode = !self.plex.scrub_mode;
                return Effect::None;
            }
            "px_play_pause" => return self.px_cmd(TransportCommand::PlayPause),
            "px_skip_fwd" => return self.px_cmd(TransportCommand::SkipSeconds(30)),
            "px_skip_back" => return self.px_cmd(TransportCommand::SkipSeconds(-15)),
            "px_stop" => {
                let eff = self.px_cmd(TransportCommand::Stop);
                self.plex.remote.active = false;
                if m.screen == Screen::PlexRemote {
                    Self::back(m);
                }
                return eff;
            }
            "px_target_clear" => {
                self.plex.target = None;
                Self::back(m);
                return Effect::None;
            }
            _ => {}
        }
        if let Some(id) = key.strip_prefix("px_target:") {
            if let Load::Ready(list) = &self.plex.targets {
                if let Some(t) = list.iter().find(|t| t.id == id).cloned() {
                    self.plex.target = Some(t);
                    Self::back(m);
                    return Effect::None;
                }
            }
        }
        if let Some(row) = key.strip_prefix("px_show:") {
            return Effect::ShowPlexRow(row.to_owned(), !m.settings.plex_row_shown(row));
        }
        if let Some(list) = key
            .strip_prefix("px_recent:")
            .and_then(PlexRecent::from_key)
        {
            Self::go(
                m,
                Screen::PlexList,
                format!("{}\u{1f}{}", list.key(), list.title()),
            );
            return self.plex_ask(PlexRead::Recent(list));
        }
        if let Some(rest) = key.strip_prefix("px_server:") {
            let (machine, name) = rest.split_once('\u{1f}').unwrap_or((rest, "Server"));
            Self::go(
                m,
                Screen::PlexList,
                format!("srvlibs:{machine}\u{1f}{name}"),
            );
            return self.plex_ask(PlexRead::ServerLibraries(machine.to_owned()));
        }
        if let Some(uuid) = key.strip_prefix("px_user:") {
            return self.px_switch_user(uuid);
        }
        if let Some(rest) = key.strip_prefix("px_lib:") {
            let (id, title) = rest.split_once('\u{1f}').unwrap_or((rest, "Library"));
            Self::go(m, Screen::PlexList, format!("lib:{id}\u{1f}{title}"));
            return self.plex_ask(PlexRead::Library(id.to_owned()));
        }
        if let Some(rest) = key.strip_prefix("px_children:") {
            let (id, title) = rest.split_once('\u{1f}').unwrap_or((rest, "Plex"));
            Self::go(m, Screen::PlexList, format!("children:{id}\u{1f}{title}"));
            return self.plex_ask(PlexRead::Children(id.to_owned()));
        }
        if let Some(rest) = key.strip_prefix("px_item:") {
            let (id, title) = rest.split_once('\u{1f}').unwrap_or((rest, "Item"));
            Self::go(m, Screen::PlexItem, format!("{id}\u{1f}{title}"));
            return self.plex_ask(PlexRead::Item(id.to_owned()));
        }
        if let Some(id) = key.strip_prefix("px_resume:") {
            let ms = match self.plex.items.get(id) {
                Some(Load::Ready(item)) => item.resume_ticks / TICKS_PER_MS,
                _ => 0,
            };
            return self.px_cast(m, id, ms);
        }
        if let Some(id) = key.strip_prefix("px_play:") {
            return self.px_cast(m, id, 0);
        }
        Effect::None
    }

    /// Try the screen's read again: the list, item, players or users it stands on.
    fn px_retry(&mut self, m: &AppModel) -> Effect {
        let filter = m.navigation.filter.as_str();
        match (m.screen, read_for(m.screen, filter)) {
            (Screen::PlexList, None) if filter.split('\u{1f}').next() == Some(USERS_KEY) => {
                self.plex.users = Some(Load::Loading);
                Effect::Plex(PlexRequest::Users)
            }
            (_, Some(read)) => self.plex_ask(read),
            _ => Effect::None,
        }
    }

    /// Switch to a Home user; a protected one first asks for its PIN on the keyboard.
    fn px_switch_user(&mut self, uuid: &str) -> Effect {
        let Some(Load::Ready(list)) = &self.plex.users else {
            return Effect::None;
        };
        let Some(user) = list.iter().find(|u| u.uuid == uuid).cloned() else {
            return Effect::None;
        };
        if user.protected {
            let purpose = crate::keyboard::Purpose::PlexPin {
                uuid: user.uuid,
                name: user.title,
            };
            self.keyboard = Some(crate::keyboard::Keyboard::new(purpose, ""));
            return Effect::None;
        }
        Effect::Plex(PlexRequest::SwitchUser {
            uuid: user.uuid,
            pin: None,
        })
    }

    fn px_cast(&mut self, m: &mut AppModel, item_id: &str, start_ms: u64) -> Effect {
        let Some(target) = self.plex.target.clone() else {
            self.flash("Choose a device first");
            Self::go(m, Screen::PlexTargets, "");
            return self.plex_ask(PlexRead::Clients);
        };
        self.plex.remote.target_id = target.id.clone();
        self.plex.remote.target_name = target.name.clone();
        self.plex.remote.active = true;
        if let Some(Load::Ready(item)) = self.plex.items.get(item_id) {
            self.plex.remote.title = item.title.clone();
            self.plex.remote.subtitle = item.subtitle.clone();
            self.plex.remote.duration_ticks = item.duration_ticks;
            self.plex.remote.position_ticks = start_ms * TICKS_PER_MS;
            self.plex.remote.paused = false;
        }
        if crate::video_player::is_video_target(&target.id) {
            let item = match self.plex.items.get(item_id) {
                Some(Load::Ready(item)) => Some(item.clone()),
                _ => None,
            };
            let service = reborn_core::video_player::VideoService::Plex;
            self.start_video_cast(m, service, &target, item.as_ref(), item_id, start_ms);
        } else {
            Self::go(m, Screen::PlexRemote, "");
        }
        Effect::Plex(PlexRequest::Cast {
            item_id: item_id.to_owned(),
            target_id: target.id,
            start_ms,
        })
    }

    pub(crate) fn px_cmd(&mut self, command: TransportCommand) -> Effect {
        let remote = &self.plex.remote;
        let target_id = if remote.active && !remote.target_id.is_empty() {
            Some(remote.target_id.clone())
        } else {
            self.plex.target.as_ref().map(|t| t.id.clone())
        };
        let Some(target_id) = target_id else {
            self.flash("No active cast target");
            return Effect::None;
        };
        // Resolve the toggle before updating the optimistic UI. The worker otherwise
        // sees the new state and sends the opposite command.
        let command = match command {
            TransportCommand::PlayPause if remote.paused => TransportCommand::Play,
            TransportCommand::PlayPause => TransportCommand::Pause,
            other => other,
        };
        match &command {
            TransportCommand::Pause => self.plex.remote.paused = true,
            TransportCommand::Play => self.plex.remote.paused = false,
            TransportCommand::SetVolume(v) => self.plex.remote.volume = *v,
            _ => {}
        }
        Effect::Plex(PlexRequest::Command { target_id, command })
    }

    pub(crate) fn plex_remote_action(&mut self, action: Action) -> Option<Effect> {
        match action {
            Action::WheelClockwise(n) => {
                if self.plex.scrub_mode {
                    Some(self.preview_wheel(crate::scrub::Output::Plex, i32::from(n)))
                } else {
                    let next = self
                        .plex
                        .remote
                        .volume
                        .saturating_add(n.saturating_mul(3))
                        .min(100);
                    Some(self.px_cmd(TransportCommand::SetVolume(next)))
                }
            }
            Action::WheelCounterClockwise(n) => {
                if self.plex.scrub_mode {
                    Some(self.preview_wheel(crate::scrub::Output::Plex, -i32::from(n)))
                } else {
                    let next = self.plex.remote.volume.saturating_sub(n.saturating_mul(3));
                    Some(self.px_cmd(TransportCommand::SetVolume(next)))
                }
            }
            Action::NextTrack => Some(self.px_cmd(TransportCommand::SkipSeconds(30))),
            Action::PreviousTrack => Some(self.px_cmd(TransportCommand::SkipSeconds(-15))),
            Action::PlayPause => Some(self.px_cmd(TransportCommand::PlayPause)),
            _ => None,
        }
    }
}

#[cfg(test)]
#[path = "plex_tests.rs"]
mod tests;
