//! Plezy Remote interactions: pick a Plezy host heard on the LAN, then drive it with the
//! click wheel (D-pad), center (select), Menu (back) and Play/Pause.

use crate::{Action, AppModel, Effect, Screen, Ui};
use reborn_core::video_cast::{PlexRequest, PlezyCommand, PlezyLink, PlezyRequest};

fn plezy(req: PlezyRequest) -> Effect {
    Effect::Plex(PlexRequest::Plezy(req))
}

/// The action-list rows of the Plezy Remote screen: key suffix, label, command.
pub(crate) const ACTIONS: [(&str, &str, PlezyCommand); 7] = [
    ("seek_fwd", "Seek Forward", PlezyCommand::SeekForward),
    ("seek_back", "Seek Back", PlezyCommand::SeekBackward),
    ("vol_up", "Volume Up", PlezyCommand::VolumeUp),
    ("vol_down", "Volume Down", PlezyCommand::VolumeDown),
    ("tab_next", "Next Tab", PlezyCommand::TabNext),
    ("tab_prev", "Previous Tab", PlezyCommand::TabPrevious),
    ("home", "Plezy Home", PlezyCommand::Home),
];

/// The wheel and buttons on the D-pad screen.
fn pad_command(action: Action) -> Option<PlezyCommand> {
    match action {
        Action::WheelClockwise(_) | Action::NavigateDown => Some(PlezyCommand::DpadDown),
        Action::WheelCounterClockwise(_) | Action::NavigateUp => Some(PlezyCommand::DpadUp),
        Action::NextTrack | Action::NavigateRight => Some(PlezyCommand::DpadRight),
        Action::PreviousTrack | Action::NavigateLeft => Some(PlezyCommand::DpadLeft),
        Action::Select => Some(PlezyCommand::Select),
        Action::Back => Some(PlezyCommand::Back),
        Action::PlayPause => Some(PlezyCommand::PlayPause),
        Action::SeekForward => Some(PlezyCommand::SeekForward),
        Action::SeekBackward => Some(PlezyCommand::SeekBackward),
        Action::VolumeUp => Some(PlezyCommand::VolumeUp),
        Action::VolumeDown => Some(PlezyCommand::VolumeDown),
        _ => None,
    }
}

impl Ui {
    pub(crate) fn plezy_open(&mut self, m: &mut AppModel) -> Effect {
        Self::go(m, Screen::PlezyHosts, "");
        plezy(PlezyRequest::Discover)
    }

    fn plezy_connected(&self) -> bool {
        matches!(self.plex.plezy_link, PlezyLink::Connected(_))
    }

    pub(crate) fn plezy_select(&mut self, m: &mut AppModel, key: &str) -> Effect {
        match key {
            "pz_open" => return self.plezy_open(m),
            "pz_rescan" => return plezy(PlezyRequest::Discover),
            "pz_pad" => {
                Self::go(m, Screen::PlezyRemote, "");
                return Effect::None;
            }
            "pz_disconnect" => return plezy(PlezyRequest::Disconnect),
            _ => {}
        }
        if let Some(id) = key.strip_prefix("pz_host:") {
            let Some(host) = self.plex.plezy_hosts.iter().find(|h| h.id == id).cloned() else {
                self.flash("That Plezy is no longer on the network");
                return Effect::None;
            };
            self.plex.plezy_link = PlezyLink::Connecting(host.name.clone());
            self.plex.plezy_host = Some(host);
            Self::go(m, Screen::PlezyRemote, "");
            return plezy(PlezyRequest::Connect(id.to_owned()));
        }
        if let Some(name) = key.strip_prefix("pz_cmd:") {
            if let Some((_, _, command)) = ACTIONS.iter().find(|(k, _, _)| *k == name) {
                return self.plezy_send(*command);
            }
        }
        Effect::None
    }

    fn plezy_send(&mut self, command: PlezyCommand) -> Effect {
        if !self.plezy_connected() {
            self.flash("Not connected to Plezy");
            return Effect::None;
        }
        plezy(PlezyRequest::Command(command))
    }

    /// Input on the D-pad screen; Home (hold Menu) and the context button leave it.
    pub(crate) fn plezy_remote_action(
        &mut self,
        m: &mut AppModel,
        action: Action,
    ) -> Option<Effect> {
        if matches!(action, Action::Home | Action::ContextMenu) {
            Self::back(m);
            return Some(Effect::None);
        }
        let command = pad_command(action)?;
        Some(self.plezy_send(command))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wheel_and_buttons_map_to_the_dpad() {
        assert_eq!(
            pad_command(Action::WheelClockwise(1)),
            Some(PlezyCommand::DpadDown)
        );
        assert_eq!(
            pad_command(Action::WheelCounterClockwise(2)),
            Some(PlezyCommand::DpadUp)
        );
        assert_eq!(pad_command(Action::Select), Some(PlezyCommand::Select));
        assert_eq!(pad_command(Action::Back), Some(PlezyCommand::Back));
        assert_eq!(
            pad_command(Action::PlayPause),
            Some(PlezyCommand::PlayPause)
        );
        assert_eq!(
            pad_command(Action::NextTrack),
            Some(PlezyCommand::DpadRight)
        );
        assert_eq!(pad_command(Action::ScreenWake), None);
    }
}
