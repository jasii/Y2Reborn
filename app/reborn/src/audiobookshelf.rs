//! The Audiobookshelf account: the worker that signs in and tests the connection, the state
//! file, the `Audiobookshelf.json` import and what Settings > Audiobookshelf shows.
//!
//! Signing in needs the network (the password is traded for tokens, then dropped), so the
//! import waits for Wi-Fi with its file left in place, and deletes it only after the account is
//! saved. A call that changed the tokens (a refresh) is saved too.
use crate::audiobookshelf_bookmarks::{BookmarkCall, Bookmarks};
use crate::audiobookshelf_browse::{Browser, Call as BrowseCall};
use crate::audiobookshelf_downloads::Downloads;
use crate::audiobookshelf_lists::ListCall;
use crate::audiobookshelf_podcasts::AutoPodcasts;
use crate::*;
use reborn_core::AudiobookshelfRequest;
use reborn_platform::audiobookshelf::{Client, Credentials, Error, Library};
use reborn_platform::audiobookshelf_account::{self as account, State};
use reborn_platform::endpoints::Endpoints;
use std::sync::mpsc::{channel, Receiver, Sender};

/// One call to the server. Not `Debug`: a sign-in holds the password.
enum Call {
    SignIn {
        /// The addresses and headers to sign in with (an import file may carry more than a
        /// typed `url`/`alt_url`).
        net: Endpoints,
        user: String,
        password: String,
        /// The import file to delete once the account is saved.
        import: Option<PathBuf>,
    },
    Test(Credentials),
}

struct Job {
    sequence: u64,
    call: Call,
}

/// What a finished call found out.
struct Found {
    credentials: Credentials,
    libraries: Vec<Library>,
    /// "OK, Audiobookshelf 2.26.0".
    said: String,
    import: Option<PathBuf>,
}

/// Remember a rejected import across boots without copying or hashing its password.
/// A new Web Setup submission always gets a fresh attempt, even on coarse FAT clocks.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct ImportStamp {
    file: PathBuf,
    modified: SystemTime,
    length: u64,
}

impl ImportStamp {
    fn read(file: &Path) -> Option<Self> {
        let meta = std::fs::metadata(file).ok()?;
        Some(Self {
            file: file.to_owned(),
            modified: meta.modified().ok()?,
            length: meta.len(),
        })
    }

    fn rejected(&self, state: &Path) -> bool {
        std::fs::read(state.with_extension("rejected"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Self>(&bytes).ok())
            .as_ref()
            == Some(self)
    }

    fn remember(&self, state: &Path) {
        if let Ok(bytes) = serde_json::to_vec(self) {
            let _ = reborn_core::atomic_write(&state.with_extension("rejected"), &bytes);
        }
    }
}

struct Reply {
    sequence: u64,
    result: Result<Found, Error>,
}

/// "OK, Audiobookshelf 2.26.0" for a server that said its version.
fn said_ok(version: Option<&str>) -> String {
    match version.filter(|v| !v.is_empty()) {
        Some(version) => format!("OK, Audiobookshelf {version}"),
        None => "OK, Audiobookshelf".to_owned(),
    }
}

fn run(call: Call) -> Result<Found, Error> {
    match call {
        Call::SignIn {
            net,
            user,
            password,
            import,
        } => {
            let (client, authorized) = Client::sign_in_with(net, &user, &password)?;
            Ok(Found {
                libraries: client.libraries()?,
                credentials: client.credentials(),
                said: said_ok(authorized.server_settings.version.as_deref()),
                import,
            })
        }
        Call::Test(credentials) => {
            let client = Client::from_credentials(&credentials)?;
            let status = client.status()?;
            status.check_supported()?;
            let authorized = client.authorize()?;
            let libraries = client.libraries()?;
            Ok(Found {
                libraries,
                // A refreshed token is in the client now.
                credentials: client.credentials(),
                said: said_ok(
                    authorized
                        .server_settings
                        .version
                        .as_deref()
                        .or(status.server_version.as_deref()),
                ),
                import: None,
            })
        }
    }
}

/// What the last sign-in or connection test said.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Check {
    Untested,
    Running,
    Said(String),
}

pub struct Audiobookshelf {
    pub(crate) storage: crate::service_storage::Storage,
    pub(crate) availability: crate::service_storage::Availability,
    pub(crate) state: State,
    pub(crate) path: PathBuf,
    /// The worker the browse pages read through.
    pub(crate) browser: Browser,
    /// Bookmarks made on the player that wait for the server.
    pub(crate) bookmarks: Bookmarks,
    /// The books on the player and the worker that brings them.
    pub(crate) downloads: Downloads,
    /// The podcasts followed for automatic downloads.
    pub(crate) podcasts: AutoPodcasts,
    jobs: Option<Sender<Job>>,
    replies: Receiver<Reply>,
    /// The newest request; an older answer is dropped (so is every answer after a sign-out).
    latest: u64,
    check: Check,
    /// An import file is waiting for Wi-Fi.
    import_waiting: bool,
    importing: Option<ImportStamp>,
}

fn identity(state: &State) -> u64 {
    state.credentials.as_ref().map_or(0, |c| {
        crate::service_storage::Storage::identity(
            &c.url,
            if c.user_id.is_empty() {
                &c.user
            } else {
                &c.user_id
            },
        )
    })
}

impl Audiobookshelf {
    pub fn load(root: &Path) -> Audiobookshelf {
        let path = root.join(account::STATE_FILE);
        let (jobs, queue) = channel::<Job>();
        let (replies_tx, replies) = channel::<Reply>();
        let jobs = std::thread::Builder::new()
            .name("audiobookshelf".into())
            .spawn(move || {
                while let Ok(job) = queue.recv() {
                    let reply = Reply {
                        sequence: job.sequence,
                        result: run(job.call),
                    };
                    if replies_tx.send(reply).is_err() {
                        break;
                    }
                }
            })
            .ok()
            .map(|_| jobs);
        let state = State::load(&path);
        let storage =
            crate::service_storage::Storage::new(root, "audiobookshelf", identity(&state));
        let root = &storage.root;
        Audiobookshelf {
            state,
            storage: storage.clone(),
            availability: Default::default(),
            path,
            browser: Browser::start(root),
            bookmarks: Bookmarks::load(root),
            downloads: Downloads::start(),
            podcasts: AutoPodcasts::load(root),
            jobs,
            replies,
            latest: 0,
            check: Check::Untested,
            import_waiting: false,
            importing: None,
        }
    }

    /// Queue a call; whether the worker took it.
    fn send(&mut self, call: Call) -> bool {
        self.latest += 1;
        self.importing = None;
        let job = Job {
            sequence: self.latest,
            call,
        };
        let sent = self
            .jobs
            .as_ref()
            .is_some_and(|jobs| jobs.send(job).is_ok());
        self.check = if sent {
            Check::Running
        } else {
            Check::Said(NO_WORKER.into())
        };
        sent
    }

    /// Every answer still on the way is stale (sign out, another account).
    fn forget(&mut self) {
        self.importing = None;
        self.import_waiting = false;
        self.latest += 1;
    }
}

pub(crate) const NO_WORKER: &str = "The network worker isn't running";
pub(crate) use reborn_ui::audiobookshelf_browse::OFFLINE;

impl Runtime {
    pub(crate) fn abs_online(&self) -> bool {
        self.ui.abs_online()
    }

    /// What Settings > Audiobookshelf shows.
    pub(crate) fn audiobookshelf_view(&mut self) {
        let owner = identity(&self.audiobookshelf.state);
        if self.audiobookshelf.storage.identity != owner {
            self.ui.clear_search_history();
            self.abs_write(true);
            self.abs_local_detach();
            self.abs_continue.forget();
            let storage = crate::service_storage::Storage::new(&self.root, "audiobookshelf", owner);
            let a = &mut self.audiobookshelf;
            a.browser.forget();
            a.bookmarks = Bookmarks::load(&storage.root);
            a.podcasts = AutoPodcasts::load(&storage.root);
            a.downloads = Downloads::start();
            self.abs_play = crate::audiobookshelf_play::AbsPlay::load(&storage.root);
            self.abs_local = crate::audiobookshelf_local::AbsLocal::load(&storage.root);
            a.storage = storage;
            a.availability = Default::default();
            self.ui.abs.clear();
        }
        let a = &self.audiobookshelf;
        let settings = &a.state.settings;
        let credentials = a.state.credentials.as_ref();
        let view = reborn_ui::AudiobookshelfView {
            signed_in: credentials.is_some(),
            server: credentials
                .map(|c| {
                    reborn_platform::endpoints::current_address("audiobookshelf")
                        .unwrap_or_else(|| c.url.clone())
                })
                .unwrap_or_default(),
            alt_server: credentials
                .and_then(|c| c.alt_url.clone())
                .unwrap_or_default(),
            user: credentials.map(|c| c.user.clone()).unwrap_or_default(),
            libraries: a
                .state
                .libraries
                .iter()
                .map(|l| (l.id.clone(), l.name.clone(), !a.state.is_hidden(&l.id)))
                .collect(),
            cache_size: account::cache_label(settings.cache_mb),
            location: settings.download_location.label().to_owned(),
            keep_next: settings.keep_next,
            auto_podcasts: settings.auto_podcasts,
            downloaded_only: settings.downloaded_only,
            unavailable: self.audiobookshelf.availability.reason,
            smart_continue: settings.smart_continue,
            collapse_series: settings.collapse_series,
            status: match &a.check {
                Check::Said(text) => Some(text.clone()),
                Check::Untested | Check::Running => None,
            },
            busy: a.check == Check::Running,
        };
        if view != self.ui.audiobookshelf {
            self.ui.audiobookshelf = view;
            self.dirty.mark_render();
        }
        self.audiobookshelf_libraries();
    }

    /// Answers from the worker; those to an older request than the newest are dropped.
    pub(crate) fn audiobookshelf_tick(&mut self) {
        let replies: Vec<Reply> = self.audiobookshelf.replies.try_iter().collect();
        for reply in replies {
            if reply.sequence != self.audiobookshelf.latest {
                continue;
            }
            let import = self.audiobookshelf.importing.take();
            match reply.result {
                Ok(found) => self.audiobookshelf_found(found, import),
                Err(error) => {
                    let explicit = self.web_setup.abs_pending.is_some();
                    self.finish_abs_setup(false);
                    let mut said = error.to_string();
                    if let Some(file) = &import {
                        if matches!(error, Error::WrongCredentials) {
                            file.remember(&self.audiobookshelf.path);
                        }
                        said = format!("{}: {said}", account::IMPORT_FILE);
                    }
                    if import.is_none()
                        || explicit
                        || self.audiobookshelf.state.credentials.is_none()
                    {
                        self.ui.flash(said.clone());
                    }
                    self.audiobookshelf.check = Check::Said(said);
                }
            }
            self.audiobookshelf_view();
        }
        self.audiobookshelf_browse_tick();
        if let Some((library, read)) = self.ui.abs_resume_online(&self.model) {
            self.audiobookshelf_browse(library, read);
            self.dirty.mark_render();
        }
        self.abs_bookmarks_flush();
        self.abs_downloads_tick();
        self.abs_podcasts_tick();
        if self.audiobookshelf.import_waiting && self.ui.online() {
            self.audiobookshelf_import();
        }
    }

    /// Web Setup changed the addresses or headers: take them from the saved file, keep the
    /// signed-in account and the libraries as they are.
    pub(crate) fn audiobookshelf_reload_net(&mut self) {
        let a = &mut self.audiobookshelf;
        let saved = State::load(&a.path).credentials;
        if let (Some(now), Some(saved)) = (a.state.credentials.as_mut(), saved) {
            now.url = saved.url;
            now.alt_url = saved.alt_url;
            now.net = saved.net;
        }
        a.forget();
    }

    fn finish_abs_setup(&mut self, ok: bool) {
        if let Some(id) = self.web_setup.abs_pending.take() {
            self.web_setup.abs_import = Some((id, ok));
        }
    }

    /// A sign-in or test succeeded: keep the (maybe new) tokens and libraries.
    fn audiobookshelf_found(&mut self, found: Found, import: Option<ImportStamp>) {
        if self
            .audiobookshelf
            .state
            .credentials
            .as_ref()
            .is_some_and(|old| {
                old.user_id != found.credentials.user_id
                    || old.url != found.credentials.url
                    || old.user != found.credentials.user
            })
        {
            self.audiobookshelf_forget_covers();
            self.ui.abs.clear();
        }
        let a = &mut self.audiobookshelf;
        a.availability = Default::default();
        a.state.adopt(found.credentials, &found.libraries);
        a.check = Check::Said(found.said.clone());
        if let Err(e) = a.state.save(&a.path) {
            let said = format!("Couldn't save the account: {e}");
            self.ui.flash(said.clone());
            a.check = Check::Said(said);
            self.finish_abs_setup(false);
            return;
        }
        // The file goes only now that the account is on disk.
        let mut left_file = false;
        if let Some(file) = found.import {
            self.finish_abs_setup(true);
            // A later edit belongs to a different setup attempt.
            if let Some(stamp) = import.filter(|s| ImportStamp::read(&file).as_ref() == Some(s)) {
                left_file = (self.import_remover())(&file).is_err();
                if stamp.rejected(&self.audiobookshelf.path) {
                    let _ =
                        std::fs::remove_file(self.audiobookshelf.path.with_extension("rejected"));
                }
            }
        }
        self.ui.flash(if left_file {
            format!("Delete {} yourself", account::IMPORT_FILE)
        } else {
            found.said
        });
    }

    fn audiobookshelf_saved(&mut self, failure: &str) -> Result<(), String> {
        let a = &mut self.audiobookshelf;
        a.state.save(&a.path).map_err(|e| format!("{failure}: {e}"))
    }

    /// Ping the server and read the libraries; the answer arrives in the tick.
    fn audiobookshelf_test(&mut self) {
        let Some(credentials) = self.audiobookshelf.state.credentials.clone() else {
            return;
        };
        if !self.ui.online() {
            self.audiobookshelf.forget();
            self.audiobookshelf.check = Check::Said(OFFLINE.into());
            return;
        }
        self.audiobookshelf.send(Call::Test(credentials));
    }

    /// Look for `Audiobookshelf.json` on the storages and sign in with it. At start, whenever a
    /// storage comes or goes, and once Wi-Fi is up when it was not.
    pub(crate) fn audiobookshelf_import(&mut self) {
        let roots = self.storage_roots();
        let pending = match account::find_import(&roots) {
            Ok(Some(pending)) => pending,
            Ok(None) => {
                self.finish_abs_setup(false);
                self.audiobookshelf.import_waiting = false;
                return;
            }
            Err(why) => {
                self.finish_abs_setup(false);
                self.audiobookshelf.import_waiting = false;
                self.log.emit(
                    Level::Warn,
                    "audiobookshelf",
                    "import_failed",
                    &why,
                    None,
                    json!({}),
                );
                self.ui.flash(why);
                return;
            }
        };
        self.audiobookshelf.import_waiting = false;
        let stamp = ImportStamp::read(&pending.file);
        if self.web_setup.abs_pending.is_none() {
            if let Some(file) = &stamp {
                if self.audiobookshelf.importing.as_ref() == Some(file) {
                    return;
                }
                if file.rejected(&self.audiobookshelf.path) {
                    self.audiobookshelf.check = Check::Said(
                        "Audiobookshelf.json rejected. Correct the file or use Web Setup.".into(),
                    );
                    self.audiobookshelf_view();
                    return;
                }
            }
        }
        if !self.ui.online() {
            self.audiobookshelf.import_waiting = true;
            return;
        }
        self.log.emit(
            Level::Info,
            "audiobookshelf",
            "import_found",
            "Audiobookshelf account file found",
            None,
            json!({}),
        );
        if self.audiobookshelf.send(Call::SignIn {
            net: pending.net,
            user: pending.user,
            password: pending.password,
            import: Some(pending.file),
        }) {
            self.audiobookshelf.importing = stamp;
        } else {
            self.finish_abs_setup(false);
        }
        self.audiobookshelf_view();
        self.dirty.mark_render();
    }

    pub(crate) fn audiobookshelf_request(
        &mut self,
        request: AudiobookshelfRequest,
    ) -> Result<(), String> {
        match request {
            AudiobookshelfRequest::SignIn {
                url,
                alt_url,
                user,
                password,
            } => {
                // The addresses are checked before the network is.
                Client::new(&url, alt_url.as_deref()).map_err(|e| e.to_string())?;
                if !self.ui.online() {
                    return Err(OFFLINE.into());
                }
                self.audiobookshelf.send(Call::SignIn {
                    net: Endpoints::from_legacy(&url, alt_url.as_deref()),
                    user,
                    password,
                    import: None,
                });
                self.model.navigation.focus = 0;
            }
            AudiobookshelfRequest::SetServer(url) => {
                let a = &mut self.audiobookshelf;
                let credentials = a.state.credentials.as_mut().ok_or("Sign in first")?;
                let previous = credentials.clone();
                credentials.url = url;
                credentials.net = credentials.endpoints();
                credentials
                    .net
                    .set_legacy(&credentials.url, credentials.alt_url.as_deref());
                credentials.net = credentials.net.for_state();
                if let Err(e) = Client::from_credentials(credentials) {
                    *credentials = previous;
                    return Err(e.to_string());
                }
                self.audiobookshelf_saved("Couldn't save the server")?;
                self.audiobookshelf_test();
            }
            AudiobookshelfRequest::SetAltServer(url) => {
                let a = &mut self.audiobookshelf;
                let credentials = a.state.credentials.as_mut().ok_or("Sign in first")?;
                let previous = credentials.clone();
                credentials.alt_url = Some(url.trim().to_owned()).filter(|u| !u.is_empty());
                credentials.net = credentials.endpoints();
                credentials
                    .net
                    .set_legacy(&credentials.url, credentials.alt_url.as_deref());
                credentials.net = credentials.net.for_state();
                if let Err(e) = Client::from_credentials(credentials) {
                    *credentials = previous;
                    return Err(e.to_string());
                }
                self.audiobookshelf_saved("Couldn't save the address")?;
                self.audiobookshelf_test();
            }
            AudiobookshelfRequest::TestConnection => self.audiobookshelf_test(),
            AudiobookshelfRequest::SignOut => {
                self.abs_signing_out();

                self.abs_podcasts_forget();
                self.abs_continue.forget();
                let a = &mut self.audiobookshelf;
                a.state.sign_out();
                a.forget();

                self.audiobookshelf_forget_covers();
                let a = &mut self.audiobookshelf;
                a.check = Check::Untested;
                self.audiobookshelf_saved("Couldn't save the change")?;
                self.model.navigation.focus = 0;
                self.ui.flash("Signed out of Audiobookshelf");
            }
            AudiobookshelfRequest::ToggleLibrary(id) => {
                self.audiobookshelf.state.toggle_library(&id);
                self.audiobookshelf_saved("Couldn't save the setting")?;
            }
            AudiobookshelfRequest::NextCacheSize => {
                let settings = &mut self.audiobookshelf.state.settings;
                settings.cache_mb = settings.next_cache_mb();
                self.audiobookshelf_saved("Couldn't save the setting")?;
            }
            AudiobookshelfRequest::NextLocation => {
                let settings = &mut self.audiobookshelf.state.settings;
                settings.download_location = settings.download_location.next();
                self.audiobookshelf_saved("Couldn't save the setting")?;
            }
            AudiobookshelfRequest::NextKeepNext => {
                let settings = &mut self.audiobookshelf.state.settings;
                settings.keep_next = settings.next_keep();
                self.audiobookshelf_saved("Couldn't save the setting")?;
            }
            AudiobookshelfRequest::ToggleAutoPodcasts => {
                let settings = &mut self.audiobookshelf.state.settings;
                settings.auto_podcasts = !settings.auto_podcasts;
                self.audiobookshelf_saved("Couldn't save the setting")?;
            }
            AudiobookshelfRequest::FollowPodcast {
                show,
                title,
                follow,
            } => self.abs_follow_podcast(&show, &title, follow)?,
            AudiobookshelfRequest::ToggleCollapseSeries => {
                let settings = &mut self.audiobookshelf.state.settings;
                settings.collapse_series = !settings.collapse_series;
                self.audiobookshelf_saved("Couldn't save the setting")?;
            }
            AudiobookshelfRequest::ToggleDownloadedOnly => {
                let settings = &mut self.audiobookshelf.state.settings;
                settings.downloaded_only = !settings.downloaded_only;
                self.audiobookshelf_saved("Couldn't save the setting")?;
            }
            AudiobookshelfRequest::ToggleSmartContinue => {
                let settings = &mut self.audiobookshelf.state.settings;
                settings.smart_continue = !settings.smart_continue;
                self.audiobookshelf_saved("Couldn't save the setting")?;
            }
            AudiobookshelfRequest::ClearCache => self.audiobookshelf_clear_cache(),
            AudiobookshelfRequest::Browse { library, read } => {
                self.audiobookshelf_browse(library, read);
            }
            AudiobookshelfRequest::SetFinished { item, finished } => {
                self.audiobookshelf_progress(BrowseCall::Finish {
                    item,
                    finished,
                    since: None,
                })?;
            }
            AudiobookshelfRequest::HideFromContinue { progress } => {
                self.audiobookshelf_progress(BrowseCall::Hide {
                    progress,
                    since: None,
                })?;
            }
            AudiobookshelfRequest::AddBookmark { item, time, title } => {
                self.abs_bookmark_request(BookmarkCall::Add { item, time, title })?;
            }
            AudiobookshelfRequest::RenameBookmark { item, time, title } => {
                self.abs_bookmark_request(BookmarkCall::Rename { item, time, title })?;
            }
            AudiobookshelfRequest::DeleteBookmark { item, time } => {
                self.abs_bookmark_request(BookmarkCall::Delete { item, time })?;
            }
            AudiobookshelfRequest::AddToList { list, item } => {
                self.abs_list_request(ListCall::Add { list, item })?;
            }
            AudiobookshelfRequest::RemoveFromList { list, item } => {
                self.abs_list_request(ListCall::Remove { list, item })?;
            }
            AudiobookshelfRequest::NewList {
                kind,
                library,
                name,
                item,
            } => {
                let call = ListCall::New {
                    kind,
                    library,
                    name,
                    item,
                };
                self.abs_list_request(call)?;
            }
            AudiobookshelfRequest::PlayFrom { list, item, start } => {
                self.abs_play_from(list, item, start)?
            }
            AudiobookshelfRequest::Download { item, title } => self.abs_download(item, title)?,
            AudiobookshelfRequest::RemoveDownload { item } => self.abs_remove_download(item)?,
            AudiobookshelfRequest::CancelDownloads => self.abs_cancel_downloads()?,
        }
        self.audiobookshelf_view();
        self.dirty.mark_render();
        Ok(())
    }

    fn audiobookshelf_clear_cache(&mut self) {
        self.audiobookshelf.browser.clear_catalog();
        let dir = self
            .audiobookshelf
            .storage
            .media(&self.model.settings.music_directory)
            .join(account::CACHE_DIR);
        let freed = account::clear_cache(&dir).unwrap_or(0);
        self.ui.flash(if freed == 0 {
            "Catalog cache reset".to_owned()
        } else {
            format!("Cache cleared ({} MB)", freed.div_ceil(1_000_000))
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejected_import_waits_for_an_edit_and_keeps_no_secret() {
        let root = std::env::temp_dir().join(format!("abs-rejection-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join(account::IMPORT_FILE);
        let state = root.join("account.json");
        std::fs::write(&file, "fixture-password").unwrap();
        let stamp = ImportStamp::read(&file).unwrap();
        stamp.remember(&state);
        assert!(ImportStamp::read(&file).unwrap().rejected(&state));
        let marker = std::fs::read_to_string(state.with_extension("rejected")).unwrap();
        assert!(!marker.contains("fixture-password"));
        std::fs::write(&file, "corrected-fixture").unwrap();
        assert!(!ImportStamp::read(&file).unwrap().rejected(&state));
        std::fs::remove_file(file).unwrap();
        std::fs::remove_file(state.with_extension("rejected")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn the_ok_line_names_the_server_version_when_it_sent_one() {
        assert_eq!(said_ok(Some("2.26.0")), "OK, Audiobookshelf 2.26.0");
        assert_eq!(said_ok(Some("")), "OK, Audiobookshelf");
        assert_eq!(said_ok(None), "OK, Audiobookshelf");
    }

    #[test]
    fn a_wrong_password_and_an_unreachable_server_read_as_the_plan_says() {
        assert_eq!(
            Error::WrongCredentials.to_string(),
            "Wrong user name or password."
        );
        let down = Error::Unreachable {
            address: "https://abs.example.com".into(),
        };
        assert!(down.to_string().contains("https://abs.example.com"));
    }
}
