//! SUB/WAVE stations in the player: the `SubWave.json` import, My Stations' saved entries and
//! the station's own now-playing feed while one of them plays.
//!
//! The feed is asked every 15 s, only while Wi-Fi is up and the stream is playing, by a worker
//! thread; an answer to an older question is dropped. While the feed has a song (or the DJ),
//! Now Playing shows that; without a fresh answer the stream's own titles show as for any station.
use crate::*;
use reborn_platform::subwave::{self as station, Imported, OnAir, Saved, State};
use reborn_ui::RadioSegment;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

/// How often the feed is asked while the station plays.
const POLL_EVERY: Duration = Duration::from_secs(15);
/// An answer older than this no longer says what is on (two missed polls).
const STALE_AFTER: Duration = Duration::from_secs(40);
/// A question unanswered for this long is asked again (the worker's own limit is 20 s).
const GIVE_UP: Duration = Duration::from_secs(30);

/// One question for the worker: what is `station` playing?
struct Request {
    sequence: u64,
    station: Saved,
}

/// The worker's answer to the request with the same `sequence`.
pub(crate) struct Reply {
    sequence: u64,
    result: Result<Option<OnAir>, String>,
}

/// Asks stations' feeds, one question at a time, on its own thread.
struct Worker {
    requests: Receiver<Request>,
    replies: Sender<Reply>,
}

impl Worker {
    fn run(self) {
        while let Ok(mut request) = self.requests.recv() {
            // Only the newest question is worth the time.
            while let Ok(newer) = self.requests.try_recv() {
                request = newer;
            }
            let result = station::now_playing(&request.station);
            let reply = Reply {
                sequence: request.sequence,
                result,
            };
            if self.replies.send(reply).is_err() {
                return;
            }
        }
    }
}

/// The saved stations and what the playing one's feed says.
pub(crate) struct SubWave {
    state: State,
    path: PathBuf,
    requests: Option<Sender<Request>>,
    replies: Receiver<Reply>,
    /// The station being followed (its saved entry) and the number of the current question.
    pub(crate) following: Option<Saved>,
    sequence: u64,
    asked: Option<Instant>,
    in_flight: bool,
    /// The last answer and when it came; `None` inside: the feed had nothing to show.
    answer: Option<(Instant, Option<OnAir>)>,
    /// The feed is what Now Playing shows.
    driving: bool,
    /// The SubWave screen's Like row.
    pub(crate) likes: crate::subwave_like::Likes,
    /// The station's switches and the song's lyrics.
    pub(crate) lyricist: crate::subwave_lyrics::Lyricist,
    /// A song request and its progress.
    pub(crate) asks: crate::subwave_request::Requests,
    /// The song the feed names, with when it started: what the lyrics follow.
    pub(crate) song: Option<crate::subwave_lyrics::SongClock>,
    song_serial: u64,
}

impl SubWave {
    pub(crate) fn load(root: &Path) -> SubWave {
        let path = root.join(station::STATE_FILE);
        station::configure(Some(path.clone()));
        let (requests, queue) = channel::<Request>();
        let (replies_tx, replies) = channel();
        let worker = Worker {
            requests: queue,
            replies: replies_tx,
        };
        let requests = std::thread::Builder::new()
            .name("subwave".into())
            .spawn(move || worker.run())
            .ok()
            .map(|_| requests);
        SubWave {
            state: State::load(&path),
            path,
            requests,
            replies,
            following: None,
            sequence: 0,
            asked: None,
            in_flight: false,
            answer: None,
            driving: false,
            likes: crate::subwave_like::Likes::new(),
            lyricist: crate::subwave_lyrics::Lyricist::new(),
            asks: crate::subwave_request::Requests::new(),
            song: None,
            song_serial: 0,
        }
    }

    /// The name requests go under.
    pub(crate) fn requester(&self) -> &str {
        &self.state.requester
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn state(&self) -> &State {
        &self.state
    }

    pub(crate) fn set_state(&mut self, state: State) {
        self.state = state;
    }

    /// The feed names this song: a new clock when it is another one.
    fn note_song(&mut self, song: (&str, &str, Option<&str>), started_ms: Option<u64>) {
        let before = self.song.take();
        let serial = self.song_serial + 1;
        let clock = crate::subwave_lyrics::SongClock::observe(
            before,
            serial,
            song,
            started_ms,
            Instant::now(),
        );
        if clock.serial == serial {
            self.song_serial = serial;
        }
        self.song = Some(clock);
    }

    /// Forget what the feed said: another station starts, or this one stops.
    fn reset(&mut self) {
        self.following = None;
        self.sequence += 1;
        self.asked = None;
        self.in_flight = false;
        self.answer = None;
        self.song = None;
    }

    /// Take the worker's answers; one to an older question is dropped.
    fn collect(&mut self) {
        while let Ok(reply) = self.replies.try_recv() {
            if reply.sequence != self.sequence {
                continue;
            }
            self.in_flight = false;
            // A failed question keeps the last answer, which goes stale by itself.
            if let Ok(on_air) = reply.result {
                self.answer = Some((Instant::now(), on_air));
            }
        }
    }

    /// Ask the feed again when it is time.
    fn ask(&mut self, saved: &Saved) {
        let due = match self.asked {
            None => true,
            Some(at) if self.in_flight => at.elapsed() >= GIVE_UP,
            Some(at) => at.elapsed() >= POLL_EVERY,
        };
        if !due {
            return;
        }
        self.asked = Some(Instant::now());
        self.in_flight = true;
        let request = Request {
            sequence: self.sequence,
            station: saved.clone(),
        };
        if self
            .requests
            .as_ref()
            .is_some_and(|requests| requests.send(request).is_err())
        {
            self.requests = None;
            self.in_flight = false;
        }
    }

    /// What the feed says is on, unless it is silent or its answer is old.
    fn on_air(&self) -> Option<&OnAir> {
        self.answer
            .as_ref()
            .filter(|(at, _)| at.elapsed() < STALE_AFTER)
            .and_then(|(_, on_air)| on_air.as_ref())
    }
}

impl Runtime {
    /// The saved SUB/WAVE stations, for My Stations.
    pub(crate) fn subwave_stations(&self) -> Vec<reborn_core::RadioStation> {
        self.subwave.state.stations()
    }

    /// Look for `SubWave.json` on the storages and save the station in it. At start and whenever
    /// a storage comes or goes.
    pub(crate) fn subwave_add_manual(&mut self, name: &str, url: &str, password: &str) {
        match self.subwave.state.add_manual(name, url, password) {
            Ok(display) => {
                if let Err(e) = self.subwave.state.save(&self.subwave.path) {
                    self.ui.flash(format!("Couldn't save station: {e}"));
                } else {
                    self.show_own_stations();
                    self.ui.flash(format!("{display} added to My Stations"));
                }
                self.dirty.mark_both();
            }
            Err(why) => self.ui.flash(why),
        }
    }

    pub(crate) fn subwave_import(&mut self) {
        let roots = self.storage_roots();
        let remove = self.import_remover();
        let path = self.subwave.path.clone();
        match station::import(&roots, &mut self.subwave.state, &path, remove) {
            Imported::NoFile => {}
            Imported::Saved { name, left_file } => {
                self.log.emit(
                    Level::Info,
                    "radio",
                    "subwave_imported",
                    "SubWave station imported",
                    None,
                    json!({"left_file": left_file}),
                );
                self.ui.flash(if left_file {
                    format!(
                        "{name} is in My Stations. Delete {} yourself",
                        station::IMPORT_FILE
                    )
                } else {
                    format!("{name} is in My Stations")
                });
                self.show_own_stations();
            }
            Imported::Bad(why) => {
                self.log.emit(
                    Level::Warn,
                    "radio",
                    "subwave_import_failed",
                    &why,
                    None,
                    json!({}),
                );
                self.ui.flash(why);
            }
        }
    }

    /// Sync SubWave's saved stations and default to the UI, and refresh My Stations if open.
    pub(crate) fn sync_subwave_ui(&mut self) {
        self.ui.radio.subwave_stations = self.subwave_stations();
        self.ui.radio.subwave_default =
            self.subwave.state.default_station().map(|s| s.stream_url());
        self.dirty.mark_render();
    }

    fn show_own_stations(&mut self) {
        self.sync_subwave_ui();
        if self.ui.radio.last_request == Some(reborn_core::RadioRequest::Own) {
            let stations = self.own_stations_list();
            self.ui.radio.set_stations(stations);
        }
        self.dirty.mark_render();
    }

    /// The owner's playlists in the Radio folder (SubWave stations stay in the SubWave app).
    pub(crate) fn own_stations_list(&self) -> Vec<reborn_core::RadioStation> {
        let mut stations = reborn_platform::radio::own_stations(&self.storage_roots());
        stations.truncate(500);
        stations
    }

    pub(crate) fn subwave_set_default(&mut self, stream_url: &str) -> Result<(), String> {
        let mut next = self.subwave.state.clone();
        if !next.set_default(stream_url) {
            return Err("station not found".into());
        }
        next.save(&self.subwave.path)
            .map_err(|e| format!("Couldn't save default station: {e}"))?;
        let name = next
            .find(stream_url)
            .map(|s| s.name.clone())
            .unwrap_or_default();
        self.subwave.state = next;
        self.sync_subwave_ui();
        self.ui.flash(format!("Default: {name}"));
        Ok(())
    }

    pub(crate) fn subwave_remove_url(&mut self, stream_url: &str) -> Result<(), String> {
        let mut kept = self.subwave.state.clone();
        let name = kept
            .find(stream_url)
            .map(|s| s.name.clone())
            .unwrap_or_else(|| "station".into());
        if !kept.remove(stream_url) {
            return Err("station not found".into());
        }
        kept.save(&self.subwave.path)
            .map_err(|e| format!("Couldn't remove the station: {e}"))?;
        self.subwave.state = kept;
        self.sync_subwave_ui();
        self.ui.flash(format!("Removed {name}"));
        Ok(())
    }

    /// Remove the SUB/WAVE station at `index` of the list on screen, with its password.
    pub(crate) fn subwave_remove(&mut self, index: usize) -> Result<(), String> {
        let shown = self
            .ui
            .radio
            .stations
            .get(index)
            .filter(|s| s.subwave)
            .cloned()
            .ok_or("station not found")?;
        let mut kept = self.subwave.state.clone();
        if !kept.remove(&shown.url) {
            return Err("station not found".into());
        }
        kept.save(&self.subwave.path)
            .map_err(|e| format!("Couldn't remove the station: {e}"))?;
        self.subwave.state = kept;
        if self.radio_favorites.iter().any(|s| s.key() == shown.key()) {
            self.toggle_favorite(shown.clone())?;
        }
        self.log.emit(
            Level::Info,
            "radio",
            "subwave_removed",
            "SubWave station removed",
            None,
            json!({}),
        );
        self.ui.flash(format!("Removed {}", shown.name));
        self.show_own_stations();
        Ok(())
    }

    /// Nothing the feed said belongs to a station that just started.
    pub(crate) fn subwave_started(&mut self) {
        self.subwave.reset();
        self.subwave_screen_reset();
        self.subwave_clear();
    }

    /// Now Playing goes back to the stream's own titles.
    fn subwave_clear(&mut self) {
        let was = std::mem::take(&mut self.subwave.driving);
        self.ui.radio.album.clear();
        self.ui.radio.song_time = None;
        self.ui.radio.segment = None;
        if was {
            self.ui.radio.song = None;
            self.radio_live = None;
            self.subwave_cover(None);
        }
    }

    /// The song's cover is the station's picture on Now Playing; the one of the song before goes.
    fn subwave_cover(&mut self, cover: Option<&str>) {
        let wanted = cover.unwrap_or_default();
        let Some(now) = self.ui.radio.now.as_mut().filter(|n| n.favicon != wanted) else {
            return;
        };
        let cache = self.root.join("cache");
        if let Some(key) = now.logo_key() {
            let file = reborn_platform::radio::logo_file(&cache, key);
            let _ = std::fs::remove_file(file.with_extension("none"));
            let _ = std::fs::remove_file(file);
        }
        now.favicon = wanted.to_owned();
        self.radio_art = None;
        self.radio_art_pending = None;
        self.art = false;
        self.dirty.mark_render();
    }

    /// Follow the playing SUB/WAVE station's feed. Returns true while the feed drives what Now
    /// Playing shows (a song or the DJ), false for the stream's own titles.
    pub(crate) fn subwave_tick(&mut self) -> bool {
        let saved = self
            .radio_current
            .as_ref()
            .filter(|s| s.subwave)
            .and_then(|s| self.subwave.state.find(&s.url))
            .cloned();
        let Some(saved) = saved else {
            if self.subwave.following.is_some() || self.subwave.driving {
                self.subwave.reset();
                self.subwave_screen_reset();
                self.subwave_clear();
            }
            return false;
        };
        if self.subwave.following.as_ref() != Some(&saved) {
            self.subwave.reset();
            self.subwave_screen_reset();
            self.subwave.following = Some(saved.clone());
        }
        self.subwave.collect();
        use reborn_platform::radio::StreamState;
        let live = reborn_platform::radio::live().map(|(state, _)| state);
        // A station that refused the password or is gone says so, not what the feed says.
        if matches!(live, Some(StreamState::Failed(_))) {
            self.subwave_clear();
            return false;
        }
        let streaming = live == Some(StreamState::Playing)
            && self.model.playback == reborn_core::PlaybackState::Playing;
        let online = self.ui.wifi.status != WifiStatus::Disconnected;
        if streaming && online {
            self.subwave.ask(&saved);
        }
        let shown = self.subwave.on_air().cloned();
        match shown {
            Some(OnAir::Song {
                title,
                artist,
                album,
                cover,
                song_id,
                started_at_ms,
                duration_ms,
            }) => {
                let song_time = started_at_ms.zip(duration_ms);
                if self.ui.radio.song_time != song_time {
                    self.ui.radio.song_time = song_time;
                    self.dirty.mark_render();
                }
                self.subwave
                    .note_song((&title, &artist, song_id.as_deref()), started_at_ms);
                let song = Some((title, artist));
                if self.ui.radio.song != song || self.ui.radio.album != album {
                    self.ui.radio.song = song;
                    self.ui.radio.album = album;
                    self.dirty.mark_render();
                }
                self.ui.radio.segment = None;
                self.subwave_cover(cover.as_deref());
            }
            Some(OnAir::Segment { dj, show }) => {
                self.subwave.song = None;
                let segment = Some(RadioSegment { dj, show });
                if self.ui.radio.segment != segment {
                    self.ui.radio.segment = segment;
                    self.dirty.mark_render();
                }
                self.ui.radio.song = None;
                self.ui.radio.album.clear();
                self.ui.radio.song_time = None;
                self.subwave_cover(None);
            }
            None => {
                self.subwave_clear();
                return false;
            }
        }
        self.subwave.driving = true;
        true
    }
}
