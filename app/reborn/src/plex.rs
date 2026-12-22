//! Plex Companion background worker, `Plex.json` import, and 3-second polling. Owns the
//! Plezy Remote worker handle (`crate::plezy`).

use crate::Runtime;
use reborn_core::video_cast::{
    CastTarget, MediaItem, PlexHomeUser, PlexRead, PlexRequest, RemoteState, TransportCommand,
};
use reborn_core::Screen;
use reborn_platform::plex::{self, account, Client, CompanionClient, Credentials, Reach};
use reborn_platform::subsonic::redact;
use std::collections::HashMap;
use std::path::Path;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

mod watching;

const POLL_INTERVAL: Duration = Duration::from_secs(3);
/// Least time between two connection probes that found nothing.
const REPROBE_GAP: Duration = Duration::from_secs(30);

enum Job {
    /// `scope`: the other server the read is on, whose ids the answer carries.
    Browse {
        client: Client,
        read: PlexRead,
        scope: Option<String>,
    },
    /// The account's servers other than `home`.
    Servers {
        account_token: String,
        home: String,
    },
    /// Probe another server's connections, then list its libraries.
    OpenServer {
        creds: Box<Credentials>,
    },
    Cast {
        revision: u64,
        client: Client,
        target: CompanionClient,
        item_id: String,
        start_ms: u64,
    },
    Command {
        revision: u64,
        client: Client,
        target: CompanionClient,
        command: TransportCommand,
        paused: bool,
    },
    Poll {
        revision: u64,
        client: Client,
        target: CompanionClient,
    },
    ReportProgress {
        client: Client,
        item_id: String,
        report: plex::PlaybackReport,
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
    /// One page of a library section and the section's total size.
    Page(PlexRead, Result<(Vec<MediaItem>, Option<usize>), String>),
    Item(String, Result<MediaItem, String>),
    Clients(Result<Vec<CompanionClient>, String>),
    CastDone(u64, Result<(), String>),
    CommandFailed(u64, String, String),
    /// State of one companion client. `polled` is true for a `Job::Poll` reply, which ends the
    /// outstanding poll.
    Poll {
        revision: u64,
        target_id: String,
        remote: Option<RemoteState>,
        polled: bool,
    },
    Probed {
        generation: u64,
        chosen: Option<(String, Reach)>,
    },
    Users(Result<Vec<PlexHomeUser>, String>),
    Servers(Result<Vec<account::Server>, String>),
    /// Another server answered (or not): its client and libraries.
    Opened {
        machine: String,
        client: Option<Client>,
        libraries: Result<Vec<MediaItem>, String>,
    },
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
    watching: watching::Watching,
    /// The connection must be chosen again (new sign-in, network change, failed read).
    probe_stale: bool,
    last_probe: Option<Instant>,
    /// The Wi-Fi state the last probe ran under.
    last_network: Option<String>,
    pub(crate) plezy: crate::plezy::Plezy,
    /// The account's other servers, as the Servers list last read them.
    others: Vec<account::Server>,
    /// Clients for other servers once opened, by machine id.
    other_clients: HashMap<String, Client>,
}

impl Plex {
    fn worker() -> (Sender<Job>, Receiver<Reply>) {
        let (jobs_tx, jobs_rx) = channel::<Job>();
        let (replies_tx, replies) = channel::<Reply>();
        let _ = std::thread::Builder::new()
            .name("plex".into())
            .spawn(move || worker_loop(jobs_rx, replies_tx));
        (jobs_tx, replies)
    }

    pub(crate) fn load(root: &Path) -> Self {
        let creds = plex::load_credentials(root);
        let client = creds
            .as_ref()
            .and_then(|c| Client::from_credentials(c).ok());
        let (jobs_tx, replies) = Self::worker();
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
            watching: Default::default(),
            probe_stale: true,
            last_probe: None,
            last_network: None,
            plezy: crate::plezy::Plezy::load(root),
            others: Vec::new(),
            other_clients: HashMap::new(),
        }
    }

    /// The client for an item id and the server's own id: another server's for a scoped id
    /// (`plex::scoped_id`), otherwise the signed-in server's.
    pub(crate) fn client_for(&self, id: &str) -> Option<(Client, String)> {
        match plex::split_scoped(id) {
            (Some(machine), bare) => self
                .other_clients
                .get(machine)
                .map(|c| (c.clone(), bare.to_owned())),
            (None, bare) => self.client.clone().map(|c| (c, bare.to_owned())),
        }
    }

    fn companion(&self, id: &str) -> Option<CompanionClient> {
        self.companions.iter().find(|c| c.target.id == id).cloned()
    }
}

fn worker_loop(jobs: Receiver<Job>, replies: Sender<Reply>) {
    while let Ok(job) = jobs.recv() {
        let reply = match job {
            Job::Browse {
                client,
                read,
                scope,
            } => match browse(&client, read, scope.as_deref()) {
                Some(reply) => reply,
                None => continue,
            },
            Job::Servers {
                account_token,
                home,
            } => Reply::Servers(
                account::servers("curl", &account_token)
                    .map(|list| {
                        list.into_iter()
                            .filter(|s| s.machine_id != home && account::valid_uuid(&s.machine_id))
                            .collect()
                    })
                    .map_err(|e| redact(&e.to_string())),
            ),
            Job::OpenServer { creds } => open_server(&creds),
            Job::Cast {
                revision,
                client,
                target,
                item_id,
                start_ms,
            } => Reply::CastDone(
                revision,
                client
                    .play_on_client(&target, &item_id, start_ms)
                    .map_err(|e| redact(&e.to_string())),
            ),
            Job::Command {
                revision,
                client,
                target,
                command,
                paused,
            } => {
                if let Err(e) = client.send_command(&target, &command, paused) {
                    Reply::CommandFailed(revision, target.target.id, redact(&e.to_string()))
                } else {
                    Reply::Poll {
                        revision,
                        target_id: target.target.id.clone(),
                        remote: client.poll_client(&target).ok(),
                        polled: false,
                    }
                }
            }
            Job::Poll {
                revision,
                client,
                target,
            } => Reply::Poll {
                revision,
                remote: client.poll_client(&target).ok(),
                target_id: target.target.id,
                polled: true,
            },
            Job::ReportProgress {
                client,
                item_id,
                report,
            } => {
                let _ = client.report_playback(&item_id, &report);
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

/// One read on a server; `scope` names another server, whose ids the answer then carries.
fn browse(client: &Client, read: PlexRead, scope: Option<&str>) -> Option<Reply> {
    let bare = |id: &str| plex::split_scoped(id).1.to_owned();
    let list = |res: Result<Vec<MediaItem>, plex::Error>| {
        res.map(|items| match scope {
            Some(machine) => items.into_iter().map(|i| scoped(machine, i)).collect(),
            None => items,
        })
        .map_err(|e| redact(&e.to_string()))
    };
    Some(match &read {
        PlexRead::ContinueWatching => return None, // Handled by watching::Watching.
        PlexRead::Libraries => Reply::List(read, list(client.libraries())),
        PlexRead::Library(id) => page(client, scope, &bare(id), 0, read),
        PlexRead::LibraryPage { library, start } => {
            page(client, scope, &bare(library), *start, read)
        }
        PlexRead::Children(id) => {
            let res = list(client.children(&bare(id)));
            Reply::List(read, res)
        }
        PlexRead::Search(q) => {
            let res = list(client.search(q));
            Reply::List(read, res)
        }
        PlexRead::SearchIn { library, query } => {
            let res = list(client.search_in(query, Some(&bare(library))));
            Reply::List(read, res)
        }
        PlexRead::Recent(kind) => {
            let res = list(client.recent(*kind));
            Reply::List(read, res)
        }
        PlexRead::Item(id) => {
            let res = client
                .item(&bare(id))
                .map(|i| match scope {
                    Some(machine) => scoped(machine, i),
                    None => i,
                })
                .map_err(|e| redact(&e.to_string()));
            Reply::Item(id.clone(), res)
        }
        PlexRead::Clients => Reply::Clients(
            client
                .discover_clients()
                .map_err(|e| redact(&e.to_string())),
        ),
        PlexRead::Root | PlexRead::Servers | PlexRead::ServerLibraries(_) => return None,
    })
}

/// One page of a library section; items of another server carry its id.
fn page(
    client: &Client,
    scope: Option<&str>,
    section: &str,
    start: usize,
    read: PlexRead,
) -> Reply {
    let res = client
        .library_page(section, start, plex::PAGE_SIZE)
        .map(|(items, total)| match scope {
            Some(machine) => (
                items.into_iter().map(|i| scoped(machine, i)).collect(),
                total,
            ),
            None => (items, total),
        })
        .map_err(|e| redact(&e.to_string()));
    Reply::Page(read, res)
}

/// An item of another server: its id carries the server.
fn scoped(machine: &str, mut item: MediaItem) -> MediaItem {
    item.id = plex::scoped_id(machine, &item.id);
    item
}

/// Probe another server's connections and list its libraries.
fn open_server(creds: &Credentials) -> Reply {
    let machine = creds.machine_id.clone();
    let client = Client::from_credentials(creds)
        .ok()
        .map(|c| match plex::probe(creds, "curl") {
            Some((base, reach)) => c.with_base(&base, reach),
            None => c,
        });
    let libraries = match &client {
        Some(c) => c
            .libraries()
            .map(|items| items.into_iter().map(|i| scoped(&machine, i)).collect())
            .map_err(|e| redact(&e.to_string())),
        None => Err("This server has no address".to_owned()),
    };
    Reply::Opened {
        machine,
        client,
        libraries,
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
        ui.poster_scope = creds.map_or(0, |c| {
            let server = if c.machine_id.is_empty() {
                &c.url
            } else {
                &c.machine_id
            };
            reborn_core::logo_key(&format!("plex:{server}\u{1f}{}", c.user_uuid))
        });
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
        if self.plex.creds.as_ref().map(|c| (&c.machine_id, &c.token))
            != creds.as_ref().map(|c| (&c.machine_id, &c.token))
            && self.ui.cast_video.active
            && self.ui.cast_video.service == reborn_core::video_player::VideoService::Plex
        {
            // Close out the old profile's timeline before changing the report destination.
            self.video_request(reborn_core::video_player::VideoCommand::Stop);
        }
        self.invalidate_artwork();
        // A late list or opened server from the old profile must not repopulate the new one.
        (self.plex.jobs, self.plex.replies) = Plex::worker();
        self.plex.watching = Default::default();
        self.plex.poll_inflight = false;
        self.plex.companions.clear();
        self.plex.client = creds
            .as_ref()
            .and_then(|c| Client::from_credentials(c).ok());
        self.plex.creds = creds;
        self.plex.generation += 1;
        self.plex.probing = false;
        self.plex.probe_stale = true;
        self.plex.last_probe = None;
        self.plex.others.clear();
        self.plex.other_clients.clear();
        self.ui.plex.pages = Default::default();
        self.ui.plex.targets = reborn_ui::navidrome_browse::Load::Loading;
        self.ui.plex.users = None;
        self.ui.plex.entries.clear();
        self.ui.plex.continue_stale = false;
        self.ui.plex.items.clear();
        self.ui
            .media_info
            .details
            .retain(|k, _| !k.starts_with("px:"));
        self.plex_show_account();
        self.dirty.mark_both();
    }

    /// Web Setup changed the addresses or headers: a fresh client, the connection probed again.
    pub(crate) fn plex_reload_net(&mut self) {
        self.plex_use_credentials(plex::load_credentials(&self.root));
    }

    /// Web Setup saved a Plex sign-in or user switch.
    pub(crate) fn plex_signed_in_from_web(&mut self) {
        self.cancel_service_import(reborn_core::NetService::Plex);
        self.plex_use_credentials(plex::load_credentials(&self.root));
        if self.plex.client.is_some() {
            self.ui.flash("Signed in to Plex");
        }
    }

    /// Queue a connection probe when the choice is stale, at most every [`REPROBE_GAP`]
    /// after one that found nothing.
    fn plex_maybe_probe(&mut self) {
        let network = self.ui.wifi.status.network().filter(|_| self.ui.online());
        if network != self.plex.last_network.as_deref() {
            self.plex.last_network = network.map(str::to_owned);
            self.plex.generation += 1;
            self.plex.probing = false;
            self.plex.watching = Default::default();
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
        if !on_plex
            || !self.ui.online()
            || self.model.screen_off
            || self.plex.probing
            || !self.plex.probe_stale
            || !waited
        {
            return;
        }
        let Some(creds) = self.plex.creds.clone() else {
            return;
        };
        self.plex.probing = true;
        self.plex.last_probe = Some(Instant::now());
        let generation = self.plex.generation;
        let creds = Box::new(creds);
        if self
            .plex
            .jobs
            .send(Job::Probe { creds, generation })
            .is_err()
        {
            self.plex.probing = false;
        }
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
        // Keep the choice as `url`, so the next start tries it first.
        if let (Some(creds), Some((base, _))) = (self.plex.creds.as_mut(), chosen.as_ref()) {
            if creds.url != *base {
                creds.url = base.clone();
                let _ = plex::save_credentials(&self.root, creds);
            }
        }
        self.plex.client = match (fresh, chosen) {
            (Some(client), Some((base, reach))) => Some(client.with_base(&base, reach)),
            (fresh, _) => fresh,
        };
        self.plex_show_account();
    }

    pub(crate) fn plex_import(&mut self, root: &Path) {
        self.queue_service_import(reborn_core::NetService::Plex, plex::find_import_file(root));
    }

    pub(crate) fn plex_request(&mut self, req: PlexRequest) -> Result<(), String> {
        match req {
            PlexRequest::Forget => {
                self.cancel_service_import(reborn_core::NetService::Plex);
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
            PlexRequest::Browse(PlexRead::ContinueWatching) => self.plex.watching.requested = true,
            PlexRequest::Browse(read) => self.plex_browse(read),
            PlexRequest::Cast {
                item_id,
                target_id,
                start_ms,
            } => {
                let Some((client, bare_id)) = self.plex.client_for(&item_id) else {
                    self.ui.flash("Open that server again");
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
                self.stop_other_casts_for(crate::video_cast::CastOwner::Plex, Some(&target_id));
                self.watch.new_video();
                let _ = self.plex.jobs.send(Job::Cast {
                    revision: self.watch.video_revision,
                    client,
                    target,
                    item_id: bare_id,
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
                self.watch
                    .command(&target_id, &command, self.ui.plex.remote.paused);
                let _ = self.plex.jobs.send(Job::Command {
                    revision: self.watch.video_revision,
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
                    let _ = self.plex.jobs.send(Job::Poll {
                        revision: self.watch.video_revision,
                        client,
                        target,
                    });
                }
            }
        }
        Ok(())
    }

    /// A read on the signed-in server, or on another server for an id that names one.
    fn plex_browse(&mut self, read: PlexRead) {
        match &read {
            PlexRead::Servers => {
                let Some(creds) = self.plex.creds.as_ref() else {
                    self.ui.flash("Sign in to Plex first");
                    return;
                };
                let account_token = creds.resources_token().to_owned();
                let home = creds.machine_id.clone();
                let _ = self.plex.jobs.send(Job::Servers {
                    account_token,
                    home,
                });
                return;
            }
            PlexRead::ServerLibraries(machine) => {
                let (Some(creds), Some(server)) = (
                    self.plex.creds.as_ref(),
                    self.plex.others.iter().find(|s| s.machine_id == *machine),
                ) else {
                    let why = "Open Servers again".to_owned();
                    self.ui.plex.apply_list(&read, Err(why));
                    return;
                };
                let creds = account::credentials_for(server, creds.resources_token(), None);
                let creds = Box::new(creds);
                let _ = self.plex.jobs.send(Job::OpenServer { creds });
                return;
            }
            _ => {}
        }
        let id = match &read {
            PlexRead::Library(id) | PlexRead::Children(id) | PlexRead::Item(id) => id.as_str(),
            PlexRead::LibraryPage { library, .. } | PlexRead::SearchIn { library, .. } => {
                library.as_str()
            }
            _ => "",
        };
        let scope = plex::split_scoped(id).0.map(str::to_owned);
        let Some((client, _)) = self.plex.client_for(id) else {
            let why = if scope.is_some() {
                "Open that server again"
            } else {
                "Sign in to Plex first"
            };
            self.ui.flash(why);
            match read {
                PlexRead::Item(id) => self.ui.plex.apply_item(&id, Err(why.to_owned())),
                read @ PlexRead::LibraryPage { .. } => {
                    self.ui.plex.apply_page(&read, Err(why.to_owned()))
                }
                read => self.ui.plex.apply_list(&read, Err(why.to_owned())),
            }
            return;
        };
        let _ = self.plex.jobs.send(Job::Browse {
            client,
            read,
            scope,
        });
    }

    /// The Servers list arrived: kept for opening, shown as rows.
    fn plex_servers(&mut self, res: Result<Vec<account::Server>, String>) {
        let rows = res.map(|mut list| {
            // The list comes from the active profile. A saved selection never grants access.
            if let Some(creds) = &self.plex.creds {
                if !creds.selected_servers.is_empty() {
                    list.retain(|s| creds.selected_servers.contains(&s.machine_id));
                }
            }
            let rows = list
                .iter()
                .map(|s| MediaItem {
                    id: s.machine_id.clone(),
                    title: s.name.clone(),
                    subtitle: if s.owned { "Owned" } else { "Shared" }.to_owned(),
                    ..MediaItem::default()
                })
                .collect();
            self.plex.others = list;
            rows
        });
        self.ui.plex.apply_list(&PlexRead::Servers, rows);
    }

    pub(crate) fn plex_report_progress(&self, item_id: &str, report: plex::PlaybackReport) {
        if let Some((client, item_id)) = self.plex.client_for(item_id) {
            self.plex.watching.invalidate();
            let _ = self.plex.jobs.send(Job::ReportProgress {
                client,
                item_id,
                report,
            });
        }
    }

    pub(crate) fn plex_tick(&mut self) {
        self.plezy_tick();
        self.plex_maybe_probe();
        if let Some(read) = self.ui.plex.next_page(&self.model) {
            self.plex_browse(read);
        }
        while let Ok(reply) = self.plex.replies.try_recv() {
            match reply {
                Reply::List(read, res) => {
                    if res.is_err() {
                        // The address in use may be gone (left home): choose again.
                        self.plex.probe_stale = true;
                    }
                    self.ui.plex.apply_list(&read, res);
                }
                Reply::Page(read, res) => {
                    if res.is_err() {
                        self.plex.probe_stale = true;
                    }
                    self.ui.plex.apply_page(&read, res);
                }
                Reply::Probed { generation, chosen } => self.plex_probed(generation, chosen),
                Reply::Users(res) => self.ui.plex.apply_users(res),
                Reply::Servers(res) => self.plex_servers(res),
                Reply::Opened {
                    machine,
                    client,
                    libraries,
                } => {
                    if let Some(client) = client {
                        self.plex.other_clients.insert(machine.clone(), client);
                    }
                    let read = PlexRead::ServerLibraries(machine);
                    self.ui.plex.apply_list(&read, libraries);
                }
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
                Reply::CommandFailed(revision, id, why) => {
                    if revision != self.watch.video_revision {
                        continue;
                    }
                    self.watch.finish_pause(&id, revision);
                    self.ui.flash(why);
                }
                Reply::CastDone(revision, _) if revision != self.watch.video_revision => continue,
                Reply::CastDone(_, Err(why)) => self.ui.flash(why),
                Reply::CastDone(_, Ok(())) => self.plex.watching.invalidate(),
                Reply::Poll {
                    revision,
                    target_id,
                    remote,
                    polled,
                } => {
                    if polled {
                        self.plex.poll_inflight = false;
                    }
                    if revision != self.watch.video_revision
                        || target_id != self.ui.plex.remote.target_id
                        || !self.ui.plex.remote.active
                    {
                        continue;
                    }
                    if let Some(state) = &remote {
                        if state.active && !self.watch.accept(&target_id, state.paused) {
                            continue;
                        }
                        if state.active && !state.paused {
                            self.watch
                                .video
                                .position(state.position_ticks / 10_000, Instant::now());
                        }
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
        self.plex_watch_tick();
        if crate::playback_watch::poll_due(
            &self.ui.plex.remote,
            self.model.screen == Screen::PlexRemote && !self.model.screen_off,
            self.plex.last_poll.elapsed(),
            POLL_INTERVAL,
        ) {
            self.plex.last_poll = Instant::now();
            if let (Some(client), Some(target)) = (
                self.plex.client.clone(),
                self.plex.companion(&self.ui.plex.remote.target_id),
            ) {
                if !self.plex.poll_inflight {
                    self.plex.poll_inflight = true;
                    let _ = self.plex.jobs.send(Job::Poll {
                        revision: self.watch.video_revision,
                        client,
                        target,
                    });
                }
            }
        }
    }

    pub(crate) fn plex_stop_remote(&self, target_id: &str) {
        if let (Some(client), Some(target)) =
            (self.plex.client.clone(), self.plex.companion(target_id))
        {
            let _ = self.plex.jobs.send(Job::Command {
                revision: self.watch.video_revision,
                client,
                target,
                command: reborn_core::video_cast::TransportCommand::Stop,
                paused: self.ui.plex.remote.paused,
            });
        }
    }
}
