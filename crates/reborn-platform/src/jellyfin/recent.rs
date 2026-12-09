//! The Jellyfin main screen's "Recently …" lists: the newest episodes, movies or albums of
//! every library the user sees, merged by the server in one recursive query.

use super::{Client, Error};
use reborn_core::video_cast::{MediaItem, RecentList};

/// How many items a list holds.
const RECENT_SIZE: usize = 50;

impl Client {
    /// The newest items of `list`'s kind across every library.
    pub fn recent(&self, list: RecentList) -> Result<Vec<MediaItem>, Error> {
        self.fetch_items(&recent_path(&self.user_id, list))
    }
}

/// A recursive query from the user's root: every library of that kind at once, newest first.
/// Episodes the server only knows of (missing ones) are left out.
fn recent_path(user_id: &str, list: RecentList) -> String {
    let sort = if list.by_added() {
        "DateCreated,SortName"
    } else {
        "PremiereDate,SortName"
    };
    let kind = list.jellyfin_type();
    let missing = if kind == "Episode" {
        "&IsMissing=false"
    } else {
        ""
    };
    format!(
        "/Users/{user_id}/Items?IncludeItemTypes={kind}&Recursive=true&SortBy={sort}\
&SortOrder=Descending&Limit={RECENT_SIZE}{missing}&EnableImages=false&ImageTypeLimit=0\
&EnableTotalRecordCount=false"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::curl_exchange::test_support::{fake_curl, sandbox};
    use crate::jellyfin::Credentials;

    #[test]
    fn paths_ask_for_the_newest_of_each_kind() {
        let tv = recent_path("u1", RecentList::TvAdded);
        assert!(tv.starts_with(
            "/Users/u1/Items?IncludeItemTypes=Episode&Recursive=true\
&SortBy=DateCreated,SortName&SortOrder=Descending&Limit=50&IsMissing=false"
        ));
        let albums = recent_path("u1", RecentList::AlbumsReleased);
        assert!(albums.contains("IncludeItemTypes=MusicAlbum&"), "{albums}");
        assert!(albums.contains("SortBy=PremiereDate,SortName"), "{albums}");
        assert!(!albums.contains("IsMissing"), "{albums}");
        assert!(recent_path("u1", RecentList::MoviesAdded).contains("=Movie&"));
    }

    #[test]
    fn recent_reads_the_list_in_server_order() {
        let dir = sandbox("jf-recent");
        let body = r#"{"Items":[
            {"Id":"e2","Name":"Two","Type":"Episode","SeriesName":"Show","SeriesId":"s1",
             "ParentIndexNumber":1,"IndexNumber":2},
            {"Id":"m1","Name":"Film","Type":"Movie","ProductionYear":2024}]}"#;
        std::fs::write(dir.join("recent"), body).expect("write");
        let script = format!(
            r#"cfg=$(cat)
case "$cfg" in
  *IncludeItemTypes=Episode*) cat '{d}/recent' ;;
esac
printf '\n200'"#,
            d = dir.display()
        );
        let curl = fake_curl(&dir, &script);
        let creds = Credentials {
            url: "http://jf:8096".into(),
            alt_url: None,
            user_id: "u1".into(),
            access_token: "t".into(),
            username: String::new(),
            net: Default::default(),
        };
        let client = Client::from_credentials(&creds)
            .expect("client")
            .with_curl(&curl);
        let items = client.recent(RecentList::TvAdded).expect("recent");
        let ids: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["e2", "m1"]);
        assert_eq!(items[0].subtitle, "Show · S01E02");
        assert_eq!(items[0].series_id.as_deref(), Some("s1"));
    }
}
