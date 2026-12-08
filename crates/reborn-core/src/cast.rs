//! Where the music plays: This Player or a Chromecast or AirPlay receiver on the network
//! (Quick Menu > Cast). Choosing a receiver records it as the target here; the steps that
//! send audio there match on [`CastTarget`], so a new kind of receiver is a compile error
//! wherever it is not handled.
use serde::{Deserialize, Serialize};

/// What a receiver speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CastKind {
    #[serde(rename = "chromecast")]
    Chromecast,
    #[serde(rename = "airplay1")]
    AirPlay1,
    #[serde(rename = "airplay2")]
    AirPlay2,
}

impl CastKind {
    /// The name a list shows beside a receiver.
    pub fn label(self) -> &'static str {
        match self {
            CastKind::Chromecast => "Chromecast",
            CastKind::AirPlay1 => "AirPlay",
            CastKind::AirPlay2 => "AirPlay 2",
        }
    }
}

/// A receiver as the player remembers it: enough to list it and to find it again.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CastDevice {
    /// Stable between scans (a Chromecast's id, an AirPlay receiver's MAC address).
    pub id: String,
    pub name: String,
    pub kind: CastKind,
}

/// Where the music goes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum CastTarget {
    #[default]
    ThisPlayer,
    Chromecast(CastDevice),
    AirPlay1(CastDevice),
    AirPlay2(CastDevice),
}

impl CastTarget {
    /// The target for a receiver, by its kind.
    pub fn of(device: CastDevice) -> CastTarget {
        match device.kind {
            CastKind::Chromecast => CastTarget::Chromecast(device),
            CastKind::AirPlay1 => CastTarget::AirPlay1(device),
            CastKind::AirPlay2 => CastTarget::AirPlay2(device),
        }
    }

    pub fn device(&self) -> Option<&CastDevice> {
        match self {
            CastTarget::ThisPlayer => None,
            CastTarget::Chromecast(d) | CastTarget::AirPlay1(d) | CastTarget::AirPlay2(d) => {
                Some(d)
            }
        }
    }

    /// What the Quick Menu's Cast row shows.
    pub fn name(&self) -> &str {
        self.device().map_or("This Player", |d| d.name.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(kind: CastKind) -> CastDevice {
        CastDevice {
            id: "abc".into(),
            name: "Den".into(),
            kind,
        }
    }

    #[test]
    fn a_receiver_becomes_the_target_of_its_kind() {
        for kind in [CastKind::Chromecast, CastKind::AirPlay1, CastKind::AirPlay2] {
            let target = CastTarget::of(device(kind));
            assert_eq!(target.device().map(|d| d.kind), Some(kind));
            assert_eq!(target.name(), "Den");
        }
        assert!(matches!(
            CastTarget::of(device(CastKind::AirPlay2)),
            CastTarget::AirPlay2(_)
        ));
    }

    #[test]
    fn this_player_is_the_default_target() {
        let target = CastTarget::default();
        assert_eq!(target, CastTarget::ThisPlayer);
        assert_eq!(target.name(), "This Player");
        assert_eq!(target.device(), None);
    }

    #[test]
    fn a_remembered_receiver_reads_back_from_json() {
        let text = serde_json::to_string(&device(CastKind::AirPlay2)).unwrap_or_default();
        assert_eq!(text, r#"{"id":"abc","name":"Den","kind":"airplay2"}"#);
        let back: Option<CastDevice> = serde_json::from_str(&text).ok();
        assert_eq!(back, Some(device(CastKind::AirPlay2)));
    }
}
