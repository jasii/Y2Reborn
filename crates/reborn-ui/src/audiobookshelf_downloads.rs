//! What the Audiobookshelf pages know of the downloads: which books are on the player, which
//! wait and how far the running one is.
use std::collections::HashSet;

/// One book's download, as a page shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DownloadState {
    /// Not on the player.
    None,
    /// Queued behind another.
    Waiting,
    /// Arriving: 0 to 100 percent.
    Running(u8),
    /// Whole on the player.
    Done,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AbsDownloads {
    /// Books whole on the player.
    pub ids: HashSet<String>,
    /// Waiting or running, in order.
    pub queue: Vec<String>,
    /// The book running and how far it is (0 to 100).
    pub running: Option<(String, u8)>,
    /// The status line; none when nothing downloads.
    pub line: Option<String>,
}

impl AbsDownloads {
    pub fn state(&self, id: &str) -> DownloadState {
        if let Some((running, percent)) = &self.running {
            if running == id {
                return DownloadState::Running(*percent);
            }
        }
        if self.queue.iter().any(|q| q == id) {
            DownloadState::Waiting
        } else if self.ids.contains(id) {
            DownloadState::Done
        } else {
            DownloadState::None
        }
    }

    /// Something waits or runs.
    pub fn active(&self) -> bool {
        !self.queue.is_empty()
    }
}
