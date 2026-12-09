//! Plex & Plezy Companion background worker, `Plex.json` import, and 3-second polling.

use crate::Runtime;
use reborn_core::video_cast::{
    CastTarget, MediaItem, PlexRead, PlexRequest, RemoteState, TransportCommand,
};
use reborn_core::Screen;
use reborn_platform::plex::{self, Client, CompanionClient, Credentials};
use reborn_platform::subsonic::redact;
use std::path::Path;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

const POLL_INTERVAL: Duration = Duration::from_secs(3);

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
        }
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
        };
        if replies.send(reply).is_err() {
            break;
        }
    }
}

impl Runtime {
    pub(crate) fn plex_init_ui(&mut self) {
        self.ui.plex.signed_in = self.plex.client.is_some();
    }

    pub(crate) fn plex_import(&mut self, root: &Path) {
        match plex::import_if_present(root, &self.root, "curl") {
            Ok(Some(creds)) => {
                self.plex.client = Client::from_credentials(&creds).ok();
                self.plex.creds = Some(creds);
                self.ui.plex.signed_in = self.plex.client.is_some();
                self.ui.flash("Signed in to Plex");
                self.dirty.mark_both();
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
                self.plex.creds = None;
                self.plex.client = None;
                self.ui.plex.signed_in = false;
                self.dirty.mark_both();
                return Ok(());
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
                    let (url, ctype, thumb) = client.cast_urls(&item_id);
                    let (title, subtitle, dur) = match self.ui.plex.items.get(&item_id) {
                        Some(reborn_ui::navidrome_browse::Load::Ready(it)) => (
                            it.title.clone(),
                            it.subtitle.clone(),
                            it.duration_ticks / 10_000,
                        ),
                        _ => (String::new(), String::new(), 0),
                    };
                    let video = crate::video_cast::VideoLoad {
                        url,
                        content_type: ctype,
                        title,
                        subtitle,
                        thumb,
                        start_ms,
                        duration_ms: dur,
                        source: crate::video_cast::VideoSource::Plex {
                            item_id,
                            duration_ms: dur,
                        },
                    };
                    if target_id.starts_with("ap:") {
                        self.video_cast_airplay(&target_id, video);
                    } else {
                        self.video_cast_chromecast(&target_id, video);
                    }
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
        while let Ok(reply) = self.plex.replies.try_recv() {
            match reply {
                Reply::List(read, res) => self.ui.plex.apply_list(&read, res),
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
