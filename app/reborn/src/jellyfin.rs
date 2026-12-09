//! Jellyfin background worker, `Jellyfin.json` import, and 3-second session polling.

use crate::Runtime;
use reborn_core::video_cast::{
    CastTarget, JellyfinRead, JellyfinRequest, MediaItem, RemoteState, TransportCommand,
};
use reborn_core::Screen;
use reborn_platform::jellyfin::{self, Client, Credentials};
use reborn_platform::subsonic::redact;
use std::path::Path;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

const POLL_INTERVAL: Duration = Duration::from_secs(3);

enum Job {
    Browse {
        client: Client,
        read: JellyfinRead,
    },
    Cast {
        client: Client,
        item_id: String,
        target_id: String,
        start_ticks: u64,
    },
    Command {
        client: Client,
        target_id: String,
        command: TransportCommand,
    },
    Poll {
        client: Client,
        target_id: String,
    },
    ReportProgress {
        client: Client,
        item_id: String,
        position_ticks: u64,
        paused: bool,
    },
}

enum Reply {
    List(JellyfinRead, Result<Vec<MediaItem>, String>),
    Item(String, Result<MediaItem, String>),
    Sessions(Result<Vec<CastTarget>, String>, Option<RemoteState>),
    CastDone(Result<(), String>),
    /// State of one session. `polled` is true for a `Job::Poll` reply, which ends the
    /// outstanding poll.
    Poll {
        target_id: String,
        remote: Option<RemoteState>,
        polled: bool,
    },
}

pub(crate) struct Jellyfin {
    creds: Option<Credentials>,
    client: Option<Client>,
    jobs: Sender<Job>,
    replies: Receiver<Reply>,
    last_poll: Instant,
    /// A `Job::Poll` is queued or running; at most one at a time.
    poll_inflight: bool,
}

impl Jellyfin {
    pub(crate) fn load(root: &Path) -> Self {
        let creds = jellyfin::load_credentials(root);
        let client = creds
            .as_ref()
            .and_then(|c| Client::from_credentials(c).ok());
        let (jobs_tx, jobs_rx) = channel::<Job>();
        let (replies_tx, replies) = channel::<Reply>();
        let _ = std::thread::Builder::new()
            .name("jellyfin".into())
            .spawn(move || worker_loop(jobs_rx, replies_tx));
        Self {
            creds,
            client,
            jobs: jobs_tx,
            replies,
            last_poll: Instant::now(),
            poll_inflight: false,
        }
    }
}

fn worker_loop(jobs: Receiver<Job>, replies: Sender<Reply>) {
    while let Ok(job) = jobs.recv() {
        let reply = match job {
            Job::Browse { client, read } => match &read {
                JellyfinRead::ContinueWatching => Reply::List(
                    read,
                    client
                        .continue_watching()
                        .map_err(|e| redact(&e.to_string())),
                ),
                JellyfinRead::Libraries => {
                    Reply::List(read, client.libraries().map_err(|e| redact(&e.to_string())))
                }
                JellyfinRead::Library(id) => Reply::List(
                    read.clone(),
                    client.library_items(id).map_err(|e| redact(&e.to_string())),
                ),
                JellyfinRead::Series(id) => Reply::List(
                    read.clone(),
                    client.seasons(id).map_err(|e| redact(&e.to_string())),
                ),
                JellyfinRead::Season {
                    series_id,
                    season_id,
                } => Reply::List(
                    read.clone(),
                    client
                        .episodes(series_id, season_id)
                        .map_err(|e| redact(&e.to_string())),
                ),
                JellyfinRead::Search(q) => Reply::List(
                    read.clone(),
                    client.search(q).map_err(|e| redact(&e.to_string())),
                ),
                JellyfinRead::Item(id) => Reply::Item(
                    id.clone(),
                    client.item(id).map_err(|e| redact(&e.to_string())),
                ),
                JellyfinRead::Sessions => match client.sessions() {
                    Ok(sessions) => {
                        let active = sessions
                            .iter()
                            .find(|s| s.remote.active)
                            .map(|s| s.remote.clone());
                        let targets = sessions.into_iter().map(|s| s.target).collect();
                        Reply::Sessions(Ok(targets), active)
                    }
                    Err(e) => Reply::Sessions(Err(redact(&e.to_string())), None),
                },
                JellyfinRead::Root => continue,
            },
            Job::Cast {
                client,
                item_id,
                target_id,
                start_ticks,
            } => Reply::CastDone(
                client
                    .play_on_session(&target_id, &item_id, start_ticks)
                    .map_err(|e| redact(&e.to_string())),
            ),
            Job::Command {
                client,
                target_id,
                command,
            } => {
                if let Err(e) = client.send_command(&target_id, &command) {
                    Reply::CastDone(Err(redact(&e.to_string())))
                } else {
                    let remote = client
                        .sessions()
                        .ok()
                        .and_then(|ss| ss.into_iter().find(|s| s.target.id == target_id))
                        .map(|s| s.remote);
                    Reply::Poll {
                        target_id,
                        remote,
                        polled: false,
                    }
                }
            }
            Job::Poll { client, target_id } => {
                let remote = client
                    .sessions()
                    .ok()
                    .and_then(|ss| ss.into_iter().find(|s| s.target.id == target_id))
                    .map(|s| s.remote);
                Reply::Poll {
                    target_id,
                    remote,
                    polled: true,
                }
            }
            Job::ReportProgress {
                client,
                item_id,
                position_ticks,
                paused,
            } => {
                let _ = client.report_progress(&item_id, position_ticks, paused);
                continue;
            }
        };
        if replies.send(reply).is_err() {
            break;
        }
    }
}

impl Runtime {
    pub(crate) fn jellyfin_init_ui(&mut self) {
        self.ui.jf.signed_in = self.jellyfin.client.is_some();
    }

    pub(crate) fn jellyfin_import(&mut self, root: &Path) {
        match jellyfin::import_if_present(root, &self.root, "curl") {
            Ok(Some(creds)) => {
                self.jellyfin.client = Client::from_credentials(&creds).ok();
                self.jellyfin.creds = Some(creds);
                self.ui.jf.signed_in = self.jellyfin.client.is_some();
                self.ui.flash("Signed in to Jellyfin");
                self.dirty.mark_both();
            }
            Ok(None) => {}
            Err(e) => {
                self.ui.flash(format!(
                    "Jellyfin sign-in failed: {}",
                    redact(&e.to_string())
                ));
                self.dirty.mark_render();
            }
        }
    }

    pub(crate) fn jellyfin_request(&mut self, req: JellyfinRequest) -> Result<(), String> {
        match req {
            JellyfinRequest::Forget => {
                jellyfin::delete_credentials(&self.root);
                self.jellyfin.creds = None;
                self.jellyfin.client = None;
                self.ui.jf.signed_in = false;
                self.dirty.mark_both();
                return Ok(());
            }
            JellyfinRequest::Test => return Ok(()),
            JellyfinRequest::Browse(read) => {
                let Some(client) = self.jellyfin.client.clone() else {
                    self.ui.flash("Sign in to Jellyfin first");
                    return Ok(());
                };
                let _ = self.jellyfin.jobs.send(Job::Browse { client, read });
            }
            JellyfinRequest::Cast {
                item_id,
                target_id,
                start_ticks,
            } => {
                let Some(client) = self.jellyfin.client.clone() else {
                    return Ok(());
                };
                if target_id.starts_with("cc:") || target_id.starts_with("ap:") {
                    let (url, ctype, thumb) = client.cast_urls(&item_id);
                    let (title, subtitle, dur) = match self.ui.jf.items.get(&item_id) {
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
                        start_ms: start_ticks / 10_000,
                        duration_ms: dur,
                        source: crate::video_cast::VideoSource::Jellyfin { item_id },
                    };
                    if target_id.starts_with("ap:") {
                        self.video_cast_airplay(&target_id, video);
                    } else {
                        self.video_cast_chromecast(&target_id, video);
                    }
                    return Ok(());
                }
                let _ = self.jellyfin.jobs.send(Job::Cast {
                    client,
                    item_id,
                    target_id,
                    start_ticks,
                });
            }
            JellyfinRequest::Command { target_id, command } => {
                if target_id.starts_with("cc:") || target_id.starts_with("ap:") {
                    self.video_cast_command(&target_id, &command);
                    return Ok(());
                }
                let Some(client) = self.jellyfin.client.clone() else {
                    return Ok(());
                };
                let _ = self.jellyfin.jobs.send(Job::Command {
                    client,
                    target_id,
                    command,
                });
            }
            JellyfinRequest::PollSession(target_id) => {
                let Some(client) = self.jellyfin.client.clone() else {
                    return Ok(());
                };
                if !self.jellyfin.poll_inflight {
                    self.jellyfin.poll_inflight = true;
                    let _ = self.jellyfin.jobs.send(Job::Poll { client, target_id });
                }
            }
        }
        Ok(())
    }

    pub(crate) fn jellyfin_report_progress(
        &self,
        item_id: &str,
        position_ticks: u64,
        paused: bool,
    ) {
        if let Some(client) = self.jellyfin.client.clone() {
            let _ = self.jellyfin.jobs.send(Job::ReportProgress {
                client,
                item_id: item_id.to_owned(),
                position_ticks,
                paused,
            });
        }
    }

    pub(crate) fn jellyfin_tick(&mut self) {
        while let Ok(reply) = self.jellyfin.replies.try_recv() {
            match reply {
                Reply::List(read, res) => self.ui.jf.apply_list(&read, res),
                Reply::Item(id, res) => self.ui.jf.apply_item(&id, res),
                Reply::Sessions(res, active) => {
                    let mut extra = self.chromecast_cast_targets();
                    extra.extend(self.airplay_cast_targets());
                    let merged = match res {
                        Ok(mut list) => {
                            list.extend(extra);
                            Ok(list)
                        }
                        Err(_) if !extra.is_empty() => Ok(extra),
                        Err(e) => Err(e),
                    };
                    self.ui.jf.apply_sessions(merged, active);
                }
                Reply::CastDone(Err(why)) => self.ui.flash(why),
                Reply::CastDone(Ok(())) => {}
                Reply::Poll {
                    target_id,
                    remote,
                    polled,
                } => {
                    if polled {
                        self.jellyfin.poll_inflight = false;
                    }
                    if target_id != self.ui.jf.remote.target_id {
                        continue;
                    }
                    if let Some(remote) = remote {
                        self.ui.jf.remote = remote;
                    }
                }
            }
            self.dirty.mark_both();
        }
        if self.model.screen == Screen::JellyfinRemote
            && self.ui.jf.remote.active
            && self.jellyfin.last_poll.elapsed() >= POLL_INTERVAL
        {
            self.jellyfin.last_poll = Instant::now();
            if let Some(client) = self.jellyfin.client.clone() {
                let target_id = self.ui.jf.remote.target_id.clone();
                if !target_id.is_empty() && !self.jellyfin.poll_inflight {
                    self.jellyfin.poll_inflight = true;
                    let _ = self.jellyfin.jobs.send(Job::Poll { client, target_id });
                }
            }
        }
    }
}
