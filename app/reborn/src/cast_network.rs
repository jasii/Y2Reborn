//! Count radio changes from existing platform snapshots. Never log network identifiers.
use crate::*;

#[derive(Default)]
pub(crate) struct Summary {
    started: Option<Instant>,
    association: Option<String>,
    address: String,
    bluetooth: bool,
    associations: u32,
    address_changed: bool,
    transitions: u32,
}

impl Summary {
    pub(crate) fn active(&self) -> bool {
        self.started.is_some()
    }

    pub(crate) fn observe(&mut self, wifi: &wifi::Status, bluetooth: bool) {
        if self.started.is_some() {
            if self.association != wifi.association_id {
                self.associations = self.associations.saturating_add(1);
            }
            if self.bluetooth != bluetooth {
                self.transitions = self.transitions.saturating_add(1);
            }
        }
        self.started.get_or_insert_with(Instant::now);
        self.bluetooth = bluetooth;
        if self.association != wifi.association_id {
            self.association.clone_from(&wifi.association_id);
        }
        if !wifi.ip.is_empty() && wifi.ip != self.address {
            self.address_changed |= !self.address.is_empty();
            self.address.clone_from(&wifi.ip);
        }
    }
}

impl Runtime {
    pub(crate) fn cast_network_snapshot(&self) -> Value {
        let summary = &self.cast_network;
        json!({
            "uptime_seconds": self.log.uptime(),
            "cast_seconds": summary.started.map(|at| at.elapsed().as_secs()),
            "dark_seconds": self.dark_since.map(|at| at.elapsed().as_secs()),
            "wifi": self.wifi_state.readiness,
            "association_changes": summary.associations,
            "address_changed": summary.address_changed,
            "bluetooth_powered": self.bt_state.powered,
            "bluetooth_transitions": summary.transitions,
        })
    }

    pub(crate) fn cast_network_event(&self, event: &'static str) {
        self.log.emit(
            Level::Info,
            "cast",
            event,
            "Receiver connection changed",
            None,
            self.cast_network_snapshot(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn losing_an_address_temporarily_is_distinct_from_changing_it() {
        let mut counts = Summary::default();
        let mut state = wifi::Status {
            ip: "192.168.0.5".into(),
            association_id: Some("a".into()),
            ..Default::default()
        };
        counts.observe(&state, true);
        counts.observe(&wifi::Status::default(), false);
        counts.observe(&state, false);
        assert_eq!((counts.transitions, counts.associations), (1, 2));
        assert!(!counts.address_changed);
        state.ip = "192.168.0.6".into();
        counts.observe(&state, false);
        assert!(counts.address_changed);
    }
}
