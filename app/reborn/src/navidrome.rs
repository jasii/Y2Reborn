//! The Navidrome account: the worker that talks to the server, the state file,
//! the `Navidrome.json` import and what Settings > Navidrome shows.
use crate::*;
use reborn_core::NavidromeRequest;
use reborn_platform::navidrome::{self as account, Imported, State};
use reborn_platform::subsonic::{Client, Credentials, Error, ServerInfo};
use std::sync::mpsc::{channel, Receiver, Sender};

/// One call to the server. Browse, search and cover requests join `Ping` here.
pub enum Call {
    Ping,
}

/// What a finished call returns, one variant per [`Call`].
pub enum Answer {
    Pong(ServerInfo),
}

/// A request for the worker. `sequence` comes back in the [`Reply`]: an answer to an
/// older request than the newest one is dropped.
pub struct Job {
    pub sequence: u64,
    pub credentials: Credentials,
    pub call: Call,
}

pub struct Reply {
    pub sequence: u64,
    pub result: Result<Answer, Error>,
}

/// Runs the calls one after the other on its own thread, so the screen never waits for the
/// network.
struct Worker {
    jobs: Receiver<Job>,
    replies: Sender<Reply>,
}

impl Worker {
    fn run(self) {
        while let Ok(job) = self.jobs.recv() {
            let result = Worker::call(&job);
            let reply = Reply {
                sequence: job.sequence,
                result,
            };
            if self.replies.send(reply).is_err() {
                break;
            }
        }
    }

    fn call(job: &Job) -> Result<Answer, Error> {
        let client = Client::from_credentials(&job.credentials)?;
        match job.call {
            Call::Ping => client.ping().map(Answer::Pong),
        }
    }
}

/// What the connection test last said.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Check {
    Untested,
    Running,
    Said(String),
}

pub struct Navidrome {
    pub(crate) state: State,
    path: PathBuf,
    jobs: Option<Sender<Job>>,
    pub(crate) replies: Receiver<Reply>,
    sequence: u64,
    check: Check,
}

impl Navidrome {
    pub fn load(root: &Path) -> Navidrome {
        let path = root.join(account::STATE_FILE);
        let (jobs, queue) = channel::<Job>();
        let (replies_tx, replies) = channel();
        let worker = Worker {
            jobs: queue,
            replies: replies_tx,
        };
        let jobs = std::thread::Builder::new()
            .name("navidrome".into())
            .spawn(move || worker.run())
            .ok()
            .map(|_| jobs);
        Navidrome {
            state: State::load(&path),
            path,
            jobs,
            replies,
            sequence: 0,
            check: Check::Untested,
        }
    }
}

/// "OK, Navidrome 0.54.1" for a server that said so.
fn said_ok(info: &ServerInfo) -> String {
    let product = if info.product.is_empty() {
        "server"
    } else {
        info.product.as_str()
    };
    let mut name = product.to_owned();
    if let Some(first) = name.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    if info.server_version.is_empty() {
        format!("OK, {name}")
    } else {
        format!("OK, {name} {}", info.server_version)
    }
}

impl Runtime {
    /// What Settings > Navidrome shows.
    pub(crate) fn navidrome_view(&mut self) {
        let n = &self.navidrome;
        let settings = &n.state.settings;
        let view = reborn_ui::NavidromeView {
            signed_in: n.state.credentials.is_some(),
            server: n
                .state
                .credentials
                .as_ref()
                .map(|c| c.url.clone())
                .unwrap_or_default(),
            user: n
                .state
                .credentials
                .as_ref()
                .map(|c| c.user.clone())
                .unwrap_or_default(),
            quality: settings.stream_quality.label().to_owned(),
            sync_format: settings.sync_format.label().to_owned(),
            cache_size: account::cache_label(settings.cache_mb),
            status: match &n.check {
                Check::Said(text) => Some(text.clone()),
                Check::Untested | Check::Running => None,
            },
            busy: n.check == Check::Running,
        };
        if view != self.ui.navidrome {
            self.ui.navidrome = view;
            self.dirty.mark_render();
        }
    }

    /// Answers from the worker; those to an older request than the newest are dropped.
    pub(crate) fn navidrome_tick(&mut self) {
        let replies: Vec<Reply> = self.navidrome.replies.try_iter().collect();
        for reply in replies {
            if reply.sequence != self.navidrome.sequence {
                continue;
            }
            let said = match reply.result {
                Ok(Answer::Pong(info)) => said_ok(&info),
                Err(error) => error.to_string(),
            };
            self.ui.flash(said.clone());
            self.navidrome.check = Check::Said(said);
            self.navidrome_view();
        }
    }

    pub(crate) fn navidrome_request(&mut self, request: NavidromeRequest) -> Result<(), String> {
        match request {
            NavidromeRequest::SignIn {
                url,
                user,
                password,
            } => {
                let credentials = Credentials::from_password(&url, &user, &password)
                    .map_err(|e| e.to_string())?;
                Client::from_credentials(&credentials).map_err(|e| e.to_string())?;
                self.navidrome.state.credentials = Some(credentials);
                self.navidrome_saved("Couldn't save the account")?;
                self.model.navigation.focus = 0;
                self.navidrome_test();
            }
            NavidromeRequest::SetServer(url) => {
                let credentials = self
                    .navidrome
                    .state
                    .credentials
                    .as_mut()
                    .ok_or("Sign in first")?;
                credentials.url = url;
                let valid = Client::from_credentials(credentials).map(|_| ());
                if let Err(e) = valid {
                    self.navidrome.state = State::load(&self.navidrome.path);
                    return Err(e.to_string());
                }
                self.navidrome_saved("Couldn't save the server")?;
                self.navidrome_test();
            }
            NavidromeRequest::TestConnection => self.navidrome_test(),
            NavidromeRequest::SignOut => {
                self.navidrome.state.credentials = None;
                self.navidrome.sequence += 1;
                self.navidrome.check = Check::Untested;
                self.navidrome_saved("Couldn't save the change")?;
                self.model.navigation.focus = 0;
                self.ui.flash("Signed out of Navidrome");
            }
            NavidromeRequest::NextQuality => {
                let settings = &mut self.navidrome.state.settings;
                settings.stream_quality = settings.stream_quality.next();
                self.navidrome_saved("Couldn't save the setting")?;
            }
            NavidromeRequest::NextSyncFormat => {
                let settings = &mut self.navidrome.state.settings;
                settings.sync_format = settings.sync_format.next();
                self.navidrome_saved("Couldn't save the setting")?;
            }
            NavidromeRequest::NextCacheSize => {
                let settings = &mut self.navidrome.state.settings;
                settings.cache_mb = settings.next_cache_mb();
                self.navidrome_saved("Couldn't save the setting")?;
            }
            NavidromeRequest::ClearCache => self.navidrome_clear_cache()?,
        }
        self.navidrome_view();
        self.dirty.mark_render();
        Ok(())
    }

    fn navidrome_saved(&mut self, failure: &str) -> Result<(), String> {
        self.navidrome
            .state
            .save(&self.navidrome.path)
            .map_err(|e| format!("{failure}: {e}"))
    }

    /// Ping the server; the answer arrives in [`Runtime::navidrome_tick`].
    fn navidrome_test(&mut self) {
        let Some(credentials) = self.navidrome.state.credentials.clone() else {
            return;
        };
        if self.ui.wifi.status == WifiStatus::Disconnected {
            self.navidrome.sequence += 1;
            self.navidrome.check = Check::Said("Connect to Wi-Fi first".into());
            return;
        }
        self.navidrome.sequence += 1;
        let job = Job {
            sequence: self.navidrome.sequence,
            credentials,
            call: Call::Ping,
        };
        let sent = self
            .navidrome
            .jobs
            .as_ref()
            .is_some_and(|jobs| jobs.send(job).is_ok());
        self.navidrome.check = if sent {
            Check::Running
        } else {
            Check::Said("The network worker isn't running".into())
        };
    }

    fn navidrome_clear_cache(&mut self) -> Result<(), String> {
        let dir = self.model.settings.music_directory.join(account::CACHE_DIR);
        if !dir.exists() {
            self.ui.flash("Cache is empty");
            return Ok(());
        }
        let freed =
            account::clear_cache(&dir).map_err(|e| format!("Couldn't clear the cache: {e}"))?;
        self.ui.flash(if freed == 0 {
            "Cache is empty".to_owned()
        } else {
            format!("Cache cleared ({} MB)", freed.div_ceil(1_000_000))
        });
        Ok(())
    }

    /// Look for `Navidrome.json` on the storages and sign in with it. At start and whenever a
    /// storage comes or goes.
    pub(crate) fn navidrome_import(&mut self) {
        let roots = self.storage_roots();
        let cards: Vec<PathBuf> = self
            .model
            .sources
            .iter()
            .filter(|s| s.online && matches!(s.kind, reborn_core::MediaSource::SdCard(_)))
            .map(|s| s.root.clone())
            .collect();
        // The SD card is read-only between writes: deleting the file opens a write window.
        let remove = |path: &Path| {
            let on_card = cards.iter().any(|root| path.starts_with(root));
            if on_card {
                let _ = client::sd_write_window(true);
            }
            let removed = std::fs::remove_file(path);
            if on_card {
                let _ = client::sd_write_window(false);
            }
            removed
        };
        let path = self.navidrome.path.clone();
        match account::import(&roots, &mut self.navidrome.state, &path, remove) {
            Imported::NoFile => return,
            Imported::SignedIn { user, left_file } => {
                self.log.emit(
                    Level::Info,
                    "navidrome",
                    "imported",
                    "Navidrome account imported",
                    None,
                    json!({"left_file": left_file}),
                );
                self.ui.flash(if left_file {
                    format!(
                        "Signed in as {user}. Delete {} yourself",
                        account::IMPORT_FILE
                    )
                } else {
                    format!("Signed in to Navidrome as {user}")
                });
                self.navidrome.check = Check::Untested;
                self.navidrome.sequence += 1;
            }
            Imported::Bad(why) => {
                self.log.emit(
                    Level::Warn,
                    "navidrome",
                    "import_failed",
                    &why,
                    None,
                    json!({}),
                );
                self.ui.flash(why);
            }
        }
        self.navidrome_view();
        self.dirty.mark_render();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_connection_test_names_the_server() {
        let info = ServerInfo {
            product: "navidrome".into(),
            server_version: "0.54.1".into(),
            ..ServerInfo::default()
        };
        assert_eq!(said_ok(&info), "OK, Navidrome 0.54.1");
        assert_eq!(said_ok(&ServerInfo::default()), "OK, Server");
    }
}
