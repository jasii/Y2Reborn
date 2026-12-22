//! Jellyfin background worker, `Jellyfin.json` import, and 3-second session polling.

use crate::Runtime;
use reborn_core::video_cast::{
    CastTarget, JellyfinRead, JellyfinRequest, MediaItem, RemoteState, TransportCommand,
    JELLYFIN_PAGE,
};
use reborn_core::Screen;
use reborn_platform::jellyfin::{self, Client, Credentials, PlaybackEvent, PlaybackReport};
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
        revision: u64,
        client: Client,
        item_id: String,
        target_id: String,
        start_ticks: u64,
    },
    Command {
        revision: u64,
        client: Client,
        target_id: String,
        command: TransportCommand,
    },
    Poll {
        revision: u64,
        client: Client,
        target_id: String,
    },
    /// A cast video's playback report (started, progress, stopped).
    Report {
        client: Client,
        event: PlaybackEvent,
        report: PlaybackReport,
    },
    /// The receiver played the video to its end.
    MarkPlayed {
        client: Client,
        item_id: String,
    },
}

/// A library page and the library's size, when the server says.
type PageResult = Result<(Vec<MediaItem>, Option<usize>), String>;

enum Reply {
    List(JellyfinRead, Result<Vec<MediaItem>, String>),
    Page(JellyfinRead, PageResult),
    Item(String, Result<MediaItem, String>),
    Sessions(Result<Vec<CastTarget>, String>),
    CastDone(u64, Result<(), String>),
    CommandFailed(u64, String, String),
    /// State of one session. `polled` is true for a `Job::Poll` reply, which ends the
    /// outstanding poll.
    Poll {
        revision: u64,
        target_id: String,
        remote: Option<RemoteState>,
        polled: bool,
    },
}

pub(crate) struct Jellyfin {
    poster_scope: u64,
    client: Option<Client>,
    jobs: Sender<Job>,
    replies: Receiver<Reply>,
    last_poll: Instant,
    /// A `Job::Poll` is queued or running; at most one at a time.
    poll_inflight: bool,
}

impl Jellyfin {
    /// The signed-in server client, for the cast video player's work.
    pub(crate) fn client(&self) -> Option<Client> {
        self.client.clone()
    }

    pub(crate) fn load(root: &Path) -> Self {
        Self::start(jellyfin::load_credentials(root))
    }

    fn start(creds: Option<Credentials>) -> Self {
        let client = creds
            .as_ref()
            .and_then(|c| Client::from_credentials(c).ok());
        let (jobs_tx, jobs_rx) = channel::<Job>();
        let (replies_tx, replies) = channel::<Reply>();
        let _ = std::thread::Builder::new()
            .name("jellyfin".into())
            .spawn(move || worker_loop(jobs_rx, replies_tx));
        Self {
            poster_scope: creds.as_ref().map_or(0, |c| {
                reborn_core::logo_key(&format!("jf:{}\u{1f}{}", c.url, c.user_id))
            }),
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
                JellyfinRead::Library(id) => {
                    let res = library_page(&client, id, 0);
                    Reply::Page(read, res)
                }
                JellyfinRead::LibraryPage { library, start } => {
                    let res = library_page(&client, library, *start);
                    Reply::Page(read, res)
                }
                JellyfinRead::Recent(list) => Reply::List(
                    read.clone(),
                    client.recent(*list).map_err(|e| redact(&e.to_string())),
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
                JellyfinRead::SearchIn { library, query } => Reply::List(
                    read.clone(),
                    client
                        .search_in(query, Some(library))
                        .map_err(|e| redact(&e.to_string())),
                ),
                JellyfinRead::Item(id) => Reply::Item(
                    id.clone(),
                    client.item(id).map_err(|e| redact(&e.to_string())),
                ),
                JellyfinRead::Sessions => Reply::Sessions(
                    client
                        .sessions()
                        .map(|sessions| sessions.into_iter().map(|s| s.target).collect())
                        .map_err(|e| redact(&e.to_string())),
                ),
                JellyfinRead::Root => continue,
            },
            Job::Cast {
                revision,
                client,
                item_id,
                target_id,
                start_ticks,
            } => Reply::CastDone(
                revision,
                client
                    .play_on_session(&target_id, &item_id, start_ticks)
                    .map_err(|e| redact(&e.to_string())),
            ),
            Job::Command {
                revision,
                client,
                target_id,
                command,
            } => {
                if let Err(e) = client.send_command(&target_id, &command) {
                    Reply::CommandFailed(revision, target_id, redact(&e.to_string()))
                } else {
                    let remote = client
                        .sessions()
                        .ok()
                        .and_then(|ss| ss.into_iter().find(|s| s.target.id == target_id))
                        .map(|s| s.remote);
                    Reply::Poll {
                        revision,
                        target_id,
                        remote,
                        polled: false,
                    }
                }
            }
            Job::Poll {
                revision,
                client,
                target_id,
            } => {
                let remote = client
                    .sessions()
                    .ok()
                    .and_then(|ss| ss.into_iter().find(|s| s.target.id == target_id))
                    .map(|s| s.remote);
                Reply::Poll {
                    revision,
                    target_id,
                    remote,
                    polled: true,
                }
            }
            Job::Report {
                client,
                event,
                report,
            } => {
                let _ = client.report_playback(event, &report);
                continue;
            }
            Job::MarkPlayed { client, item_id } => {
                let _ = client.mark_played(&item_id);
                continue;
            }
        };
        if replies.send(reply).is_err() {
            break;
        }
    }
}

fn library_page(client: &Client, library: &str, start: usize) -> PageResult {
    client
        .library_page(library, start, JELLYFIN_PAGE)
        .map_err(|e| redact(&e.to_string()))
}

impl Runtime {
    pub(crate) fn jellyfin_init_ui(&mut self) {
        self.ui.jf.poster_scope = self.jellyfin.poster_scope;
        self.ui.jf.signed_in = self.jellyfin.client.is_some();
    }

    pub(crate) fn jellyfin_import(&mut self, root: &Path) {
        self.queue_service_import(
            reborn_core::NetService::Jellyfin,
            jellyfin::find_import_file(root),
        );
    }

    /// Reopen the service after Web Setup changes the connection or account.
    pub(crate) fn jellyfin_reload_net(&mut self) {
        // Swap the reply queue together with the account. Replies still
        // travelling from the previous server must never fill the new list.
        self.invalidate_artwork();
        self.jellyfin = Jellyfin::load(&self.root);
        self.ui.jf = Default::default();
        self.ui
            .media_info
            .details
            .retain(|k, _| !k.starts_with("jf:"));
        self.jellyfin_init_ui();
    }

    pub(crate) fn jellyfin_request(&mut self, req: JellyfinRequest) -> Result<(), String> {
        match req {
            JellyfinRequest::Forget => {
                self.invalidate_artwork();
                self.cancel_service_import(reborn_core::NetService::Jellyfin);
                jellyfin::delete_credentials(&self.root);
                self.jellyfin = Jellyfin::start(None);
                self.ui.jf = Default::default();
                self.ui
                    .media_info
                    .details
                    .retain(|k, _| !k.starts_with("jf:"));
                self.dirty.mark_both();
                return Ok(());
            }
            JellyfinRequest::Test => return Ok(()),
            JellyfinRequest::Browse(read) => {
                self.jellyfin_browse(read);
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
                    let service = reborn_core::video_player::VideoService::Jellyfin;
                    let start_ms = start_ticks / 10_000;
                    self.video_cast_start(service, &target_id, &item_id, start_ms);
                    return Ok(());
                }
                self.stop_other_casts_for(crate::video_cast::CastOwner::Jellyfin, Some(&target_id));
                self.watch.new_video();
                let _ = self.jellyfin.jobs.send(Job::Cast {
                    revision: self.watch.video_revision,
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
                self.watch
                    .command(&target_id, &command, self.ui.jf.remote.paused);
                let _ = self.jellyfin.jobs.send(Job::Command {
                    revision: self.watch.video_revision,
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
                    let _ = self.jellyfin.jobs.send(Job::Poll {
                        revision: self.watch.video_revision,
                        client,
                        target_id,
                    });
                }
            }
        }
        Ok(())
    }

    fn jellyfin_browse(&mut self, read: JellyfinRead) {
        let Some(client) = self.jellyfin.client.clone() else {
            let why = "Sign in to Jellyfin first";
            self.ui.flash(why);
            if let read @ JellyfinRead::LibraryPage { .. } = read {
                self.ui.jf.apply_page(&read, Err(why.to_owned()));
            }
            return;
        };
        let _ = self.jellyfin.jobs.send(Job::Browse { client, read });
    }

    /// Report a cast video's playback to the server, off the UI thread.
    pub(crate) fn jellyfin_report(&self, event: PlaybackEvent, report: PlaybackReport) {
        if let Some(client) = self.jellyfin.client.clone() {
            let _ = self.jellyfin.jobs.send(Job::Report {
                client,
                event,
                report,
            });
        }
    }

    /// Mark a cast video watched: the receiver reached its end.
    pub(crate) fn jellyfin_mark_played(&self, item_id: &str) {
        if let Some(client) = self.jellyfin.client.clone() {
            let item_id = item_id.to_owned();
            let _ = self.jellyfin.jobs.send(Job::MarkPlayed { client, item_id });
        }
    }

    pub(crate) fn jellyfin_tick(&mut self) {
        if let Some(read) = self.ui.jf.next_page(&self.model) {
            self.jellyfin_browse(read);
        }
        while let Ok(reply) = self.jellyfin.replies.try_recv() {
            match reply {
                Reply::List(read, res) => self.ui.jf.apply_list(&read, res),
                Reply::Page(read, res) => self.ui.jf.apply_page(&read, res),
                Reply::Item(id, res) => self.ui.jf.apply_item(&id, res),
                Reply::Sessions(res) => {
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
                    self.ui.jf.apply_sessions(merged);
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
                Reply::CastDone(_, Ok(())) => {}
                Reply::Poll {
                    revision,
                    target_id,
                    remote,
                    polled,
                } => {
                    if polled {
                        self.jellyfin.poll_inflight = false;
                    }
                    if revision != self.watch.video_revision
                        || target_id != self.ui.jf.remote.target_id
                        || !self.ui.jf.remote.active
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
                    if let Some(remote) = remote {
                        self.ui.jf.remote = remote;
                    }
                }
            }
            self.dirty.mark_both();
        }
        if crate::playback_watch::poll_due(
            &self.ui.jf.remote,
            self.model.screen == Screen::JellyfinRemote && !self.model.screen_off,
            self.jellyfin.last_poll.elapsed(),
            POLL_INTERVAL,
        ) {
            self.jellyfin.last_poll = Instant::now();
            if let Some(client) = self.jellyfin.client.clone() {
                let target_id = self.ui.jf.remote.target_id.clone();
                if !target_id.is_empty() && !self.jellyfin.poll_inflight {
                    self.jellyfin.poll_inflight = true;
                    let _ = self.jellyfin.jobs.send(Job::Poll {
                        revision: self.watch.video_revision,
                        client,
                        target_id,
                    });
                }
            }
        }
    }

    pub(crate) fn jellyfin_stop_remote(&self, target_id: &str) {
        if let Some(client) = self.jellyfin.client.clone() {
            let _ = self.jellyfin.jobs.send(Job::Command {
                revision: self.watch.video_revision,
                client,
                target_id: target_id.to_owned(),
                command: reborn_core::video_cast::TransportCommand::Stop,
            });
        }
    }
}
