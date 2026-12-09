//! Podcasts followed for automatic download: which shows, the episodes the automatic download
//! brought to the player, and what to fetch and drop for a show once the server's episodes are
//! known.
//!
//! The state lives in `<root>/state/audiobookshelf-podcasts.json` (written through a temporary
//! file; one that does not parse is kept as `.bad`). A show that is followed keeps the newest
//! [`KEEP_EPISODES`] episodes not yet played on the player; an episode the listener played or one
//! that fell out of the newest ones is taken off again, but only if the automatic download put it
//! there: an episode the listener downloaded by hand is never removed.

use crate::audiobookshelf_sync::{load_or_set_aside, Job};
use reborn_core::audiobookshelf_episode::{episode_item, split_item};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::Path;

/// The state file, under the player's root.
pub const FILE: &str = "state/audiobookshelf-podcasts.json";

/// How many unplayed episodes of a followed show stay on the player.
pub const KEEP_EPISODES: usize = 3;

/// A show the listener follows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Followed {
    /// The server's id of the show.
    pub show: String,
    pub title: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Podcasts {
    followed: Vec<Followed>,
    /// Player ids of the episodes the automatic download brought.
    auto: Vec<String>,
}

/// One episode of a show as the server lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub episode: String,
    pub title: String,
    /// Any unit, as long as it is the same for every episode of the show.
    pub published: i64,
    pub played: bool,
}

/// What to do for one show.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    pub download: Vec<Job>,
    pub remove: Vec<String>,
}

impl Podcasts {
    /// The state, and whether a damaged file was set aside as `.bad`.
    pub fn load_checked(path: &Path) -> (Podcasts, bool) {
        load_or_set_aside(path)
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let bytes = serde_json::to_vec(self).map_err(std::io::Error::other)?;
        reborn_core::atomic_write(path, &bytes)
    }

    pub fn followed(&self) -> &[Followed] {
        &self.followed
    }

    pub fn is_followed(&self, show: &str) -> bool {
        self.followed.iter().any(|f| f.show == show)
    }

    /// Follow or stop following a show; whether anything changed. The episodes already on the
    /// player stay, and become the listener's own.
    pub fn set_followed(&mut self, show: &str, title: &str, follow: bool) -> bool {
        if self.is_followed(show) == follow {
            return false;
        }
        if follow {
            self.followed.push(Followed {
                show: show.to_owned(),
                title: title.to_owned(),
            });
        } else {
            self.followed.retain(|f| f.show != show);
            self.auto.retain(|item| split_item(item).0 != show);
        }
        true
    }

    /// Note episodes the automatic download queued.
    pub fn note_auto(&mut self, items: &[String]) {
        for item in items {
            if !self.auto.contains(item) {
                self.auto.push(item.clone());
            }
        }
    }

    /// The episodes of `show` the automatic download brought.
    pub fn auto_of(&self, show: &str) -> Vec<String> {
        self.auto
            .iter()
            .filter(|item| split_item(item).0 == show)
            .cloned()
            .collect()
    }

    /// An episode downloaded by hand is the listener's own from now on; whether it had been
    /// brought by the automatic download.
    pub fn claim(&mut self, item: &str) -> bool {
        let before = self.auto.len();
        self.auto.retain(|a| a != item);
        self.auto.len() != before
    }

    /// Forget episodes that were taken off the player.
    pub fn forget_auto(&mut self, items: &[String]) {
        self.auto.retain(|item| !items.contains(item));
    }

    /// What to fetch and drop for `show`. `held` is every episode the player has or has queued
    /// (player ids). The server's list is the whole truth: an empty one plans nothing, so a
    /// failed or partial read never empties the player.
    pub fn plan(&self, show: &str, episodes: &[Candidate], held: &HashSet<String>) -> Plan {
        if episodes.is_empty() {
            return Plan::default();
        }
        let mut unplayed: Vec<&Candidate> = episodes.iter().filter(|e| !e.played).collect();
        unplayed.sort_by_key(|e| std::cmp::Reverse(e.published));
        unplayed.truncate(KEEP_EPISODES);
        let wanted: Vec<String> = unplayed
            .iter()
            .map(|e| episode_item(show, &e.episode))
            .collect();
        let download = unplayed
            .iter()
            .zip(&wanted)
            .filter(|(_, item)| !held.contains(*item))
            .map(|(e, item)| Job {
                item: item.clone(),
                title: e.title.clone(),
            })
            .collect();
        let remove = self
            .auto_of(show)
            .into_iter()
            .filter(|item| !wanted.contains(item))
            .collect();
        Plan { download, remove }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn episode(id: &str, published: i64, played: bool) -> Candidate {
        Candidate {
            episode: id.into(),
            title: format!("Title {id}"),
            published,
            played,
        }
    }

    fn followed() -> Podcasts {
        let mut podcasts = Podcasts::default();
        assert!(podcasts.set_followed("li_1", "The Show", true));
        podcasts
    }

    #[test]
    fn following_twice_changes_nothing_and_unfollowing_makes_downloads_the_listeners_own() {
        let mut podcasts = followed();
        assert!(!podcasts.set_followed("li_1", "The Show", true));
        podcasts.note_auto(&["li_1~a".into(), "li_2~b".into()]);
        assert!(podcasts.set_followed("li_1", "", false));
        assert!(!podcasts.is_followed("li_1"));
        assert!(podcasts.auto_of("li_1").is_empty());
        assert_eq!(podcasts.auto_of("li_2"), ["li_2~b"]);
    }

    #[test]
    fn the_newest_unplayed_episodes_are_fetched_and_the_ones_held_are_not_fetched_again() {
        let podcasts = followed();
        let list = [
            episode("a", 10, false),
            episode("b", 40, false),
            episode("c", 30, true),
            episode("d", 20, false),
            episode("e", 5, false),
        ];
        let held: HashSet<String> = ["li_1~d".to_owned()].into();
        let plan = podcasts.plan("li_1", &list, &held);
        let items: Vec<&str> = plan.download.iter().map(|j| j.item.as_str()).collect();
        assert_eq!(items, ["li_1~b", "li_1~a"]);
        assert_eq!(plan.download[0].title, "Title b");
        assert!(plan.remove.is_empty());
    }

    #[test]
    fn an_automatic_episode_that_was_played_or_fell_behind_goes_but_a_manual_one_stays() {
        let mut podcasts = followed();
        podcasts.note_auto(&["li_1~old".into(), "li_1~played".into(), "li_1~new".into()]);
        let list = [
            episode("new", 50, false),
            episode("played", 40, true),
            episode("old", 1, false),
            episode("x", 30, false),
            episode("y", 20, false),
            episode("manual", 2, false),
        ];
        let held: HashSet<String> = ["li_1~old", "li_1~played", "li_1~new", "li_1~manual"]
            .map(str::to_owned)
            .into();
        let plan = podcasts.plan("li_1", &list, &held);
        assert_eq!(plan.remove, ["li_1~old", "li_1~played"]);
        let fetched: Vec<&str> = plan.download.iter().map(|j| j.item.as_str()).collect();
        assert_eq!(fetched, ["li_1~x", "li_1~y"]);
    }

    #[test]
    fn an_episode_downloaded_by_hand_is_never_pruned_after_the_automatic_one_had_it() {
        let mut podcasts = followed();
        podcasts.note_auto(&["li_1~old".into(), "li_1~new".into()]);
        assert!(podcasts.claim("li_1~old"));
        assert!(!podcasts.claim("li_1~old"));
        let list = [episode("new", 50, false), episode("old", 1, false)];
        let held: HashSet<String> = ["li_1~old", "li_1~new"].map(str::to_owned).into();
        let others = [
            episode("x", 40, false),
            episode("y", 30, false),
            episode("z", 20, false),
        ];
        let all: Vec<Candidate> = list.into_iter().chain(others).collect();
        let plan = podcasts.plan("li_1", &all, &held);
        assert!(plan.remove.is_empty(), "old is the listener's: {plan:?}");
    }

    #[test]
    fn an_empty_server_list_plans_nothing() {
        let mut podcasts = followed();
        podcasts.note_auto(&["li_1~a".into()]);
        assert_eq!(podcasts.plan("li_1", &[], &HashSet::new()), Plan::default());
    }

    #[test]
    fn the_state_survives_a_save_and_a_damaged_file_is_kept_as_bad() {
        let dir = std::env::temp_dir().join(format!("abs-podcasts-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap_or_default();
        let file = dir.join("p.json");
        let mut podcasts = followed();
        podcasts.note_auto(&["li_1~a".into()]);
        assert!(podcasts.save(&file).is_ok());
        assert_eq!(Podcasts::load_checked(&file), (podcasts, false));
        std::fs::write(&file, b"{nope").unwrap_or_default();
        let (loaded, damaged) = Podcasts::load_checked(&file);
        assert!(damaged && loaded.followed().is_empty());
        assert!(dir.join("p.json.bad").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
