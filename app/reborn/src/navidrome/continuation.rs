//! Read ahead one album or track page at a time on the existing worker.
use super::*;
use std::collections::VecDeque;

#[derive(Clone, Debug)]
pub enum Read {
    Album(String),
    Tracks(String, u32),
}
impl Read {
    pub(super) fn fetch(&self, client: &Client) -> Result<Vec<NdSong>, Error> {
        let rows = match self {
            Self::Album(id) => client.album(id)?.song,
            Self::Tracks(genre, offset) => client.tracks(genre, *offset, nd::TRACK_BATCH + 1)?,
        };
        Ok(rows.iter().map(song).collect())
    }
}

#[derive(PartialEq)]
pub(super) struct Anchor {
    len: usize,
    tail: Option<PathBuf>,
    source: String,
}
impl Anchor {
    pub(super) fn new(m: &AppModel) -> Self {
        Self {
            len: m.queue.len(),
            tail: m.queue.last().map(|t| t.path.clone()),
            source: m.queue_source.clone(),
        }
    }
    pub(super) fn matches(&self, m: &AppModel) -> bool {
        self.len == m.queue.len()
            && self.source == m.queue_source
            && self.tail.as_ref() == m.queue.last().map(|t| &t.path)
    }
}

pub(super) struct Plan {
    anchor: Anchor,
    first: Option<NavidromePlay>,
    shuffle: bool,
    albums: VecDeque<String>,
    page: Option<(String, u32)>,
}
impl Plan {
    pub(super) fn artist(m: &AppModel, play: NavidromePlay, ids: Vec<String>) -> Self {
        Self {
            anchor: Anchor::new(m),
            shuffle: play.shuffle,
            first: Some(play),
            albums: ids.into(),
            page: None,
        }
    }
    pub(super) fn tracks(m: &AppModel, genre: String, offset: u32) -> Self {
        Self {
            anchor: Anchor::new(m),
            shuffle: false,
            first: None,
            albums: VecDeque::new(),
            page: Some((genre, offset)),
        }
    }
    fn next(&mut self) -> Option<Read> {
        if let Some((genre, offset)) = &self.page {
            return Some(Read::Tracks(genre.clone(), *offset));
        }
        self.albums.pop_front().map(Read::Album)
    }
    fn advance(&mut self, songs: &mut Vec<NdSong>) {
        if let Some((_, offset)) = &mut self.page {
            if songs.len() > nd::TRACK_BATCH as usize {
                songs.truncate(nd::TRACK_BATCH as usize);
                *offset += nd::TRACK_BATCH;
            } else {
                self.page = None;
            }
        }
    }
}

impl Runtime {
    pub(super) fn nd_fill_queue(&mut self) {
        let Some(plan) = self.navidrome.continuation.as_mut() else {
            return;
        };
        if !plan.anchor.matches(&self.model) || !self.ui.nd_online() {
            self.navidrome.continuation = None;
            self.navidrome.pending.newest.remove(&Key::More);
            return;
        }
        if self.navidrome.pending.newest.contains_key(&Key::More) {
            return;
        }
        if plan.first.is_none() && self.model.queue.len() >= reborn_core::MAX_QUEUE {
            self.navidrome.continuation = None;
            return;
        }
        if plan.first.is_none()
            && self
                .model
                .queue
                .len()
                .saturating_sub(self.model.queue_position)
                > 12
        {
            return;
        }
        let Some(read) = plan.next() else {
            if let Some(NavidromeWhat::Artist(id)) = plan.first.as_ref().map(|play| &play.what) {
                self.ui.nd.retry_artist = Some(id.clone());
                self.ui.flash("No playable album · Hold Select to retry");
            }
            self.navidrome.continuation = None;
            return;
        };
        let Some(credentials) = self.navidrome.state.credentials.clone() else {
            return;
        };
        if !self.navidrome.send(credentials, Call::More(read)) {
            self.navidrome.continuation = None;
            self.ui.flash("Couldn't load more songs");
        }
    }
    pub(super) fn nd_batch(&mut self, result: Result<Answer, Error>) {
        let Some(mut plan) = self.navidrome.continuation.take() else {
            return;
        };
        if !plan.anchor.matches(&self.model) || !self.ui.nd_online() {
            return;
        }
        let Ok(Answer::Batch(mut songs)) = result else {
            if plan.page.is_none() {
                self.navidrome.continuation = Some(plan);
            } else {
                self.ui.flash("Couldn't load more songs");
            }
            return;
        };
        let page = plan.page.is_some();
        plan.advance(&mut songs);
        if songs.is_empty() {
            self.navidrome.continuation = Some(plan);
            return;
        }
        if let Some(mut play) = plan.first.take() {
            play.what = NavidromeWhat::Songs { songs, start: 0 };
            if let Err(error) = self.with_model_action(|rt| rt.navidrome_enqueue(play)) {
                self.fail("navidrome", error);
                return;
            }
        } else {
            if page {
                let ids: HashSet<_> = self.model.queue.iter().map(|t| t.path.as_path()).collect();
                songs.retain(|s| !ids.contains(Path::new(&s.id)));
                if songs.is_empty() {
                    return;
                }
            }
            if plan.shuffle || self.model.settings.shuffle_mode() != ShuffleMode::Off {
                shuffle_from(&mut songs, 0, shuffle_seed());
            }
            for song in &songs {
                let end = self.model.queue.len();
                let Ok(id) = self.model.insert_queue_entry(end, Track::navidrome(song)) else {
                    break;
                };
                self.model.queue_order.push(id);
            }
            self.upcoming_changed();
            self.checkpoint();
        }
        plan.anchor = Anchor::new(&self.model);
        if plan.first.is_some() || !plan.albums.is_empty() || plan.page.is_some() {
            self.navidrome.continuation = Some(plan);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn continuation_belongs_to_one_queue_and_advances_by_the_playable_count() {
        let mut m = AppModel::default();
        let mut plan = Plan::tracks(&m, "Jazz".into(), 250);
        let mut songs = vec![NdSong::default(); 251];
        plan.advance(&mut songs);
        assert_eq!(songs.len(), 250);
        assert!(matches!(plan.next(), Some(Read::Tracks(_, 500))));
        m.queue_source = "Other".into();
        assert!(!plan.anchor.matches(&m));
        songs.truncate(1);
        plan.advance(&mut songs);
        assert!(plan.next().is_none());
    }
}
