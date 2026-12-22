//! Playing on a Chromecast: Reborn's queue stays the master, the receiver does the sound.
//!
//! While a Chromecast is the target, `Runtime::load` hands the current song (and the next one,
//! for a gapless change) to the receiver instead of the local output, and the transport (pause,
//! seek, volume, next) goes there too. The receiver's status comes back through
//! [`Runtime::cast_play_tick`]: it moves the position, the play state and the song on the
//! screen. A receiver that is lost or closed leaves the player paused on This Player.
//!
//! Local files are given to the receiver by `cast_http` (a small server on the Wi-Fi address);
//! so are Navidrome songs and their covers, which `cast_http` fetches from the server itself:
//! the receiver never gets an address with the account's sign-in in it. Stations are given as
//! the address the receiver fetches itself.
#[path = "cast_routes.rs"]
mod routes;
#[path = "airplay_audio.rs"]
mod url_audio;
use crate::runtime::{art_owner_of, keeps_art};
use crate::*;
use reborn_core::{CastDevice, CastTarget};
use reborn_platform::cast_formats::{self, StreamPlan};
use reborn_platform::cast_http::{Served, Server, COVER, COVER_PLAYABLE};
use reborn_platform::chromecast::{
    Event as CastEvent, Item, Load, Loss, Media, PlayerState, Reply, Request, Seek, Status,
};
#[cfg(test)]
use reborn_platform::navidrome::StreamQuality;
use reborn_platform::navidrome_stream::{self, Song};
#[cfg(test)]
use reborn_platform::subsonic::Client;
use reborn_platform::subsonic::StreamOptions;
pub(crate) use routes::Routes;
use std::net::{IpAddr, SocketAddr};

/// A receiver state that contradicts a Play or Pause sent this recently is the receiver
/// catching up, not someone else pressing a button.
const ASK_GRACE: Duration = Duration::from_millis(2500);

/// Our own volume change comes back as the receiver's status; it is not applied again.
const VOLUME_ECHO: Duration = Duration::from_millis(1500);

/// The size of the cover the receiver is asked to show.
const COVER_SIZE: u32 = 512;

/// A receiver the player is connected to.
pub(crate) struct Remote {
    requests: reborn_platform::chromecast::Commands,
    address: SocketAddr,
    epoch: u64,
    device: CastDevice,
    /// The player's own volume, back when the cast ends.
    local_volume: u8,
    /// The queue entry the receiver plays, and the one it has ready after it.
    current: Option<u64>,
    next: Option<u64>,
    /// What the receiver last said about the current song, and when.
    seen: Option<(Status, Instant)>,
    /// The receiver has a song of ours (false after it finished its last one).
    loaded: bool,
    used_epoch: bool,
    revision: u64,
    /// The last Play (true) or Pause (false) sent.
    asked: Option<(bool, Instant)>,
    volume_sent: Option<Instant>,
    chapter: Option<(u64, usize)>,
    reconnecting: bool,
    books: BookRoutes,
    public_links: bool,
    /// Gives the receiver the local songs; not running without a Wi-Fi address.
    server: Option<Server>,
}

/// Where the music was when the cast ended.
pub(crate) struct Resume {
    pub(crate) position_ms: u64,
    pub(crate) playing: bool,
}

/// Whether the current and queued files use an open ABS session on the server.
/// After a receiver fails, relay the rest of this cast without repeated retries.
#[derive(Default)]
struct BookRoutes {
    current: bool,
    next: bool,
    relay: bool,
}

struct Prepared {
    item: Item,
    direct_book: bool,
}

impl Remote {
    fn retry_book(&mut self, entry: u64) -> bool {
        if self.current != Some(entry) || !self.loaded || !self.books.current || self.books.relay {
            return false;
        }
        self.books.relay = true;
        true
    }

    fn connect(
        cast: &mut crate::video_cast::VideoCast,
        device: CastDevice,
        address: SocketAddr,
        local_volume: u8,
    ) -> Option<Remote> {
        let (epoch, requests) = cast.open_chromecast(address, &device.id)?;
        Some(Remote {
            requests,
            address,
            epoch,
            device,
            local_volume,
            current: None,
            next: None,
            seen: None,
            loaded: false,
            used_epoch: false,
            revision: 0,
            asked: None,
            volume_sent: None,
            chapter: None,
            reconnecting: false,
            books: BookRoutes::default(),
            public_links: false,
            server: reborn_platform::share::own_address().and_then(|host| Server::start(host).ok()),
        })
    }

    /// The song's position now: what the receiver said, moved on by the time since.
    fn position_ms(&self) -> Option<u64> {
        let (status, at) = self.seen.as_ref()?;
        let moving = status.state == PlayerState::Playing;
        let elapsed = if moving {
            (at.elapsed().as_millis() as u64).saturating_mul(u64::from(status.rate_milli)) / 1000
        } else {
            0
        };
        Some(status.position_ms.saturating_add(elapsed))
    }

    /// A delayed status for an old entry or an unacknowledged command must
    /// not change the position used to resume on this player.
    fn accept_status(&mut self, status: Status) -> bool {
        if self.current != Some(status.entry) || status.state == PlayerState::Idle {
            return false;
        }
        let playing = status.state != PlayerState::Paused;
        if self.asked.is_some_and(|(wanted, at)| {
            wanted != playing
                && at.elapsed()
                    < if wanted {
                        ASK_GRACE
                    } else {
                        crate::playback_watch::CONFIRM
                    }
        }) {
            return false;
        }
        if self.asked.is_some_and(|(wanted, _)| !wanted) {
            self.asked = None;
        }
        self.seen = Some((status, Instant::now()));
        true
    }

    fn paused_transition(&mut self, event: &CastEvent, paused: bool) -> bool {
        if !paused {
            return false;
        }
        let late = match event {
            CastEvent::Advanced { entry } => self.next == Some(*entry),
            CastEvent::Ended { entry }
            | CastEvent::Failed { entry, .. }
            | CastEvent::SeekFailed { entry, .. } => self.current == Some(*entry),
            _ => false,
        };
        if late {
            self.loaded = false;
            self.current = None;
            self.next = None;
            self.seen = None;
        }
        late
    }

    fn asks(&mut self, playing: bool) {
        if !playing {
            if let Some(position) = self.position_ms() {
                if let Some((status, _)) = self.seen.as_mut() {
                    status.position_ms = position;
                    status.state = PlayerState::Paused;
                }
            }
        }
        self.revision = self.revision.wrapping_add(1);
        self.asked = Some((playing, Instant::now()));
    }
}

/// What the player says when the receiver goes.
fn lost_message(name: &str, loss: &Loss) -> String {
    match loss {
        Loss::Unreachable | Loss::Disconnected(_) => format!("Lost connection to {name}"),
        Loss::Refused(_) => format!("Can't reach {name}"),
        Loss::AppClosed => format!("{name} closed the player"),
        Loss::TakenOver => format!("{name} is playing something else"),
    }
}

impl Runtime {
    /// Whether the music goes to a receiver now.
    pub(crate) fn casting(&self) -> bool {
        self.remote.is_some() || self.cast.routes.direct.is_some()
    }

    /// The player's own volume while a receiver (Chromecast or AirPlay) has the music: the
    /// wheel's level is the receiver's, and this is what is kept.
    pub(crate) fn cast_local_volume(&self) -> Option<u8> {
        self.remote
            .as_ref()
            .map(|remote| remote.local_volume)
            .or_else(|| self.airplay.local_volume())
    }

    /// Send to the receiver. Returns whether it is still the target: a worker that stopped ends
    /// the cast (`cast_lost`) and the caller must not write the state of a cast that is over.
    fn cast_send(&mut self, request: Request) -> bool {
        let failed = self
            .remote
            .as_ref()
            .is_some_and(|remote| remote.requests.send(request).is_err());
        if failed {
            self.cast_lost(Loss::Disconnected("the cast worker stopped".into()));
        }
        self.remote.is_some()
    }

    pub(crate) fn cast_book_speed(&mut self, speed: f32) {
        if self.cast.routes.direct.is_some() {
            if speed != 1.0 {
                self.resume_realtime();
            }
            return;
        }
        self.cast_send(Request::Rate(speed));
    }

    /// The receiver `device` is chosen: stop here, connect, and carry on there.
    pub(crate) fn cast_start(
        &mut self,
        device: CastDevice,
        address: SocketAddr,
        resume: Option<Resume>,
        loading: bool,
    ) {
        let playing = resume.as_ref().map_or_else(
            || {
                matches!(
                    self.model.playback,
                    PlaybackState::Playing | PlaybackState::Buffering
                )
            },
            |resume| resume.playing,
        );
        if let Some(resume) = &resume {
            self.model.position_ms = resume.position_ms;
        }
        self.stop_local_sound();
        let volume = self.model.settings.volume;
        let name = device.name.clone();
        let Some(remote) = Remote::connect(&mut self.video_cast, device, address, volume) else {
            self.model.cast_target = CastTarget::ThisPlayer;
            self.model.playback = PlaybackState::Paused;
            self.ui.flash(format!("Can't reach {name}"));
            self.dirty.mark_both();
            return;
        };
        let mut remote = remote;
        remote.books.relay = self.cast.routes.book_relay.contains(&remote.device.id);
        self.cast.routes.confirm = None;
        self.remote = Some(remote);
        self.log.emit(
            Level::Info,
            "cast",
            "cast_started",
            "Casting to a Chromecast",
            None,
            json!({"name":name,"playing":playing}),
        );
        if !loading && self.model.current().is_some() {
            if let Err(error) = self.cast_load(playing) {
                self.fail("cast", error);
            }
        }
        self.dirty.mark_both();
    }

    /// Nothing plays here any more: the sink is let go, whatever was playing or held.
    fn stop_local_sound(&mut self) {
        self.seek_until = None;
        self.held_since = None;
        self.abandon_pending_reconfiguration();
        self.model.invalidate();
        self.playback.stop(self.model.generation);
        self.active_transport_generation = None;
    }

    /// Leave the receiver: its player ends, the player's volume is back. Says where the music
    /// was.
    pub(crate) fn cast_stop(&mut self) -> Option<Resume> {
        self.cast_stop_with(true)
    }

    /// Leave the receiver, stopping the receiver app unless another app on the player is taking
    /// over the same Chromecast.
    pub(crate) fn cast_stop_with(&mut self, stop_app: bool) -> Option<Resume> {
        self.cast.routes.confirm = None;
        let remote = self.remote.take()?;
        if let Some(server) = &remote.server {
            server.clear_links();
        }
        let position_ms = if self.model.current().is_some_and(Track::is_spotify) {
            self.model.position_ms
        } else {
            remote.position_ms().unwrap_or(self.model.position_ms)
        };
        let playing = matches!(
            self.model.playback,
            PlaybackState::Playing | PlaybackState::Buffering
        );
        if stop_app {
            let _ = remote.requests.send(Request::Close { stop_app });
        }
        self.model.settings.volume = remote.local_volume;
        self.dirty.mark_persistence();
        Some(Resume {
            position_ms,
            playing,
        })
    }

    /// Back on This Player: from where the receiver was, playing if it was.
    pub(crate) fn cast_resume_local(&mut self, resume: Resume) {
        self.cap_wired_volume();
        self.playback.set_volume(self.sink_volume());
        if self.model.current().is_none() {
            return;
        }
        let radio = self.model.current().is_some_and(Track::is_radio);
        self.model.position_ms = if radio { 0 } else { resume.position_ms };
        if resume.playing {
            self.paused_at = None;
            if let Err(error) = self.with_model_action(|runtime| runtime.load()) {
                self.fail("playback", error);
            }
        } else {
            self.model.playback = PlaybackState::Paused;
        }
        self.dirty.mark_both();
    }

    /// A paused session must not hold a local Play behind receiver retries.
    /// Leave active casts alone during a brief Wi-Fi interruption.
    pub(crate) fn release_offline_cast(&mut self, starting: bool) {
        if !leave_receiver(self.ui.online(), self.model.playback, starting)
            || (!starting && self.ui.cast_video.active)
        {
            return;
        }
        if self.airplay.id().is_some() {
            // Discard the held receiver sink. The caller owns the next load.
            self.release_hold();
            if let Err(error) = self.leave_airplay_output(true) {
                self.fail("cast", error);
            }
            self.ui.sync_cast_target(None);
        }
        if self.remote.is_none() {
            return;
        }
        let resume = self.cast_stop();
        self.model.cast_target = CastTarget::ThisPlayer;
        self.ui.sync_cast_target(None);
        if !starting && self.model.playback == PlaybackState::Paused {
            if let Some(resume) = resume {
                self.model.position_ms = resume.position_ms;
            }
        }
        self.cap_wired_volume();
        self.playback.set_volume(self.sink_volume());
        self.dirty.mark_both();
    }

    // A station fetched directly by the receiver can keep playing without
    // this controller. Release its session without sending Pause or Stop.
    pub(crate) fn release_direct_radio(&mut self) {
        if let Some(remote) = &self.remote {
            let _ = remote.requests.send(Request::Release {
                epoch: remote.epoch,
            });
        }
        if let Some(mut resume) = self.cast_stop_with(false) {
            self.model.cast_target = CastTarget::ThisPlayer;
            self.ui.sync_cast_target(None);
            resume.playing = false;
            self.cast_resume_local(resume);
            self.paused_at = Some(Instant::now());
            self.checkpoint();
        }
    }

    /// The receiver went: This Player, paused, where the receiver was, and a word about it.
    fn cast_lost(&mut self, loss: Loss) {
        let Some(name) = self.remote.as_ref().map(|r| r.device.name.clone()) else {
            return;
        };
        self.log.emit(
            Level::Warn,
            "cast",
            "cast_lost",
            &reborn_platform::subsonic::redact(&format!("{loss:?}")),
            None,
            json!({"name":name, "network":self.cast_network_snapshot()}),
        );
        self.spotify_pause();
        let position = self.cast_stop().map(|resume| resume.position_ms);
        self.model.cast_target = CastTarget::ThisPlayer;
        if let Some(position) = position {
            self.model.position_ms = position;
        }
        self.cast_resume_local(Resume {
            position_ms: self.model.position_ms,
            playing: false,
        });
        self.model.playback = PlaybackState::Paused;
        self.ui.flash(lost_message(&name, &loss));
        self.dirty.mark_both();
        self.checkpoint();
    }

    // ---------------------------------------------------------------- what the receiver gets

    fn cast_entry(&self, index: usize) -> u64 {
        self.model
            .queue_entry_ids
            .get(index)
            .map_or(index as u64 + 1, |id| id.0)
    }

    /// The song as the receiver is told it, or what to say when it cannot play it.
    fn cast_item(&self, track: &Track, entry: u64) -> Result<Prepared, String> {
        let mut direct_book = false;
        let mut media = Media {
            title: track.title.clone(),
            artist: track.artist.clone(),
            album: track.album.clone(),
            album_artist: track.album_artist.clone(),
            track_number: track.track,
            disc_number: track.disc,
            duration_ms: track.duration_ms,
            ..Media::default()
        };
        if track.is_spotify() {
            let remote = self.remote.as_ref().ok_or("Choose a Chromecast")?;
            let server = remote
                .server
                .as_ref()
                .ok_or("Connect to Wi-Fi to cast Spotify")?;
            let playable = cast_formats::playable_of("audio/wav");
            let source = reborn_platform::cast_http::Source::Spotify(
                remote.address.ip(),
                self.spotify.relay()?,
            );
            server.add(entry, Served { source, playable });
            media.url = server.url(entry, &playable);
            media.content_type = playable.content_type.into();
            media.live = true;
            media.duration_ms = 0;
            if let Some((_, url)) = &self.spotify_cover {
                if url.starts_with("https://i.scdn.co/") {
                    media.images.push(url.clone());
                }
            }
        } else if track.is_radio() {
            self.cast_station(track, entry, &mut media)?;
        } else if let Some(song) = Song::of(track) {
            self.cast_navidrome(track, &song, entry, &mut media)?;
        } else if let Some(abs_file) = reborn_platform::audiobookshelf_stream::File::of(track) {
            direct_book = self.cast_audiobookshelf(track, &abs_file, entry, &mut media)?;
        } else {
            self.cast_local(track, entry, &mut media)?;
        }
        if media.artist.is_empty() {
            media.artist.clone_from(&track.album_artist);
        }
        if let Some(book) = &self.model.book {
            if let Some(part) = book.part_of(track) {
                let pos = if entry == self.cast_entry(self.model.queue_position) {
                    self.model.position_ms
                } else {
                    0
                };
                media.album.clone_from(&book.title);
                if !book.author.is_empty() {
                    media.artist.clone_from(&book.author);
                }
                media.title = book
                    .chapter_at(part, pos)
                    .and_then(|i| book.chapters.get(i))
                    .map(|c| &c.title)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&book.title)
                    .clone();
            }
        }
        if !track.is_live() && media.images.is_empty() {
            if let Some(server) = self.remote.as_ref().and_then(|r| r.server.as_ref()) {
                let cover = self.cast_cover(track);
                media
                    .images
                    .push(server.url(COVER | entry, &cover.playable));
                server.add(COVER | entry, cover);
            }
        }
        Ok(Prepared {
            item: Item { entry, media },
            direct_book,
        })
    }

    fn cast_cover(&self, track: &Track) -> Served {
        use crate::artwork::{Art, Key};
        use reborn_graphics::ART_SIZE;
        let art = if track.is_streamed() {
            Art::Stream(Box::new(track.clone()))
        } else {
            let mount = self
                .model
                .sources
                .iter()
                .find(|s| s.id == track.source_id)
                .and_then(|s| s.mount_id);
            Art::Track(Key::new(track, mount, &self.model.settings.music_directory))
        };
        let abs = track.audiobookshelf_item().and_then(|id| {
            Some((
                reborn_platform::audiobookshelf_stream::setup()?,
                id.to_owned(),
            ))
        });
        Served::cover(ART_SIZE, move || {
            if let Some((setup, id)) = &abs {
                if let Some(rgba) = setup
                    .cast_cover(id)
                    .and_then(|p| reborn_media::external_artwork(&p, ART_SIZE as u32).ok())
                {
                    return Some(rgba);
                }
            }
            art.load(ART_SIZE, &reborn_media::Cancel::new().ok()?)
        })
    }

    fn cast_station(&self, track: &Track, entry: u64, media: &mut Media) -> Result<(), String> {
        let url = track.path.to_string_lossy().into_owned();
        if url.starts_with("fm:") {
            return Err("Can't cast FM radio".into());
        }
        let content_type = cast_formats::station(&track.codec, &url);
        media.content_type = content_type.into();
        media.url = match reborn_platform::subwave::saved(&url) {
            Some(station) if station.needs_relay() => {
                let server = self
                    .remote
                    .as_ref()
                    .and_then(|remote| remote.server.as_ref())
                    .ok_or("Connect to Wi-Fi to cast this station")?;
                let playable = cast_formats::playable_of(content_type);
                server.add(
                    entry,
                    Served {
                        source: reborn_platform::cast_http::Source::Station(Box::new(station)),
                        playable,
                    },
                );
                server.url(entry, &playable)
            }
            Some(station) => format!(
                "{}/stream.{}",
                station.net().first(),
                station.format.extension()
            ),
            None => url.clone(),
        };
        media.live = true;
        media.duration_ms = 0;
        media.images = self
            .radio_current
            .as_ref()
            .filter(|station| station.url == url && !station.favicon.is_empty())
            .map(|station| station.favicon.clone())
            .into_iter()
            .collect();
        Ok(())
    }

    /// A Navidrome song: the receiver is given `cast_http`'s address for it and for its cover;
    /// the server's address (with the sign-in) stays here.
    fn cast_navidrome(
        &self,
        track: &Track,
        song: &Song,
        entry: u64,
        media: &mut Media,
    ) -> Result<(), String> {
        let setup = navidrome_stream::setup().ok_or("Sign in to Navidrome to play this song")?;
        let server = self
            .remote
            .as_ref()
            .and_then(|remote| remote.server.as_ref())
            .ok_or("Connect to Wi-Fi to cast this song")?;
        navidrome_media(
            &setup,
            server,
            track,
            song,
            entry,
            media,
            self.remote.as_ref().is_some_and(|r| r.public_links),
        );
        Ok(())
    }

    fn cast_audiobookshelf(
        &self,
        track: &Track,
        file: &reborn_platform::audiobookshelf_stream::File,
        entry: u64,
        media: &mut Media,
    ) -> Result<bool, String> {
        let setup = reborn_platform::audiobookshelf_stream::setup()
            .ok_or("Sign in to Audiobookshelf to play this book")?;
        let server = self
            .remote
            .as_ref()
            .and_then(|remote| remote.server.as_ref())
            .ok_or("Connect to Wi-Fi to cast this book")?;
        let served = match cast_formats::audiobookshelf(&file.ext) {
            Ok(playable) => {
                if let Some(cached) =
                    Served::cached(setup.cache_path(file), &file.address, playable)
                {
                    cached
                } else if let Some(url) = self
                    .remote
                    .as_ref()
                    .filter(|r| !r.books.relay)
                    .and_then(|_| self.abs_receiver_track(track, &setup.client))
                {
                    media.url = url;
                    media.content_type = playable.content_type.into();
                    return Ok(true);
                } else {
                    Served::abs_stream(setup.client, file.address.clone(), playable)
                }
            }
            Err(_) => crate::playback::cast_wav(track, &self.model.settings.music_directory)?,
        };
        let playable = served.playable;
        server.add(entry, served);
        media.url = server.url(entry, &playable);
        media.content_type = playable.content_type.into();
        Ok(false)
    }

    /// A file of the player: the receiver fetches it from `cast_http`. A format it cannot play
    /// is decoded here, or by Navidrome for a synced song.
    fn cast_local(&self, track: &Track, entry: u64, media: &mut Media) -> Result<(), String> {
        let served = match cast_formats::local(&track.codec, &track.path) {
            Ok(playable) => Served::file(track.path.clone(), playable),
            Err(_) => {
                let song =
                    reborn_platform::navidrome_sync::id_of_path(&track.path).map(|id| Song {
                        cover_art: None,
                        id,
                        suffix: track.codec.clone(),
                    });
                // Why the server's stream cannot be had (not signed in, no Wi-Fi) is said as it is.
                if let Some(song) = song {
                    return self.cast_navidrome(track, &song, entry, media);
                }
                crate::playback::cast_wav(track, &self.model.settings.music_directory)?
            }
        };
        if !track.path.is_file() {
            return Err("track source unavailable".into());
        }
        let server = self
            .remote
            .as_ref()
            .and_then(|remote| remote.server.as_ref())
            .ok_or("Connect to Wi-Fi to cast this song")?;
        let playable = served.playable;
        server.add(entry, served);
        media.url = server.url(entry, &playable);
        media.content_type = playable.content_type.into();
        Ok(())
    }

    /// Only the song playing and the one after it are given out.
    fn cast_retain(&self) {
        let Some(remote) = self.remote.as_ref() else {
            return;
        };
        let keep: Vec<u64> = remote.current.into_iter().chain(remote.next).collect();
        if let Some(server) = remote.server.as_ref() {
            server.retain(&keep);
        }
    }

    /// The song after the current one, when the receiver can have it ready.
    fn cast_next_item(&self) -> Option<Prepared> {
        if self.model.current().is_some_and(Track::is_spotify) {
            return None;
        }
        let (track, id) = self.model.next_entry()?;
        self.cast_item(track, id.0).ok()
    }

    /// `Runtime::load` while casting: the current song goes to the receiver. A song it cannot
    /// play is said and skipped, as far as the queue goes.
    pub(crate) fn cast_load(&mut self, autoplay: bool) -> Result<(), String> {
        let mut tries = self.model.queue.len();
        let (current, skipped) = loop {
            let track = self.model.current().cloned().ok_or("queue is empty")?;
            let entry = self.cast_entry(self.model.queue_position);
            match self.cast_item(&track, entry) {
                Ok(item) => break (item, tries != self.model.queue.len()),
                Err(message) => {
                    self.ui.flash(message);
                    if track.is_spotify() {
                        self.pause();
                        if let Some(r) = self.remote.as_mut() {
                            r.loaded = false;
                        }
                        return Ok(());
                    }
                    if self.model.book.is_some() {
                        self.pause_failed_book();
                        return Ok(());
                    }
                    self.model.position_ms = 0;
                    if tries == 0 || !self.model.step(1) {
                        if let Some(remote) = self.remote.as_mut() {
                            remote.current = None;
                            remote.next = None;
                            remote.loaded = false;
                            let _ = remote.requests.send(Request::Pause);
                        }
                        self.model.playback = PlaybackState::Paused;
                        self.dirty.mark_both();
                        return Ok(());
                    }
                    tries -= 1;
                }
            }
        };
        let live = self.model.current().is_some_and(Track::is_live);
        let next = self.cast_next_item();
        let direct_next = next.as_ref().is_some_and(|x| x.direct_book);
        let direct_current = current.direct_book;
        let load = Load {
            next: next.map(|x| x.item),
            start_ms: if live { 0 } else { self.model.position_ms },
            autoplay,
            current: current.item,
        };
        let Some(remote) = self.remote.as_mut() else {
            return Err("not casting".into());
        };
        if remote.used_epoch {
            let (epoch, _) = self
                .video_cast
                .open_chromecast(remote.address, &remote.device.id)
                .ok_or("Chromecast player unavailable")?;
            remote.epoch = epoch;
            remote.reconnecting = false;
        }
        remote.used_epoch = true;
        remote.chapter = None;
        remote.books.current = direct_current;
        remote.books.next = direct_next;
        remote.current = Some(load.current.entry);
        remote.next = load.next.as_ref().map(|item| item.entry);
        remote.loaded = true;
        remote.seen = None;
        remote.asks(autoplay);
        let epoch = remote.epoch;
        self.cast_retain();
        let entries: Vec<u64> = std::iter::once(load.current.entry)
            .chain(load.next.as_ref().map(|item| item.entry))
            .collect();
        self.cast_seek_modes(&entries);
        let sent = self.cast_send(Request::Load {
            epoch,
            load: Box::new(load),
        });
        if sent {
            if let Some((book, _)) = self.model.book_part() {
                if book.speed != 1.0 && !self.cast_send(Request::Rate(book.speed)) {
                    return Ok(());
                }
            }
            self.model.playback = if autoplay {
                PlaybackState::Buffering
            } else {
                PlaybackState::Paused
            };
        }
        self.model.reopening = false;
        self.paused_at = None;
        self.art &= !skipped && keeps_art(self.art_owner, art_owner_of(&self.model));
        self.dirty.mark_both();
        Ok(())
    }

    /// The queue changed after the song playing: the receiver gets the new next song.
    pub(crate) fn cast_next_changed(&mut self) {
        if self.cast.routes.direct.is_some() {
            return;
        }
        let next = self.cast_next_item();
        let direct = next.as_ref().is_some_and(|x| x.direct_book);
        let next = next.map(|x| x.item);
        let wanted = next.as_ref().map(|item| item.entry);
        let Some(remote) = self.remote.as_mut() else {
            return;
        };
        if remote.next == wanted || !remote.loaded {
            return;
        }
        remote.books.next = direct;
        remote.next = wanted;
        let epoch = remote.epoch;
        self.cast_retain();
        if self.cast_send(Request::Next { epoch, next }) {
            self.cast_seek_modes(&wanted.into_iter().collect::<Vec<_>>());
        }
    }

    /// How a seek reaches each served stream in `entries`: a transcoded Navidrome stream starts
    /// part of the way in when asked, any other stream cannot seek, a file has ranges. Sent after
    /// the load or the next song, which is when the receiver's queue knows the entries.
    fn cast_seek_modes(&mut self, entries: &[u64]) {
        let modes: Vec<(u64, Seek)> = {
            let Some(server) = self
                .remote
                .as_ref()
                .and_then(|remote| remote.server.as_ref())
            else {
                return;
            };
            entries
                .iter()
                .filter(|entry| server.is_stream(**entry))
                .map(|entry| {
                    let mode = if server.offset_seekable(*entry) {
                        Seek::Offset
                    } else if server.range_seekable(*entry) {
                        Seek::Receiver
                    } else {
                        Seek::Unavailable
                    };
                    (*entry, mode)
                })
                .collect()
        };
        for (entry, mode) in modes {
            let _ = self.cast_send(Request::SeekMode { entry, mode });
        }
    }

    // ---------------------------------------------------------------- the transport

    fn cast_transport(&mut self, playing: bool) -> bool {
        let Some(remote) = self.remote.as_ref() else {
            return false;
        };
        self.cast_send(Request::Transport {
            epoch: remote.epoch,
            revision: remote.revision,
            playing,
        })
    }

    pub(crate) fn cast_pause(&mut self) {
        self.paused_at = Some(Instant::now());
        if let Some(remote) = self.remote.as_mut() {
            remote.asks(false);
        }
        if let Some(d) = &mut self.cast.routes.direct {
            d.rate(false);
        } else {
            let _ = self.cast_transport(false);
        }
        self.model.playback = PlaybackState::Paused;
        self.dirty.mark_both();
        self.checkpoint();
    }

    /// Play while casting: the receiver continues, or gets the song again after its last one.
    pub(crate) fn cast_play(&mut self) -> Result<(), String> {
        self.watch.select();
        if let Some(d) = &mut self.cast.routes.direct {
            d.rate(true);
            self.paused_at = None;
            self.model.playback = PlaybackState::Buffering;
            self.dirty.mark_both();
            return Ok(());
        }
        self.paused_at = None;
        let loaded = self.remote.as_ref().is_some_and(|remote| remote.loaded);
        if !loaded {
            return self.cast_load(true);
        }
        if let Some(remote) = self.remote.as_mut() {
            remote.asks(true);
        }
        if self.cast_transport(true) {
            self.model.playback = PlaybackState::Buffering;
        }
        self.dirty.mark_both();
        Ok(())
    }

    /// The collected seek goes to the receiver.
    pub(crate) fn cast_seek(&mut self) {
        if let Some(d) = &mut self.cast.routes.direct {
            d.seek(self.model.position_ms);
            return;
        }
        let position = self.model.position_ms;
        if let Some(remote) = self.remote.as_mut() {
            if let Some((status, at)) = remote.seen.as_mut() {
                status.position_ms = position;
                *at = Instant::now();
            }
        }
        let _ = self.cast_send(Request::Seek(position));
    }

    /// The wheel while casting: the receiver's volume, not the player's.
    pub(crate) fn cast_volume(&mut self, delta: i8) {
        if self.cast.routes.direct.is_some() {
            self.ui.flash("Use TV volume");
            return;
        }
        let volume = (self.model.settings.volume as i16 + delta as i16).clamp(0, 100) as u8;
        self.model.settings.volume = volume;
        if let Some(remote) = self.remote.as_mut() {
            remote.volume_sent = Some(Instant::now());
        }
        let _ = self.cast_send(Request::Volume(f32::from(volume) / 100.0));
        self.ui.show_volume();
        self.dirty.mark_render();
        self.dirty.mark_persistence();
    }

    // ---------------------------------------------------------------- what the receiver says

    pub(crate) fn cast_play_tick(&mut self) {
        self.direct_tick();
        if self.remote.is_some() {
            self.cast_interpolate();
            self.cast_chapter();
        }
    }

    fn cast_chapter(&mut self) {
        let Some((book, part)) = self.model.book_part() else {
            return;
        };
        let Some(index) = book.chapter_at(part, self.model.position_ms) else {
            return;
        };
        let Some(remote) = self
            .remote
            .as_mut()
            .filter(|r| r.loaded && r.seen.is_some())
        else {
            return;
        };
        let Some(entry) = remote.current else { return };
        if remote.chapter == Some((entry, index)) {
            return;
        }
        remote.chapter = Some((entry, index));
        let title = book
            .chapters
            .get(index)
            .map(|c| &c.title)
            .filter(|s| !s.is_empty())
            .unwrap_or(&book.title);
        let _ = remote.requests.send(Request::Chapter {
            epoch: remote.epoch,
            entry,
            title: title.clone(),
        });
    }

    pub(crate) fn cast_reply(&mut self, reply: Reply) {
        if self
            .remote
            .as_ref()
            .is_some_and(|remote| remote.epoch == reply.epoch)
        {
            self.cast_event(reply.event);
        }
    }

    fn cast_event(&mut self, event: CastEvent) {
        if self.remote.as_mut().is_some_and(|r| {
            r.paused_transition(&event, self.model.playback == PlaybackState::Paused)
        }) {
            // The next Play reloads the frozen entry at the saved position.
            let _ = self.cast_send(Request::Pause);
            return;
        }
        match event {
            CastEvent::VerifiedPeer(_) | CastEvent::Tracks(_) | CastEvent::SpeedSupported(_) => {}
            CastEvent::ControlRefused(why) => self.ui.flash(why),
            CastEvent::Transport {
                revision,
                playing,
                accepted,
            } => {
                if let Some(remote) = self.remote.as_mut().filter(|r| {
                    r.revision == revision && r.asked.is_some_and(|(wanted, _)| wanted == playing)
                }) {
                    remote.asked = None;
                    if !accepted {
                        self.ui.flash("TV refused playback change");
                    }
                }
            }
            CastEvent::Status(status) => self.cast_status(status),
            CastEvent::Advanced { entry } => self.cast_advanced(entry),
            CastEvent::Ended { entry } => self.cast_ended(entry),
            CastEvent::Stopped { entry } => {
                if let Some(remote) = self.remote.as_mut().filter(|r| r.current == Some(entry)) {
                    if !self.model.current().is_some_and(Track::is_spotify) {
                        self.model.position_ms =
                            remote.position_ms().unwrap_or(self.model.position_ms);
                    }
                    remote.seen = None;
                    remote.loaded = false;
                    remote.next = None;
                    self.spotify_pause();
                    self.model.playback = PlaybackState::Paused;
                    self.seek_until = None;
                    self.paused_at = Some(Instant::now());
                    self.checkpoint();
                    self.dirty.mark_both();
                }
            }
            CastEvent::SeekFailed { entry, position_ms } => {
                if self.retry_direct_relay(entry, Some(position_ms)) {
                    return;
                }
                if let Some(remote) = self.remote.as_mut().filter(|r| r.current == Some(entry)) {
                    remote.loaded = false;
                    remote.seen = None;
                    remote.next = None;
                    if self.seek_until.is_none() {
                        self.model.position_ms = position_ms;
                    }
                    self.seek_until = None;
                    self.model.playback = PlaybackState::Paused;
                    self.paused_at = Some(Instant::now());
                    self.checkpoint();
                    self.ui.flash("Seek failed. Press Play to retry.");
                    self.dirty.mark_both();
                }
            }
            CastEvent::Failed { entry, message } => self.cast_failed(entry, &message),
            CastEvent::Volume(level) => self.cast_receiver_volume(level),
            CastEvent::Reconnecting => {
                if let Some(remote) = &mut self.remote {
                    remote.reconnecting = true;
                }
                self.cast_network_event("chromecast_reconnecting");
                self.ui.flash("Reconnecting to Chromecast…");
                self.dirty.mark_render();
            }
            CastEvent::Lost(loss) => self.cast_lost(loss),
        }
    }

    fn cast_status(&mut self, status: Status) {
        let Some(remote) = self.remote.as_mut() else {
            return;
        };
        if !remote.accept_status(status) {
            return;
        }
        if status.state == PlayerState::Playing {
            let now = Instant::now();
            let writes = remote
                .server
                .as_ref()
                .and_then(|s| s.live_writes(status.entry));
            if let Some(count) = writes {
                if count > 0 {
                    self.watch.audio.position(u64::from(count), now);
                }
            } else if let Some(ms) = status
                .reported_ms
                .filter(|ms| *ms > 0 || !self.model.current().is_some_and(Track::is_radio))
            {
                self.watch.audio.position(ms, now);
            } else if self.model.current().is_some_and(Track::is_radio) {
                // Direct internet stations may have neither a timeline nor a Y2 relay.
                self.watch.audio.clockless(now, true);
            }
        }
        let state = match status.state {
            PlayerState::Playing => PlaybackState::Playing,
            PlayerState::Buffering => PlaybackState::Buffering,
            PlayerState::Paused => PlaybackState::Paused,
            PlayerState::Idle => return,
        };
        if remote.reconnecting {
            remote.reconnecting = false;
            if let (Some(server), Some(host)) = (
                remote.server.as_mut(),
                reborn_platform::share::own_address(),
            ) {
                let old = server.address();
                if old.ip() != host && server.rebind(host).is_ok() {
                    let _ = remote.requests.send(Request::Rebind {
                        epoch: remote.epoch,
                        entry: status.entry,
                        old,
                        new: server.address(),
                    });
                }
            }
            self.cast_network_event("chromecast_rejoined");
        }
        if self.seek_until.is_none() && !self.model.current().is_some_and(Track::is_spotify) {
            self.model.position_ms = status.position_ms;
        }
        if self.model.playback != state {
            if state == PlaybackState::Paused {
                self.spotify_receiver_state(false);
            } else if self.model.playback == PlaybackState::Paused
                && state == PlaybackState::Playing
            {
                self.spotify_receiver_state(true);
            }
            self.model.playback = state;
            self.model.reopening = false;
            self.dirty.mark_both();
            self.dirty.mark_persistence();
        }
    }

    /// The receiver went on to the next song by itself: so does the queue.
    fn cast_advanced(&mut self, entry: u64) {
        let Some(remote) = self.remote.as_mut() else {
            return;
        };
        if remote.next != Some(entry) {
            return;
        }
        remote.books.current = std::mem::take(&mut remote.books.next);
        remote.current = Some(entry);
        remote.next = None;
        remote.seen = None;
        let generation = self.model.generation;
        self.model.apply(reborn_core::Event::TrackBoundary {
            generation,
            next_entry_id: Some(reborn_core::QueueEntryId(entry)),
            next_track_id: None,
            output_position_ms: 0,
        });
        self.art = false;
        self.dirty.mark_both();
        self.dirty.mark_persistence();
        self.cast_next_changed();
        self.cast_retain();
    }

    /// The receiver finished its last song: the queue decides what comes.
    fn cast_ended(&mut self, entry: u64) {
        let Some(remote) = self.remote.as_mut() else {
            return;
        };
        if remote.current != Some(entry) {
            return;
        }
        remote.loaded = false;
        if self.model.current().is_some_and(Track::is_spotify) {
            self.spotify_pause();
            self.model.playback = PlaybackState::Paused;
            self.dirty.mark_both();
            return;
        }
        let generation = self.model.generation;
        self.model
            .apply(reborn_core::Event::TrackEnded { generation });
        self.dirty.mark_both();
        if let Err(error) = self.finish_track() {
            self.fail("cast", error);
        }
    }

    /// A replacement session invalidates both the playing URL and the next part.
    pub(crate) fn cast_refresh_book_session(&mut self) {
        if self.cast.routes.direct.as_ref().is_some_and(|d| d.book) {
            self.resume_realtime();
            return;
        }
        if self
            .remote
            .as_ref()
            .is_some_and(|r| r.loaded && !r.books.relay && (r.books.current || r.books.next))
        {
            if let Err(error) = self.cast_load(self.model.playback != PlaybackState::Paused) {
                self.fail("cast", error);
            }
        }
    }

    fn retry_direct_relay(&mut self, entry: u64, seek: Option<u64>) -> bool {
        let Some(remote) = self.remote.as_mut() else {
            return false;
        };
        if remote.retry_book(entry) {
            self.cast.routes.book_relay.insert(remote.device.id.clone());
        } else if remote.current == Some(entry)
            && remote.loaded
            && remote.public_links
            && remote.server.as_ref().and_then(|s| s.link_result(entry)) == Some(true)
        {
            remote.public_links = false;
            self.cast
                .routes
                .link_failed
                .insert(remote.device.id.clone());
        } else {
            return false;
        }
        self.ui.flash("Retrying through Y2");
        if self.seek_until.is_none() {
            if let Some(position) = seek {
                self.model.position_ms = position;
            }
        }
        self.seek_until = None;
        let play = self.model.playback != PlaybackState::Paused;
        if let Err(error) = self.cast_load(play) {
            self.fail("cast", error);
        }
        true
    }

    /// The receiver could not play the song: said, and the queue goes on.
    fn cast_failed(&mut self, entry: u64, message: &str) {
        if self.retry_direct_relay(entry, None) {
            return;
        }
        let current = self.remote.as_ref().and_then(|remote| remote.current);
        self.log.emit(
            Level::Warn,
            "cast",
            "cast_song_failed",
            &reborn_platform::subsonic::redact(message),
            None,
            json!({"entry":entry}),
        );
        if current != Some(entry) {
            return;
        }
        if self.model.book.is_some() {
            self.pause_failed_book();
            return;
        }
        if self.model.current().is_some_and(Track::is_spotify) {
            if let Some(remote) = self.remote.as_mut() {
                remote.loaded = false;
            }
            self.spotify_pause();
            self.model.playback = PlaybackState::Paused;
            self.dirty.mark_both();
            self.ui.flash("Spotify cast failed. Press Play to retry");
            return;
        }
        self.ui.flash("The receiver can't play this song");
        let more = self.model.step(1);
        self.model.position_ms = 0;
        let result = if more {
            self.cast_load(true)
        } else {
            if let Some(remote) = self.remote.as_mut() {
                remote.loaded = false;
                remote.current = None;
            }
            self.model.playback = PlaybackState::Paused;
            Ok(())
        };
        if let Err(error) = result {
            self.fail("cast", error);
        }
        self.dirty.mark_both();
    }

    fn pause_failed_book(&mut self) {
        if let Some(r) = self.remote.as_mut() {
            r.loaded = false;
            r.seen = None;
            r.current = None;
            r.next = None;
            let _ = r.requests.send(Request::Pause);
        }
        self.seek_until = None;
        self.model.playback = PlaybackState::Paused;
        self.paused_at = Some(Instant::now());
        self.checkpoint();
        self.ui.flash("Book paused. Press Play to retry.");
        self.dirty.mark_both();
    }

    /// The receiver's volume changed (its remote, another phone): the wheel follows.
    fn cast_receiver_volume(&mut self, level: f32) {
        let ours = self
            .remote
            .as_ref()
            .and_then(|remote| remote.volume_sent)
            .is_some_and(|at| at.elapsed() < VOLUME_ECHO);
        let volume = (level.clamp(0.0, 1.0) * 100.0).round() as u8;
        if ours || volume == self.model.settings.volume {
            return;
        }
        self.model.settings.volume = volume;
        self.ui.show_volume();
        self.dirty.mark_render();
        self.dirty.mark_persistence();
    }

    /// Between the receiver's reports the position moves on by itself.
    fn cast_interpolate(&mut self) {
        if self.model.current().is_some_and(Track::is_spotify) {
            return;
        }
        if self.model.playback != PlaybackState::Playing || self.seek_until.is_some() {
            return;
        }
        let Some(mut ms) = self.remote.as_ref().and_then(Remote::position_ms) else {
            return;
        };
        let length = self.model.current().map_or(0, |t| t.duration_ms);
        if length > 0 {
            ms = ms.min(length);
        }
        if ms == self.model.position_ms {
            return;
        }
        let new_second = ms / 1000 != self.model.position_ms / 1000;
        self.model.position_ms = ms;
        self.dirty.mark_persistence();
        if new_second && self.model.screen == Screen::NowPlaying && !self.model.screen_off {
            self.dirty.mark_render();
        }
    }
}

/// What the receiver is told of a Navidrome song: `server`'s addresses for the stream and the
/// cover, which it fetches from `client`'s server on the receiver's behalf.
fn navidrome_media(
    setup: &navidrome_stream::Setup,
    server: &Server,
    track: &Track,
    song: &Song,
    entry: u64,
    media: &mut Media,
    public_links: bool,
) {
    // The scan's codec for a Navidrome song is the file's suffix: only a codec that is
    // more than that says what is inside an `.m4a`.
    let codec = if track.codec == song.suffix {
        ""
    } else {
        track.codec.as_str()
    };
    let client = &setup.client;
    let plan = cast_formats::navidrome(&song.suffix, codec, track.bitrate, setup.quality);
    let (options, content_type) = match plan {
        StreamPlan::Original { content_type } => (
            StreamOptions {
                format: Some("raw".into()),
                ..StreamOptions::default()
            },
            content_type,
        ),
        StreamPlan::Convert {
            format,
            kbps,
            content_type,
        } => (
            StreamOptions {
                format: Some(format.into()),
                max_bit_rate: Some(kbps),
                ..StreamOptions::default()
            },
            content_type,
        ),
    };
    let playable = cast_formats::playable_of(content_type);
    // A cache file is already in the selected quality. Never serve an incompatible
    // original (e.g. ALAC) under the MIME type of a fallback transcode.
    let compatible =
        matches!(plan, StreamPlan::Original { .. }) || setup.quality.transcode().is_some();
    let cached = if compatible {
        Served::cached(setup.cache_path(song), &song.id, playable)
    } else {
        None
    };
    let served = cached.unwrap_or_else(|| {
        let stream = client.stream_url(&song.id, &options);
        Served::stream(client.clone(), stream, playable)
    });
    let share = (public_links
        && served.is_stream()
        && matches!(plan, StreamPlan::Original { .. })
        && track.duration_ms < 3_300_000)
        .then_some(song.id.as_str());
    server.add_song(entry, served, share);
    media.url = server.url(entry, &playable);
    media.content_type = content_type.into();
    let Some(cover_id) = &song.cover_art else {
        return;
    };
    let cover = setup
        .cover_path(song)
        .and_then(|path| Served::cached(path, &song.id, COVER_PLAYABLE))
        .unwrap_or_else(|| {
            let url = client.cover_art_url(cover_id, Some(COVER_SIZE));
            Served::stream(client.clone(), url, COVER_PLAYABLE)
        });
    server.add(COVER | entry, cover);
    media
        .images
        .push(server.url(COVER | entry, &COVER_PLAYABLE));
}

/// The address a receiver is reached at.
pub(crate) fn socket_of(address: std::net::Ipv4Addr, port: u16) -> SocketAddr {
    SocketAddr::new(IpAddr::V4(address), port)
}

fn leave_receiver(online: bool, state: PlaybackState, starting_local: bool) -> bool {
    !online && (starting_local || matches!(state, PlaybackState::Paused | PlaybackState::Stopped))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_local_play_bypasses_a_receiver_but_active_casts_can_recover() {
        assert!(leave_receiver(false, PlaybackState::Paused, false));
        assert!(leave_receiver(false, PlaybackState::Stopped, false));
        assert!(leave_receiver(false, PlaybackState::Buffering, true));
        assert!(!leave_receiver(true, PlaybackState::Paused, true));
        assert!(!leave_receiver(false, PlaybackState::Playing, false));
        assert!(!leave_receiver(false, PlaybackState::Buffering, false));
    }

    fn remote_at(status: Option<(Status, Instant)>) -> Remote {
        let (requests, _) = reborn_platform::chromecast::request_channel();
        Remote {
            requests,
            address: SocketAddr::from(([127, 0, 0, 1], 8009)),
            epoch: 1,
            device: CastDevice {
                id: "a".into(),
                name: "Bedroom".into(),
                kind: reborn_core::CastKind::Chromecast,
            },
            local_volume: 40,
            current: Some(1),
            next: None,
            seen: status,
            loaded: true,
            used_epoch: false,
            revision: 0,
            asked: None,
            volume_sent: None,
            chapter: None,
            reconnecting: false,
            books: BookRoutes::default(),
            public_links: false,
            server: None,
        }
    }

    fn status(state: PlayerState, position_ms: u64) -> Status {
        Status {
            reported_ms: Some(position_ms),
            entry: 1,
            rate_milli: 1000,
            state,
            position_ms,
        }
    }

    #[test]
    fn only_the_current_direct_book_can_trigger_one_relay_retry() {
        let mut r = remote_at(None);
        r.current = Some(4);
        assert!(!r.retry_book(4));
        r.books.current = true;
        assert!(!r.retry_book(3));
        assert!(r.retry_book(4));
        assert!(r.books.relay);
        assert!(!r.retry_book(4));
    }

    #[test]
    fn a_navidrome_song_reaches_the_receiver_without_the_sign_in() {
        let client = Client::new("http://music.example", "joe", "slt123", "tok456").unwrap();
        let upstream = client.stream_url("al-1", &StreamOptions::default());
        assert!(upstream.contains("u=joe"));
        let server = Server::start(std::net::Ipv4Addr::LOCALHOST).unwrap();
        let track = Track {
            codec: "flac".into(),
            ..Track::default()
        };
        let song = Song {
            cover_art: Some("mf-al-1_abc".into()),
            id: "al-1".into(),
            suffix: "flac".into(),
        };
        let mut media = Media::default();
        let setup = navidrome_stream::Setup {
            client,
            quality: StreamQuality::default(),
            cache_dir: std::env::temp_dir().join(format!("nd-cast-{}", std::process::id())),
            cap_bytes: 0,
        };
        navidrome_media(&setup, &server, &track, &song, 7, &mut media, false);
        assert!(server.is_stream(7));
        std::fs::create_dir_all(&setup.cache_dir).unwrap();
        std::fs::write(setup.cache_path(&song), b"audio").unwrap();
        let mut cached = Media::default();
        navidrome_media(&setup, &server, &track, &song, 8, &mut cached, false);
        assert!(!server.is_stream(8));
        assert!(server.range_seekable(8));
        setup.trim();
        assert!(setup.cache_path(&song).is_file());
        server.retain(&[7]);
        setup.trim();
        assert!(!setup.cache_path(&song).exists());
        let sent: Vec<&String> = std::iter::once(&media.url).chain(&media.images).collect();
        assert_eq!(sent.len(), 2);
        for url in sent {
            assert!(
                url.starts_with(&format!("http://{}/", server.address())),
                "{url}"
            );
            for param in [
                "u=",
                "t=",
                "s=",
                "p=",
                "joe",
                "tok456",
                "slt123",
                "music.example",
            ] {
                assert!(!url.contains(param), "{param} in {url}");
            }
        }
    }

    #[test]
    fn the_player_says_why_the_receiver_went() {
        let said = |loss| lost_message("Bedroom", &loss);
        assert_eq!(said(Loss::Unreachable), "Lost connection to Bedroom");
        assert_eq!(said(Loss::Refused("x".into())), "Can't reach Bedroom");
        assert_eq!(said(Loss::AppClosed), "Bedroom closed the player");
        assert_eq!(said(Loss::TakenOver), "Bedroom is playing something else");
    }

    #[test]
    fn pausing_freezes_handoff_until_the_receiver_confirms_the_position() {
        let mut remote = remote_at(Some((status(PlayerState::Playing, 5000), Instant::now())));
        remote.asks(false);
        let frozen = remote.position_ms();
        remote.asked = Some((false, Instant::now() - ASK_GRACE - Duration::from_secs(5)));
        assert!(!remote.accept_status(status(PlayerState::Buffering, 9000)));
        assert!(!remote.accept_status(status(PlayerState::Playing, 9000)));
        assert_eq!(remote.position_ms(), frozen);
        assert!(remote.accept_status(status(PlayerState::Paused, 5200)));
        assert!(!remote.accept_status(status(PlayerState::Idle, 0)));
        assert_eq!(remote.position_ms(), Some(5200));
        assert!(remote.accept_status(status(PlayerState::Playing, 5300)));
    }

    #[test]
    fn paused_queue_does_not_advance_or_retry_late_events() {
        for event in [
            CastEvent::Advanced { entry: 2 },
            CastEvent::Ended { entry: 1 },
            CastEvent::Failed {
                entry: 1,
                message: "failed".into(),
            },
        ] {
            let mut remote = remote_at(None);
            remote.next = Some(2);
            assert!(!remote.paused_transition(&event, false));
            assert!(remote.paused_transition(&event, true));
            assert!(!remote.loaded);
            assert!(!remote.accept_status(status(PlayerState::Playing, 10)));
        }
        let mut remote = remote_at(None);
        remote.asked = Some((false, Instant::now() - crate::playback_watch::CONFIRM));
        assert!(remote.accept_status(status(PlayerState::Playing, 10)));
    }
    #[test]
    fn the_position_moves_on_only_while_the_receiver_plays() {
        let ago = Instant::now() - Duration::from_secs(3);
        let playing = remote_at(Some((status(PlayerState::Playing, 10_000), ago)));
        let moved = playing.position_ms().unwrap_or(0);
        assert!((13_000..14_000).contains(&moved), "{moved}");
        let paused = remote_at(Some((status(PlayerState::Paused, 10_000), ago)));
        assert_eq!(paused.position_ms(), Some(10_000));
        assert_eq!(remote_at(None).position_ms(), None);
    }
}
