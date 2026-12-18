//! Settings → System → Diagnostics. The one deliberately technical subtree.
//! Sections arrive as typed facts from the platform client and application;
//! this module only lists them and the explicit, bounded checks.
use crate::Item;
use reborn_core::{
    platform::{Fact, HealthLevel},
    AppModel,
};

pub const SECTIONS: [(&str, &str); 11] = [
    ("battery", "Battery"),
    ("storage", "Storage"),
    ("network", "Network"),
    ("bluetooth", "Bluetooth"),
    ("audio", "Audio"),
    ("cpu", "CPU & Power"),
    ("usb", "USB"),
    ("update", "Update"),
    ("boot", "Boot & Services"),
    ("build", "Build Information"),
    ("capabilities", "Capabilities"),
];

pub fn title(id: &str) -> &'static str {
    match id {
        "health" => "Health",
        "mic" => "Microphone",
        "result" => "Latest Result",
        _ => SECTIONS
            .iter()
            .find(|(key, _)| *key == id)
            .map(|(_, title)| *title)
            .unwrap_or("Diagnostics"),
    }
}

fn action(label: &str, key: &str, secondary: &str, enabled: bool) -> Item {
    let mut item = Item::new(label, key).with_secondary(secondary);
    item.enabled = enabled;
    item
}

pub fn root(m: &AppModel) -> Vec<Item> {
    let idle = m.platform.busy.is_none();
    let health = match m.platform.snapshot.health {
        HealthLevel::Ok => "All checks passed",
        HealthLevel::Degraded => "Some checks need attention",
        HealthLevel::Failed => "A check failed",
        HealthLevel::Unknown => "Run read-only checks",
    };
    let mut rows = vec![Item::new("Health", "diag:health").with_secondary(health)];
    rows.extend(
        SECTIONS
            .iter()
            .map(|(id, label)| Item::new(*label, format!("diag:{id}"))),
    );
    rows.extend([
        action(
            "Export Diagnostic Report",
            "task:diagnostics_export",
            "Redacted report for sharing",
            idle,
        ),
        action("Network Check", "task:network", "Read-only readiness", idle),
        action(
            "Storage Benchmark",
            "confirm:storage_benchmark",
            "16 MiB private scratch file",
            idle,
        ),
        action(
            "Library Benchmark",
            "confirm:library_benchmark",
            "1,000 synthetic tracks",
            idle,
        ),
        action(
            "Export Player Data",
            "task:export",
            "Private backup; keep it to yourself",
            idle,
        ),
        action(
            "Restore Previous System",
            "confirm:update_rollback",
            "Only after a verified update",
            idle && m.platform.snapshot.update.can_rollback,
        ),
        Item::new("Latest Result", "diag:result"),
    ]);
    rows
}

/// Facts of one section, including application-owned observations.
pub fn facts(m: &AppModel, id: &str) -> Vec<Fact> {
    let mut facts: Vec<Fact> = match id {
        "audio" => m.platform.audio_facts.clone(),
        "bluetooth" => m.platform.bluetooth_facts.clone(),
        "result" => {
            let mut f = vec![Fact::new(
                "Operation",
                if m.platform.busy.is_some() {
                    "In progress".into()
                } else if let Some(failure) = &m.platform.failure {
                    failure.clone()
                } else if let Some(result) = &m.platform.result {
                    if result.succeeded {
                        "Completed".into()
                    } else {
                        "Did not finish".into()
                    }
                } else {
                    "No operation has run".to_string()
                },
            )];
            if let Some(result) = &m.platform.result {
                f.extend(result.facts.iter().cloned());
            }
            return f;
        }
        _ => vec![],
    };
    if let Some(section) = m.platform.snapshot.section(id) {
        facts.extend(section.facts.iter().cloned());
    }
    if facts.is_empty() {
        facts.push(Fact::new(
            "Status",
            if m.platform.snapshot.observed {
                "Nothing reported"
            } else {
                "Reading platform status…"
            },
        ));
    }
    facts
}

pub fn section_rows(m: &AppModel, id: &str) -> Vec<Item> {
    let mut rows: Vec<Item> = facts(m, id)
        .into_iter()
        .map(|f| {
            Item::new(&f.label, format!("value:{}\u{1f}{}", f.label, f.value))
                .with_secondary(f.value)
        })
        .collect();
    let idle = m.platform.busy.is_none();
    rows.push(if id == "health" {
        action("Run Checks", "task:health", "Read-only", idle)
    } else {
        action("Refresh", "task:refresh", "", idle)
    });
    rows
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mic {
    #[default]
    Unavailable,
    Ready,
    Start,
    Record,
    Recorded,
    Quick,
    Benchmark(u8),
    Transcribe,
    Transcript {
        millis: u64,
        peak_kib: u32,
    },
    Listen(bool),
    Digital,
    DigitalResult {
        route: Option<i32>,
        rms: [u32; 2],
    },
    Quiet,
    Speak,
    Failed(&'static str),
    Result {
        range: [(i16, i16); 2],
        route: Option<i32>,
        quiet: [u32; 2],
        speech: [u32; 2],
        clipped: [bool; 2],
    },
}

fn increased(quiet: [u32; 2], speech: [u32; 2], clipped: [bool; 2]) -> bool {
    (0..2).any(|i| !clipped[i] && speech[i] > 50 && speech[i] >= 3 * quiet[i])
}
impl Mic {
    pub fn running(self) -> bool {
        matches!(
            self,
            Self::Start
                | Self::Record
                | Self::Quick
                | Self::Benchmark(_)
                | Self::Transcribe
                | Self::Listen(_)
                | Self::Digital
                | Self::Quiet
                | Self::Speak
        )
    }

    pub(crate) fn toggle(&mut self) {
        *self = match self {
            Self::Unavailable if !reborn_core::mic_developer_tools() => return,
            Self::Listen(_) | Self::Benchmark(_) | Self::Transcribe | Self::Transcript { .. } => {
                Self::Recorded
            }
            Self::Start
            | Self::Quick
            | Self::Record
            | Self::Digital
            | Self::Quiet
            | Self::Speak => Self::Ready,
            _ => Self::Start,
        };
    }

    pub fn has_clip(self) -> bool {
        matches!(
            self,
            Self::Recorded
                | Self::Listen(_)
                | Self::Benchmark(_)
                | Self::Transcribe
                | Self::Transcript { .. }
        )
    }

    pub(crate) fn rows(self, text: &str) -> Vec<Item> {
        let hint = |text: &str| action(text, "mic_note", "", false);
        if !reborn_core::mic_developer_tools() {
            let button = |text| action(text, "mic_toggle", "", true);
            return match self {
                Self::Start | Self::Quiet | Self::Speak => vec![
                    button("Stop Test"),
                    hint(match self {
                        Self::Start => "Opening microphone…",
                        Self::Quiet => "Stay quiet…",
                        _ => "Speak now",
                    }),
                    hint("No recording saved"),
                ],
                Self::Failed(msg) => vec![button("Try Again"), hint(msg)],
                Self::Result {
                    quiet,
                    speech,
                    clipped,
                    ..
                } => {
                    let result = if increased(quiet, speech, clipped) {
                        "Voice detected"
                    } else if clipped.contains(&true) {
                        "Try speaking more softly"
                    } else {
                        "No clear increase. Try speaking closer."
                    };
                    vec![button("Test Again"), hint(result)]
                }
                _ => vec![
                    button("Start Test"),
                    hint("Stay quiet, then speak when asked."),
                    hint("No recording saved"),
                ],
            };
        }
        let route_status = |route: Option<i32>| match route {
            None => "Readback unavailable".into(),
            Some(0) => "Route registers match".into(),
            Some(n) if n < 0 => format!("Route read error {n}"),
            Some(reg) => format!("Mismatch at 0x{reg:03X}"),
        };
        let digital = || action("Digital Check", "mic_digital", "2 seconds", true);
        let record = || action("Record Voice", "mic_record", "5 seconds", true);
        let button = |text| action(text, "mic_toggle", "", true);
        match self {
            Self::Quick => vec![
                button("Cancel Recording"),
                hint("Speak now • 5 seconds"),
                hint("Then transcribe offline"),
            ],
            Self::Benchmark(n) => vec![
                button("Cancel"),
                hint(&format!("{n} threads • 3 passes")),
                hint("First, repeat, full clip"),
                hint("Screen stays awake"),
            ],
            Self::Record => vec![
                button("Cancel Recording"),
                hint("Speak now • 5 seconds"),
                hint("Playback waits for Select"),
            ],
            Self::Transcribe => vec![
                button("Cancel"),
                hint("Transcribing offline…"),
                hint("English • Moonshine Tiny"),
            ],
            Self::Transcript { millis, peak_kib } => {
                // Wheel navigation skips disabled rows. Let Select return to
                // the clip from any line of a long benchmark report.
                let hint = |line: &str| action(line, "mic_toggle", "", true);
                let mut rows = vec![button("Back to Recording")];
                if peak_kib != 0 {
                    rows.push(hint(&format!(
                        "{:.1} s • {} MiB peak",
                        millis as f64 / 1000.0,
                        peak_kib.div_ceil(1024)
                    )));
                }
                for paragraph in text.lines() {
                    let mut line = String::new();
                    for word in paragraph.split_whitespace() {
                        if !line.is_empty() && line.chars().count() + word.chars().count() >= 22 {
                            rows.push(hint(&line));
                            line.clear();
                        }
                        if !line.is_empty() {
                            line.push(' ');
                        }
                        line.push_str(word);
                    }
                    if !line.is_empty() {
                        rows.push(hint(&line));
                    }
                }
                rows
            }
            Self::Recorded => vec![
                action("Transcribe Offline", "mic_transcribe", "English", true),
                action("Benchmark 2 Threads", "mic_two", "", true),
                action("Benchmark 4 Threads", "mic_four", "", true),
                action("Play Left", "mic_left_play", "", true),
                action("Play Right", "mic_right_play", "", true),
                action("Record Again", "mic_record", "5 seconds", true),
                action("Discard Recording", "mic_clear", "", true),
                hint("Back discards this clip"),
            ],
            Self::Listen(right) => vec![
                button("Stop Playback"),
                hint(if right {
                    "Playing right channel"
                } else {
                    "Playing left channel"
                }),
            ],
            Self::Start | Self::Digital | Self::Quiet | Self::Speak => vec![
                button("Stop Test"),
                hint(match self {
                    Self::Start => "Opening microphone…",
                    Self::Digital => "Checking digital input…",
                    Self::Quiet => "Stay quiet…",
                    _ => "Speak now",
                }),
                hint("No recording saved"),
            ],
            Self::DigitalResult { route, rms } => vec![
                button("Start Mic Test"),
                digital(),
                hint(&route_status(route)),
                action("Digital L RMS", "mic_left", &rms[0].to_string(), false),
                action("Digital R RMS", "mic_right", &rms[1].to_string(), false),
                record(),
            ],
            Self::Result {
                range,
                route,
                quiet,
                speech,
                clipped,
            } => {
                let clear = increased(quiet, speech, clipped);
                let level = |i: usize| {
                    format!(
                        "{} → {}{}",
                        quiet[i],
                        speech[i],
                        if clipped[i] { " (clip)" } else { "" }
                    )
                };
                let channel = |i: usize, side: &str, key: &str| {
                    if quiet[i] == 0 && speech[i] == 0 {
                        action(
                            &format!("{side} range"),
                            key,
                            &format!("{} … {}", range[i].0, range[i].1),
                            false,
                        )
                    } else {
                        action(&format!("{side} RMS"), key, &level(i), false)
                    }
                };
                vec![
                    button("Test Again"),
                    hint(&route_status(route)),
                    hint(if range == [(0, 0); 2] {
                        "All samples zero"
                    } else if range.iter().all(|(lo, hi)| lo == hi) {
                        "Constant samples"
                    } else if quiet == [0; 2] && speech == [0; 2] {
                        "Below RMS resolution"
                    } else if clear {
                        "Signal increased"
                    } else if clipped.contains(&true) {
                        "Clipping • speak softer"
                    } else {
                        "No clear increase"
                    }),
                    channel(0, "Left", "mic_left"),
                    channel(1, "Right", "mic_right"),
                    record(),
                    digital(),
                ]
            }
            Self::Failed(msg) => vec![button("Start Mic Test"), digital(), record(), hint(msg)],
            _ => vec![
                button("Start Test"),
                digital(),
                record(),
                action("Voice Search Test", "mic_quick", "5 seconds", true),
                hint("Start Test • quiet then speak"),
                hint("Voice clip stays in memory"),
            ],
        }
    }
}

#[cfg(test)]
mod mic_tests {
    use super::*;
    use crate::Ui;
    use reborn_core::Screen;

    #[test]
    fn microphone_is_only_in_diagnostics() {
        let mut ui = Ui {
            mic: Mic::Ready,
            ..Default::default()
        };
        let mut m = AppModel {
            screen: Screen::Settings,
            ..Default::default()
        };
        ui.select_row(&mut m, &[], "update");
        assert!(!ui.rows(&m, &[]).iter().any(|r| r.key == "diag:mic"));
    }

    #[test]
    fn recording_and_register_details_are_developer_only() {
        for mic in [
            Mic::Ready,
            Mic::Failed("Error"),
            Mic::DigitalResult {
                route: Some(0),
                rms: [181; 2],
            },
            Mic::Result {
                range: [(-100, 100); 2],
                route: Some(0),
                quiet: [4; 2],
                speech: [215, 209],
                clipped: [false; 2],
            },
        ] {
            let rows = mic.rows("");
            assert_eq!(
                rows.iter().any(|row| row.key == "mic_record"),
                reborn_core::mic_developer_tools()
            );
            if !reborn_core::mic_developer_tools() {
                assert!(rows
                    .iter()
                    .all(|r| r.key == "mic_toggle" || r.key == "mic_note"));
                assert!(!rows.iter().any(|r| r.label.contains("register")));
                if matches!(mic, Mic::Result { .. }) {
                    assert_eq!(rows[1].label, "Voice detected");
                }
            }
        }
    }

    #[test]
    fn recording_and_playback_require_separate_choices() {
        let mut ui = Ui {
            mic: Mic::Ready,
            ..Default::default()
        };
        let mut m = AppModel {
            screen: Screen::Diagnostics,
            ..Default::default()
        };
        ui.select_row(&mut m, &[], "diag:mic");
        if !reborn_core::mic_developer_tools() {
            for key in [
                "mic_record",
                "mic_quick",
                "mic_digital",
                "mic_transcribe",
                "mic_two",
                "mic_four",
                "mic_left_play",
            ] {
                ui.select_row(&mut m, &[], key);
                assert_eq!(ui.mic, Mic::Ready);
            }
            return;
        }
        ui.select_row(&mut m, &[], "mic_quick");
        assert_eq!(ui.mic, Mic::Quick);
        ui.select_row(&mut m, &[], "mic_toggle");
        assert_eq!(ui.mic, Mic::Ready);
        ui.select_row(&mut m, &[], "mic_record");
        assert_eq!(ui.mic, Mic::Record);
        ui.mic = Mic::Recorded;
        assert!(!ui.mic.running());
        for key in ["mic_two", "mic_four"] {
            ui.select_row(&mut m, &[], key);
            assert!(ui.mic.running() && ui.mic.has_clip());
            ui.select_row(&mut m, &[], "mic_toggle");
            assert_eq!(ui.mic, Mic::Recorded);
        }
        ui.select_row(&mut m, &[], "mic_transcribe");
        assert_eq!(ui.mic, Mic::Transcribe);
        ui.select_row(&mut m, &[], "mic_toggle");
        assert_eq!(ui.mic, Mic::Recorded);
        ui.mic = Mic::Transcript {
            millis: 2300,
            peak_kib: 100 * 1024,
        };
        ui.mic_text = "Find songs by the bird and the bee".into();
        let rows = ui.rows(&m, &[]);
        assert_eq!(rows[1].label, "2.3 s • 100 MiB peak");
        assert_eq!(rows[2].label, "Find songs by the bird");
        assert_eq!(rows[3].label, "and the bee");
        ui.move_focus(&mut m, &[], 3);
        assert_eq!(m.navigation.focus, 3);
        ui.select_row(&mut m, &[], "mic_toggle");
        assert!(ui.mic_text.is_empty());
        ui.select_row(&mut m, &[], "mic_right_play");
        assert_eq!(ui.mic, Mic::Listen(true));
        ui.select_row(&mut m, &[], "mic_toggle");
        assert_eq!(ui.mic, Mic::Recorded);
        ui.select_row(&mut m, &[], "mic_clear");
        assert_eq!(ui.mic, Mic::Ready);
    }

    #[test]
    fn diagnostics_has_an_explicit_start_and_stop() {
        let mut ui = Ui::default();
        let mut m = AppModel {
            screen: Screen::Diagnostics,
            ..Default::default()
        };
        assert_eq!(
            ui.rows(&m, &[]).iter().any(|i| i.key == "diag:mic"),
            reborn_core::mic_developer_tools()
        );
        ui.mic = Mic::Ready;
        assert_eq!(ui.rows(&m, &[])[1].key, "diag:mic");
        ui.select_row(&mut m, &[], "diag:mic");
        assert_eq!(m.screen, Screen::DiagnosticSection);
        assert_eq!(ui.rows(&m, &[])[0].label, "Start Test");
        assert!(!ui.mic.running());
        ui.select_row(&mut m, &[], "mic_toggle");
        assert_eq!(ui.mic, Mic::Start);
        ui.mic = Mic::Speak;
        assert_eq!(ui.rows(&m, &[])[0].label, "Stop Test");
        ui.select_row(&mut m, &[], "mic_toggle");
        assert_eq!(ui.mic, Mic::Ready);
        ui.select_row(&mut m, &[], "mic_digital");
        if !reborn_core::mic_developer_tools() {
            assert_eq!(ui.mic, Mic::Ready);
            return;
        }
        assert_eq!(ui.mic, Mic::Digital);
        ui.select_row(&mut m, &[], "mic_toggle");
        assert_eq!(ui.mic, Mic::Ready);
    }
}
