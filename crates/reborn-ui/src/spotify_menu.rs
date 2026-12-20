//! Spotify actions use service URIs, never local library indices.
use crate::*;
use reborn_core::{SpotifyEdit, SpotifyRequest as R};

impl SpotifyView {
    pub fn sort_spotify_library(&mut self, key: &str) {
        if !matches!(key, "saved-albums" | "followed-artists") {
            return;
        }
        use reborn_core::sort::{sort_key, SortAs};
        if let Some(list) = self.lists.get_mut(key) {
            list.rows
                .sort_by_cached_key(|r| sort_key(&r.title, SortAs::Title));
            self.letters.entry(key.to_owned()).or_default().extend(
                0,
                Screen::SpotifyList,
                list.rows.iter().map(|r| r.title.as_str()),
            );
        }
    }
}
impl SpotifyRow {
    pub fn kind<'a>(&self, list: &'a str) -> &'a str {
        match self.uri.split(':').nth(1) {
            Some("playlist") => "playlists",
            Some("artist") => "followed-artists",
            Some("album") => "saved-albums",
            _ => spotify_list_kind(list).0,
        }
    }
}
impl Ui {
    pub(crate) fn spotify_saved(&self, uri: &str, library: &str) -> bool {
        self.spotify
            .library_edits
            .get(uri)
            .copied()
            .unwrap_or_else(|| {
                self.spotify
                    .lists
                    .get(library)
                    .is_some_and(|l| l.rows.iter().any(|r| r.uri == uri))
            })
    }
    pub(crate) fn spotify_lettered(m: &AppModel) -> bool {
        m.screen == Screen::SpotifyList
            && matches!(
                spotify_filter(&m.navigation.filter).0,
                "saved-albums" | "followed-artists"
            )
    }
    pub(crate) fn spotify_letters(&self, m: &AppModel) -> Option<&pages::window::Letters> {
        self.spotify
            .letters
            .get(spotify_filter(&m.navigation.filter).0)
    }
    pub(crate) fn spotify_window<'a>(
        &'a self,
        m: &'a AppModel,
    ) -> Option<pages::window::Window<'a>> {
        let key = spotify_filter(&m.navigation.filter).0;
        let list = self.spotify.lists.get(key)?;
        if list.rows.is_empty() {
            return None;
        }
        let kind = spotify_list_kind(key).0;
        let play = matches!(kind, "playlist-tracks" | "album-tracks" | "liked-songs");
        let prefix = usize::from(play || kind == "search");
        let rows = pages::window::Window::new(list.rows.len() + prefix, move |index| {
            if index < prefix {
                return if play {
                    Item::new("Play All", "spotify_play_all")
                } else {
                    Item::new("Search Again", "spotify_search")
                };
            }
            let i = index - prefix;
            let r = &list.rows[i];
            let mut detail = r.detail.clone();
            let ty = r.kind(key);
            if kind == "search" {
                let name = match ty {
                    "playlists" => "Playlist",
                    "followed-artists" => "Artist",
                    "saved-albums" => "Album",
                    _ => "Song",
                };
                detail = if detail.is_empty() {
                    name.into()
                } else {
                    format!("{name} · {detail}")
                };
            }
            if let Some(ms) = r.duration_ms.filter(|ms| *ms > 0) {
                if !detail.is_empty() {
                    detail.push_str(" · ");
                }
                detail.push_str(&components::time(ms));
            }
            let prefix = if ty == "followed-artists" {
                "spotify_row:artist:"
            } else {
                "spotify_row:"
            };
            let mut item = Item::new(&r.title, format!("{prefix}{i}")).with_secondary(detail);
            if matches!(ty, "playlists" | "saved-albums" | "followed-artists") {
                item.kind = RowKind::Chevron;
            }
            item
        })?;
        let tail = if list.error.is_some() && list.next.is_none() {
            Some(Item::new("Retry Refresh", "spotify_retry"))
        } else {
            list.next.as_ref().map(|_| {
                Item::new(
                    if list.loading {
                        "Loading…"
                    } else if list.error.is_some() {
                        "Retry More"
                    } else {
                        "More"
                    },
                    "spotify_more",
                )
            })
        };
        Some(rows.with_tail(tail))
    }
    pub(crate) fn spotify_image(&self, m: &AppModel, key: &str) -> Option<(u64, String)> {
        let url = self.spotify_target(m, key)?.2.image?;
        let key = reborn_core::logo_key(&url);
        if !self.thumb_resident(key) {
            self.want_logo(key, &url);
        }
        Some((key, url))
    }

    pub(crate) fn spotify_target(
        &self,
        m: &AppModel,
        key: &str,
    ) -> Option<(String, usize, SpotifyRow)> {
        let (list, index) = if let Some(hit) = key.strip_prefix("spotify_hit:") {
            let (list, id) = hit.split_once('\u{1f}')?;
            let index = self
                .spotify
                .lists
                .get(list)?
                .rows
                .iter()
                .position(|r| r.uri == id || (r.uri.is_empty() && r.id == id))?;
            (list, index)
        } else {
            (
                spotify_filter(&m.navigation.filter).0,
                key.strip_prefix("spotify_row:artist:")
                    .or_else(|| key.strip_prefix("spotify_row:"))?
                    .parse()
                    .ok()?,
            )
        };
        Some((
            list.into(),
            index,
            self.spotify.lists.get(list)?.rows.get(index)?.clone(),
        ))
    }

    pub(crate) fn spotify_browse_menu(&self, m: &AppModel, key: &str) -> Vec<Item> {
        if key == "spotify_now" {
            return m
                .current()
                .filter(|t| t.is_spotify())
                .map(|t| self.spotify_song_menu(m, t))
                .unwrap_or_default();
        }
        let Some((list, _, row)) = self.spotify_target(m, key) else {
            return vec![];
        };
        let mut rows = vec![];
        match row.kind(&list) {
            "playlists" | "saved-albums" | "artist-albums" => {
                rows.push(Item::new("Play All", "spm:play"));
                rows.push(Item::new(
                    if row.kind(&list) == "playlists" {
                        "Open Playlist"
                    } else {
                        "Open Album"
                    },
                    "spm:open",
                ));
            }
            "followed-artists" => rows.push(Item::new("Go to Artist", "spm:open")),
            _ => rows.push(Item::new("Play", "spm:open")),
        }
        self.spotify_item_actions(&mut rows, &row.uri, Some(&row));
        if m.current().is_some_and(Track::is_spotify) && row.uri.starts_with("spotify:track:") {
            rows.push(Item::new("Add to Queue", format!("spm:queue:{}", row.uri)));
        }
        rows
    }

    pub(crate) fn spotify_song_menu(&self, m: &AppModel, current: &Track) -> Vec<Item> {
        let path = current.path.to_string_lossy();
        let uri = m
            .navigation
            .context_key
            .as_deref()
            .and_then(|k| k.strip_prefix("sp_now:"))
            .unwrap_or(&path);
        let row = self
            .spotify
            .lists
            .values()
            .flat_map(|l| &l.rows)
            .find(|r| r.uri == uri);
        let mut rows = vec![];
        if uri.starts_with("spotify:track:") {
            self.spotify_item_actions(&mut rows, uri, row);
            rows.push(Item::new("Toggle Shuffle", "spm:shuffle"));
        }
        rows
    }

    fn spotify_item_actions(&self, rows: &mut Vec<Item>, uri: &str, row: Option<&SpotifyRow>) {
        let (library, add, remove) = match uri.split(':').nth(1) {
            Some("track") => ("liked-songs", "Like Song", "Remove from Liked Songs"),
            Some("album") => ("saved-albums", "Save Album", "Remove from Albums"),
            Some("artist") => ("followed-artists", "Follow Artist", "Unfollow Artist"),
            _ => return,
        };
        if !self.spotify.signed_in {
            return;
        }
        let saved = self.spotify_saved(uri, library);
        let action = if saved { "remove" } else { "save" };
        rows.push(Item::new(
            if saved { remove } else { add },
            format!("spm:{action}:{uri}"),
        ));
        if library == "liked-songs" {
            rows.push(
                Item::new("Add to Playlist", format!("spm:add:{uri}")).with_kind(RowKind::Chevron),
            );
            if let Some(r) = row.filter(|r| !r.id.is_empty()) {
                rows.push(Item::new("Go to Album", format!("spm:album:{}", r.id)));
            }
        }
        if let Some(r) = row.filter(|r| r.artist_id.is_some()) {
            rows.push(Item::new(
                "Go to Artist",
                format!(
                    "spm:artist:{}:{}",
                    r.artist_id.as_deref().unwrap_or_default(),
                    r.detail
                ),
            ));
        }
    }

    pub(crate) fn spotify_playlist_choices(&self) -> Vec<Item> {
        let Some(list) = self.spotify.lists.get("playlists") else {
            return vec![];
        };
        if list.error.is_some() && list.rows.is_empty() {
            return vec![Item::new("Retry Playlists", "spm:retry")];
        }
        let mut rows: Vec<_> = list
            .rows
            .iter()
            .filter(|r| r.owned != Some(false))
            .map(|r| {
                let name = if r.detail.is_empty() {
                    r.title.clone()
                } else {
                    format!("{} - {}", r.title, r.detail)
                };
                Item::new(name, format!("spm:pick:{}", r.id))
            })
            .collect();
        if list.next.is_some() {
            rows.push(Item::new(
                if list.loading {
                    "Loading…"
                } else if list.error.is_some() {
                    "Retry More"
                } else {
                    "More Playlists"
                },
                "spm:more",
            ));
        }
        if rows.is_empty() {
            let mut item = Item::new(
                if list.loading {
                    "Loading playlists..."
                } else {
                    "No personal playlists"
                },
                "",
            );
            item.enabled = false;
            rows.push(item);
        }
        rows.push(Item::new("Cancel", "spm:cancel"));
        rows
    }

    pub(crate) fn spotify_menu_action(
        &mut self,
        m: &mut AppModel,
        source: &str,
        action: &str,
    ) -> Effect {
        if action == "more" {
            if let Some(list) = self
                .spotify
                .lists
                .get_mut("playlists")
                .filter(|l| !l.loading && l.next.is_some())
            {
                list.loading = true;
                list.error = None;
                return Effect::Spotify(R::More("playlists".into()));
            }
            return Effect::None;
        }
        if action == "retry" || action.starts_with("add:") {
            if let Some(track) = action.strip_prefix("add:") {
                m.navigation.context_key = Some(format!("sp_pick:{track}"));
            }
            m.navigation.modal_focus = 0;
            let list = self.spotify.lists.entry("playlists".into()).or_default();
            if list.loading || (!list.rows.is_empty() && list.error.is_none()) {
                return Effect::None;
            }
            list.error = None;
            list.loading = true;
            return Effect::Spotify(R::Load("playlists".into()));
        }
        Self::close_modal(m);
        let (key, arg) = action.split_once(':').unwrap_or((action, ""));
        let edit = match key {
            "open" => return self.spotify_select(m, source),
            "play" => {
                let Some((list, _, row)) = self.spotify_target(m, source) else {
                    return Effect::None;
                };
                let kind = if row.kind(&list) == "playlists" {
                    "playlist-tracks"
                } else {
                    "album-tracks"
                };
                let key = format!("{kind}:{}", row.id);
                self.spotify.lists.entry(key.clone()).or_default().title = row.title;
                Self::go(m, Screen::NowPlaying, "");
                return Effect::Spotify(R::PlayAll(key));
            }
            "album" => return self.spotify_open(m, format!("album-tracks:{arg}"), "Album"),
            "artist" => {
                if let Some((id, title)) = arg.split_once(':') {
                    return self.spotify_open(m, format!("artist:{id}"), title);
                } else {
                    return Effect::None;
                }
            }
            "queue" => SpotifyEdit::Queue(arg.into()),
            "shuffle" => SpotifyEdit::ToggleShuffle,
            "save" | "remove" => SpotifyEdit::Library {
                uri: arg.into(),
                save: key == "save",
            },
            "pick" => {
                let Some(track) = source.strip_prefix("sp_pick:") else {
                    return Effect::None;
                };
                SpotifyEdit::Add {
                    track: track.into(),
                    playlist: arg.into(),
                }
            }
            _ => return Effect::None,
        };
        Effect::Spotify(R::Edit(edit))
    }
}
