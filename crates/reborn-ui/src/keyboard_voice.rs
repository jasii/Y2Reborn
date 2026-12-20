//! Voice review stays inside the active search keyboard. A transcript only
//! becomes a query when the listener explicitly chooses Search.
use super::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReviewAction {
    #[default]
    Search,
    Edit,
    Retry,
}

impl ReviewAction {
    fn next(self) -> Self {
        match self {
            Self::Search => Self::Edit,
            Self::Edit => Self::Retry,
            Self::Retry => Self::Search,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Voice {
    #[default]
    Off,
    Idle,
    Start,
    Listening(u8),
    Finish,
    Working,
    Review {
        raw: String,
        suggestion: Option<String>,
        original: bool,
        choice: ReviewAction,
    },
    Error(&'static str),
}

impl Voice {
    pub fn active(&self) -> bool {
        !matches!(self, Self::Off | Self::Idle)
    }
    pub fn recording(&self) -> bool {
        matches!(self, Self::Start | Self::Listening(_) | Self::Finish)
    }

    pub(super) fn draw(&self, c: &mut Canvas, accent: u32) {
        let (heading, value, hint) = match self {
            Self::Start => ("Opening microphone", "Get ready…", "Back to cancel"),
            Self::Listening(_) => (
                "Listening",
                "Say a name or title",
                "Select to finish   •   Back to cancel",
            ),
            Self::Finish | Self::Working => {
                ("Recognizing offline", "One moment…", "Back to cancel")
            }
            Self::Error(reason) => (
                "Voice search",
                *reason,
                "Select to retry   •   Back for keyboard",
            ),
            Self::Review {
                raw,
                suggestion,
                original,
                ..
            } => match suggestion.as_deref() {
                Some(name) if !original => ("Catalog match", name, "Play/Pause for original words"),
                Some(_) => ("Your words", raw.as_str(), "Play/Pause for catalog match"),
                None => ("Your words", raw.as_str(), "Back to keyboard"),
            },
            _ => return,
        };
        let center = WIDTH / 2.;
        c.text_mid_center(center, 83., heading, Face::S15, accent);
        for (i, line) in text::wrap(Face::S20, value, WIDTH - 48., 3)
            .iter()
            .enumerate()
        {
            c.text_mid_center(center, 132. + i as f32 * 27., line, Face::S20, color::TEXT);
        }
        if let Self::Listening(pct) = self {
            c.rrect(60., 214., WIDTH - 120., 6., 3., color::GLASS);
            if *pct > 0 {
                c.rrect(
                    60.,
                    214.,
                    (WIDTH - 120.) * f32::from(*pct) / 100.,
                    6.,
                    3.,
                    accent,
                );
            }
        }
        c.text_mid_center(center, 252., hint, Face::R13, color::MUTED);
        if let Self::Review { choice, .. } = self {
            for (i, (action, label)) in [
                (ReviewAction::Search, "Search"),
                (ReviewAction::Edit, "Edit"),
                (ReviewAction::Retry, "Retry"),
            ]
            .into_iter()
            .enumerate()
            {
                let x = center - 208. + i as f32 * 142.;
                let (fill, ink) = if *choice == action {
                    (color::TEXT, color::INK)
                } else {
                    (color::GLASS, color::TEXT)
                };
                c.rrect(x, 275., 132., 44., 11., fill);
                c.text_mid_center(x + 66., 297., label, Face::S15, ink);
            }
        }
    }
}

impl Keyboard {
    /// Voice availability is reported by the runtime after opening the keyboard.
    /// Never start recording or move focus off an existing query to enable it.
    pub fn enable_voice(&mut self) {
        if self.voice != Voice::Off || !self.search_input() {
            return;
        }
        if self.row == 3 {
            self.col += 1;
        } else if self.row == 0 && self.col == 0 && self.text.is_empty() {
            self.row = 3;
            self.aim = None;
        }
        self.voice = Voice::Idle;
    }

    pub fn search_input(&self) -> bool {
        matches!(
            self.purpose,
            Purpose::SpotifySearch
                | Purpose::RadioSearch
                | Purpose::LibrarySearch
                | Purpose::NavidromeSearch
                | Purpose::AudiobookshelfSearch
        )
    }

    pub(super) fn voice_action(&mut self, action: Action) -> Outcome {
        match (&mut self.voice, action) {
            (_, Action::NavigateUp | Action::Back | Action::Home) => self.voice = Voice::Idle,
            (Voice::Review { choice, .. }, Action::NavigateRight | Action::WheelClockwise(_)) => {
                *choice = choice.next()
            }
            (
                Voice::Review { choice, .. },
                Action::NavigateLeft | Action::WheelCounterClockwise(_),
            ) => *choice = choice.next().next(),
            (
                Voice::Review {
                    original,
                    suggestion: Some(_),
                    ..
                },
                Action::NavigateDown,
            ) => {
                *original = !*original;
            }
            (
                Voice::Review {
                    choice: ReviewAction::Retry,
                    ..
                },
                Action::Select,
            ) => self.voice = Voice::Start,
            (
                Voice::Review {
                    raw,
                    suggestion,
                    original,
                    choice,
                },
                Action::Select,
            ) => {
                let value = if *original {
                    raw.as_str()
                } else {
                    suggestion.as_deref().unwrap_or(raw)
                };
                self.text = value.chars().take(self.purpose.max_chars()).collect();
                let submit = *choice == ReviewAction::Search;
                self.voice_edit = !submit;
                self.found = 0;
                self.note.clear();
                self.voice = Voice::Idle;
                self.aim = None;
                if submit {
                    return Outcome::Done;
                }
                // Corrections most often start at the end of the phrase.
                self.row = 2;
                self.col = self.rows()[2].len() - 1;
            }
            (Voice::Listening(_), Action::Select) => self.voice = Voice::Finish,
            (Voice::Error(_), Action::Select) => self.voice = Voice::Start,
            _ => (),
        }
        Outcome::Stay
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_voice_edit_stays_local_until_search_and_keeps_the_plex_scope() {
        use crate::{Effect, Ui};
        use reborn_core::{buttons::Command, AppModel, Screen};
        let mut ui = Ui::default();
        ui.wifi.status = crate::WifiStatus::NoInternet("LAN".into());
        ui.plex.signed_in = true;
        ui.jf.signed_in = true;
        let mut m = AppModel {
            screen: Screen::PlexItem,
            ..Default::default()
        };
        ui.run_command(&mut m, &[], Command::OpenSearch);
        let k = ui.keyboard.as_mut().unwrap();
        k.voice = Voice::Review {
            raw: "film".into(),
            suggestion: None,
            original: false,
            choice: Default::default(),
        };
        ui.entry(&mut m, &[], Action::NavigateRight);
        assert!(matches!(
            ui.entry(&mut m, &[], Action::Select),
            Effect::None
        ));
        let k = ui.keyboard.as_mut().unwrap();
        assert_eq!(k.focused(), Key::Delete);
        k.row = 0;
        k.col = 0;
        assert!(matches!(
            ui.entry(&mut m, &[], Action::Select),
            Effect::None
        ));
        assert!(ui.plex.entries.is_empty() && ui.jf.entries.is_empty());
        ui.entry(&mut m, &[], Action::ContextMenu);
        assert!(ui.plex.entries.contains_key("search:filmq"));
        assert!(ui.jf.entries.is_empty());
    }

    #[test]
    fn a_single_select_submits_the_match_and_back_dismisses_the_review() {
        use crate::Ui;
        use reborn_core::{buttons::Command, AppModel, Screen};
        let mut ui = Ui::default();
        ui.wifi.status = crate::WifiStatus::NoInternet("LAN".into());
        ui.plex.signed_in = true;
        ui.jf.signed_in = true;
        let mut m = AppModel {
            screen: Screen::PlexItem,
            ..Default::default()
        };
        ui.run_command(&mut m, &[], Command::OpenSearch);
        let review = Voice::Review {
            raw: "allien".into(),
            suggestion: Some("Alien".into()),
            original: false,
            choice: Default::default(),
        };
        ui.keyboard.as_mut().unwrap().voice = review.clone();
        ui.entry(&mut m, &[], Action::NavigateUp);
        assert!(ui.keyboard.as_ref().unwrap().text.is_empty());
        assert!(ui.plex.entries.is_empty());
        ui.keyboard.as_mut().unwrap().voice = review;
        ui.entry(&mut m, &[], Action::Select);
        assert!(ui.keyboard.is_none());
        assert_eq!(m.navigation.filter, "Alien");
        assert!(ui.plex.entries.contains_key("search:Alien"));
        assert!(ui.jf.entries.is_empty());
    }

    #[test]
    fn mic_is_a_search_control_and_review_requires_submission() {
        let mut k = Keyboard::new(Purpose::LibrarySearch, "");
        k.enable_voice();
        assert_eq!(k.focused(), Key::Mic);
        k.action(Action::Select);
        assert_eq!(k.voice, Voice::Start);
        k.voice = Voice::Listening(25);
        k.action(Action::Select);
        assert_eq!(k.voice, Voice::Finish);
        k.voice = Voice::Review {
            raw: "the burden to be".into(),
            suggestion: Some("The Bird and the Bee".into()),
            original: false,
            choice: Default::default(),
        };
        let mut original = k.clone();
        original.action(Action::NavigateDown);
        original.action(Action::Select);
        assert_eq!(original.text, "the burden to be");
        let mut retry = k.clone();
        retry.action(Action::NavigateLeft);
        assert_eq!(retry.action(Action::Select), Outcome::Stay);
        assert_eq!(retry.voice, Voice::Start);
        assert!(retry.text.is_empty());
        assert_eq!(k.action(Action::Select), Outcome::Done);
        assert_eq!(k.text, "The Bird and the Bee");
        assert!(!Keyboard::new(Purpose::WifiName, "").search_input());
    }
}
