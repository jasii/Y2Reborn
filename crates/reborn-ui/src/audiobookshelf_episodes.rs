//! What Select and the menu do on an episode of a podcast: play it, download it, mark it
//! played, and follow a podcast so its new episodes download by themselves.
//!
//! An episode row's key is `abs_episode:` and the player's id of the episode (the show's id and
//! the episode's, `reborn_core::audiobookshelf_episode`). The same id names it everywhere else:
//! its download, its place and its play session.
use crate::audiobookshelf_browse::{AbsEpisode, AbsRead, DownloadState, OFFLINE};
use crate::*;
use reborn_core::audiobookshelf_episode::{episode_item, split_item};
use reborn_core::{audiobookshelf_play, AudiobookshelfRequest as Request, BookStart};

/// The prefix of an episode row's key.
pub(crate) const ROW: &str = "abs_episode:";

/// The row that turns the automatic download of a podcast's new episodes on or off.
pub(crate) const FOLLOW: &str = "abs_follow";

/// An episode row's key.
pub(crate) fn row_key(episode: &AbsEpisode) -> String {
    format!("{ROW}{}", episode_item(&episode.show_id, &episode.id))
}

/// The player's id of the episode a row key names.
fn item_of_key(key: &str) -> Option<&str> {
    key.strip_prefix(ROW)
        .filter(|item| split_item(item).1.is_some())
}

/// The row at the top of a podcast's page: follow it for automatic downloads.
pub(crate) fn follow_row(ui: &Ui, show: &str) -> Item {
    let on = ui.abs.followed.contains(show);
    let note = if on && !ui.audiobookshelf.auto_podcasts {
        "Turn on in Settings"
    } else if on {
        "On"
    } else {
        "Off"
    };
    Item::new("Auto-download New Episodes", FOLLOW)
        .with_secondary(note)
        .with_kind(RowKind::Toggle(on))
}

impl Ui {
    fn abs_episode_of(&self, item: &str) -> Option<&AbsEpisode> {
        let (show, episode) = split_item(item);
        self.abs.find_episode(show, episode?)
    }

    /// Select on an episode row plays it, or on the follow row toggles it; `None` for any other
    /// key.
    pub(crate) fn abs_episode_select(&mut self, m: &mut AppModel, key: &str) -> Option<Effect> {
        if key == FOLLOW {
            return Some(self.abs_follow(m));
        }
        let item = item_of_key(key)?.to_owned();
        Some(self.abs_episode_play(m, &item, BookStart::Resume))
    }

    fn abs_follow(&mut self, m: &AppModel) -> Effect {
        let Some(AbsRead::Podcast(show)) = AbsRead::from_filter(&m.navigation.filter) else {
            return Effect::None;
        };
        let title = self
            .abs
            .entry(&AbsRead::Podcast(show.clone()).key())
            .and_then(|entry| match entry.data.as_ref()? {
                crate::audiobookshelf_browse::AbsData::Episodes(list) => {
                    list.first().map(|e| e.show.clone())
                }
                _ => None,
            })
            .unwrap_or_default();
        let follow = !self.abs.followed.contains(&show);
        if follow {
            self.abs.followed.insert(show.clone());
        } else {
            self.abs.followed.remove(&show);
        }
        Effect::Audiobookshelf(Request::FollowPodcast {
            show,
            title,
            follow,
        })
    }

    fn abs_episode_play(&mut self, m: &mut AppModel, item: &str, start: BookStart) -> Effect {
        // An episode on the player plays without the network.
        let on_player = self.abs.downloads.state(item) == DownloadState::Done;
        if !on_player && !self.abs_online() {
            self.flash(OFFLINE);
            return Effect::None;
        }
        Self::go(m, Screen::NowPlaying, "");
        Effect::PlayBook(audiobookshelf_play::book_key(item), start)
    }

    fn abs_episode_download(&mut self, item: &str, download: bool) -> Effect {
        let item = item.to_owned();
        if !download {
            return Effect::Audiobookshelf(Request::RemoveDownload { item });
        }
        let title = self
            .abs_episode_of(&item)
            .map(|e| e.title.clone())
            .unwrap_or_default();
        Effect::Audiobookshelf(Request::Download { item, title })
    }

    fn abs_episode_mark(&mut self, item: &str, finished: bool) -> Effect {
        let (show, episode) = split_item(item);
        let Some(episode) = episode else {
            return Effect::None;
        };
        let (show, episode) = (show.to_owned(), episode.to_owned());
        self.abs.each_episode(
            |e| e.show_id == show && e.id == episode,
            |e| {
                let seconds = e.seconds;
                let progress = e.progress.get_or_insert_with(Default::default);
                progress.finished = finished;
                if finished {
                    progress.percent = 100;
                    progress.seconds = seconds;
                } else if progress.percent >= 100 {
                    progress.percent = 0;
                    progress.seconds = 0;
                }
            },
        );
        Effect::Audiobookshelf(Request::SetFinished {
            item: item.to_owned(),
            finished,
        })
    }

    /// The menu of an episode row: Play or Continue, Start Over, Download, Mark Played.
    pub(crate) fn abs_episode_rows(&self, key: &str) -> Vec<Item> {
        let Some(item) = item_of_key(key) else {
            return Vec::new();
        };
        let progress = self.abs_episode_of(item).and_then(|e| e.progress.as_ref());
        let begun = progress.is_some_and(|p| p.percent > 0 || p.seconds > 0 || p.finished);
        let finished = progress.is_some_and(|p| p.finished);
        let mut rows = vec![Item::new(
            if begun && !finished {
                "Continue"
            } else {
                "Play"
            },
            "abs_play",
        )];
        if begun {
            rows.push(Item::new("Start Over", "abs_restart"));
        }
        rows.push(match self.abs.downloads.state(item) {
            DownloadState::None => Item::new("Download", "abs_download"),
            DownloadState::Waiting => {
                Item::new("Cancel Download", "abs_undownload").with_secondary("Waiting")
            }
            DownloadState::Running(percent) => Item::new("Cancel Download", "abs_undownload")
                .with_secondary(format!("{percent} %")),
            DownloadState::Done => Item::new("Remove Download", "abs_undownload"),
        });
        rows.push(if finished {
            Item::new("Mark Not Played", "abs_unfinish")
        } else {
            Item::new("Mark Played", "abs_finish")
        });
        rows
    }

    /// A choice of an episode row's menu; `None` when the row is no episode.
    pub(crate) fn abs_episode_action(
        &mut self,
        m: &mut AppModel,
        key: &str,
        choice: &str,
    ) -> Option<Effect> {
        let item = item_of_key(key)?.to_owned();
        Some(match choice {
            "abs_play" => self.abs_episode_play(m, &item, BookStart::Resume),
            "abs_restart" => self.abs_episode_play(m, &item, BookStart::Beginning),
            "abs_download" | "abs_undownload" => {
                self.abs_episode_download(&item, choice == "abs_download")
            }
            "abs_finish" | "abs_unfinish" => self.abs_episode_mark(&item, choice == "abs_finish"),
            _ => Effect::None,
        })
    }
}
