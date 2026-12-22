//! Spotify on the player: the sign-in, the lists, and spotifyd as a source.
//!
//! One queue entry (`Track::spotify`) stands for whatever spotifyd plays;
//! its tags, length and position follow spotifyd's MPRIS metadata. Play,
//! Pause, Previous, Next and the wheel's seek go to spotifyd, and its sound
//! comes back through Reborn's own decoder and output
//! (`reborn_platform::spotify::Audio`, opened in `playback::BoundDecoder`).
//!
//! spotifyd starts when Spotify is first used after a sign-in (opening its
//! page warms it up), not at boot. Network work runs in short worker threads
//! that answer on a channel, as Last.fm's does. No token is ever logged.
use crate::Runtime;
use reborn_core::{PlaybackState, SpotifyRequest, Track};
use reborn_observability::Level;
use reborn_platform::spotify::{self as sp, Command, Daemon, DeviceCode, Paths, Phase, Poll};
use reborn_platform::web_setup::{SpotifyAction, SpotifyStatus};
use reborn_ui::{SpotifyList, SpotifyRow};
use serde_json::json;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

/// A sign-in gives up after this long (Spotify's codes last about as long).
const SIGN_IN_FOR: Duration = Duration::from_secs(15 * 60);
/// After a command, spotifyd's own state is not followed back for a moment:
/// it may still report the state from before.
const SETTLE: Duration = Duration::from_secs(3);
/// spotifyd that stopped by itself is started again at most this often.
const RESTART_AFTER: [u64; 4] = [5, 15, 60, 300];
/// Bound the wait for Wi-Fi, a trusted clock and daemon startup.
const START_TIMEOUT: Duration = Duration::from_secs(45);

pub enum Reply {
    Saved(String, Option<bool>),
    Edited(reborn_core::SpotifyEdit, Result<(), String>),
    Code(Result<DeviceCode, sp::Error>),
    Tested(Result<(), String>),
    Polled(Result<Poll, sp::Error>, Duration),
    /// spotifyd's credentials are ready (or why not).
    Prepared(Result<(), sp::Error>),
    Listing {
        key: String,
        more: bool,
        result: Result<sp::Listing, String>,
    },
}

/// A worker's answer, tagged with the request sequence it belongs to.
type Tagged = (u64, Reply);

pub struct Spotify {
    web_error: Option<String>,
    web_pairing: bool,
    test: Option<bool>,
    editing: bool,
    checking: Option<String>,
    checked: std::collections::HashMap<String, Instant>,
    online: bool,
    last_list: String,
    preview: Option<String>,
    refreshed: std::collections::HashMap<String, Instant>,
    refreshing: std::collections::HashMap<String, Vec<SpotifyRow>>,
    paths: Paths,
    available: bool,
    signed_in: bool,
    /// A sign-in in progress and when it started.
    code: Option<(DeviceCode, Instant)>,
    next_poll: Instant,
    polling: bool,
    busy: bool,
    clock_deadline: Option<Instant>,
    daemon: Option<Daemon>,
    /// Credentials are being prepared before spotifyd starts.
    preparing: bool,
    next_start: Instant,
    failures: usize,
    /// What to play once spotifyd answers.
    pending: Option<Command>,
    /// When Reborn last told spotifyd what to do.
    commanded: Option<Instant>,
    awaiting_pause: bool,
    pause_retries: u8,
    last_sample: Option<Instant>,
    buffering_since: Option<Instant>,
    /// spotifyd's play state has differed from the player's since then:
    /// (Spotify is the entry, the player plays, spotifyd plays).
    differs: Option<((bool, bool, bool), Instant)>,
    /// spotifyd's phase last shown on the Spotify page.
    phase_seen: Option<Phase>,
    /// The song last shown (MPRIS track id) and the refusals already logged.
    song_id: String,
    refused_seen: u64,
    /// The newest request per list: older replies are dropped.
    sequence: u64,
    session_start: u64,
    requests: std::collections::HashMap<String, u64>,
    replies: (Sender<Tagged>, Receiver<Tagged>),
}
impl Spotify {
    pub(crate) fn web_status(&self) -> SpotifyStatus {
        SpotifyStatus {
            available: self.available,
            signed_in: self.signed_in,
            busy: self.busy,
            waiting_for_clock: self.clock_deadline.is_some(),
            user_code: self
                .code
                .as_ref()
                .map(|(c, _)| c.user_code.clone())
                .unwrap_or_default(),
            testing: self.test == Some(false),
            tested: self.test == Some(true),
            error: self.web_error.clone(),
        }
    }

    pub fn load(root: &std::path::Path) -> Self {
        let paths = Paths::new(root);
        Self {
            web_error: None,
            web_pairing: false,
            test: None,
            editing: false,
            checking: None,
            checked: Default::default(),
            online: false,
            last_list: String::new(),
            preview: None,
            refreshed: Default::default(),
            refreshing: Default::default(),
            signed_in: sp::load_account(&paths).is_some(),
            available: sp::installed(),
            paths,
            code: None,
            next_poll: Instant::now(),
            polling: false,
            busy: false,
            clock_deadline: None,
            daemon: None,
            preparing: false,
            next_start: Instant::now(),
            failures: 0,
            pending: None,
            commanded: None,
            awaiting_pause: false,
            pause_retries: 0,
            last_sample: None,
            buffering_since: None,
            differs: None,
            phase_seen: None,
            song_id: String::new(),
            refused_seen: 0,
            sequence: 0,
            session_start: 0,
            requests: Default::default(),
            replies: channel(),
        }
    }
    pub(crate) fn relay(&self) -> Result<sp::Relay, String> {
        self.daemon
            .as_ref()
            .map(Daemon::relay)
            .ok_or_else(|| "Start Spotify to cast".into())
    }

    fn ready(&self) -> bool {
        self.daemon
            .as_ref()
            .is_some_and(|d| d.status().phase == Phase::Ready)
    }
    /// Tell spotifyd; false when it isn't running.
    fn send(&mut self, command: Command) -> bool {
        self.pause_retries = 0;
        self.commanded = Some(Instant::now());
        self.differs = None;
        match command {
            Command::Pause => self.awaiting_pause = true,
            Command::Seek(_) => {}
            _ => self.awaiting_pause = false,
        }
        self.daemon.as_ref().is_some_and(|d| d.send(command))
    }
    // MPRIS reports the same song change for autoplay and for a phone
    // selection. Only a confirmed pause or an explicit local Play re-arms
    // Connect. Retry on fresh Playing samples at most three times.
    fn follow_sample(&mut self, at: Instant, playing: bool) -> bool {
        if Some(at) < self.commanded || self.last_sample.is_some_and(|last| at <= last) {
            return false;
        }
        self.last_sample = Some(at);
        if self.awaiting_pause && playing {
            if self.pause_retries < 3
                && self.commanded.is_some_and(|sent| {
                    at.saturating_duration_since(sent) >= SETTLE * (1 << self.pause_retries)
                })
            {
                self.pause_retries += 1;
                self.commanded = Some(at);
                if let Some(daemon) = &self.daemon {
                    daemon.send(Command::Pause);
                }
            }
            return false;
        }
        self.awaiting_pause = false;
        true
    }

    fn start_expired(&mut self, buffering: bool, now: Instant) -> bool {
        if !buffering {
            self.buffering_since = None;
            return false;
        }
        now.duration_since(*self.buffering_since.get_or_insert(now)) >= START_TIMEOUT
    }
    fn settled(&self) -> bool {
        self.commanded.is_none_or(|at| at.elapsed() > SETTLE)
    }
}

fn playing_uri(id: &str) -> String {
    let Some(id) = id
        .strip_prefix("/spotify/track/")
        .or_else(|| id.strip_prefix("/org/spotify/track/"))
        .or_else(|| id.strip_prefix("spotify:track:"))
    else {
        return "spotify:".into();
    };
    if id.len() == 22 && id.bytes().all(|c| c.is_ascii_alphanumeric()) {
        format!("spotify:track:{id}")
    } else {
        "spotify:".into()
    }
}

/// The Spotify context a song plays in: its playlist or album, Liked Songs,
/// else its own album (top songs, an artist's songs).
pub fn context_for(key: &str, list: &SpotifyList, row: &SpotifyRow) -> Option<String> {
    let (kind, id) = reborn_ui::spotify_list_kind(key);
    match kind {
        "playlist-tracks" => Some(format!("spotify:playlist:{id}")),
        "album-tracks" => Some(format!("spotify:album:{id}")),
        "liked-songs" if list.context.is_some() => list.context.clone(),
        _ if !row.id.is_empty() => Some(format!("spotify:album:{}", row.id)),
        _ => None,
    }
}

/// A list key as the helper's command and argument.
fn command_of(key: &str) -> Option<(&str, &str)> {
    let (kind, id) = reborn_ui::spotify_list_kind(key);
    let command = match kind {
        "playlist-tracks" | "album-tracks" | "artist-albums" | "artist-top-tracks"
        | "artist-all-tracks" | "search" => kind,
        "playlists" | "liked-songs" | "saved-albums" | "followed-artists" if id.is_empty() => kind,
        _ => return None,
    };
    Some((command, id))
}

impl Runtime {
    pub(crate) fn spotify_web_action(&mut self, action: SpotifyAction) {
        if self.spotify.test == Some(false) && action != SpotifyAction::Disconnect {
            return;
        }
        self.spotify.web_error = None;
        self.spotify.test = None;
        let result = match action {
            SpotifyAction::Connect
                if !self.spotify.signed_in && self.spotify.code.is_none() && !self.spotify.busy =>
            {
                let result = self.spotify_request(SpotifyRequest::Connect);
                self.spotify.web_pairing = result.is_ok();
                result
            }
            SpotifyAction::Cancel if self.spotify.code.is_some() || self.spotify.busy => {
                self.spotify_request(SpotifyRequest::Cancel)
            }
            SpotifyAction::Disconnect => self.spotify_request(SpotifyRequest::Disconnect),
            SpotifyAction::Test if self.spotify.signed_in => self.spotify_web_test(),
            _ => return,
        };
        if let Err(e) = result {
            self.spotify.web_error = Some(e);
        }
    }

    pub(crate) fn spotify_web_closed(&mut self) {
        if self.spotify.web_pairing {
            self.spotify_web_action(SpotifyAction::Cancel);
            self.spotify.web_pairing = false;
        }
    }

    fn spotify_web_test(&mut self) -> Result<(), String> {
        if !self.online() {
            return Err("Connect the Y2 to Wi-Fi first.".into());
        }
        let now = self
            .trusted_unix()
            .ok_or("Wait for the Y2 clock to sync.")?
            .max(0) as u64;
        let paths = self.spotify.paths.clone();
        // Exercise the authenticated library path, without starting or interrupting audio.
        if !self.spotify_spawn("spotify-check", move || {
            Reply::Tested(sp::browse(&paths, "playlists", "", "", now).map(|_| ()))
        }) {
            return Err("Could not start the connection test.".into());
        }
        self.spotify.test = Some(false);
        Ok(())
    }

    fn spotify_spawn(&self, name: &str, job: impl FnOnce() -> Reply + Send + 'static) -> bool {
        let reply = self.spotify.replies.0.clone();
        let sequence = self.spotify.sequence;
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let _ = reply.send((sequence, job()));
            })
            .is_ok()
    }
    /// What the Spotify page shows (sign-in, problems, the song).
    pub(crate) fn spotify_view(&mut self) {
        let s = &self.spotify;
        let approval = s.code.as_ref().map(|(c, _)| c.url.clone());
        let code = if approval == self.ui.spotify.approval {
            self.ui.spotify.code.clone()
        } else {
            approval
                .as_deref()
                .and_then(|url| reborn_ui::qr::encode(url.as_bytes()))
        };
        let view = &mut self.ui.spotify;
        view.available = s.available;
        view.signed_in = s.signed_in;
        view.user_code = s
            .code
            .as_ref()
            .map(|(c, _)| c.user_code.clone())
            .unwrap_or_default();
        view.approval = approval;
        view.code = code;
        view.busy = s.busy;
        view.waiting_for_clock = s.clock_deadline.is_some();
        view.problem = match s.daemon.as_ref().map(Daemon::status) {
            Some(status) => match status.phase {
                Phase::Failed(reason) => Some(reason),
                Phase::Starting => Some("Starting Spotify…".into()),
                Phase::Ready => None,
            },
            None if s.preparing => Some("Starting Spotify…".into()),
            None => None,
        };
        self.dirty.mark_render();
    }

    pub(crate) fn spotify_request(&mut self, request: SpotifyRequest) -> Result<(), String> {
        let key = match &request {
            SpotifyRequest::Load(key) | SpotifyRequest::More(key) => Some(key.clone()),
            _ => None,
        };
        let result = self.spotify_request_inner(request);
        if let (Some(key), Err(message)) = (key, &result) {
            if let Some(list) = self.ui.spotify.lists.get_mut(&key) {
                list.loading = false;
                list.error = Some(message.clone());
            }
        }
        self.spotify_view();
        result
    }

    fn spotify_request_inner(&mut self, request: SpotifyRequest) -> Result<(), String> {
        let needs_network = !matches!(request, SpotifyRequest::Cancel | SpotifyRequest::Disconnect);
        if needs_network && !self.spotify.available {
            return Err("Spotify isn't installed on this player".into());
        }
        if needs_network && !self.online() {
            return Err("Connect to Wi-Fi first".into());
        }
        match request {
            SpotifyRequest::Connect if self.spotify.busy => Ok(()),
            // Certificate checks need the right date.
            SpotifyRequest::Connect if self.trusted_unix().is_none() => {
                self.spotify.busy = true;
                self.spotify.clock_deadline = Some(Instant::now() + Duration::from_secs(90));
                Ok(())
            }
            SpotifyRequest::Connect => {
                self.spotify.web_error = None;
                self.spotify.busy =
                    self.spotify_spawn("spotify-code", || Reply::Code(sp::request_code()));
                if !self.spotify.busy {
                    return Err("Could not start Spotify sign-in.".into());
                }
                Ok(())
            }
            SpotifyRequest::Cancel => {
                self.spotify_reset_requests();
                self.spotify.code = None;
                Ok(())
            }
            SpotifyRequest::Disconnect => {
                self.invalidate_artwork();
                self.spotify_forget();
                if let Some(error) = &self.spotify.web_error {
                    return Err(error.clone());
                }
                self.ui.flash("Disconnected from Spotify");
                Ok(())
            }
            SpotifyRequest::Edit(edit) => self.spotify_edit(edit),
            SpotifyRequest::Load(key) => self.spotify_load(key, None),
            SpotifyRequest::More(key) => {
                let cursor = self.ui.spotify.lists.get(&key).and_then(|l| l.next.clone());
                match cursor {
                    Some(cursor) => self.spotify_load(key, Some(cursor)),
                    None => Ok(()),
                }
            }
            SpotifyRequest::Play { list, index } => {
                let l = self
                    .ui
                    .spotify
                    .lists
                    .get(&list)
                    .ok_or("Spotify list not found")?;
                let row = l.rows.get(index).ok_or("Spotify song not found")?;
                if row.uri.is_empty() {
                    return Err("Spotify can't play this song".into());
                }
                let command = match context_for(&list, l, row) {
                    Some(context) => Command::PlayInContext {
                        context,
                        track: row.uri.clone(),
                    },
                    None => Command::OpenUri(row.uri.clone()),
                };
                let mut track = Track::spotify(&row.uri, &row.title);
                track.artist = row.detail.clone();
                self.spotify_play(command, track, &l.title.clone(), row.image.clone())
            }
            SpotifyRequest::PlayAll(list) => {
                let l = self
                    .ui
                    .spotify
                    .lists
                    .get(&list)
                    .ok_or("Spotify list not found")?;
                let (kind, id) = reborn_ui::spotify_list_kind(&list);
                let uri = match kind {
                    "playlist-tracks" => format!("spotify:playlist:{id}"),
                    "album-tracks" => format!("spotify:album:{id}"),
                    _ => match (&l.context, l.rows.first()) {
                        (Some(context), Some(first)) => {
                            let title = l.title.clone();
                            let command = Command::PlayInContext {
                                context: context.clone(),
                                track: first.uri.clone(),
                            };
                            let track = Track::spotify(&first.uri, &first.title);
                            return self.spotify_play(command, track, &title, first.image.clone());
                        }
                        _ => return Err("Spotify can't play this list".into()),
                    },
                };
                let title = l.title.clone();
                let track = Track::spotify(&uri, &title);
                self.spotify_play(Command::OpenUri(uri), track, &title, None)
            }
        }
    }

    fn spotify_edit(&mut self, edit: reborn_core::SpotifyEdit) -> Result<(), String> {
        if self.spotify.editing {
            return Err("Another Spotify edit is in progress".into());
        }
        let now = self
            .trusted_unix()
            .ok_or("Waiting for network time. Try again shortly.")?;
        let paths = self.spotify.paths.clone();
        self.spotify.editing = self.spotify_spawn("spotify-edit", move || {
            let result = sp::edit(&paths, &edit, now as u64);
            Reply::Edited(edit, result)
        });
        if !self.spotify.editing {
            return Err("Could not start Spotify edit".into());
        }
        self.ui.flash("Updating Spotify...");
        Ok(())
    }

    fn spotify_load(&mut self, key: String, cursor: Option<String>) -> Result<(), String> {
        if key.starts_with("search:") {
            self.spotify
                .requests
                .retain(|k, _| !k.starts_with("search:") || k == &key);
            self.spotify
                .refreshed
                .retain(|k, _| !k.starts_with("search:") || k == &key);
            self.ui
                .spotify
                .lists
                .retain(|k, _| !k.starts_with("search:") || k == &key);
        }
        let (command, arg) = command_of(&key).ok_or("unknown Spotify list")?;
        let (command, arg) = (command.to_owned(), arg.to_owned());
        self.spotify.sequence += 1;
        self.spotify
            .requests
            .insert(key.clone(), self.spotify.sequence);
        let paths = self.spotify.paths.clone();
        let more = cursor.is_some();
        if !more {
            self.spotify.refreshing.remove(&key);
        }

        let now = self.trusted_unix().unwrap_or(0).max(0) as u64;
        let started = self.spotify_spawn("spotify-list", move || Reply::Listing {
            result: sp::browse(&paths, &command, &arg, cursor.as_deref().unwrap_or(""), now),
            key,
            more,
        });
        if !started {
            return Err("Couldn't ask Spotify".into());
        }
        // Lists come faster while spotifyd starts alongside.
        self.spotify_start();
        Ok(())
    }

    /// Start playing on spotifyd; the queue becomes the Spotify entry.
    fn spotify_play(
        &mut self,
        command: Command,
        track: Track,
        source: &str,
        image: Option<String>,
    ) -> Result<(), String> {
        self.watch.select();
        self.save_book();
        if matches!(
            self.model.playback,
            PlaybackState::Playing | PlaybackState::Buffering
        ) && !self.model.current().is_some_and(Track::is_spotify)
        {
            self.model.invalidate();
            self.playback.stop(self.model.generation);
        }
        let same_song = self.model.current().is_some_and(|t| {
            t.is_spotify()
                && t.path == track.path
                && track
                    .path
                    .to_str()
                    .is_some_and(|s| s.starts_with("spotify:track:"))
        });
        self.model.replace_queue(vec![track.clone()], 0)?;
        let label = if source.starts_with("Spotify") {
            source.to_owned()
        } else {
            format!("Spotify: {source}")
        };
        self.model.set_source(label, None);
        self.seek_until = None;
        self.model.position_ms = 0;
        // Until spotifyd answers and the sound arrives.
        self.model.playback = PlaybackState::Buffering;
        self.spotify.buffering_since = None;
        self.spotify.song_id.clear();
        // The list already knows the album while spotifyd is opening the stream.
        if same_song && self.spotify_cover.is_some() {
            if self.art {
                self.art_owner = crate::runtime::art_owner_of(&self.model);
            }
        } else {
            self.spotify_art(image.as_deref().unwrap_or(""), false);
        }
        self.ui.spotify.song = Some((track.title.clone(), track.artist.clone()));
        self.spotify.pending = Some(command);
        self.log.emit(
            Level::Info,
            "spotify",
            "play_requested",
            "Spotify playback requested",
            None,
            json!({"running": self.spotify.daemon.is_some()}),
        );
        self.spotify_start();
        self.spotify_flush_pending()
    }

    /// Hand the waiting play to spotifyd once it answers, then listen.
    fn spotify_flush_pending(&mut self) -> Result<(), String> {
        // Paused while it waited: it starts when Play is pressed.
        if !self.spotify.ready() || self.model.playback == PlaybackState::Paused {
            return Ok(());
        }
        let Some(command) = self.spotify.pending.take() else {
            return Ok(());
        };
        if !self.spotify.send(command) {
            self.pause();
            return Err("Spotify isn't answering".into());
        }
        if self.model.current().is_some_and(Track::is_spotify) {
            if let Err(error) = self.load() {
                self.pause();
                return Err(error);
            }
        }
        Ok(())
    }

    /// Start spotifyd if it should run and does not (credentials first).
    fn spotify_start(&mut self) {
        let s = &self.spotify;
        if !s.available
            || !s.signed_in
            || s.daemon.is_some()
            || s.preparing
            || Instant::now() < s.next_start
            || !self.online()
        {
            return;
        }
        let Some(now) = self.trusted_unix() else {
            return;
        };
        let paths = self.spotify.paths.clone();
        self.spotify.preparing = self.spotify_spawn("spotify-prepare", move || {
            Reply::Prepared(sp::prepare(&paths, now.max(0) as u64))
        });
    }

    /// Before local music starts: Spotify pauses (both would play at once).
    pub(crate) fn spotify_yield(&mut self) {
        if self.model.current().is_some_and(Track::is_spotify) {
            return;
        }
        self.spotify.pending = None;
        if self
            .spotify
            .daemon
            .as_ref()
            .is_some_and(|d| d.status().playing)
        {
            self.spotify.send(Command::Pause);
        }
    }

    /// Mirror changes initiated with the Chromecast remote.
    pub(crate) fn spotify_receiver_state(&mut self, playing: bool) {
        if self.model.current().is_some_and(Track::is_spotify)
            && self.spotify.pending.is_none()
            && self.spotify.ready()
        {
            self.spotify.send(if playing {
                Command::Play
            } else {
                Command::Pause
            });
        }
    }

    pub(crate) fn spotify_pause(&mut self) {
        if self.model.current().is_some_and(Track::is_spotify) && self.spotify.daemon.is_some() {
            self.spotify.send(Command::Pause);
        }
    }

    /// Play on the paused Spotify entry: spotifyd first, then the output as
    /// for any song (`None`); after a restart of the player, Spotify starts
    /// over with the entry (`Some`). Pausing goes through `spotify_pause`.
    pub(crate) fn spotify_toggle(&mut self) -> Option<Result<(), String>> {
        if !self.model.current().is_some_and(Track::is_spotify)
            || matches!(
                self.model.playback,
                PlaybackState::Playing | PlaybackState::Buffering
            )
        {
            return None;
        }
        if !self.online() {
            return Some(Err("Connect to Wi-Fi first".into()));
        }
        self.watch.select();
        self.spotify.buffering_since = None;
        if self.spotify.pending.is_some() {
            self.model.playback = PlaybackState::Buffering;
            return Some(self.spotify_flush_pending());
        }
        if self.spotify.daemon.is_some() {
            if !self.spotify.send(Command::Play) {
                return Some(Err("Spotify is not responding".into()));
            }
            return None;
        }
        let track = self.model.current().cloned()?;
        let uri = track.path.to_string_lossy().into_owned();
        // An entry Spotify started by itself names nothing to start again.
        if !uri.starts_with("spotify:") || uri == "spotify:" {
            return Some(Err("Choose something to play in Spotify".into()));
        }
        if !self.spotify.signed_in {
            return Some(Err("Connect Spotify first".into()));
        }
        let source = self.model.queue_source.clone();
        Some(self.spotify_play(Command::OpenUri(uri), track, &source, None))
    }

    /// Previous/Next on the Spotify entry move through spotifyd's own queue.
    pub(crate) fn spotify_step(&mut self, delta: i32) -> bool {
        if !self.model.current().is_some_and(Track::is_spotify) {
            return false;
        }
        self.spotify.send(if delta > 0 {
            Command::Next
        } else {
            Command::Previous
        });
        true
    }

    pub(crate) fn spotify_seek(&mut self) {
        let Some(status) = self.spotify.daemon.as_ref().map(Daemon::status) else {
            return;
        };
        let delta = self.model.position_ms as i64 - status.position_now() as i64;
        if !self.spotify.send(Command::Seek(delta)) {
            self.ui.flash("Spotify is not responding");
        }
    }

    pub(crate) fn spotify_suspend_metadata(&mut self) {
        self.spotify.paths.maintain_metadata(false);
        self.spotify.online = false;
    }

    fn spotify_reset_requests(&mut self) {
        self.spotify.sequence += 1;
        self.spotify.session_start = self.spotify.sequence;
        self.spotify.web_pairing = false;
        self.spotify.web_error = None;
        self.spotify.test = None;
        self.spotify.polling = false;
        self.spotify.clock_deadline = None;
        self.spotify.editing = false;
        self.spotify.checking = None;
        self.spotify.busy = false;
        self.spotify.preparing = false;
        self.spotify.requests.clear();
        self.spotify.preview = None;
        self.spotify.checked.clear();
        self.spotify.refreshed.clear();
        self.spotify.refreshing.clear();
        self.spotify.last_list.clear();
    }

    fn spotify_forget(&mut self) {
        self.spotify_reset_requests();
        if self.model.current().is_some_and(Track::is_spotify) {
            if self.casting() {
                self.cast_pause();
            }
            self.model.invalidate();
            self.playback.stop(self.model.generation);
            self.model.playback = PlaybackState::Stopped;
        }
        self.spotify.daemon = None;
        self.spotify.pending = None;
        self.spotify.code = None;
        if let Err(e) = sp::forget(&self.spotify.paths) {
            self.spotify.web_error = Some("Could not remove the saved Spotify session.".into());
            self.log.emit(
                Level::Warn,
                "spotify",
                "forget_failed",
                "Spotify sign-in not removed",
                None,
                json!({"error": e.to_string()}),
            );
        }
        if self.spotify_cover.take().is_some() {
            self.radio_art = None;
            self.radio_art_pending = None;
            self.art = false;
        }
        self.spotify.signed_in = sp::load_account(&self.spotify.paths).is_some();
        self.ui.spotify.lists.clear();
        self.ui.spotify.library_edits.clear();
        self.ui.spotify.song = None;
        self.log.emit(
            Level::Info,
            "spotify",
            "disconnected",
            "Spotify disconnected",
            None,
            json!({}),
        );
    }

    fn spotify_wait_for_clock(&mut self) {
        let Some(deadline) = self.spotify.clock_deadline else {
            return;
        };
        let ready = self.trusted_unix().is_some();
        if !ready && Instant::now() < deadline {
            return;
        }
        self.spotify.clock_deadline = None;
        self.spotify.busy = false;
        let result = if ready {
            self.spotify_request_inner(SpotifyRequest::Connect)
        } else {
            Err("Clock sync timed out. Check Wi-Fi and try again.".into())
        };
        if let Err(message) = result {
            self.spotify.web_pairing = false;
            self.spotify.web_error = Some(message.clone());
            self.ui.flash(message);
        }
        self.spotify_view();
    }

    /// Warm the playlist index on entry and one unopened playlist after
    /// the wheel settles. Opening it adopts the in-flight request and rows.
    fn spotify_preview(&mut self) {
        use reborn_core::Screen;
        let m = &self.model;
        if m.screen_off
            || m.navigation.modal.is_some()
            || m.battery_saver_active()
            || !self.spotify.available
            || self.spotify.busy
            || self.spotify.editing
            || self.spotify.pending.is_some()
            || m.playback == PlaybackState::Buffering
            || !matches!(m.screen, Screen::Spotify | Screen::SpotifyList)
        {
            return;
        }
        let lists = &mut self.ui.spotify.lists;
        let target = if m.screen == Screen::Spotify {
            if lists.contains_key("playlists") {
                return;
            }
            "playlists".to_owned()
        } else {
            let key = reborn_ui::spotify_filter(&m.navigation.filter).0;
            if self.spotify.preview.as_deref() == Some(key) {
                self.spotify.preview = None;
            }
            if key != "playlists" || self.last_activity.elapsed() < Duration::from_millis(550) {
                return;
            }
            let Some(row) = lists.get(key).and_then(|l| l.rows.get(m.navigation.focus)) else {
                return;
            };
            if row.id.is_empty() {
                return;
            }
            format!("playlist-tracks:{}", row.id)
        };
        if lists.contains_key(&target) || lists.values().any(|l| l.loading) {
            return;
        }
        if let Some(old) = self.spotify.preview.replace(target.clone()) {
            // spotify_open gives an explicitly visited list its title.
            if lists.get(&old).is_some_and(|l| l.title.is_empty()) {
                lists.remove(&old);
                self.spotify.refreshed.remove(&old);
                self.spotify.requests.remove(&old);
            }
        }
        lists.entry(target.clone()).or_default().loading = true;
        let _ = self.spotify_request(SpotifyRequest::Load(target));
    }

    /// Revalidate on return and prefetch before the wheel reaches the last song.
    fn spotify_browse_tick(&mut self) {
        if !self.spotify.signed_in {
            return;
        }
        let online = self.online();
        if online || self.spotify.online {
            self.spotify.paths.maintain_metadata(online);
        }
        let connected = online && !self.spotify.online;
        if connected {
            for list in self.ui.spotify.lists.values_mut() {
                if list.error.is_some() {
                    list.stale = true;
                }
            }
        }
        self.spotify.online = online;
        if online {
            self.spotify_preview();
        }
        if self.model.screen != reborn_core::Screen::SpotifyList {
            self.spotify.last_list.clear();
            return;
        }
        let key = reborn_ui::spotify_filter(&self.model.navigation.filter).0;
        if !online || self.model.navigation.modal.is_some() || command_of(key).is_none() {
            return;
        }
        let entered = self.spotify.last_list != key;
        if entered {
            self.spotify.last_list = key.into();
        }
        let Some(list) = self.ui.spotify.lists.get_mut(key) else {
            return;
        };
        if list.loading {
            return;
        }
        let expired = self
            .spotify
            .refreshed
            .get(key)
            .is_some_and(|t| t.elapsed() >= Duration::from_secs(60));
        let refresh = connected || (entered && (expired || list.stale || list.error.is_some()));
        let prefetch = list.next.is_some()
            && list.error.is_none()
            && (matches!(key, "followed-artists" | "saved-albums")
                || self.model.navigation.focus.saturating_add(20) >= list.rows.len());
        if refresh || prefetch {
            list.loading = true;
            let request = if refresh {
                SpotifyRequest::Load(key.into())
            } else {
                SpotifyRequest::More(key.into())
            };
            let _ = self.spotify_request(request);
        }
    }
    fn spotify_saved_tick(&mut self) {
        if !self.spotify.signed_in || self.spotify.editing || self.spotify.checking.is_some() {
            return;
        }
        let uri = match self.model.navigation.context_key.as_deref() {
            Some(k) if k.starts_with("sp_now:") => k.trim_start_matches("sp_now:").to_owned(),
            Some(k) if k.starts_with("spotify_hit:") => reborn_ui::spotify_filter(k).1.to_owned(),
            _ if self.model.screen == reborn_core::Screen::SpotifyList
                && self.model.navigation.filter.starts_with("artist:") =>
            {
                format!(
                    "spotify:{}",
                    reborn_ui::spotify_filter(&self.model.navigation.filter).0
                )
            }
            _ => return,
        };
        if self
            .spotify
            .checked
            .get(&uri)
            .is_some_and(|t| t.elapsed() < Duration::from_secs(90))
            || uri.starts_with("spotify:playlist:")
            || !self.online()
        {
            return;
        }
        let Some(now) = self.trusted_unix() else {
            return;
        };
        let paths = self.spotify.paths.clone();
        self.spotify.checked.insert(uri.clone(), Instant::now());
        self.spotify.checking = Some(uri.clone());
        if !self.spotify_spawn("spotify-saved", move || {
            let value = sp::saved(&paths, &uri, now as u64);
            Reply::Saved(uri, value)
        }) {
            self.spotify.checking = None;
        }
    }
    pub(crate) fn spotify_tick(&mut self) {
        self.spotify_wait_for_clock();
        self.spotify_browse_tick();
        self.spotify_saved_tick();
        let replies: Vec<Tagged> = self.spotify.replies.1.try_iter().collect();
        for (sequence, reply) in replies {
            self.spotify_reply(sequence, reply);
        }
        if let Some(started) = self.spotify.code.as_ref().map(|c| c.1) {
            if started.elapsed() > SIGN_IN_FOR
                || self
                    .spotify
                    .code
                    .as_ref()
                    .is_some_and(|(code, _)| Instant::now() >= code.expires)
            {
                self.spotify_reset_requests();
                self.spotify.code = None;
                self.spotify.web_error = Some("Spotify sign-in timed out. Try again.".into());
                self.ui.flash("The Spotify sign-in timed out");
                self.spotify_view();
            } else if !self.spotify.polling
                && Instant::now() >= self.spotify.next_poll
                && self.online()
            {
                let now = self.trusted_unix().unwrap_or(0).max(0) as u64;
                if let Some((mut code, _)) = self.spotify.code.clone() {
                    self.spotify.polling = self.spotify_spawn("spotify-poll", move || {
                        Reply::Polled(sp::poll(&mut code, now), code.interval)
                    });
                }
            }
        }
        // The command can have left pending while the decoder still waits
        // for the first PCM bytes. Bound that wait even if MPRIS goes away.
        let buffering = self.model.playback == PlaybackState::Buffering
            && self.model.current().is_some_and(Track::is_spotify);
        if self.spotify.start_expired(buffering, Instant::now()) {
            self.timeout_log("Spotify startup", START_TIMEOUT.as_secs());
            self.expire_audio();
            self.ui.flash("Spotify timed out. Press Play to retry");
        } else if buffering && self.spotify.pending.is_some() {
            self.spotify_start();
        }
        // Opening Spotify warms spotifyd up for the first song.
        if matches!(
            self.model.screen,
            reborn_core::Screen::Spotify | reborn_core::Screen::SpotifyList
        ) && self.spotify.code.is_none()
        {
            self.spotify_start();
        }
        self.spotify_follow();
    }

    /// spotifyd's side: it stopped, it answers now, its song and state.
    fn spotify_follow(&mut self) {
        let Some(status) = self.spotify.daemon.as_ref().map(Daemon::status) else {
            return;
        };
        if self.spotify.phase_seen.as_ref() != Some(&status.phase) {
            self.spotify.phase_seen = Some(status.phase.clone());
            self.spotify_view();
        }
        if let Phase::Failed(reason) = &status.phase {
            let wait = RESTART_AFTER[self.spotify.failures.min(RESTART_AFTER.len() - 1)];
            self.log.emit(
                Level::Warn,
                "spotify",
                "daemon_stopped",
                reason,
                None,
                json!({"restart_in_s": wait}),
            );
            self.spotify.failures += 1;
            self.spotify.daemon = None;
            self.spotify.next_start = Instant::now() + Duration::from_secs(wait);
            if self.model.current().is_some_and(Track::is_spotify)
                && self.spotify.pending.is_none()
                && matches!(
                    self.model.playback,
                    PlaybackState::Playing | PlaybackState::Buffering
                )
            {
                self.pause();
                self.ui.flash("Spotify stopped. Press Play to retry");
            }
            self.spotify_view();
            return;
        }
        if status.refused != self.spotify.refused_seen {
            self.spotify.refused_seen = status.refused;
            if let Some((command, error)) = &status.last_refusal {
                self.log.emit(
                    Level::Warn,
                    "spotify",
                    "command_refused",
                    "spotifyd refused a command",
                    None,
                    json!({"command": command, "error": error}),
                );
                if self.model.current().is_some_and(Track::is_spotify) {
                    if matches!(*command, "open_uri" | "play_in_context" | "play") {
                        self.pause();
                        self.ui.flash("Spotify couldn't start playback");
                    } else if *command != "pause" {
                        self.ui.flash("Spotify couldn't complete that action");
                    }
                }
            }
        }
        if status.phase == Phase::Ready
            && self.spotify.pending.is_some()
            && self.model.playback == PlaybackState::Buffering
        {
            self.spotify.failures = 0;
            if let Err(e) = self.spotify_flush_pending() {
                self.pause();
                self.ui.flash(e);
            }
            self.spotify_view();
        }
        let current = self.model.current().is_some_and(Track::is_spotify);
        if !current && self.spotify_cover.is_some() {
            self.spotify_cover = None;
            if self.ui.radio.now.is_none() {
                self.radio_art = None;
                self.radio_art_pending = None;
            }
        }
        // A status sampled before our play/seek command still describes
        // the previous song or position.
        self.watch.spotify_state = if !status.active {
            "inactive"
        } else if status.playing {
            "playing"
        } else {
            "paused"
        };
        let Some(at) = status.read_at.filter(|_| status.active) else {
            self.spotify.differs = None;
            return;
        };
        if self.spotify.last_sample == Some(at) {
            return;
        }
        let follow = self.spotify.follow_sample(at, status.playing);
        if self.video_owned() {
            self.spotify.differs = None;
            return;
        }
        if current && self.spotify.pending.is_none() && follow {
            if let Some(song) = &status.song {
                let position = self.model.queue_position;
                if self.spotify.song_id != song.id {
                    self.seek_until = None;
                    self.spotify.song_id = song.id.clone();
                    let uri = playing_uri(&song.id);
                    let same_song = uri != "spotify:"
                        && self
                            .model
                            .current()
                            .is_some_and(|track| track.path.to_str() == Some(uri.as_str()));
                    if let Some(track) = self.model.queue.get_mut(position) {
                        // Spotifyd can advance independently of the original selection.
                        track.path = uri.into();
                        track.title = song.title.clone();
                        track.artist = song.artist.clone();
                        track.album = song.album.clone();
                        track.album_artist = song.artist.clone();
                        track.duration_ms = song.length_ms;
                    }
                    self.ui.spotify.song = Some((song.title.clone(), song.artist.clone()));
                    self.spotify_art(&song.art_url, same_song);
                    self.airplay_progress = None;
                    self.dirty.mark_render();
                } else if !song.art_url.is_empty()
                    && self
                        .spotify_cover
                        .as_ref()
                        .is_none_or(|(_, u)| u != &song.art_url)
                {
                    // MPRIS sometimes publishes the artwork after the track id.
                    self.spotify_art(&song.art_url, true);
                }
                if self.seek_until.is_some() {
                    return;
                }
                let position_ms = status.position_now();
                if position_ms / 1000 != self.model.position_ms / 1000 {
                    self.dirty.mark_render();
                }
                self.model.position_ms = position_ms;
            }
        }
        if !follow || !self.spotify.settled() || self.spotify.pending.is_some() {
            self.spotify.differs = None;
            return;
        }
        let ours = matches!(
            self.model.playback,
            PlaybackState::Playing | PlaybackState::Buffering
        );
        let state = (current, ours, status.playing);
        // A song change can show "Paused" for a moment: only a difference
        // that lasts is followed.
        let lasting = match self.spotify.differs {
            Some((seen, since)) if seen == state => {
                at.saturating_duration_since(since) >= Duration::from_secs(2)
            }
            _ => {
                self.spotify.differs = Some((state, at));
                false
            }
        };
        if !lasting {
            return;
        }
        self.spotify.differs = None;
        match state {
            // Paused from a phone (Spotify Connect) or at the end of the list.
            (true, true, false) => self.pause(),
            // Resumed from a phone (not after a failure: that would retry
            // for as long as spotifyd plays).
            (true, false, true) if self.model.playback == PlaybackState::Paused => {
                if let Err(e) = self.load() {
                    self.ui.flash(e);
                }
            }
            // Started from a phone while the player was quiet: listen.
            (false, false, true) => {
                let track = Track::spotify("spotify:", "Spotify");
                if self.model.replace_queue(vec![track], 0).is_ok() {
                    self.model.set_source("Spotify", None);
                    self.spotify.song_id.clear();
                    if let Err(e) = self.load() {
                        self.ui.flash(e);
                    }
                }
            }
            // Local music plays: Spotify waits.
            (false, true, true) => {
                self.spotify.send(Command::Pause);
            }
            _ => {}
        }
    }

    /// Use the row art before playback starts and upgrade it when spotifyd
    /// supplies a larger image. A missing URL cannot erase a matching cover.
    fn spotify_art(&mut self, url: &str, same_song: bool) {
        if let Some((key, old)) = &self.spotify_cover {
            if old == url || (same_song && url.is_empty()) {
                if self.art && self.radio_art == Some(*key) {
                    self.art_owner = crate::runtime::art_owner_of(&self.model);
                }
                return;
            }
        }
        // Upgrade a list thumbnail without blanking it during the fetch.
        if !same_song || self.spotify_cover.is_none() {
            self.art = false;
        }
        self.radio_art = None;
        self.radio_art_pending = None;
        self.spotify_cover =
            (!url.is_empty()).then(|| (reborn_core::logo_key(url), url.to_owned()));
    }

    fn spotify_edited(&mut self, edit: reborn_core::SpotifyEdit) {
        use reborn_core::SpotifyEdit;
        let (key, message) = match edit {
            SpotifyEdit::Queue(_) => {
                self.ui.flash("Added to Spotify queue");
                return;
            }
            SpotifyEdit::ToggleShuffle => {
                self.ui.flash("Spotify shuffle changed");
                return;
            }
            SpotifyEdit::Add { playlist, .. } => {
                (format!("playlist-tracks:{playlist}"), "Added to playlist")
            }
            SpotifyEdit::Library { uri, save } => {
                let (key, added, removed) = if uri.starts_with("spotify:album:") {
                    ("saved-albums", "Album saved", "Album removed")
                } else if uri.starts_with("spotify:artist:") {
                    ("followed-artists", "Following artist", "Unfollowed artist")
                } else {
                    (
                        "liked-songs",
                        "Added to Liked Songs",
                        "Removed from Liked Songs",
                    )
                };
                if self.spotify.checking.as_ref() == Some(&uri) {
                    self.spotify.checking = None;
                }
                self.spotify.checked.insert(uri.clone(), Instant::now());
                self.ui.spotify.library_edits.insert(uri, save);
                (key.to_owned(), if save { added } else { removed })
            }
        };
        self.ui.flash(message);
        // Drop replies requested before the write. Refresh an open list immediately.
        self.spotify.requests.remove(&key);
        if let Some(list) = self.ui.spotify.lists.get_mut(&key) {
            list.stale = true;
            list.loading = false;
            if self.model.screen == reborn_core::Screen::SpotifyList
                && reborn_ui::spotify_filter(&self.model.navigation.filter).0 == key
            {
                list.loading = true;
                let _ = self.spotify_request(SpotifyRequest::Load(key));
            }
        }
    }

    fn spotify_reply(&mut self, sequence: u64, reply: Reply) {
        if sequence < self.spotify.session_start {
            return;
        }
        match reply {
            Reply::Saved(uri, value) => {
                if let Some(value) = value.filter(|_| self.spotify.checking.as_ref() == Some(&uri))
                {
                    self.ui.spotify.library_edits.insert(uri.clone(), value);
                }
                if self.spotify.checking.as_ref() == Some(&uri) {
                    self.spotify.checking = None;
                }
            }
            Reply::Edited(edit, result) => {
                self.spotify.editing = false;
                match result {
                    Err(error) => self.ui.flash(error),
                    Ok(()) => self.spotify_edited(edit),
                }
            }
            Reply::Tested(result) => {
                self.spotify.test = result.is_ok().then_some(true);
                self.spotify.web_error = result.err();
            }
            Reply::Code(result) => {
                self.spotify.busy = false;
                match result {
                    Ok(code) => {
                        self.spotify.next_poll = Instant::now() + code.interval;
                        self.spotify.code = Some((code, Instant::now()));
                    }
                    Err(e) => {
                        self.spotify.web_pairing = false;
                        self.spotify.web_error = Some(e.message());
                        self.ui.flash(e.message());
                    }
                }
            }
            Reply::Polled(result, interval) => {
                self.spotify.polling = false;
                let Some((code, _)) = self.spotify.code.as_mut() else {
                    return;
                };
                code.interval = interval;
                match result {
                    Ok(Poll::Pending) => {
                        self.spotify.next_poll = Instant::now() + interval;
                    }
                    Ok(Poll::Approved(account)) => {
                        self.spotify.code = None;
                        let from_web = std::mem::take(&mut self.spotify.web_pairing);
                        if let Err(e) = sp::sign_in(&self.spotify.paths, &account) {
                            self.spotify.web_error = Some("Could not save Spotify sign-in.".into());
                            self.ui
                                .flash(format!("Couldn't save the Spotify sign-in: {e}"));
                            return self.spotify_view();
                        }
                        if from_web {
                            self.ui.web_setup.saved += 1;
                        }
                        // Discard late answers from the previous sign-in.
                        self.spotify_reset_requests();
                        self.spotify.signed_in = true;
                        self.spotify.daemon = None;
                        self.spotify.failures = 0;
                        self.spotify.next_start = Instant::now();
                        self.ui.spotify.lists.clear();
                        self.ui.spotify.library_edits.clear();
                        self.ui.flash("Spotify connected");
                        self.log.emit(
                            Level::Info,
                            "spotify",
                            "connected",
                            "Spotify connected",
                            None,
                            json!({}),
                        );
                        if !from_web {
                            self.spotify_start();
                        }
                    }
                    // A slow_down reply already lengthened the interval.
                    Err(sp::Error::Offline(_)) => {
                        self.spotify.next_poll = Instant::now() + interval * 2;
                    }
                    Err(e) => {
                        self.spotify.code = None;
                        self.spotify.web_pairing = false;
                        self.spotify.web_error = Some(e.message());
                        self.ui.flash(e.message());
                    }
                }
            }
            Reply::Prepared(result) => {
                self.spotify.preparing = false;
                match result {
                    Ok(()) => {
                        let name = self.spotify_device_name();
                        match Daemon::start(&self.spotify.paths, &name) {
                            Ok(daemon) => {
                                self.log.emit(
                                    Level::Info,
                                    "spotify",
                                    "daemon_started",
                                    "spotifyd started",
                                    None,
                                    json!({}),
                                );
                                self.spotify.commanded = None;
                                self.spotify.last_sample = None;
                                self.spotify.pause_retries = 0;
                                self.spotify.differs = None;
                                self.spotify.refused_seen = 0;
                                self.spotify.phase_seen = None;
                                self.spotify.daemon = Some(daemon);
                            }
                            Err(e) => {
                                self.spotify.next_start =
                                    Instant::now() + Duration::from_secs(RESTART_AFTER[1]);
                                self.ui.flash(format!("Spotify couldn't start: {e}"));
                            }
                        }
                    }
                    // The sign-in was revoked: sign in again.
                    Err(sp::Error::Refused(reason)) if reason == "invalid_grant" => {
                        self.log.emit(
                            Level::Warn,
                            "spotify",
                            "sign_in_refused",
                            "Spotify refused the stored sign-in",
                            None,
                            json!({"reason": reason}),
                        );
                        self.spotify_forget();
                        self.ui.flash("Spotify needs you to connect again");
                    }
                    Err(sp::Error::Offline(_) | sp::Error::Refused(_)) => {
                        self.spotify.next_start =
                            Instant::now() + Duration::from_secs(RESTART_AFTER[0]);
                    }
                }
            }
            Reply::Listing { key, more, result } => {
                self.spotify_listing(sequence, key, more, result)
            }
        }
        self.spotify_view();
    }

    /// Keep focus on the same URI while appending or refreshing pages.
    fn spotify_listing(
        &mut self,
        sequence: u64,
        key: String,
        more: bool,
        result: Result<sp::Listing, String>,
    ) {
        if self.spotify.requests.get(&key) != Some(&sequence) {
            return;
        }
        let list = self.ui.spotify.lists.entry(key.clone()).or_default();
        list.loading = false;
        match result {
            Ok(listing) => {
                list.stale = false;
                let rows = listing.items.iter().map(|r| {
                    let mut row = SpotifyRow::from_label(
                        &r.label,
                        r.uri.as_deref().unwrap_or(""),
                        r.id.as_deref().unwrap_or(""),
                    );
                    if matches!(row.kind(&key), "playlists" | "followed-artists") {
                        row.title = r.label.clone();
                        row.detail.clear();
                    }
                    row.image = r.image.clone();
                    row.duration_ms = r.duration_ms;
                    row.artist_id = r.artist_id.clone();
                    row.owned = r.owned;
                    row
                });
                let active = self.model.screen == reborn_core::Screen::SpotifyList
                    && reborn_ui::spotify_filter(&self.model.navigation.filter).0 == key;
                let focus = self.model.navigation.focus;
                let offset = usize::from(matches!(
                    reborn_ui::spotify_list_kind(&key).0,
                    "liked-songs" | "playlist-tracks" | "album-tracks" | "search"
                ));
                let old = focus
                    .checked_sub(offset)
                    .and_then(|i| list.rows.get(i))
                    .map(|r| r.uri.clone());
                if more && !self.spotify.refreshing.contains_key(&key) {
                    list.rows.extend(rows);
                } else {
                    // Keep the old page visible until a refresh reaches the selected row.
                    let mut replacement = self.spotify.refreshing.remove(&key).unwrap_or_default();
                    replacement.extend(rows);
                    if active
                        && old.is_some()
                        && (replacement.len() <= focus.saturating_sub(offset)
                            || (matches!(key.as_str(), "saved-albums" | "followed-artists")
                                && replacement.len() < list.rows.len()))
                        && !replacement.is_empty()
                    {
                        if let Some(cursor) = listing.next.clone() {
                            self.spotify.refreshing.insert(key.clone(), replacement);
                            list.loading = true;
                            if let Err(e) = self.spotify_load(key.clone(), Some(cursor)) {
                                self.spotify.refreshing.remove(&key);
                                if let Some(l) = self.ui.spotify.lists.get_mut(&key) {
                                    l.loading = false;
                                    l.error = Some(e);
                                }
                            }
                            return;
                        }
                    }
                    list.rows = replacement;
                }
                self.spotify.refreshed.insert(key.clone(), Instant::now());
                list.next = listing.next;
                if listing.context.is_some() {
                    list.context = listing.context;
                }
                list.error = None;
                self.ui.spotify.sort_spotify_library(&key);
                if active {
                    let rows = &self.ui.spotify.lists[&key].rows;
                    if let Some(uri) = old {
                        let i = focus.saturating_sub(offset);
                        if rows.get(i).is_none_or(|r| r.uri != uri) {
                            self.model.navigation.focus =
                                rows.iter().position(|r| r.uri == uri).map_or_else(
                                    || {
                                        focus.min(
                                            rows.len().saturating_add(offset).saturating_sub(1),
                                        )
                                    },
                                    |i| i + offset,
                                );
                        }
                    }
                }
            }
            Err(e) => {
                self.spotify.refreshing.remove(&key);
                list.error = Some(e);
            }
        }
    }

    fn spotify_device_name(&self) -> String {
        "Y2Reborn".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refused_pause_survives_autoplay_without_endless_retries() {
        let mut s = Spotify::load(std::path::Path::new("/nonexistent"));
        s.send(Command::Pause);
        let start = Instant::now();
        for i in 0..900 {
            let sample = start + Duration::from_secs(i * 60);
            assert!(!s.follow_sample(sample, true));
            assert!(!s.follow_sample(sample, false));
        }
        assert_eq!(s.pause_retries, 3);
        assert!(s.follow_sample(start + Duration::from_secs(54000), false));
        assert!(s.follow_sample(start + Duration::from_secs(54001), true));
    }

    #[test]
    fn local_pause_requires_confirmation_before_connect_resume() {
        let mut s = Spotify::load(std::path::Path::new("/nonexistent"));
        let before = Instant::now() - Duration::from_secs(1);
        s.send(Command::Pause);
        assert!(!s.follow_sample(before, false));
        assert!(!s.follow_sample(Instant::now(), true));
        assert!(s.follow_sample(Instant::now(), false));
        assert!(s.follow_sample(Instant::now(), true));
        s.send(Command::Pause);
        s.send(Command::Play);
        assert!(s.follow_sample(Instant::now(), true));
    }

    #[test]
    fn buffering_timeout_survives_dispatch_and_resets_on_playback() {
        let mut s = Spotify::load(std::path::Path::new("/nonexistent"));
        let now = Instant::now();
        assert!(!s.start_expired(true, now));
        assert!(s.start_expired(true, now + START_TIMEOUT));
        assert!(!s.start_expired(false, now + START_TIMEOUT));
        assert!(!s.start_expired(true, now + START_TIMEOUT));
    }

    #[test]
    fn spotifyd_track_paths_resolve_without_reusing_an_old_uri() {
        assert_eq!(
            playing_uri("/spotify/track/7a3LWj5xSFhFRYmztS8wgK"),
            "spotify:track:7a3LWj5xSFhFRYmztS8wgK"
        );
        assert_eq!(
            playing_uri("/org/mpris/MediaPlayer2/TrackList/NoTrack"),
            "spotify:"
        );
    }

    #[test]
    fn web_setup_shares_the_public_code_only() {
        let root = std::env::temp_dir().join("reborn-spotify-web-test");
        let mut player = Spotify::load(&root);
        let now = Instant::now();
        let reply = json!({"device_code":"private","user_code":"ABC-DEF",
            "verification_uri_complete":"https://www.spotify.com/pair?code=ABC-DEF"});
        player.code = Some((sp::parse_code(&reply, now).unwrap(), now));
        let data = serde_json::to_string(&player.web_status()).unwrap();
        assert!(data.contains("ABC-DEF"));
        assert!(!data.contains("private"));
        assert!(!data.contains("https://"));
    }

    fn row(id: &str) -> SpotifyRow {
        SpotifyRow {
            title: "Song".into(),
            detail: "Artist".into(),
            uri: "spotify:track:t".into(),
            id: id.into(),
            ..Default::default()
        }
    }

    #[test]
    fn songs_play_in_the_list_they_were_chosen_from() {
        let list = SpotifyList::default();
        assert_eq!(
            context_for("playlist-tracks:p1", &list, &row("a")).as_deref(),
            Some("spotify:playlist:p1")
        );
        assert_eq!(
            context_for("album-tracks:a1", &list, &row("a")).as_deref(),
            Some("spotify:album:a1")
        );
        let liked = SpotifyList {
            context: Some("spotify:user:me:collection".into()),
            ..Default::default()
        };
        assert_eq!(
            context_for("liked-songs", &liked, &row("a")).as_deref(),
            Some("spotify:user:me:collection")
        );
        // Top songs play on within their own album; no album, no context.
        assert_eq!(
            context_for("artist-top-tracks:x", &list, &row("alb")).as_deref(),
            Some("spotify:album:alb")
        );
        assert_eq!(context_for("artist-top-tracks:x", &list, &row("")), None);
    }

    #[test]
    fn list_keys_map_to_helper_commands() {
        assert_eq!(command_of("playlists"), Some(("playlists", "")));
        assert_eq!(
            command_of("playlist-tracks:abc"),
            Some(("playlist-tracks", "abc"))
        );
        assert_eq!(command_of("artist:abc"), None);
        assert_eq!(command_of("playlists:x"), None);
        assert_eq!(command_of("rm"), None);
    }
}
