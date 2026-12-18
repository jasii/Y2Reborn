//! Deferred Navidrome changes live beside the account's sync manifest.
//! Only absolute star values and "ensure membership" can be safely replayed.
use super::*;

#[derive(Default)]
pub(super) struct Edits {
    root: PathBuf,
    queue: Vec<NavidromeEdit>,
    groups: HashSet<(bool, String)>,
    playlists: Vec<NdPlaylist>,
    sent: Option<(NavidromeEdit, bool)>,
    retry: Option<Instant>,
    failures: u32,
}

fn save(root: &Path, name: &str, rows: &impl serde::Serialize) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(rows).map_err(std::io::Error::other)?;
    reborn_core::atomic_write(&root.join(name), &bytes)
}

const CHANGES: &str = "navidrome-edits.json";
const GROUPS: &str = "navidrome-starred-groups.json";
const LISTS: &str = "navidrome-playlists.json";

fn replayable(edit: &NavidromeEdit) -> bool {
    matches!(
        edit,
        NavidromeEdit::FavoriteGroup { .. }
            | NavidromeEdit::Favorite { .. }
            | NavidromeEdit::Add { .. }
    )
}

fn temporary(error: &Error) -> bool {
    matches!(
        error,
        Error::Dns
            | Error::Connect
            | Error::Timeout
            | Error::Tls
            | Error::Curl { .. }
            | Error::Http(408 | 429 | 500..=599)
            | Error::BadResponse(_)
    )
}

pub(super) fn replay(client: &Client, edit: &NavidromeEdit) -> Result<Answer, Error> {
    // A dropped response may mean the first add already succeeded.
    if let NavidromeEdit::Add { playlist, song } = edit {
        if client
            .playlist(playlist)?
            .entry
            .iter()
            .any(|s| s.id == *song)
        {
            return Ok(Answer::Edited(edit.clone()));
        }
    }
    client.edit(edit)?;
    Ok(Answer::Edited(edit.clone()))
}

impl Edits {
    pub(super) fn load(root: &Path) -> Self {
        let root = root.join("state");
        let mut queue: Vec<NavidromeEdit> = std::fs::read(root.join(CHANGES))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        queue.retain(replayable);
        let playlists = std::fs::read(root.join(LISTS))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let groups = std::fs::read(root.join(GROUPS))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Self {
            groups,
            root,
            queue,
            playlists,
            ..Default::default()
        }
    }

    pub(super) fn remember(&mut self, lists: &[NdPlaylist]) {
        if self.playlists != lists {
            self.playlists = lists.to_vec();
            let _ = save(&self.root, LISTS, &self.playlists);
        }
    }

    pub(super) fn targets(&self, downloaded: &[NdPlaylist]) -> Vec<NdPlaylist> {
        let mut lists = self.playlists.clone();
        let ids: HashSet<_> = self.playlists.iter().map(|p| &p.id).collect();
        lists.extend(downloaded.iter().filter(|p| !ids.contains(&p.id)).cloned());
        lists
    }

    pub(super) fn confirm_group(&mut self, artist: bool, id: &str, on: bool) {
        let key = (artist, id.to_owned());
        if on {
            self.groups.insert(key);
        } else {
            self.groups.remove(&key);
        }
        let _ = save(&self.root, GROUPS, &self.groups);
    }

    pub(super) fn remember_groups(&mut self, found: &NdFound, lib: &mut offline::Library) {
        let groups = found
            .artists
            .iter()
            .map(|a| (true, a.id.clone()))
            .chain(found.albums.iter().map(|a| (false, a.id.clone())))
            .collect();
        if self.groups != groups {
            self.groups = groups;
            let _ = save(&self.root, GROUPS, &self.groups);
        }
        self.apply_stars(lib);
    }

    pub(super) fn apply_stars(&self, library: &mut offline::Library) {
        for a in &mut library.artists {
            a.starred = self.groups.contains(&(true, a.id.clone()));
        }
        for a in &mut library.albums {
            a.starred = self.groups.contains(&(false, a.id.clone()));
        }
        for change in &self.queue {
            match change {
                NavidromeEdit::Favorite { song, starred } => library.star(song, *starred),
                NavidromeEdit::FavoriteGroup {
                    artist,
                    id,
                    starred,
                } => library.group_star(*artist, id, *starred),
                _ => {}
            }
        }
    }

    pub(super) fn overlay(&self, found: &mut NdFound, lib: &offline::Library) {
        for edit in &self.queue {
            match edit {
                NavidromeEdit::FavoriteGroup {
                    artist: true,
                    id,
                    starred,
                } => {
                    found.artists.retain(|a| &a.id != id);
                    if *starred {
                        found
                            .artists
                            .extend(lib.artists.iter().find(|a| &a.id == id).cloned());
                    }
                }
                NavidromeEdit::FavoriteGroup {
                    artist: false,
                    id,
                    starred,
                } => {
                    found.albums.retain(|a| &a.id != id);
                    if *starred {
                        found
                            .albums
                            .extend(lib.albums.iter().find(|a| &a.id == id).cloned());
                    }
                }
                NavidromeEdit::Favorite { song, starred } => {
                    found.songs.retain(|s| &s.id != song);
                    if *starred {
                        found.songs.extend(lib.matching(|s| &s.id == song));
                    }
                }
                _ => {}
            }
        }
    }

    pub(super) fn reconnected(&mut self) {
        self.retry = None;
    }

    pub(super) fn reset_request(&mut self) {
        self.sent = None;
        self.retry = None;
        self.failures = 0;
    }

    fn defer(&mut self, edit: &NavidromeEdit) -> std::io::Result<()> {
        let mut next = self.queue.clone();
        if let NavidromeEdit::Favorite { song, .. } = edit {
            next.retain(|e| !matches!(e,NavidromeEdit::Favorite{song:s,..} if song==s));
        }
        if let NavidromeEdit::FavoriteGroup { artist, id, .. } = edit {
            next.retain(
                |e| !matches!(e,NavidromeEdit::FavoriteGroup{artist:a,id:i,..} if artist==a&&id==i),
            );
        }
        if !next.contains(edit) {
            next.push(edit.clone());
        }
        save(&self.root, CHANGES, &next)?;
        self.queue = next;
        Ok(())
    }

    fn delay(&mut self) {
        self.retry = Some(Instant::now() + Duration::from_secs(5 << self.failures.min(6)));
        self.failures = self.failures.saturating_add(1);
    }

    fn complete(&mut self, edit: &NavidromeEdit) -> bool {
        self.queue.retain(|item| item != edit);
        self.reset_request();
        save(&self.root, CHANGES, &self.queue).is_ok()
    }
}

impl Runtime {
    pub(super) fn navidrome_edit(&mut self, edit: NavidromeEdit) {
        let Some(credentials) = self.navidrome.state.credentials.clone() else {
            self.ui.flash("Sign in to Navidrome first");
            return;
        };
        if !self.ui.online()
            || self.ui.navidrome.unavailable.is_some()
            || self.navidrome.edits.sent.is_some()
            || !self.navidrome.edits.queue.is_empty()
        {
            self.defer_nd_edit(edit);
        } else if self.navidrome.send(credentials, Call::Edit(edit.clone())) {
            self.navidrome.edits.sent = Some((edit, false));
            self.ui.flash("Saving to Navidrome…");
        } else {
            self.navidrome.pending.newest.remove(&Key::Edit);
            self.defer_nd_edit(edit);
        }
    }

    fn defer_nd_edit(&mut self, edit: NavidromeEdit) {
        if !replayable(&edit) {
            self.ui.flash(if self.ui.nd_online() {
                "Wait for pending changes"
            } else {
                "Connect to Navidrome for this change"
            });
        } else if self.navidrome.edits.defer(&edit).is_err() {
            self.ui.flash("Couldn't save change on player");
        } else if let NavidromeEdit::FavoriteGroup {
            artist,
            id,
            starred,
        } = edit
        {
            self.navidrome.offline.group_star(artist, &id, starred);
            self.ui.nd.group_stars.insert((artist, id), starred);
            self.refresh_nd_favorites();
            self.ui.flash("Favorite change queued");
        } else if let NavidromeEdit::Favorite { song, starred } = edit {
            self.nd_local_star(&song, starred);
            self.refresh_nd_favorites();
            self.ui.flash("Favorite change queued");
        } else {
            self.ui.flash("Playlist addition queued");
        }
    }

    pub(super) fn flush_nd_edits(&mut self) {
        let n = &mut self.navidrome;
        if n.edits.sent.is_some()
            || n.edits.queue.is_empty()
            || !self.ui.online()
            || self.ui.navidrome.unavailable.is_some()
            || n.edits.retry.is_some_and(|at| Instant::now() < at)
        {
            return;
        }
        let Some(credentials) = n.state.credentials.clone() else {
            return;
        };
        let edit = n.edits.queue[0].clone();
        if n.send(credentials, Call::Replay(edit.clone())) {
            n.edits.sent = Some((edit, true));
        } else {
            n.pending.newest.remove(&Key::Edit);
            n.edits.delay();
        }
    }

    pub(super) fn finish_nd_edit(&mut self, result: Result<Answer, Error>) {
        let Some((edit, replay)) = self.navidrome.edits.sent.take() else {
            return;
        };
        let superseded = match &edit {
            NavidromeEdit::FavoriteGroup { artist, id, .. } => {
                self.navidrome.edits.queue.iter().any(|e| {
                    matches!(e,NavidromeEdit::FavoriteGroup{artist:a,id:i,..}
                    if artist==a&&id==i&&*e!=edit)
                })
            }
            NavidromeEdit::Favorite { song, .. } => self.navidrome.edits.queue.iter().any(
                |e| matches!(e, NavidromeEdit::Favorite { song: s, .. } if s == song && *e != edit),
            ),
            _ => false,
        };
        if superseded {
            return;
        }
        if let Err(error) = &result {
            if replay && matches!(error, Error::WrongCredentials | Error::Http(401)) {
                if self.navidrome.edits.failures == 0 {
                    self.ui.flash("Sign in to send queued changes");
                }
                self.navidrome.edits.delay();
                return;
            }
            if replayable(&edit) && temporary(error) {
                if !replay {
                    self.defer_nd_edit(edit);
                }
                self.navidrome.edits.delay();
                return;
            }
        }
        let saved = !replay || self.navidrome.edits.complete(&edit);
        match result {
            Ok(Answer::Edited(change)) => self.navidrome_edited(change),
            Err(error) => {
                if replay {
                    if let NavidromeEdit::Favorite { song, starred } = edit {
                        self.nd_local_star(&song, !starred);
                    }
                }
                self.ui.flash(format!("Navidrome change failed. {error}"));
            }
            _ => {}
        }
        if !saved {
            self.ui.flash("Couldn't update pending changes");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_changes_coalesce_persist_and_stay_with_the_account() {
        let root = std::env::temp_dir().join(format!("reborn-nd-edits-{}", std::process::id()));
        let a = crate::service_storage::Storage::new(&root, "navidrome", 42);
        let b = crate::service_storage::Storage::new(&root, "navidrome", 43);
        let mut edits = Edits::load(&a.root);
        let star = |starred| NavidromeEdit::Favorite {
            song: "s".into(),
            starred,
        };
        let add = NavidromeEdit::Add {
            song: "s".into(),
            playlist: "p".into(),
        };
        edits.defer(&star(true)).unwrap();
        edits.defer(&add).unwrap();
        edits.defer(&star(false)).unwrap();
        edits.defer(&add).unwrap();
        let target = NdPlaylist {
            id: "p".into(),
            name: "Mix".into(),
            songs: 0,
            seconds: 0,
        };
        edits.remember(std::slice::from_ref(&target));
        let mut restored = Edits::load(&a.root);
        assert_eq!(restored.queue, [add.clone(), star(false)]);
        assert_eq!(restored.targets(std::slice::from_ref(&target)), [target]);
        assert!(Edits::load(&b.root).queue.is_empty());
        assert!(Edits::load(&b.root).playlists.is_empty());
        assert!(restored.complete(&add));
        assert_eq!(Edits::load(&a.root).queue, [star(false)]);
        restored.confirm_group(true, "same", true);
        restored
            .defer(&NavidromeEdit::FavoriteGroup {
                artist: false,
                id: "same".into(),
                starred: true,
            })
            .unwrap();
        let mut lib = offline::Library::default();
        lib.artists.push(NdArtist {
            starred: false,
            id: "same".into(),
            name: "A".into(),
            albums: 1,
            cover: None,
        });
        lib.albums.push(NdAlbum {
            id: "same".into(),
            title: "B".into(),
            artist: "A".into(),
            artist_id: None,
            year: None,
            songs: 1,
            cover: None,
            starred: false,
        });
        Edits::load(&a.root).apply_stars(&mut lib);
        assert!(lib.artists[0].starred && lib.albums[0].starred);
        Edits::load(&b.root).apply_stars(&mut lib);
        assert!(!lib.artists[0].starred && !lib.albums[0].starred);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn replay_checks_playlist_before_appending_and_skips_an_existing_song() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        for present in [false, true] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let client = Client::new(&url, "listener", "salt", "token").unwrap();
            let worker = std::thread::spawn(move || {
                let mut paths = vec![];
                listener.set_nonblocking(true).unwrap();
                let deadline = Instant::now() + Duration::from_secs(5);
                while Instant::now() < deadline && paths.len() < if present { 1 } else { 2 } {
                    let Ok((mut socket, _)) = listener.accept() else {
                        std::thread::sleep(Duration::from_millis(5));
                        continue;
                    };
                    socket
                        .set_read_timeout(Some(Duration::from_secs(3)))
                        .unwrap();
                    let mut buf = [0u8; 4096];
                    let n = socket.read(&mut buf).unwrap();
                    let path = String::from_utf8_lossy(&buf[..n])
                        .split_whitespace()
                        .nth(1)
                        .unwrap()
                        .to_owned();
                    paths.push(path);
                    let id = if present { "s" } else { "other" };
                    let body = serde_json::json!({
                        "subsonic-response": {
                            "status": "ok", "version": "1.16.1",
                            "playlist": {
                                "id": "p", "name": "Mix",
                                "entry": [{"id": id, "title": "Song"}]
                            }
                        }
                    })
                    .to_string();
                    write!(
                        socket,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                    .unwrap();
                }
                paths
            });
            let edit = NavidromeEdit::Add {
                playlist: "p".into(),
                song: "s".into(),
            };
            assert!(matches!(replay(&client, &edit), Ok(Answer::Edited(_))));
            let paths = worker.join().unwrap();
            assert!(paths[0].contains("getPlaylist"));
            if !present {
                assert!(paths[1].contains("updatePlaylist") && paths[1].contains("songIdToAdd=s"));
            }
        }
    }

    #[test]
    fn only_transient_failures_are_automatically_retried() {
        assert!(temporary(&Error::Timeout));
        assert!(temporary(&Error::Http(503)));
        assert!(!temporary(&Error::NotAuthorized));
        assert!(!temporary(&Error::NotFound));
        assert!(!replayable(&NavidromeEdit::Remove {
            song: "s".into(),
            playlist: "p".into(),
            index: 2
        }));
    }
}
