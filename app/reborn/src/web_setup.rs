//! Built-in HTTPS Web Setup controller in `app/reborn`.

use crate::Runtime;
use reborn_core::RadioScan;
use reborn_platform::web_setup::{
    Server, Service, ServiceStatus, WebSetupEvent, WifiJoinState, WifiNetwork, WifiSnapshot,
    DEFAULT_PORT,
};
use reborn_platform::wifi::{self, JoinOutcome};

#[derive(Default)]
pub(crate) struct WebSetup {
    server: Option<Server>,
    /// Last Wi-Fi snapshot handed to the server, to push only on change.
    last_wifi: Option<WifiSnapshot>,
    ssh_key: bool,
    pub(crate) abs_pending: Option<String>,
    pub(crate) abs_import: Option<(String, bool)>,
}

fn wifi_snapshot(s: &wifi::Status) -> WifiSnapshot {
    let mut best: Vec<WifiNetwork> = Vec::new();
    for n in s.networks.iter().filter(|n| !n.ssid.is_empty()) {
        let needs = n.password_required();
        let net = WifiNetwork {
            ssid: n.ssid.clone(),
            signal: n.signal,
            security: match needs {
                Some(true) => "psk",
                Some(false) => "open",
                None => "unsupported",
            }
            .into(),
            saved: n.saved_id.is_some(),
            supported: needs.is_some(),
            needs_password: needs == Some(true),
        };
        match best.iter_mut().find(|b| b.ssid == net.ssid) {
            Some(old) if old.signal >= net.signal => {}
            Some(old) => *old = net,
            None => best.push(net),
        }
    }
    best.sort_by_key(|n| std::cmp::Reverse(n.signal));
    WifiSnapshot {
        connected_ssid: s.ssid.clone(),
        networks: best,
        scanning: matches!(s.scan, RadioScan::Starting | RadioScan::Scanning),
        join: s.join.as_ref().map(|j| WifiJoinState {
            ssid: j.ssid.clone(),
            outcome: match j.outcome {
                JoinOutcome::Checking => "checking",
                JoinOutcome::JoinedUnsaved => "joined_unsaved",
                JoinOutcome::Joined => "joined",
                JoinOutcome::WrongPassword => "wrong_password",
                JoinOutcome::NotFound => "not_found",
                JoinOutcome::Failed => "failed",
            }
            .into(),
        }),
    }
}

impl WebSetup {
    pub(crate) fn is_running(&self) -> bool {
        self.server.is_some()
    }
}

impl Runtime {
    fn web_setup_status(&self) -> ServiceStatus {
        ServiceStatus {
            navidrome: self.ui.navidrome.signed_in,
            audiobookshelf: self.ui.audiobookshelf.signed_in,
            abs_import: self.web_setup.abs_import.clone(),
            subwave: !self.ui.radio.subwave_stations.is_empty(),
            jellyfin: self.ui.jf.signed_in,
            plex: self.ui.plex.signed_in,
            spotify: self.spotify.web_status(),
            immich: self.ui.immich.signed_in,
            lastfm: self.ui.lastfm.user.is_some(),
            ssh_key: self.web_setup.ssh_key,
        }
    }

    pub(crate) fn start_web_setup(&mut self) {
        if self.web_setup.server.is_some() {
            return;
        }
        let state_root = self.root.clone();
        let import_root = self.model.settings.music_directory.clone();
        self.web_setup.ssh_key = reborn_platform::wifi_ssh::has_public_keys();
        let status = self.web_setup_status();
        match Server::start(state_root, import_root, DEFAULT_PORT, status) {
            Ok(server) => {
                self.ui.web_setup.address = server.address.clone();
                self.ui.web_setup.code = server.code.clone();
                self.ui.web_setup.saved = 0;
                self.ui.web_setup.error = None;
                self.web_setup.server = Some(server);
                self.web_setup.last_wifi = None;
                self.web_setup_push_wifi();
            }
            Err(why) => {
                self.ui.web_setup.error = Some(why.clone());
                self.ui.flash(why);
            }
        }
        self.dirty.mark_both();
    }

    pub(crate) fn stop_web_setup(&mut self) {
        if let Some(server) = self.web_setup.server.take() {
            server.stop();
        }
        self.spotify_web_closed();
        self.ui.web_setup.address.clear();
        self.ui.web_setup.code.clear();
        self.dirty.mark_both();
    }

    /// Pushes the Wi-Fi state to the page when it changed since the last push.
    pub(crate) fn web_setup_push_wifi(&mut self) {
        let Some(server) = &self.web_setup.server else {
            return;
        };
        let snap = wifi_snapshot(&self.wifi_state);
        if self.web_setup.last_wifi.as_ref() != Some(&snap) {
            server.update_wifi(snap.clone());
            self.web_setup.last_wifi = Some(snap);
        }
    }

    fn web_setup_wifi_join(&mut self, ssid: String, password: String, hidden: bool) {
        let saved = self
            .wifi_state
            .networks
            .iter()
            .find(|n| n.ssid == ssid)
            .and_then(|n| n.saved_id);
        let command = match saved {
            Some(id) if password.is_empty() => wifi::Command::Saved(id),
            _ => wifi::Command::Connect {
                ssid: ssid.clone(),
                password,
                hidden,
            },
        };
        match self.wifi.as_ref().map(|w| w.commands.try_send(command)) {
            Some(Ok(())) => self.ui.flash(format!("Joining {ssid}...")),
            _ => self.ui.flash("Wi-Fi unavailable"),
        }
    }

    /// A connected service's addresses or headers were saved: use them now.
    fn web_setup_net_saved(&mut self, svc: Service) {
        match svc {
            Service::Jellyfin => self.jellyfin_reload_net(),
            Service::Immich => self.immich_reload_net(),
            Service::Plex => self.plex_reload_net(),
            Service::Audiobookshelf => self.audiobookshelf_reload_net(),
            Service::Navidrome => self.navidrome_reload_net(),
            Service::SubWave | Service::SshKey => return,
        }
        self.ui.flash("Connection settings saved");
    }

    pub(crate) fn web_setup_tick(&mut self) {
        self.web_setup_push_wifi();
        let mut events = Vec::new();
        if let Some(server) = &self.web_setup.server {
            while let Ok(ev) = server.events.try_recv() {
                events.push(ev);
            }
        }
        if events.is_empty() {
            let limit = std::time::Duration::from_secs(15 * 60);
            if self.last_activity.elapsed() >= limit
                && self
                    .web_setup
                    .server
                    .as_ref()
                    .is_some_and(|s| s.idle_for() >= limit)
            {
                self.stop_web_setup();
                self.ui.web_setup.error = Some("Setup expired. Reopen to connect.".into());
                return;
            }
            // Imports finish on workers, often long after the original save event.
            if let Some(server) = &self.web_setup.server {
                server.update_status(self.web_setup_status());
            }
            return;
        }
        let import_root = self.model.settings.music_directory.clone();
        for ev in events {
            match ev {
                WebSetupEvent::WifiScan => {
                    let sent = self
                        .wifi
                        .as_ref()
                        .map(|w| w.commands.try_send(wifi::Command::Scan));
                    if !matches!(sent, Some(Ok(()))) {
                        self.ui.flash("Wi-Fi unavailable");
                    }
                }
                WebSetupEvent::WifiJoin {
                    ssid,
                    password,
                    hidden,
                } => self.web_setup_wifi_join(ssid, password, hidden),
                WebSetupEvent::Spotify(action) => self.spotify_web_action(action),
                WebSetupEvent::PlexSignedIn => {
                    self.ui.web_setup.saved += 1;
                    self.plex_signed_in_from_web();
                }
                WebSetupEvent::NetSaved(svc) => {
                    self.ui.web_setup.saved += 1;
                    self.web_setup_net_saved(svc);
                }
                WebSetupEvent::Saved(svc, id) => {
                    self.ui.web_setup.saved += 1;
                    match svc {
                        Service::Navidrome => self.navidrome_import(),
                        Service::Audiobookshelf => {
                            self.web_setup.abs_pending = Some(id);
                            self.audiobookshelf_import();
                        }
                        Service::SubWave => self.subwave_import(),
                        Service::Jellyfin => self.jellyfin_import(&import_root),
                        Service::Plex => self.plex_import(&import_root),
                        Service::Immich => self.immich_import(&import_root),
                        Service::SshKey => self.ui.flash("SSH public key saved"),
                    }
                }
                WebSetupEvent::Forget(svc) => match svc {
                    Service::Navidrome => {
                        let _ = self.navidrome_request(reborn_core::NavidromeRequest::SignOut);
                    }
                    Service::Audiobookshelf => {
                        let _ = self
                            .audiobookshelf_request(reborn_core::AudiobookshelfRequest::SignOut);
                    }
                    Service::SubWave => {
                        self.ui
                            .flash("Remove SubWave stations from Radio → My Stations");
                    }
                    Service::Jellyfin => {
                        let _ =
                            self.jellyfin_request(reborn_core::video_cast::JellyfinRequest::Forget);
                    }
                    Service::Plex => {
                        let _ = self.plex_request(reborn_core::video_cast::PlexRequest::Forget);
                    }
                    Service::Immich => {
                        let _ = self.immich_request(reborn_core::video_cast::ImmichRequest::Forget);
                    }
                    Service::SshKey => {
                        if let Err(why) = reborn_platform::wifi_ssh::clear_public_keys() {
                            self.ui.flash(why);
                        } else {
                            self.ui.flash("SSH public keys cleared");
                        }
                    }
                },
            }
        }
        self.refresh_net_views();
        self.web_setup.ssh_key = reborn_platform::wifi_ssh::has_public_keys();
        let next_status = self.web_setup_status();
        if let Some(server) = &self.web_setup.server {
            server.update_status(next_status);
        }
        self.dirty.mark_both();
    }
}
