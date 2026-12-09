//! Plex & Plezy Companion UI state and interactions.

use crate::navidrome_browse::Load;
use crate::{Action, AppModel, Effect, Screen, Ui};
use reborn_core::video_cast::{
    CastTarget, MediaItem, PlexRead, PlexRequest, RemoteState, TransportCommand,
};
use std::collections::HashMap;

const TICKS_PER_MS: u64 = 10_000;

/// UI state for Plex browsing and Plex/Plezy Companion remote control.
#[derive(Default)]
pub struct PlexState {
    pub signed_in: bool,
    pub target: Option<CastTarget>,
    pub targets: Load<Vec<CastTarget>>,
    pub remote: RemoteState,
    pub entries: HashMap<String, Load<Vec<MediaItem>>>,
    pub items: HashMap<String, Load<MediaItem>>,
    pub scrub_mode: bool,
}

pub(crate) fn read_key(read: &PlexRead) -> String {
    match read {
        PlexRead::Root => "root".into(),
        PlexRead::ContinueWatching => "continue".into(),
        PlexRead::Libraries => "libraries".into(),
        PlexRead::Library(id) => format!("lib:{id}"),
        PlexRead::Children(id) => format!("children:{id}"),
        PlexRead::Item(id) => format!("item:{id}"),
        PlexRead::Search(q) => format!("search:{q}"),
        PlexRead::Clients => "clients".into(),
    }
}

impl PlexState {
    pub fn apply_list(&mut self, read: &PlexRead, result: Result<Vec<MediaItem>, String>) {
        let key = read_key(read);
        match result {
            Ok(list) => {
                for item in &list {
                    self.items
                        .insert(item.id.clone(), Load::Ready(item.clone()));
                }
                self.entries.insert(key, Load::Ready(list));
            }
            Err(why) => {
                self.entries.insert(key, Load::Failed(why));
            }
        }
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
            PlexRead::Clients => self.plex.targets = Load::Loading,
            PlexRead::Item(id) => {
                self.plex.items.insert(id.clone(), Load::Loading);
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
            "px_remote" => {
                Self::go(m, Screen::PlexRemote, "");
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

    fn px_cast(&mut self, m: &mut AppModel, item_id: &str, start_ms: u64) -> Effect {
        let Some(target) = self.plex.target.clone() else {
            self.flash("Pick a Cast Target first");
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
        Self::go(m, Screen::PlexRemote, "");
        Effect::Plex(PlexRequest::Cast {
            item_id: item_id.to_owned(),
            target_id: target.id,
            start_ms,
        })
    }

    pub(crate) fn px_cmd(&mut self, command: TransportCommand) -> Effect {
        let target_id = self.plex.target.as_ref().map(|t| t.id.clone()).or_else(|| {
            (!self.plex.remote.target_id.is_empty()).then(|| self.plex.remote.target_id.clone())
        });
        let Some(target_id) = target_id else {
            self.flash("No active cast target");
            return Effect::None;
        };
        match &command {
            TransportCommand::PlayPause => self.plex.remote.paused = !self.plex.remote.paused,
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
                    let delta = i32::from(n.min(4)) * 15;
                    Some(self.px_cmd(TransportCommand::SkipSeconds(delta)))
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
                    let delta = -i32::from(n.min(4)) * 15;
                    Some(self.px_cmd(TransportCommand::SkipSeconds(delta)))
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
