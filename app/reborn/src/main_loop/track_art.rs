//! What the cover worker is asked to decode for a song: a list thumbnail, Cover Flow's centre cover
//! and Now Playing's picture for the song a restart brings back.
use super::*;
use crate::runtime::{art_owner_of, ArtOwner};

/// The worker's job for `track`'s picture, filed under the renderer's `thumb` key.
pub(super) fn job(model: &AppModel, track: &Track, thumb: u64, cache: PathBuf) -> artwork::Job {
    let mount = model
        .sources
        .iter()
        .find(|s| s.id == track.source_id)
        .and_then(|s| s.mount_id);
    artwork::Job {
        thumb,
        art: artwork::Key::new(track, mount, &model.settings.music_directory).into(),
        cache,
    }
}

/// Pick the same representative tracks as the library, without queuing an entire library.
pub(super) fn prepare_scanned(rt: &mut Runtime) {
    let Some(worker) = &mut rt.thumbs else { return };
    let model = &rt.model;
    let cache = rt.root.join("cache");
    let mut seen = HashSet::new();
    let jobs = model
        .library
        .tracks
        .iter()
        .filter(|t| t.is_music() || t.book)
        .filter_map(|t| {
            let key = reborn_ui::art_key(t);
            seen.insert(key).then(|| job(model, t, key, cache.clone()))
        });
    worker.prepare(jobs);
}

/// Tells the restored song's request from Cover Flow's, which is filed under the album's key
/// (`art_key`) too: a reply is told apart by its key alone.
const RESTORED: u64 = 1 << 62;

pub(super) fn restored_key(track: &Track) -> u64 {
    if track.is_streamed() {
        // Album labels can coincide across services or editions.
        return reborn_core::logo_key(&format!("{}:{}", track.source_id, track.path.display()))
            ^ RESTORED;
    }
    reborn_ui::art_key(track) ^ RESTORED
}

/// The job for Now Playing's picture of the song a restart brings back, once. The player starts
/// paused with no decoder open, and the decoder is what publishes a song's picture, so it only
/// showed after Play. `asked` keeps the key, so a song without a cover is not asked for again.
/// Not while the song is still the session's reference (`current_is_stub`): asked then, its file
/// did not match the reference's empty size and time, and the cover never came (Y2Linux #181).
pub(super) fn restored_job(
    model: &AppModel,
    art: bool,
    asked: &mut Option<u64>,
    cache: &Path,
) -> Option<artwork::Job> {
    let track = model.current().filter(|t| !t.is_radio())?;
    if art
        || asked.is_some()
        || model.generation != 0
        || model.playback != PlaybackState::Paused
        || model.current_is_stub()
        || (track.size == 0 && !track.is_streamed())
    {
        return None;
    }
    let key = restored_key(track);
    *asked = Some(key);
    if track.is_streamed() {
        return Some(artwork::Job {
            thumb: key,
            art: artwork::Art::Stream(Box::new(track.clone())),
            cache: cache.to_path_buf(),
        });
    }
    Some(job(model, track, key, cache.to_path_buf()))
}

/// Use the same account, disk keys and in-flight requests as the service lists.
fn browse_cover(
    track: &Track,
    cache: &Path,
    online: bool,
    navidrome: &mut crate::navidrome::Navidrome,
    shelf: &mut crate::audiobookshelf::Audiobookshelf,
    nd: &reborn_ui::navidrome_browse::NdBrowse,
) -> Option<PathBuf> {
    if track.is_navidrome() {
        use reborn_platform::navidrome_stream as stream;
        use reborn_ui::navidrome_browse::cover_address;
        // A stream cover can arrive after the decoder's one artwork event.
        if let Some(path) =
            stream::Song::of(track).and_then(|song| stream::setup()?.cover_path(&song))
        {
            return Some(path);
        }
        let song = track.navidrome_cover.as_deref().filter(|s| !s.is_empty());
        let album = album_cover(track, nd);
        // Prefer an existing browse or synced file over another network request.
        let id = song.or(album)?;
        if let Some(other) = album.filter(|other| *other != id) {
            for cached in [id, other] {
                if let Some(path) = navidrome.cover(cache, false, cover_address(cached).0, cached) {
                    return Some(path);
                }
            }
        }
        return navidrome.cover(cache, online, cover_address(id).0, id);
    }
    let item = track.audiobookshelf_item()?;
    let what = format!("item:{item}");
    let (key, _) = reborn_ui::audiobookshelf_browse::cover_address(&what);
    crate::audiobookshelf_downloads::local_cover(&what)
        .or_else(|| reborn_platform::audiobookshelf_stream::setup()?.stream_cover(item))
        .or_else(|| shelf.cover(online, cache, key, &what))
}

fn album_cover<'a>(
    track: &Track,
    nd: &'a reborn_ui::navidrome_browse::NdBrowse,
) -> Option<&'a str> {
    let id = track.navidrome_links.as_ref()?.album.as_deref()?;
    if let Some(reborn_ui::navidrome_browse::Load::Ready(page)) = nd.album(id) {
        if let Some(cover) = page.cover.as_deref().filter(|s| !s.is_empty()) {
            return Some(cover);
        }
    }
    nd.find_album(id)?
        .cover
        .as_deref()
        .filter(|s| !s.is_empty())
}

/// Only a miss in the playback cache needs the service's browse worker.
/// Polling is bounded to once a second while waiting for Wi-Fi or a download.
#[derive(Default)]
pub(super) enum StreamFallback {
    #[default]
    Idle,
    Reading,
    Waiting {
        due: Instant,
        attempts: u8,
        checked_offline: bool,
    },
}

#[derive(Default)]
pub(super) struct NowPlayingArt {
    active: Option<ArtOwner>,
    pub(super) fallback: StreamFallback,
}

impl NowPlayingArt {
    fn follow(&mut self, model: &AppModel, asked: &mut Option<u64>) {
        let owner = art_owner_of(model)
            .filter(|_| model.generation != 0 && model.current().is_some_and(Track::is_streamed));
        if owner == self.active && asked.is_some() {
            return;
        }
        self.active = owner;
        if let Some(track) = model.current().filter(|_| owner.is_some()) {
            *asked = Some(restored_key(track));
            // Let the decoder publish first. Direct casts have no local decoder.
            self.fallback = StreamFallback::Waiting {
                due: Instant::now() + Duration::from_secs(1),
                attempts: 0,
                checked_offline: false,
            };
        }
    }

    pub(super) fn request(&mut self, rt: &mut Runtime) {
        if rt.art
            || rt.model.screen_off
            || rt.sleep_prepared
            || rt.graphics.is_none()
            || rt.model.playback == PlaybackState::Stopped
        {
            return;
        }
        if rt.model.generation != 0 && !rt.model.current().is_some_and(Track::is_streamed) {
            return;
        }
        self.follow(&rt.model, &mut rt.resume_art);
        if rt.resume_art.is_some() && !self.fallback.due(rt.ui.online()) {
            return;
        }
        let Some(worker) = &mut rt.thumbs else { return };
        let cache = rt.root.join("cache");
        if let Some(job) = restored_job(&rt.model, false, &mut rt.resume_art, &cache) {
            self.fallback.started(&job);
            worker.want_restored(job);
            return;
        }
        let online = rt.ui.online();
        if let Some(job) = self
            .fallback
            .next(&rt.model, rt.resume_art, &cache, online, |track| {
                browse_cover(
                    track,
                    &cache,
                    online,
                    &mut rt.navidrome,
                    &mut rt.audiobookshelf,
                    &rt.ui.nd,
                )
            })
        {
            worker.want_restored(job);
        }
    }
}

impl StreamFallback {
    fn started(&mut self, job: &artwork::Job) {
        *self = if matches!(job.art, artwork::Art::Stream(_)) {
            Self::Reading
        } else {
            Self::Idle
        };
    }

    pub(super) fn finished(&mut self, missing: bool) {
        // A restore reply may be in flight when Play starts a new wait.
        if !matches!(self, Self::Reading) {
            return;
        }
        *self = if missing {
            Self::Waiting {
                due: Instant::now(),
                attempts: 0,
                checked_offline: false,
            }
        } else {
            Self::Idle
        };
    }

    fn due(&self, online: bool) -> bool {
        matches!(self, Self::Waiting { due, checked_offline, .. }
            if Instant::now() >= *due && (online || !*checked_offline))
    }

    fn next(
        &mut self,
        model: &AppModel,
        asked: Option<u64>,
        cache: &Path,
        online: bool,
        file: impl FnOnce(&Track) -> Option<PathBuf>,
    ) -> Option<artwork::Job> {
        if !self.due(online) {
            return None;
        }
        let Self::Waiting {
            due,
            attempts,
            checked_offline,
        } = self
        else {
            return None;
        };
        let track = model.current()?;
        if !track.is_streamed() || asked != Some(restored_key(track)) {
            *self = Self::Idle;
            return None;
        }
        // An offline miss should only wait for connectivity. Online, bound
        // the wait for the browse worker so a missing cover costs no idle I/O.
        if *attempts >= 30 {
            *self = Self::Idle;
            return None;
        }
        *checked_offline = !online;
        if online {
            *attempts += 1;
            *due = Instant::now() + Duration::from_secs(1);
        }
        let path = file(track)?;
        *self = Self::Idle;
        Some(artwork::Job {
            thumb: asked?,
            art: artwork::Art::Logo(path),
            cache: cache.to_owned(),
        })
    }
}

/// A source came or went: the restored song is asked for again. On a cold start the first request
/// runs before the SD card is mounted, when its song cannot be read, and without this the cover
/// stayed away until Play.
pub(super) fn sources_changed(asked: &mut Option<u64>) {
    *asked = None;
}

/// A service picture can arrive after playback starts. Keep the decoder's picture
/// if it won the race and never attach a late reply to a different song.
pub(super) fn restored_picture(
    model: &AppModel,
    art: bool,
    thumb: u64,
    rgba: Option<Vec<u8>>,
) -> Option<(Vec<u8>, ArtOwner)> {
    let current = model.current()?;
    if art || (model.generation != 0 && !current.is_streamed()) || restored_key(current) != thumb {
        return None;
    }
    Some((rgba?, art_owner_of(model)?))
}

#[cfg(test)]
#[path = "../main_tests/track_art_tests.rs"]
mod tests;

impl Runtime {
    /// Reset both decoded pixels and the renderer's residency on an account change.
    pub(crate) fn invalidate_artwork(&mut self) {
        if let Some(worker) = &mut self.thumbs {
            worker.invalidate();
        }
        if let Some(renderer) = &mut self.graphics {
            renderer.forget_thumbs();
        }
        self.ui.forget_missing_covers();
        self.resume_art = None;
        self.radio_art = None;
    }
}
