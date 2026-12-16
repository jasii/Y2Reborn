//! Whose cover Now Playing shows, so that opening the same song again (a seek, a resume after the
//! pause released its sink) does not blank the picture until the decoder publishes it anew.
use crate::*;

/// A song in the queue as the decoder tags its picture (`PlaybackEvent::Artwork`): the queue entry
/// and the library id. The entry tells two occurrences of one song apart.
pub(crate) type ArtOwner = (QueueEntryId, i64);

/// The song a `load` is about to open.
pub(crate) fn art_owner_of(model: &AppModel) -> Option<ArtOwner> {
    Some((model.current_entry_id()?, model.current()?.id))
}

/// How long the last song's cover stays on screen for the next song, whose picture the decoder
/// publishes once its first audio is queued (Y2Linux #181).
pub(crate) const ART_HOLD: std::time::Duration = std::time::Duration::from_secs(3);

/// Until when the cover on screen (`shown`, if `art`) is held for the song now current (`next`):
/// `None` when it belongs to that song, or nothing that can be held (a station's logo) is shown.
pub(crate) fn held_until(
    art: bool,
    shown: Option<ArtOwner>,
    next: Option<ArtOwner>,
    now: Instant,
) -> Option<Instant> {
    (art && shown.is_some() && !keeps_art(shown, next)).then(|| now + ART_HOLD)
}

impl Runtime {
    /// Another song is current: the last one's cover stays on screen until the new picture comes
    /// (`show_art`), the decoder says the song has none (`no_art`) or `ART_HOLD` has passed.
    /// Blanked at once, every skin showed its "no cover" picture between two songs (Y2Linux #181).
    pub(crate) fn hold_art(&mut self) {
        let next = art_owner_of(&self.model);
        if keeps_art(self.art_owner, next) {
            return;
        }
        match held_until(self.art, self.art_owner, next, Instant::now()) {
            // Several skips in a row: held from the first, never longer.
            Some(until) => _ = self.art_held.get_or_insert(until),
            None => self.art = false,
        }
    }

    /// The song `owner` has no picture: a cover held for it goes.
    pub(crate) fn no_art(&mut self, owner: ArtOwner) {
        self.art_held = None;
        if self.art && self.art_owner != Some(owner) {
            self.art = false;
            self.dirty.mark_render();
        }
    }

    /// A held cover whose time is up goes.
    pub(crate) fn expire_held_art(&mut self, now: Instant) {
        if self.art_held.is_some_and(|until| now >= until) {
            self.art_held = None;
            if self.art {
                self.art = false;
                self.dirty.mark_render();
            }
        }
    }
}

/// Whether the picture shown (`shown`: whose it is, `None` for a station's logo) still belongs
/// to the song about to open (`next`).
pub(crate) fn keeps_art(shown: Option<ArtOwner>, next: Option<ArtOwner>) -> bool {
    shown.is_some() && shown == next
}

#[cfg(test)]
#[path = "../main_tests/art_owner_tests.rs"]
mod tests;
