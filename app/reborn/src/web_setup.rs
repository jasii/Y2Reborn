//! Built-in HTTPS Web Setup controller in `app/reborn`.

use crate::Runtime;
use reborn_platform::web_setup::{Server, Service, ServiceStatus, WebSetupEvent, DEFAULT_PORT};

#[derive(Default)]
pub(crate) struct WebSetup {
    server: Option<Server>,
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
            subwave: !self.ui.radio.subwave_stations.is_empty(),
            jellyfin: self.ui.jf.signed_in,
            plex: self.ui.plex.signed_in,
            immich: self.ui.immich.signed_in,
            lastfm: self.ui.lastfm.user.is_some(),
            ssh_key: reborn_platform::wifi_ssh::has_public_keys(),
        }
    }

    pub(crate) fn start_web_setup(&mut self) {
        if self.web_setup.server.is_some() {
            return;
        }
        let state_root = self.root.clone();
        let import_root = self.model.settings.music_directory.clone();
        let status = self.web_setup_status();
        match Server::start(state_root, import_root, DEFAULT_PORT, status) {
            Ok(server) => {
                self.ui.web_setup.address = server.address.clone();
                self.ui.web_setup.code = server.code.clone();
                self.ui.web_setup.saved = 0;
                self.ui.web_setup.error = None;
                self.web_setup.server = Some(server);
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
        self.ui.web_setup.address.clear();
        self.ui.web_setup.code.clear();
        self.dirty.mark_both();
    }

    pub(crate) fn web_setup_tick(&mut self) {
        let mut events = Vec::new();
        if let Some(server) = &self.web_setup.server {
            while let Ok(ev) = server.events.try_recv() {
                events.push(ev);
            }
        }
        if events.is_empty() {
            return;
        }
        let import_root = self.model.settings.music_directory.clone();
        for ev in events {
            match ev {
                WebSetupEvent::Saved(svc) => {
                    self.ui.web_setup.saved += 1;
                    match svc {
                        Service::Navidrome => self.navidrome_import(),
                        Service::Audiobookshelf => self.audiobookshelf_import(),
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
        let next_status = self.web_setup_status();
        if let Some(server) = &self.web_setup.server {
            server.update_status(next_status);
        }
        self.dirty.mark_both();
    }
}
