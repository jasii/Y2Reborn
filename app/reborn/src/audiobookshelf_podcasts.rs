//! New episodes of the podcasts the listener follows come to the player by themselves, on
//! Wi-Fi and the charger: every so often the server is asked for each followed show's episodes,
//! the newest unplayed ones are queued for download and the ones that fell behind or were played
//! are taken off again (`reborn_platform::audiobookshelf_podcasts` decides which).
use crate::*;
use reborn_core::platform::ChargingState;
use reborn_platform::audiobookshelf::{Client, Credentials, Error};
use reborn_platform::audiobookshelf_podcasts::{Candidate, Followed, Podcasts, FILE};
use reborn_platform::audiobookshelf_sync as sync;
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{channel, Receiver};

/// The server is asked for new episodes this often while the player is on a charger.
const CHECK_EVERY: Duration = Duration::from_secs(30 * 60);

/// A check that failed is made again no sooner than this.
const RETRY_AFTER: Duration = Duration::from_secs(5 * 60);

/// What a check found: for each followed show, its episodes (a show that could not be read is
/// left out), and the tokens as the calls left them.
struct Checked {
    shows: Vec<(String, Vec<Candidate>)>,
    credentials: Credentials,
    failed: bool,
}

pub(crate) struct AutoPodcasts {
    podcasts: Podcasts,
    file: PathBuf,
    /// The state file was damaged and set aside; the player says so once.
    damaged: bool,
    checking: Option<Receiver<Checked>>,
    /// Not before this; none: whenever the conditions are met.
    not_before: Option<Instant>,
    on_charger: bool,
    /// The pages have to be told which podcasts are followed.
    publish: bool,
}

impl AutoPodcasts {
    pub(crate) fn load(root: &Path) -> AutoPodcasts {
        let file = root.join(FILE);
        let (podcasts, damaged) = Podcasts::load_checked(&file);
        AutoPodcasts {
            podcasts,
            file,
            damaged,
            checking: None,
            not_before: None,
            on_charger: false,
            publish: true,
        }
    }
}

/// The episodes of a show, as the check reads them: `played` from the listener's progress.
fn candidates(
    client: &Client,
    show: &str,
    played: &HashMap<(String, String), bool>,
) -> Result<Vec<Candidate>, Error> {
    let item = client.item(show)?;
    Ok(item
        .media
        .episodes
        .iter()
        .map(|e| Candidate {
            episode: e.id.clone(),
            title: e.title.clone(),
            published: e.published_at.unwrap_or(e.added_at),
            played: played
                .get(&(show.to_owned(), e.id.clone()))
                .copied()
                .unwrap_or(false),
        })
        .collect())
}

fn check(credentials: &Credentials, followed: &[Followed]) -> Checked {
    let mut result = Checked {
        shows: Vec::new(),
        credentials: credentials.clone(),
        failed: false,
    };
    let Ok(client) = Client::from_credentials(credentials) else {
        result.failed = true;
        return result;
    };
    // Without the listener's progress a played episode would come back: no check at all.
    let played: HashMap<(String, String), bool> = match client.me() {
        Ok(user) => user
            .media_progress
            .iter()
            .filter_map(|p| {
                let episode = p.episode_id.clone()?;
                Some(((p.library_item_id.clone(), episode), p.is_finished))
            })
            .collect(),
        Err(_) => {
            result.credentials = client.credentials();
            result.failed = true;
            return result;
        }
    };
    for show in followed {
        match candidates(&client, &show.show, &played) {
            Ok(episodes) => result.shows.push((show.show.clone(), episodes)),
            Err(_) => result.failed = true,
        }
    }
    result.credentials = client.credentials();
    result
}

impl Runtime {
    fn abs_podcasts_saved(&mut self) {
        let auto = &self.audiobookshelf.podcasts;
        if let Err(e) = auto.podcasts.save(&auto.file) {
            self.ui.flash(format!("Couldn't save the podcasts: {e}"));
        }
    }

    /// Follow a podcast for automatic downloads, or stop.
    pub(crate) fn abs_follow_podcast(
        &mut self,
        show: &str,
        title: &str,
        follow: bool,
    ) -> Result<(), String> {
        let auto = &mut self.audiobookshelf.podcasts;
        if auto.podcasts.set_followed(show, title, follow) {
            auto.not_before = None;
            auto.publish = true;
            self.abs_podcasts_saved();
        }
        let said = match (follow, self.audiobookshelf.state.settings.auto_podcasts) {
            (true, true) => "New episodes download on Wi-Fi and the charger",
            (true, false) => "Turn on Auto-download Podcasts in Settings",
            (false, _) => "Episodes on the player stay",
        };
        self.ui.flash(said);
        Ok(())
    }

    /// Signing out: the followed podcasts go with the account.
    pub(crate) fn abs_podcasts_forget(&mut self) {
        let auto = &mut self.audiobookshelf.podcasts;
        auto.podcasts = Podcasts::default();
        auto.checking = None;
        auto.publish = true;
        let _ = std::fs::remove_file(&auto.file);
    }

    fn abs_charger(&self) -> bool {
        let battery = &self.model.platform.battery;
        battery.cable
            || matches!(
                battery.charging,
                ChargingState::Charging | ChargingState::Full
            )
    }

    /// Once per tick: the answer of a check, and a new one when it is time.
    pub(crate) fn abs_podcasts_tick(&mut self) {
        let auto = &mut self.audiobookshelf.podcasts;
        if std::mem::take(&mut auto.damaged) {
            self.ui
                .flash("Followed podcasts were damaged; kept as .bad");
        }
        if std::mem::take(&mut auto.publish) {
            let followed: HashSet<String> = auto
                .podcasts
                .followed()
                .iter()
                .map(|f| f.show.clone())
                .collect();
            self.ui.abs.followed = followed;
            self.dirty.mark_render();
        }
        self.abs_podcasts_answer();
        let charger = self.abs_charger();
        let auto = &mut self.audiobookshelf.podcasts;
        // Plugging in is a reason to look at once.
        if charger && !auto.on_charger {
            auto.not_before = None;
        }
        auto.on_charger = charger;
        let state = &self.audiobookshelf.state;
        let wanted = state.settings.auto_podcasts
            && charger
            && self.abs_online()
            && !self.audiobookshelf.podcasts.podcasts.followed().is_empty();
        let auto = &self.audiobookshelf.podcasts;
        let waiting = auto.not_before.is_some_and(|at| Instant::now() < at);
        if !wanted || waiting || auto.checking.is_some() {
            return;
        }
        let Some(credentials) = state.credentials.clone() else {
            return;
        };
        let followed = auto.podcasts.followed().to_vec();
        let (outbox, inbox) = channel();
        let spawned = std::thread::Builder::new()
            .name("audiobookshelf-podcasts".into())
            .spawn(move || {
                let _ = outbox.send(check(&credentials, &followed));
            });
        let auto = &mut self.audiobookshelf.podcasts;
        if spawned.is_ok() {
            auto.checking = Some(inbox);
        } else {
            auto.not_before = Some(Instant::now() + RETRY_AFTER);
        }
    }

    fn abs_podcasts_answer(&mut self) {
        let Some(inbox) = &self.audiobookshelf.podcasts.checking else {
            return;
        };
        let Ok(checked) = inbox.try_recv() else {
            return;
        };
        let auto = &mut self.audiobookshelf.podcasts;
        auto.checking = None;
        auto.not_before = Some(
            Instant::now()
                + if checked.failed {
                    RETRY_AFTER
                } else {
                    CHECK_EVERY
                },
        );
        self.audiobookshelf_keep_tokens(checked.credentials);
        let held = self.abs_held();
        let playing = self
            .model
            .book
            .as_ref()
            .and_then(|b| b.parts.first())
            .and_then(|p| sync::item_of_file(p));
        let mut download = Vec::new();
        let mut remove = Vec::new();
        for (show, episodes) in &checked.shows {
            let plan = self
                .audiobookshelf
                .podcasts
                .podcasts
                .plan(show, episodes, &held);
            download.extend(plan.download);
            remove.extend(
                plan.remove
                    .into_iter()
                    .filter(|i| playing.as_ref() != Some(i)),
            );
        }
        if download.is_empty() && remove.is_empty() {
            return;
        }
        let queued: Vec<String> = download.iter().map(|j| j.item.clone()).collect();
        let sent = self.abs_auto_send(download, &remove);
        // What was queued is noted whatever happened to the removals; an episode is only
        // forgotten once the worker took its removal.
        let auto = &mut self.audiobookshelf.podcasts;
        auto.podcasts.note_auto(&queued);
        if sent {
            auto.podcasts.forget_auto(&remove);
        }
        self.abs_podcasts_saved();
    }

    /// The listener downloaded an episode by hand: it is theirs, never taken off by the
    /// automatic download.
    pub(crate) fn abs_podcasts_claim(&mut self, item: &str) {
        let auto = &mut self.audiobookshelf.podcasts;
        if auto.podcasts.claim(item) {
            self.abs_podcasts_saved();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_player_follows_nothing_and_checks_nothing() {
        let dir = std::env::temp_dir().join("abs-auto-podcasts-none");
        let auto = AutoPodcasts::load(&dir);
        assert!(auto.podcasts.followed().is_empty());
        assert!(auto.checking.is_none() && auto.not_before.is_none());
    }
}
