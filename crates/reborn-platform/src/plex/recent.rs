//! The Plex main screen's "Recently …" lists: the newest episodes, movies or albums of every
//! library of that kind, merged into one list.

use super::{encode_component, Client, Error, MetadataRecord};
use reborn_core::video_cast::{MediaItem, PlexRecent};
use serde::Deserialize;

/// How many items each library gives, and the merged list keeps.
const RECENT_SIZE: usize = 50;

/// An item with the dates the lists sort by.
struct Dated {
    item: MediaItem,
    added: i64,
    /// `YYYY-MM-DD`, empty when unknown (sorts last).
    released: String,
}

impl Client {
    /// The newest items of `list`'s kind across every library of that type.
    pub fn recent(&self, list: PlexRecent) -> Result<Vec<MediaItem>, Error> {
        let sections = self.libraries()?;
        let mut lists = Vec::new();
        let mut failed = None;
        for section in sections
            .iter()
            .filter(|s| s.subtitle == list.section_type())
        {
            match self.send_server("GET", &recent_path(&section.id, list)) {
                Ok(raw) => lists.push(parse_dated(&raw)?),
                Err(e) => failed = Some(e),
            }
        }
        match failed {
            Some(e) if lists.is_empty() => Err(e),
            _ => Ok(merge_recent(lists, list.by_added())),
        }
    }
}

fn recent_path(section: &str, list: PlexRecent) -> String {
    let sort = if list.by_added() {
        "addedAt"
    } else {
        "originallyAvailableAt"
    };
    format!(
        "/library/sections/{}/all?type={}&sort={sort}:desc\
&X-Plex-Container-Start=0&X-Plex-Container-Size={RECENT_SIZE}",
        encode_component(section),
        list.item_type()
    )
}

fn parse_dated(raw: &[u8]) -> Result<Vec<Dated>, Error> {
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Wrap {
        media_container: Container,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Container {
        #[serde(default)]
        metadata: Vec<MetadataRecord>,
    }
    let parsed: Wrap =
        serde_json::from_slice(raw).map_err(|e| Error::BadResponse(e.to_string()))?;
    Ok(parsed
        .media_container
        .metadata
        .into_iter()
        .map(|r| Dated {
            added: r.added_at.unwrap_or(0),
            released: r.originally_available_at.clone(),
            item: r.into_media_item(),
        })
        .collect())
}

/// Every library's list in one, newest first, at most [`RECENT_SIZE`].
fn merge_recent(lists: Vec<Vec<Dated>>, by_added: bool) -> Vec<MediaItem> {
    let mut all: Vec<Dated> = lists.into_iter().flatten().collect();
    if by_added {
        all.sort_by_key(|d| std::cmp::Reverse(d.added));
    } else {
        all.sort_by(|a, b| b.released.cmp(&a.released));
    }
    all.into_iter().take(RECENT_SIZE).map(|d| d.item).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::curl_exchange::test_support::{fake_curl, sandbox};
    use crate::plex::{scoped_id, split_scoped, Credentials};

    #[test]
    fn paths_ask_each_section_for_its_newest() {
        assert_eq!(
            recent_path("3", PlexRecent::TvAdded),
            "/library/sections/3/all?type=4&sort=addedAt:desc\
&X-Plex-Container-Start=0&X-Plex-Container-Size=50"
        );
        assert!(recent_path("9", PlexRecent::AlbumsReleased)
            .contains("type=9&sort=originallyAvailableAt:desc"));
    }

    #[test]
    fn merges_libraries_newest_first() {
        let a = br#"{"MediaContainer":{"Metadata":[
            {"ratingKey":"1","title":"Old","type":"movie","addedAt":100,
             "originallyAvailableAt":"2001-01-01"},
            {"ratingKey":"2","title":"New","type":"movie","addedAt":300}]}}"#;
        let b = br#"{"MediaContainer":{"Metadata":[
            {"ratingKey":"3","title":"Mid","type":"album","parentTitle":"Band","addedAt":200,
             "originallyAvailableAt":"2024-05-01"}]}}"#;
        let lists = || vec![parse_dated(a).expect("a"), parse_dated(b).expect("b")];
        let added: Vec<String> = merge_recent(lists(), true)
            .into_iter()
            .map(|i| i.id)
            .collect();
        assert_eq!(added, ["2", "3", "1"]);
        let released = merge_recent(lists(), false);
        assert_eq!(released[0].id, "3");
        assert_eq!(released[0].subtitle, "Band");
        assert_eq!(released[2].id, "2", "no date sorts last");
        assert!(parse_dated(b"[]").is_err());
    }

    #[test]
    fn recent_reads_only_libraries_of_that_type() {
        let dir = sandbox("plex-recent");
        let meta = |id: &str, kind: &str, added: u32| {
            format!(
                r#"{{"MediaContainer":{{"Metadata":[
                {{"ratingKey":"{id}","type":"{kind}","addedAt":{added}}}]}}}}"#
            )
        };
        let sections = r#"{"MediaContainer":{"Directory":[{"key":"1","title":"A","type":"movie"},
            {"key":"2","title":"B","type":"movie"},{"key":"3","title":"C","type":"show"}]}}"#;
        for (name, body) in [
            ("s1", meta("10", "movie", 5)),
            ("s2", meta("20", "movie", 9)),
            ("s3", meta("30", "episode", 7)),
            ("libs", sections.to_owned()),
        ] {
            std::fs::write(dir.join(name), body).expect("write");
        }
        let script = format!(
            r#"cfg=$(cat)
case "$cfg" in
  *sections/1/all*) cat '{d}/s1' ;;
  *sections/2/all*) cat '{d}/s2' ;;
  *sections/3/all*) cat '{d}/s3' ;;
  *library/sections*) cat '{d}/libs' ;;
esac
printf '\n200'"#,
            d = dir.display()
        );
        let curl = fake_curl(&dir, &script);
        let creds = Credentials {
            url: "http://pms:32400".into(),
            token: "t".into(),
            ..Credentials::default()
        };
        let client = Client::from_credentials(&creds)
            .expect("client")
            .with_curl(&curl);
        let ids: Vec<String> = client
            .recent(PlexRecent::MoviesAdded)
            .expect("recent")
            .into_iter()
            .map(|i| i.id)
            .collect();
        assert_eq!(ids, ["20", "10"]);
    }

    #[test]
    fn scoped_ids_name_their_server() {
        let id = scoped_id("abc123", "42");
        assert_eq!(id, "@abc123/42");
        assert_eq!(split_scoped(&id), (Some("abc123"), "42"));
        assert_eq!(split_scoped("42"), (None, "42"));
        assert_eq!(split_scoped("@/42"), (None, "@/42"));
    }
}
