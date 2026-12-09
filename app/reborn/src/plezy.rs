//! Plezy Remote worker: derives the account keys, listens for Plezy beacons, and holds the
//! encrypted connection, all off the UI thread.

use crate::Runtime;
use reborn_core::video_cast::{PlezyCommand, PlezyHost, PlezyLink, PlezyRequest};
use reborn_core::Screen;
use reborn_platform::plezy_remote::{self, Error, Host, Identity, Listener, Session};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

/// How long beacons are listened for after the Plezy screens last asked.
const LISTEN_FOR: Duration = Duration::from_secs(15);
/// The worker's pass period.
const PASS: Duration = Duration::from_millis(150);
/// A host that refused the sign-in is not tried again for this long: Plezy locks an IP out
/// for 30 s after five failures.
const AFTER_REFUSAL: Duration = Duration::from_secs(30);
const RENEW_EVERY: Duration = Duration::from_secs(3);
const DEVICE_NAME: &str = "Innioasis Y2";

enum Job {
    Discover,
    KeepListening,
    Connect(String),
    Command(PlezyCommand),
    Disconnect,
}

enum Reply {
    Hosts(Vec<PlezyHost>),
    Link(PlezyLink),
}

pub(crate) struct Plezy {
    jobs: Sender<Job>,
    replies: Receiver<Reply>,
    last_renew: Instant,
}

impl Plezy {
    pub(crate) fn load(root: &Path) -> Self {
        let (jobs, jobs_rx) = channel::<Job>();
        let (replies_tx, replies) = channel::<Reply>();
        let worker = Worker::new(root.to_path_buf(), jobs_rx, replies_tx);
        let _ = std::thread::Builder::new()
            .name("plezy".into())
            .spawn(move || worker.run());
        Self {
            jobs,
            replies,
            last_renew: Instant::now(),
        }
    }
}

struct Worker {
    root: PathBuf,
    jobs: Receiver<Job>,
    replies: Sender<Reply>,
    identities: Vec<Identity>,
    listener: Option<Listener>,
    hosts: Vec<Host>,
    session: Option<Session>,
    listen_until: Instant,
    refused: HashMap<String, Instant>,
}

fn reason(e: &Error) -> String {
    reborn_platform::subsonic::redact(&e.to_string())
}

impl Worker {
    fn new(root: PathBuf, jobs: Receiver<Job>, replies: Sender<Reply>) -> Self {
        Self {
            root,
            jobs,
            replies,
            identities: Vec::new(),
            listener: None,
            hosts: Vec::new(),
            session: None,
            listen_until: Instant::now(),
            refused: HashMap::new(),
        }
    }

    fn run(mut self) {
        loop {
            match self.jobs.recv_timeout(PASS) {
                Ok(job) => self.handle(job),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            self.pass();
        }
    }

    fn reply(&self, reply: Reply) {
        let _ = self.replies.send(reply);
    }

    fn handle(&mut self, job: Job) {
        match job {
            Job::Discover => self.discover(),
            Job::KeepListening => self.listen_until = Instant::now() + LISTEN_FOR,
            Job::Connect(id) => self.connect(&id),
            Job::Command(command) => self.command(command),
            Job::Disconnect => self.disconnect(),
        }
    }

    fn discover(&mut self) {
        self.listen_until = Instant::now() + LISTEN_FOR;
        if self.identities.is_empty() {
            if self.session.is_none() {
                self.reply(Reply::Link(PlezyLink::Searching));
            }
            match plezy_remote::load_identities(&self.root, "curl") {
                Ok(ids) => self.identities = ids,
                Err(e) => {
                    self.reply(Reply::Link(PlezyLink::Failed(reason(&e))));
                    return;
                }
            }
        }
        if self.listener.is_none() {
            match Listener::bind() {
                Ok(l) => self.listener = Some(l),
                Err(e) => self.reply(Reply::Link(PlezyLink::Failed(reason(&e)))),
            }
        }
        self.send_hosts();
    }

    fn send_hosts(&self) {
        self.reply(Reply::Hosts(self.hosts.iter().map(Host::summary).collect()));
    }

    fn connect(&mut self, id: &str) {
        if let Some(old) = self.session.take() {
            old.close();
        }
        let Some(host) = self.hosts.iter().find(|h| h.client_id == id).cloned() else {
            self.reply(Reply::Link(PlezyLink::Failed(
                "Plezy host went away".into(),
            )));
            return;
        };
        if self
            .refused
            .get(id)
            .is_some_and(|t| t.elapsed() < AFTER_REFUSAL)
        {
            let text = "Plezy refused the last try; wait 30 seconds".to_owned();
            self.reply(Reply::Link(PlezyLink::Failed(text)));
            return;
        }
        let Some(identity) = self.identities.get(host.identity) else {
            return;
        };
        self.reply(Reply::Link(PlezyLink::Connecting(host.name.clone())));
        match Session::connect(&host, identity, DEVICE_NAME) {
            Ok(session) => {
                self.refused.remove(id);
                self.reply(Reply::Link(PlezyLink::Connected(host.name.clone())));
                self.session = Some(session);
            }
            Err(e) => {
                if matches!(e, Error::AuthFailed | Error::LockedOut | Error::WrongHome) {
                    self.refused.insert(id.to_owned(), Instant::now());
                }
                self.reply(Reply::Link(PlezyLink::Failed(reason(&e))));
            }
        }
    }

    fn command(&mut self, command: PlezyCommand) {
        let Some(session) = self.session.as_mut() else {
            self.reply(Reply::Link(PlezyLink::Failed(
                "Not connected to Plezy".into(),
            )));
            return;
        };
        if let Err(e) = session.send(plezy_remote::wire_index(command)) {
            self.session = None;
            self.reply(Reply::Link(PlezyLink::Failed(reason(&e))));
        }
    }

    fn disconnect(&mut self) {
        if let Some(session) = self.session.take() {
            session.close();
        }
        self.reply(Reply::Link(PlezyLink::Idle));
    }

    fn pass(&mut self) {
        if let Some(session) = self.session.as_mut() {
            if let Err(e) = session.pump() {
                self.session = None;
                self.reply(Reply::Link(PlezyLink::Failed(reason(&e))));
            }
        }
        let listening = Instant::now() < self.listen_until;
        if !listening {
            self.listener = None;
            return;
        }
        if self.listener.is_none() && !self.identities.is_empty() {
            self.listener = Listener::bind().ok();
        }
        if let Some(listener) = &self.listener {
            if listener.poll(&self.identities, &mut self.hosts) {
                self.send_hosts();
            }
        }
    }
}

impl Runtime {
    pub(crate) fn plezy_request(&mut self, req: PlezyRequest) {
        let job = match req {
            PlezyRequest::Discover => Job::Discover,
            PlezyRequest::Connect(id) => Job::Connect(id),
            PlezyRequest::Command(command) => Job::Command(command),
            PlezyRequest::Disconnect => Job::Disconnect,
        };
        let _ = self.plex.plezy.jobs.send(job);
    }

    pub(crate) fn plezy_tick(&mut self) {
        while let Ok(reply) = self.plex.plezy.replies.try_recv() {
            match reply {
                Reply::Hosts(hosts) => self.ui.plex.plezy_hosts = hosts,
                Reply::Link(link) => self.ui.plex.plezy_link = link,
            }
            self.dirty.mark_both();
        }
        let on_plezy = matches!(self.model.screen, Screen::PlezyHosts | Screen::PlezyRemote);
        if on_plezy && self.plex.plezy.last_renew.elapsed() >= RENEW_EVERY {
            self.plex.plezy.last_renew = Instant::now();
            let _ = self.plex.plezy.jobs.send(Job::KeepListening);
        }
    }
}
