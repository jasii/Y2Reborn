//! An episode of a podcast as one id. The player keys listening, downloads and progress by a
//! single string; an episode is named by its show and itself, joined by `~`
//! (`li_show~ep_episode`). A book's id has no `~`, so the two never meet.

/// What joins a show's id and an episode's id.
const JOIN: char = '~';

/// The id the player uses for one episode of a show.
pub fn episode_item(show: &str, episode: &str) -> String {
    format!("{show}{JOIN}{episode}")
}

/// A player id as the server's item and, for an episode, the episode's id.
pub fn split_item(item: &str) -> (&str, Option<&str>) {
    match item.split_once(JOIN) {
        Some((show, episode)) if !show.is_empty() && !episode.is_empty() => (show, Some(episode)),
        _ => (item, None),
    }
}

/// Whether the id names an episode.
pub fn is_episode(item: &str) -> bool {
    split_item(item).1.is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_episode_id_splits_back_into_its_show_and_episode() {
        let item = episode_item("li_1", "ep_9");
        assert_eq!(item, "li_1~ep_9");
        assert_eq!(split_item(&item), ("li_1", Some("ep_9")));
        assert!(is_episode(&item));
    }

    #[test]
    fn a_book_id_and_a_damaged_episode_id_are_whole_items() {
        assert_eq!(split_item("li_1"), ("li_1", None));
        assert_eq!(split_item("li_1~"), ("li_1~", None));
        assert_eq!(split_item("~ep"), ("~ep", None));
        assert!(!is_episode("li_1"));
    }
}
