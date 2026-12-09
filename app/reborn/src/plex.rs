//! Plex Companion background worker, `Plex.json` import, and 3-second polling. Owns the
//! Plezy Remote worker handle (`crate::plezy`).

use crate::Runtime;
use reborn_core::video_cast::{
    CastTarget, MediaItem, PlexHomeUser, PlexRead, PlexRequest, RemoteState, TransportCommand,
};
use reborn_core::Screen;
use reborn_platform::plex::{self, account, Client, CompanionClient, Credentials, Reach};
use reborn_platform::subsonic::redact;
use std::path::Path;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

const POLL_INTERVAL: Duration = Duration::from_secs(3);
/// Least time between two connection probes that found nothing.
const REPROBE_GAP: Duration = Duration::from_secs(30);

enum Job {
    Browse {
        client: Client,
        read: PlexRead,
    },
    Cast {
        client: Client,
        target: CompanionClient,
        item_id: String,
        start_ms: u64,
    },
    Command {
        client: Client,
        target: CompanionClient,
        command: TransportCommand,
        paused: bool,
    },
    Poll {
        client: Client,
        target: CompanionClient,
    },
    ReportProgress {
        client: Client,
        item_id: String,
        time_ms: u64,
        duration_ms: u64,
        paused: bool,
    },
    /// Find the connection that answers (local, then remote, then relay).
    Probe {
        creds: Box<Credentials>,
        generation: u64,
    },
    Users {
        creds: Box<Credentials>,
    },
    /// The PIN is used for this one request and dropped with the job.
    Switch {
        creds: Box<Credentials>,
        uuid: String,
        pin: Option<String>,
    },
}

enum Reply {
    List(PlexRead, Result<Vec<MediaItem>, String>),
    Item(String, Result<MediaItem, String>),
    Clients(Result<Vec<CompanionClient>, String>),
    CastDone(Result<(), String>),
    /// State of one companion client. `polled` is true for a `Job::Poll` reply, which ends the
    /// outstanding poll.
    Poll {
        target_id: String,
        remote: Option<RemoteState>,
        polled: bool,
    },
    Probed {
        generation: u64,
        chosen: Option<(String, Reach)>,
    },
    Users(Result<Vec<PlexHomeUser>, String>),
    Switched(Result<Box<Credentials>, String>),
}

pub(crate) struct Plex {
    creds: Option<Credentials>,
    client: Option<Client>,
    companions: Vec<CompanionClient>,
    jobs: Sender<Job>,
    replies: Receiver<Reply>,
    last_poll: Instant,
    /// A `Job::Poll` is queued or running; at most one at a time.
    poll_inflight: bool,
    /// Bumped whenever the credentials change, so an older probe's answer is dropped.
    generation: u64,
    probing: bool,
    /// The connection must be chosen again (new sign-in, network change, failed read).
    probe_stale: bool,
    last_probe: Option<Instant>,
    /// The Wi-Fi state the last probe ran under.
    last_network: String,
    pub(crate) plezy: crate::plezy::Plezy,
}

impl Plex {
    pub(crate) fn load(root: &Path) -> Self {
        let creds = plex::load_credentials(root);
        let client = creds
            .as_ref()
            .and_then(|c| Client::from_credentials(c).ok());
        let (jobs_tx, jobs_rx) = channel::<Job>();
        let (replies_tx, replies) = channel::<Reply>();
        let _ = std::thread::Builder::new()
            .name("plex".into())
            .spawn(move || worker_loop(jobs_rx, replies_tx));
        Self {
            creds,
            client,
            companions: Vec::new(),
            jobs: jobs_tx,
            replies,
            last_poll: Instant::now(),
            poll_inflight: false,
            generation: 0,
            probing: false,
            probe_stale: true,
            last_probe: None,
            last_network: String::new(),
            plezy: crate::plezy::Plezy::load(root),
        }
    }

    /// The signed-in server client, for the cast video player's work.
    pub(crate) fn client(&self) -> Option<Client> {
        self.client.clone()
    }

    fn companion(&self, id: &str) -> Option<CompanionClient> {
        self.companions.iter().find(|c| c.target.id == id).cloned()
    }
}

fn worker_loop(jobs: Receiver<Job>, replies: Sender<Reply>) {
    while let Ok(job) = jobs.recv() {
        let reply = match job {
            Job::Browse { client, read } => match &read {
                PlexRead::ContinueWatching => Reply::List(
                    read,
                    client
                        .continue_watching()
                        .map_err(|e| redact(&e.to_string())),
                ),
                PlexRead::Libraries => {
                    Reply::List(read, client.libraries().map_err(|e| redact(&e.to_string())))
                }
                PlexRead::Library(id) => Reply::List(
                    read.clone(),
                    client.library_items(id).map_err(|e| redact(&e.to_string())),
                ),
                PlexRead::Children(id) => Reply::List(
                    read.clone(),
                    client.children(id).map_err(|e| redact(&e.to_string())),
                ),
                PlexRead::Search(q) => Reply::List(
                    read.clone(),
                    client.search(q).map_err(|e| redact(&e.to_string())),
                ),
                PlexRead::SearchIn { library, query } => Reply::List(
                    read.clone(),
                    client
                        .search_in(query, Some(library))
                        .map_err(|e| redact(&e.to_string())),
                ),
                PlexRead::Item(id) => Reply::Item(
                    id.clone(),
                    client.item(id).map_err(|e| redact(&e.to_string())),
                ),
                PlexRead::Clients => Reply::Clients(
                    client
                        .discover_clients()
                        .map_err(|e| redact(&e.to_string())),
                ),
                PlexRead::Root => continue,
            },
            Job::Cast {
                client,
                target,
                item_id,
                start_ms,
            } => Reply::CastDone(
                client
                    .play_on_client(&target, &item_id, start_ms)
                    .map_err(|e| redact(&e.to_string())),
            ),
            Job::Command {
                client,
                target,
                command,
                paused,
            } => {
                if let Err(e) = client.send_command(&target, &command, paused) {
                    Reply::CastDone(Err(redact(&e.to_string())))
                } else {
                    Reply::Poll {
                        target_id: target.target.id.clone(),
                        remote: client.poll_client(&target).ok(),
                        polled: false,
                    }
                }
            }
            Job::Poll { client, target } => Reply::Poll {
                remote: client.poll_client(&target).ok(),
                target_id: target.target.id,
                polled: true,
            },
            Job::ReportProgress {
                client,
                item_id,
                time_ms,
                duration_ms,
                paused,
            } => {
                let _ = client.report_progress(&item_id, time_ms, duration_ms, paused);
                continue;
            }
            Job::Probe { creds, generation } => Reply::Probed {
                generation,
                chosen: plex::probe(&creds, "curl"),
            },
            Job::Users { creds } => Reply::Users(
                account::home_users("curl", creds.account_token())
                    .map_err(|e| redact(&e.to_string())),
            ),
            Job::Switch { creds, uuid, pin } => Reply::Switched(
                account::switch_user(&creds, &uuid, pin.as_deref(), "curl")
                    .map(Box::new)
                    .map_err(|e| match e {
                        plex::Error::SignInRequired => "Wrong PIN or no access".to_owned(),
                        other => redact(&other.to_string()),
                    }),
            ),
        };
        if replies.send(reply).is_err() {
            break;
        }
    }
}

impl Runtime {
    pub(crate) fn plex_init_ui(&mut self) {
        self.plex_show_account();
    }

    /// The signed-in state, server, user and connection kind on the Plex pages.
    fn plex_show_account(&mut self) {
        let ui = &mut self.ui.plex;
        ui.signed_in = self.plex.client.is_some();
        let creds = self.plex.creds.as_ref();
        ui.server_name = creds.map(|c| c.server_name.clone()).unwrap_or_default();
        ui.user_title = creds.map(|c| c.user_title.clone()).unwrap_or_default();
        ui.user_uuid = creds.map(|c| c.user_uuid.clone()).unwrap_or_default();
        ui.reach = match self.plex.client.as_ref().map(Client::reach) {
            _ if self.plex.probing => "Checking…".to_owned(),
            Some(Reach::Unknown) if self.plex.last_probe.is_some() => "Unreachable".to_owned(),
            Some(reach) => reach.label().to_owned(),
            None => String::new(),
        };
    }

    /// Use new credentials: a fresh client, cached lists dropped, the connection probed again.
    fn plex_use_credentials(&mut self, creds: Option<Credentials>) {
        self.plex.client = creds
            .as_ref()
            .and_then(|c| Client::from_credentials(c).ok());
        self.plex.creds = creds;
        self.plex.generation += 1;
        self.plex.probing = false;
        self.plex.probe_stale = true;
        self.plex.last_probe = None;
        self.ui.plex.entries.clear();
        self.ui.plex.items.clear();
        self.plex_show_account();
        self.dirty.mark_both();
    }

    /// Web Setup saved a Plex sign-in or user switch.
    pub(crate) fn plex_signed_in_from_web(&mut self) {
        self.plex_use_credentials(plex::load_credentials(&self.root));
        if self.plex.client.is_some() {
            self.ui.flash("Signed in to Plex");
        }
    }

    /// Queue a connection probe when the choice is stale, at most every [`REPROBE_GAP`]
    /// after one that found nothing.
    fn plex_maybe_probe(&mut self) {
        let network = format!("{:?}", self.ui.wifi.status);
        if network != self.plex.last_network {
            self.plex.last_network = network;
            self.plex.probe_stale = true;
            self.plex.last_probe = None;
        }
        let on_plex = matches!(
            self.model.screen,
            Screen::PlexRoot | Screen::PlexList | Screen::PlexItem | Screen::PlexTargets
        );
        let waited = self
            .plex
            .last_probe
            .is_none_or(|t| t.elapsed() >= REPROBE_GAP);
        if !on_plex || self.plex.probing || !self.plex.probe_stale || !waited {
            return;
        }
        let Some(creds) = self.plex.creds.clone() else {
            return;
        };
        self.plex.probing = true;
        self.plex.last_probe = Some(Instant::now());
        let generation = self.plex.generation;
        let creds = Box::new(creds);
        let _ = self.plex.jobs.send(Job::Probe { creds, generation });
        self.plex_show_account();
        self.dirty.mark_render();
    }

    fn plex_probed(&mut self, generation: u64, chosen: Option<(String, Reach)>) {
        if generation != self.plex.generation {
            return;
        }
        self.plex.probing = false;
        self.plex.probe_stale = chosen.is_none();
        // Nothing answered: the client keeps trying every address in order, and the probe
        // runs again after `REPROBE_GAP`.
        let fresh = self
            .plex
            .creds
            .as_ref()
            .and_then(|c| Client::from_credentials(c).ok());
        self.plex.client = match (fresh, chosen) {
            (Some(client), Some((base, reach))) => Some(client.with_base(&base, reach)),
            (fresh, _) => fresh,
        };
        self.plex_show_account();
    }

    pub(crate) fn plex_import(&mut self, root: &Path) {
        match plex::import_if_present(root, &self.root, "curl") {
            Ok(Some(creds)) => {
                self.plex_use_credentials(Some(creds));
                self.ui.flash("Signed in to Plex");
            }
            Ok(None) => {}
            Err(e) => {
                self.ui
                    .flash(format!("Plex sign-in failed: {}", redact(&e.to_string())));
                self.dirty.mark_render();
            }
        }
    }

    pub(crate) fn plex_request(&mut self, req: PlexRequest) -> Result<(), String> {
        match req {
            PlexRequest::Forget => {
                plex::delete_credentials(&self.root);
                self.plex_use_credentials(None);
                return Ok(());
            }
            PlexRequest::Reprobe => {
                self.plex.probe_stale = true;
                self.plex.last_probe = None;
                self.plex_maybe_probe();
            }
            PlexRequest::Users => {
                let Some(creds) = self.plex.creds.clone() else {
                    self.ui.flash("Sign in to Plex first");
                    return Ok(());
                };
                let creds = Box::new(creds);
                let _ = self.plex.jobs.send(Job::Users { creds });
            }
            PlexRequest::SwitchUser { uuid, pin } => {
                let Some(creds) = self.plex.creds.clone() else {
                    return Ok(());
                };
                let creds = Box::new(creds);
                let pin = pin.map(|p| p.0);
                let _ = self.plex.jobs.send(Job::Switch { creds, uuid, pin });
                self.ui.flash("Switching Plex user…");
            }
            PlexRequest::Browse(read) => {
                let Some(client) = self.plex.client.clone() else {
                    self.ui.flash("Sign in to Plex first");
                    return Ok(());
                };
                let _ = self.plex.jobs.send(Job::Browse { client, read });
            }
            PlexRequest::Cast {
                item_id,
                target_id,
                start_ms,
            } => {
                let Some(client) = self.plex.client.clone() else {
                    return Ok(());
                };
                if target_id.starts_with("cc:") || target_id.starts_with("ap:") {
                    let service = reborn_core::video_player::VideoService::Plex;
                    self.video_cast_start(service, &target_id, &item_id, start_ms);
                    return Ok(());
                }
                let Some(target) = self.plex.companion(&target_id) else {
                    self.ui.flash("Plex target is no longer available");
                    return Ok(());
                };
                let _ = self.plex.jobs.send(Job::Cast {
                    client,
                    target,
                    item_id,
                    start_ms,
                });
            }
            PlexRequest::Command { target_id, command } => {
                if target_id.starts_with("cc:") || target_id.starts_with("ap:") {
                    self.video_cast_command(&target_id, &command);
                    return Ok(());
                }
                let (Some(client), Some(target)) =
                    (self.plex.client.clone(), self.plex.companion(&target_id))
                else {
                    return Ok(());
                };
                let _ = self.plex.jobs.send(Job::Command {
                    client,
                    target,
                    command,
                    paused: self.ui.plex.remote.paused,
                });
            }
            PlexRequest::Plezy(req) => self.plezy_request(req),
            PlexRequest::PollClient(target_id) => {
                let (Some(client), Some(target)) =
                    (self.plex.client.clone(), self.plex.companion(&target_id))
                else {
                    return Ok(());
                };
                if !self.plex.poll_inflight {
                    self.plex.poll_inflight = true;
                    let _ = self.plex.jobs.send(Job::Poll { client, target });
                }
            }
        }
        Ok(())
    }

    pub(crate) fn plex_report_progress(
        &self,
        item_id: &str,
        time_ms: u64,
        duration_ms: u64,
        paused: bool,
    ) {
        if let Some(client) = self.plex.client.clone() {
            let _ = self.plex.jobs.send(Job::ReportProgress {
                client,
                item_id: item_id.to_owned(),
                time_ms,
                duration_ms,
                paused,
            });
        }
    }

    pub(crate) fn plex_tick(&mut self) {
        self.plezy_tick();
        self.plex_maybe_probe();
        while let Ok(reply) = self.plex.replies.try_recv() {
            match reply {
                Reply::List(read, res) => {
                    if res.is_err() {
                        // The address in use may be gone (left home): choose again.
                        self.plex.probe_stale = true;
                    }
                    self.ui.plex.apply_list(&read, res);
                }
                Reply::Probed { generation, chosen } => self.plex_probed(generation, chosen),
                Reply::Users(res) => self.ui.plex.apply_users(res),
                Reply::Switched(Ok(creds)) => {
                    if let Err(e) = plex::save_credentials(&self.root, &creds) {
                        self.ui.flash(redact(&e.to_string()));
                    }
                    let name = creds.user_title.clone();
                    let refresh = Box::new((*creds).clone());
                    self.plex_use_credentials(Some(*creds));
                    self.ui.plex.users = Some(reborn_ui::navidrome_browse::Load::Loading);
                    let _ = self.plex.jobs.send(Job::Users { creds: refresh });
                    self.ui.flash(format!("Watching as {name}"));
                }
                Reply::Switched(Err(why)) => self.ui.flash(why),
                Reply::Item(id, res) => self.ui.plex.apply_item(&id, res),
                Reply::Clients(Ok(list)) => {
                    let mut targets: Vec<CastTarget> = list
                        .iter()
                        .map(|c| {
                            let mut target = c.target.clone();
                            if !c.confirmed {
                                target.client = format!("{} (not on server)", target.client);
                            }
                            target
                        })
                        .collect();
                    targets.extend(self.chromecast_cast_targets());
                    targets.extend(self.airplay_cast_targets());
                    self.plex.companions = list;
                    self.ui.plex.apply_clients(Ok(targets));
                }
                Reply::Clients(Err(why)) => {
                    let mut extra = self.chromecast_cast_targets();
                    extra.extend(self.airplay_cast_targets());
                    if extra.is_empty() {
                        self.ui.plex.apply_clients(Err(why));
                    } else {
                        self.ui.plex.apply_clients(Ok(extra));
                    }
                }
                Reply::CastDone(Err(why)) => self.ui.flash(why),
                Reply::CastDone(Ok(())) => {}
                Reply::Poll {
                    target_id,
                    remote,
                    polled,
                } => {
                    if polled {
                        self.plex.poll_inflight = false;
                    }
                    if target_id != self.ui.plex.remote.target_id {
                        continue;
                    }
                    let Some(mut remote) = remote else {
                        continue;
                    };
                    if remote.title.is_empty() {
                        remote.title = self.ui.plex.remote.title.clone();
                        remote.subtitle = self.ui.plex.remote.subtitle.clone();
                    }
                    self.ui.plex.remote = remote;
                }
            }
            self.dirty.mark_both();
        }
        if self.model.screen == Screen::PlexRemote
            && self.ui.plex.remote.active
            && self.plex.last_poll.elapsed() >= POLL_INTERVAL
        {
            self.plex.last_poll = Instant::now();
            if let (Some(client), Some(target)) = (
                self.plex.client.clone(),
                self.plex.companion(&self.ui.plex.remote.target_id),
            ) {
                if !self.plex.poll_inflight {
                    self.plex.poll_inflight = true;
                    let _ = self.plex.jobs.send(Job::Poll { client, target });
                }
            }
        }
    }
}
