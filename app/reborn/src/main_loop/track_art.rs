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
) -> Option<PathBuf> {
    if track.is_navidrome() {
        let id = track.navidrome_cover.as_deref().filter(|s| !s.is_empty())?;
        let (key, _) = reborn_ui::navidrome_browse::cover_address(id);
        return navidrome.cover(cache, online, key, id);
    }
    let what = format!("item:{}", track.audiobookshelf_item()?);
    let (key, _) = reborn_ui::audiobookshelf_browse::cover_address(&what);
    crate::audiobookshelf_downloads::local_cover(&what)
        .or_else(|| shelf.cover(online, cache, key, &what))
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

impl StreamFallback {
    pub(super) fn request(&mut self, rt: &mut Runtime) {
        if rt.art
            || rt.model.generation != 0
            || rt.model.playback != PlaybackState::Paused
            || rt.model.screen_off
            || rt.sleep_prepared
            || rt.graphics.is_none()
            || (rt.resume_art.is_some() && !matches!(self, Self::Waiting { .. }))
        {
            return;
        }
        let Some(worker) = &mut rt.thumbs else { return };
        let cache = rt.root.join("cache");
        if let Some(job) = restored_job(&rt.model, false, &mut rt.resume_art, &cache) {
            self.started(&job);
            worker.want_restored(job);
            return;
        }
        let online = rt.ui.online();
        if let Some(job) = self.next(&rt.model, rt.resume_art, &cache, online, |track| {
            browse_cover(
                track,
                &cache,
                online,
                &mut rt.navidrome,
                &mut rt.audiobookshelf,
            )
        }) {
            worker.want_restored(job);
        }
    }

    fn started(&mut self, job: &artwork::Job) {
        *self = if matches!(job.art, artwork::Art::Stream(_)) {
            Self::Reading
        } else {
            Self::Idle
        };
    }

    pub(super) fn finished(&mut self, missing: bool) {
        *self = if missing && matches!(self, Self::Reading) {
            Self::Waiting {
                due: Instant::now(),
                attempts: 0,
                checked_offline: false,
            }
        } else {
            Self::Idle
        };
    }

    fn next(
        &mut self,
        model: &AppModel,
        asked: Option<u64>,
        cache: &Path,
        online: bool,
        file: impl FnOnce(&Track) -> Option<PathBuf>,
    ) -> Option<artwork::Job> {
        let Self::Waiting {
            due,
            attempts,
            checked_offline,
        } = self
        else {
            return None;
        };
        if Instant::now() < *due || (!online && *checked_offline) {
            return None;
        }
        let track = model.current()?;
        if model.generation != 0
            || model.playback != PlaybackState::Paused
            || !track.is_streamed()
            || asked != Some(restored_key(track))
        {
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

/// The restored song's picture when it still belongs on screen: playback has not started (Play
/// moves the generation on and the decoder publishes its own), nothing else was shown, and it is
/// still the current song. It comes with its song as the owner (`ArtOwner`), so that Play, which
/// opens the same song again, keeps it on screen until the decoder publishes the same picture.
pub(super) fn restored_picture(
    model: &AppModel,
    art: bool,
    thumb: u64,
    rgba: Option<Vec<u8>>,
) -> Option<(Vec<u8>, ArtOwner)> {
    let current = model.current()?;
    if art || model.generation != 0 || restored_key(current) != thumb {
        return None;
    }
    Some((rgba?, art_owner_of(model)?))
}

#[cfg(test)]
#[path = "../main_tests/track_art_tests.rs"]
mod tests;
