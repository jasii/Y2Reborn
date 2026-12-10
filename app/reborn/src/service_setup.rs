//! On-device setup and Radarr-style networking edits for Jellyfin, Plex, Immich and SubWave.

use crate::Runtime;
use reborn_core::{NetService, ServiceSetupRequest};
use reborn_platform::endpoints::{self, Header, Local};
use reborn_platform::net_state::{self, ProbeOutcome};
use reborn_platform::{immich, jellyfin, plex, subsonic};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};

enum Job {
    SignInJellyfin {
        root: PathBuf,
        url: String,
        user: String,
        password: String,
    },
    SignInPlex {
        root: PathBuf,
        url: String,
        token: String,
    },
    SignInImmich {
        root: PathBuf,
        url: String,
        api_key: String,
    },
    Test {
        root: PathBuf,
        service: NetService,
        ssid: Option<String>,
    },
}

enum Reply {
    SignedIn(NetService, Result<(), String>, Option<immich::ApiKeyAccess>),
    Tested(NetService, ProbeOutcome, Option<immich::ApiKeyAccess>),
}

pub(crate) struct ServiceSetup {
    jobs: Sender<Job>,
    replies: Receiver<Reply>,
}

impl ServiceSetup {
    pub(crate) fn spawn() -> Self {
        let (jobs_tx, jobs_rx) = channel::<Job>();
        let (replies_tx, replies) = channel::<Reply>();
        let _ = std::thread::Builder::new()
            .name("service-setup".into())
            .spawn(move || worker_loop(jobs_rx, replies_tx));
        Self {
            jobs: jobs_tx,
            replies,
        }
    }
}

fn worker_loop(jobs: Receiver<Job>, replies: Sender<Reply>) {
    while let Ok(job) = jobs.recv() {
        let reply = match job {
            Job::SignInJellyfin {
                root,
                url,
                user,
                password,
            } => {
                let res = jellyfin::Client::sign_in(&url, None, &user, &password, "curl")
                    .and_then(|creds| jellyfin::save_credentials(&root, &creds))
                    .map(|_| ())
                    .map_err(|e| subsonic::redact(&e.to_string()));
                Reply::SignedIn(NetService::Jellyfin, res, None)
            }
            Job::SignInPlex { root, url, token } => {
                let res = plex::sign_in_manual(&root, &url, &token, "curl")
                    .map(|_| ())
                    .map_err(|e| subsonic::redact(&e.to_string()));
                Reply::SignedIn(NetService::Plex, res, None)
            }
            Job::SignInImmich { root, url, api_key } => {
                let res = immich::sign_in(&root, &url, &api_key, "curl")
                    .map(|_| ())
                    .map_err(|e| subsonic::redact(&e.to_string()));
                let access = if res.is_ok() {
                    immich::load_credentials(&root)
                        .and_then(|c| immich::Client::from_credentials(&c).ok())
                        .map(|client| client.check_api_key_access())
                } else {
                    None
                };
                Reply::SignedIn(NetService::Immich, res, access)
            }
            Job::Test {
                root,
                service,
                ssid,
            } => {
                let outcome = net_state::read(&root, service.state_name()).map_or(
                    ProbeOutcome {
                        ok: false,
                        address: None,
                        kind: None,
                        version: None,
                        error: Some("Not signed in".into()),
                        tried: Vec::new(),
                    },
                    |ep| {
                        net_state::probe_endpoints(
                            "curl",
                            service.state_name(),
                            &ep,
                            ssid.as_deref(),
                        )
                    },
                );
                let access = if service == NetService::Immich && outcome.ok {
                    immich::load_credentials(&root)
                        .and_then(|c| immich::Client::from_credentials(&c).ok())
                        .map(|client| client.check_api_key_access())
                } else {
                    None
                };
                Reply::Tested(service, outcome, access)
            }
        };
        if replies.send(reply).is_err() {
            break;
        }
    }
}

impl Runtime {
    pub(crate) fn refresh_net_views(&mut self) {
        for service in NetService::ALL {
            let prev_status = self.ui.net_views[service.index()].test_status.clone();
            self.ui.net_views[service.index()] =
                match net_state::read(&self.root, service.state_name()) {
                    Some(ep) => {
                        let (primary, backup) = ep.legacy_pair();
                        reborn_ui::ServiceNetView {
                            primary,
                            backup: backup.unwrap_or_default(),
                            auto_switch: ep.auto_switch,
                            local_url: ep
                                .local
                                .as_ref()
                                .map_or_else(String::new, |l| l.url.clone()),
                            local_ssid: ep
                                .local
                                .as_ref()
                                .map_or_else(String::new, |l| l.ssid.clone()),
                            headers: ep.headers.into_iter().map(|h| h.name).collect(),
                            test_status: prev_status,
                        }
                    }
                    None => reborn_ui::ServiceNetView::default(),
                };
        }
    }

    fn reload_net_service(&mut self, service: NetService) {
        match service {
            NetService::Jellyfin => self.jellyfin_reload_net(),
            NetService::Plex => self.plex_reload_net(),
            NetService::Immich => self.immich_reload_net(),
            NetService::Navidrome => self.navidrome_reload_net(),
            NetService::Audiobookshelf => self.audiobookshelf_reload_net(),
        }
    }

    fn edit_net(&mut self, service: NetService, f: impl FnOnce(&mut endpoints::Endpoints)) {
        let name = service.state_name();
        let Some(mut ep) = net_state::read(&self.root, name) else {
            self.ui.flash("Sign in first");
            return;
        };
        f(&mut ep);
        if let Err(why) = net_state::write(&self.root, name, &ep) {
            self.ui.flash(why);
            return;
        }
        endpoints::forget_address(name);
        self.reload_net_service(service);
        self.refresh_net_views();
        self.dirty.mark_both();
    }

    pub(crate) fn service_setup_request(&mut self, req: ServiceSetupRequest) {
        match req {
            ServiceSetupRequest::SignInJellyfin {
                url,
                user,
                password,
            } => {
                let _ = self.service_setup.jobs.send(Job::SignInJellyfin {
                    root: self.root.clone(),
                    url,
                    user,
                    password,
                });
            }
            ServiceSetupRequest::SignInPlex { url, token } => {
                let _ = self.service_setup.jobs.send(Job::SignInPlex {
                    root: self.root.clone(),
                    url,
                    token,
                });
            }
            ServiceSetupRequest::SignInImmich { url, api_key } => {
                let _ = self.service_setup.jobs.send(Job::SignInImmich {
                    root: self.root.clone(),
                    url,
                    api_key,
                });
            }
            ServiceSetupRequest::AddSubWave {
                name,
                url,
                password,
            } => self.subwave_add_manual(&name, &url, &password),
            ServiceSetupRequest::SetPrimary(service, url) => {
                self.edit_net(service, |ep| {
                    let (_, bak) = ep.legacy_pair();
                    ep.set_legacy(&url, bak.as_deref());
                });
            }
            ServiceSetupRequest::SetBackup(service, url) => {
                let bak = (!url.trim().is_empty()).then_some(url);
                self.edit_net(service, |ep| {
                    let (pri, _) = ep.legacy_pair();
                    ep.set_legacy(&pri, bak.as_deref());
                });
            }
            ServiceSetupRequest::ToggleAutoSwitch(service) => {
                self.edit_net(service, |ep| ep.auto_switch = !ep.auto_switch);
            }
            ServiceSetupRequest::SetLocalUrl(service, url) => {
                let trimmed = endpoints::trim_url(&url);
                self.edit_net(service, |ep| {
                    if trimmed.is_empty() {
                        ep.local = None;
                    } else {
                        let ssid = ep
                            .local
                            .as_ref()
                            .map_or_else(String::new, |l| l.ssid.clone());
                        ep.local = Some(Local { ssid, url: trimmed });
                    }
                });
            }
            ServiceSetupRequest::SetLocalSsid(service, ssid) => {
                let ssid = ssid.trim().to_owned();
                if !ssid.is_empty() && self.ui.net_views[service.index()].local_url.is_empty() {
                    self.ui.flash("Set Local Address first");
                    return;
                }
                self.edit_net(service, |ep| {
                    if ssid.is_empty() {
                        if ep.local.as_ref().is_some_and(|l| l.url.is_empty()) {
                            ep.local = None;
                        }
                    } else if let Some(l) = ep.local.as_mut() {
                        l.ssid = ssid;
                    }
                });
            }
            ServiceSetupRequest::UseCurrentWifi(service) => {
                let ssid = self.wifi_state.ssid.clone();
                if ssid.is_empty() {
                    self.ui.flash("Not connected to Wi-Fi");
                    return;
                }
                if self.ui.net_views[service.index()].local_url.is_empty() {
                    self.ui.flash("Set Local Address first");
                    return;
                }
                self.edit_net(service, |ep| {
                    if let Some(l) = ep.local.as_mut() {
                        l.ssid = ssid.clone();
                    }
                });
            }
            ServiceSetupRequest::AddHeader {
                service,
                name,
                value,
            } => {
                self.edit_net(service, |ep| {
                    if let Some(existing) = ep
                        .headers
                        .iter_mut()
                        .find(|h| h.name.eq_ignore_ascii_case(&name))
                    {
                        existing.value = value;
                    } else {
                        ep.headers.push(Header { name, value });
                    }
                });
            }
            ServiceSetupRequest::RemoveHeader { service, name } => {
                self.edit_net(service, |ep| {
                    ep.headers.retain(|h| !h.name.eq_ignore_ascii_case(&name));
                });
            }
            ServiceSetupRequest::TestConnection(service) => {
                let ssid = Some(self.wifi_state.ssid.clone()).filter(|s| !s.is_empty());
                let _ = self.service_setup.jobs.send(Job::Test {
                    root: self.root.clone(),
                    service,
                    ssid,
                });
            }
        }
    }

    pub(crate) fn service_setup_tick(&mut self) {
        while let Ok(reply) = self.service_setup.replies.try_recv() {
            match reply {
                Reply::SignedIn(service, Ok(()), access) => {
                    self.reload_net_service(service);
                    self.refresh_net_views();
                    if access == Some(immich::ApiKeyAccess::ReadWrite) {
                        self.ui
                            .flash("Signed in — API key has write access; use a read-only key");
                    } else {
                        self.ui.flash(format!("Signed in to {}", service.label()));
                    }
                    self.dirty.mark_both();
                }
                Reply::SignedIn(service, Err(why), _) => {
                    self.ui
                        .flash(format!("{} sign-in failed: {why}", service.label()));
                    self.dirty.mark_render();
                }
                Reply::Tested(service, outcome, access) => {
                    let status = if outcome.ok {
                        let kind = outcome.kind.map_or("ok", endpoints::Kind::as_str);
                        let base = match outcome.version {
                            Some(v) => format!("OK · {kind} (v{v})"),
                            None => format!("OK · {kind}"),
                        };
                        match access {
                            Some(immich::ApiKeyAccess::ReadOnly) => {
                                format!("{base} · Read-only key")
                            }
                            Some(immich::ApiKeyAccess::ReadWrite) => {
                                self.ui.flash(
                                    "Immich key has write access — create a read-only API key",
                                );
                                format!("{base} · Read/Write (use read-only key)")
                            }
                            _ => base,
                        }
                    } else {
                        outcome.error.unwrap_or_else(|| "Failed".into())
                    };
                    self.ui.net_views[service.index()].test_status = status;
                    self.dirty.mark_both();
                }
            }
        }
    }
}
