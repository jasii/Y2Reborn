//! Library changes and optional OpenSubsonic song lyrics.
use super::*;
use reborn_core::{
    lyrics::{self, Line, Lyrics},
    NavidromeEdit,
};

#[derive(Deserialize)]
struct Stars {
    starred2: SearchResult,
}

impl Client {
    pub fn favorites(&self) -> Result<SearchResult, Error> {
        Ok(self.call::<Stars>("getStarred2", &[])?.starred2)
    }

    pub fn edit(&self, edit: &NavidromeEdit) -> Result<(), Error> {
        let (endpoint, params) = match edit {
            NavidromeEdit::FavoriteGroup {
                artist,
                id,
                starred,
            } => (
                if *starred { "star" } else { "unstar" },
                vec![(if *artist { "artistId" } else { "albumId" }, id.clone())],
            ),
            NavidromeEdit::Favorite { song, starred } => (
                if *starred { "star" } else { "unstar" },
                vec![("id", song.clone())],
            ),
            NavidromeEdit::Rename { playlist, name } => (
                "updatePlaylist",
                vec![("playlistId", playlist.clone()), ("name", name.clone())],
            ),
            NavidromeEdit::Add { playlist, song } => (
                "updatePlaylist",
                vec![
                    ("playlistId", playlist.clone()),
                    ("songIdToAdd", song.clone()),
                ],
            ),
            NavidromeEdit::Create { name, song } => (
                "createPlaylist",
                vec![("name", name.clone()), ("songId", song.clone())],
            ),
            NavidromeEdit::Remove {
                playlist,
                song,
                index,
            } => {
                let current = self.playlist(playlist)?;
                if current
                    .entry
                    .get(*index)
                    .is_none_or(|entry| entry.id != *song)
                {
                    return Err(Error::BadResponse(
                        "Playlist changed. Reopen it and try again".into(),
                    ));
                }
                (
                    "updatePlaylist",
                    vec![
                        ("playlistId", playlist.clone()),
                        ("songIndexToRemove", index.to_string()),
                    ],
                )
            }
        };
        // A timeout may mean the edit already took effect. Never retry a write on a backup.
        let url = self.url(endpoint, &params);
        let body =
            fetch_json(&self.curl, &url, &self.net.headers()).map_err(|e| self.scrub_error(e))?;
        check_status(&body).map_err(|e| self.scrub_error(e))
    }

    pub fn song_lyrics(
        &self,
        id: &str,
        artist: &str,
        title: &str,
    ) -> Result<Option<Lyrics>, Error> {
        match self.call::<ById>("getLyricsBySongId", &[("id", id.to_owned())]) {
            Ok(body) => {
                if let Some(doc) = body.document()? {
                    return Ok(Some(doc));
                }
            }
            Err(
                Error::Http(404 | 405 | 501)
                | Error::NotFound
                | Error::Api {
                    code: 0 | 20 | 30, ..
                },
            ) => {}
            Err(error) => return Err(error),
        }
        if title.trim().is_empty() {
            return Ok(None);
        }
        let body = self.call::<Legacy>(
            "getLyrics",
            &[("artist", artist.into()), ("title", title.into())],
        )?;
        let Some(value) = body.lyrics.and_then(|l| l.value) else {
            return Ok(None);
        };
        let document = lyrics::parse_tag(value.as_bytes())
            .map_err(|_| Error::BadResponse("Invalid lyrics".into()))?;
        Ok((!document.lines.is_empty()).then_some(document))
    }
}

#[derive(Deserialize)]
struct Legacy {
    lyrics: Option<LegacyText>,
}
#[derive(Deserialize)]
struct LegacyText {
    value: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ById {
    lyrics_list: Option<List>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct List {
    structured_lyrics: Option<Vec<Version>>,
}
#[derive(Deserialize, Default)]
#[serde(default)]
struct Version {
    synced: bool,
    offset: i64,
    line: Vec<Verse>,
}
#[derive(Deserialize)]
struct Verse {
    start: Option<u64>,
    value: String,
}

impl ById {
    fn document(self) -> Result<Option<Lyrics>, Error> {
        let versions = self
            .lyrics_list
            .and_then(|l| l.structured_lyrics)
            .unwrap_or_default();
        let Some(version) = versions
            .iter()
            .filter(|v| v.line.iter().any(|l| !l.value.trim().is_empty()))
            .min_by_key(|v| !v.synced)
        else {
            return Ok(None);
        };
        if version.line.len() > lyrics::MAX_ENTRIES {
            return Err(Error::TooLarge);
        }
        let mut bytes = 0;
        let mut lines = Vec::new();
        for verse in &version.line {
            bytes += verse.value.len();
            if bytes > lyrics::MAX_EXPANDED_TEXT || verse.value.len() > lyrics::MAX_LINE_BYTES {
                return Err(Error::TooLarge);
            }
            let at_ms = verse
                .start
                .unwrap_or(0)
                .saturating_add_signed(version.offset.saturating_neg());
            lines.push(Line {
                at_ms,
                text: verse.value.as_str().into(),
            });
        }
        if version.synced {
            lines.sort_by_key(|l| l.at_ms);
        }
        Ok(Some(Lyrics {
            lines,
            synced: version.synced,
        }))
    }
}
