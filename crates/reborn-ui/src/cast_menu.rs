//! The picker chooses a receiver. Hold Select to choose its transport.
use crate::pages::row;
use crate::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CastEndpoint {
    pub id: String,
    pub address: std::net::Ipv4Addr,
    pub peer: Option<String>,
    pub preferred: bool,
    pub cc_photos: Option<&'static str>,
    pub photo_mode: Option<&'static str>,
}

impl Ui {
    fn endpoint(&self, id: &str) -> Option<&CastEndpoint> {
        self.cast_endpoints.iter().find(|e| e.id == id)
    }

    pub(crate) fn cast_peer(&self, id: &str) -> Option<&str> {
        self.endpoint(id)?.peer.as_deref()
    }

    fn cast_entry(&self, id: &str) -> Option<&CastEntry> {
        self.cast.devices.iter().find(|e| e.device.id == id)
    }

    pub(crate) fn receiver_rows(&self, m: &AppModel, rows: &mut Vec<Item>) {
        let chosen = self.cast_receiver(m).map(|d| d.id.as_str());
        for (index, entry) in self.cast.devices.iter().enumerate() {
            let id = &entry.device.id;
            let peer = self.cast_peer(id).and_then(|other| self.cast_entry(other));
            if peer.is_some_and(|p| self.cast.devices[..index].contains(p)) {
                continue;
            }
            let target = match peer {
                Some(other)
                    if chosen == Some(&other.device.id)
                        || (chosen != Some(id)
                            && self.endpoint(id).is_some_and(|e| !e.preferred)) =>
                {
                    other
                }
                _ => entry,
            };
            let current = chosen == Some(target.device.id.as_str());
            let label = if self.cast.phase == CastPhase::Offline {
                "Waiting for Wi-Fi"
            } else if !target.found {
                if self.cast.phase == CastPhase::Searching {
                    "Checking…"
                } else {
                    "Unavailable"
                }
            } else if peer.is_some() {
                "Cast + AirPlay"
            } else {
                target.device.kind.label()
            };
            rows.push(
                row(
                    &entry.device.name,
                    &format!("cast_set:{}", target.device.id),
                    label,
                )
                .with_kind(RowKind::Check(current)),
            );
        }
    }

    fn cast_subject(&self, m: &AppModel) -> Option<&CastEntry> {
        let id = m
            .navigation
            .context_key
            .as_deref()?
            .strip_prefix("cast_set:")?;
        self.cast_entry(id)
    }

    pub(crate) fn cast_heading(&self, m: &AppModel) -> (Option<String>, String) {
        let Some(e) = self.cast_subject(m) else {
            return (None, String::new());
        };
        let mut subtitle = self
            .endpoint(&e.device.id)
            .map(|e| e.address.to_string())
            .unwrap_or_default();
        if self.subject_active(m, e) && !self.cast_details.route.is_empty() {
            if !subtitle.is_empty() {
                subtitle.push_str(" • ");
            }
            subtitle.push_str(self.cast_details.route);
        }
        if let Some((id, status)) = &self.cast_details.video_status {
            if id == &e.device.id || self.cast_peer(&e.device.id) == Some(id) {
                subtitle.clone_from(status);
            }
        }
        (Some(e.device.name.clone()), subtitle)
    }

    fn subject_active(&self, m: &AppModel, e: &CastEntry) -> bool {
        self.cast_receiver(m)
            .is_some_and(|d| d.id == e.device.id || self.cast_peer(&e.device.id) == Some(&d.id))
    }

    pub(crate) fn cast_options(&self, m: &AppModel) -> Vec<Item> {
        let Some(entry) = self.cast_subject(m) else {
            return vec![];
        };
        let mut rows = Vec::new();
        let peer = self
            .cast_peer(&entry.device.id)
            .and_then(|id| self.cast_entry(id));
        for e in std::iter::once(entry).chain(peer) {
            let device = &e.device;
            let label = if self.cast_receiver(m).is_some_and(|d| d.id == device.id) {
                "Selected"
            } else if !e.found {
                "Unavailable"
            } else if self.endpoint(&device.id).is_some_and(|ep| ep.preferred) {
                "Default"
            } else {
                "Connect"
            };
            rows.push(row(
                device.kind.label(),
                &format!("cast_set:{}", device.id),
                label,
            ));
        }
        for e in std::iter::once(entry).chain(peer) {
            if let Some(mode) = self.endpoint(&e.device.id).and_then(|ep| ep.photo_mode) {
                rows.push(row(
                    if peer.is_some() {
                        "AirPlay Photos"
                    } else {
                        "Photo Casting"
                    },
                    &format!("cast_photo:{}", e.device.id),
                    mode,
                ));
            }
        }
        for e in std::iter::once(entry).chain(peer) {
            if let Some(mode) = self.endpoint(&e.device.id).and_then(|ep| ep.cc_photos) {
                rows.push(row("Chromecast Photos", "cc_photos", mode));
                if self.cc_photo_choices {
                    for (key, label) in [
                        ("inherit", "Use Immich"),
                        ("relay", "Relay"),
                        ("jpeg", "JPEG Relay"),
                        ("direct", "Direct • shares key"),
                    ] {
                        let selected =
                            label == mode || (key == "inherit" && mode.starts_with("Auto"));
                        rows.push(row(
                            label,
                            &format!("cc_photos:{key}:{}", e.device.id),
                            if selected { "Selected" } else { "" },
                        ));
                    }
                }
            }
        }
        if !self.subject_active(m, entry) {
            return rows;
        }
        if self.cast.phase != CastPhase::Offline {
            let info = &self.cast_details;
            if let Some(mode) = info.audio_mode {
                rows.push(row("AirPlay audio", "cast_audio_mode", mode));
            }
            if let Some(label) = info.links {
                rows.push(row("Public song links", "cast_links", label));
            }
            if info.retry_direct {
                rows.push(row("Retry direct book", "cast_direct", ""));
            }
            if info.audio_mode.is_some() {
                rows.push(row(
                    "Audio tests",
                    "cast_tests",
                    if self.cast_tests { "Hide" } else { "Show" },
                ));
                if self.cast_tests {
                    for ((name, key), result) in [
                        ("Test WAV", "cast_probe"),
                        ("Test MP3", "cast_mp3"),
                        ("Test AAC (M4A)", "cast_m4a"),
                        ("Test FLAC", "cast_flac"),
                        ("Test M4B", "cast_m4b"),
                        ("Test raw AAC", "cast_aac"),
                    ]
                    .into_iter()
                    .zip(info.probes)
                    {
                        rows.push(row(name, key, result));
                    }
                }
            }
        }
        rows.push(row("Disconnect", "cast_set:this", ""));
        rows
    }
}
