//! Downloading one episode of a podcast: the player's id for it names the show and the episode
//! (`reborn_core::audiobookshelf_episode`), the file comes from the show's item.

use super::engine::{RemoteFile, Resolved};
use crate::audiobookshelf::{Client, Error, PodcastEpisode};
use reborn_core::audiobookshelf_episode::split_item;

/// The episode a player id names, with what the download needs of it.
pub(super) fn resolve(client: &Client, item: &str) -> Result<Resolved, Error> {
    let (show_id, Some(episode_id)) = split_item(item) else {
        return Err(Error::NotFound);
    };
    let show = client.item(show_id)?;
    let episode = show
        .media
        .episodes
        .iter()
        .find(|e| e.id == episode_id)
        .ok_or(Error::NotFound)?;
    Ok(describe(&show.library_id, show.title(), episode))
}

fn describe(library_id: &str, show: &str, episode: &PodcastEpisode) -> Resolved {
    let files = episode
        .audio_file
        .iter()
        .filter(|f| !f.ino.is_empty())
        .map(|f| RemoteFile {
            ino: f.ino.clone(),
            filename: if f.metadata.filename.is_empty() {
                format!(
                    "{}.{}",
                    episode.title,
                    f.metadata.ext.trim_start_matches('.')
                )
            } else {
                f.metadata.filename.clone()
            },
            size: u64::try_from(f.metadata.size).unwrap_or(0),
            seconds: f.duration,
        })
        .collect();
    Resolved {
        title: episode.title.clone(),
        author: show.to_owned(),
        seconds: episode.length(),
        library_id: library_id.to_owned(),
        files,
        ..Resolved::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audiobookshelf::{AudioFileRef, FileMetadata};

    fn episode(filename: &str) -> PodcastEpisode {
        PodcastEpisode {
            id: "ep_1".into(),
            title: "Pilot".into(),
            duration: 1800.,
            audio_file: Some(AudioFileRef {
                ino: "99".into(),
                metadata: FileMetadata {
                    filename: filename.into(),
                    ext: ".mp3".into(),
                    size: 4096,
                    ..FileMetadata::default()
                },
                duration: 1799.,
            }),
            ..PodcastEpisode::default()
        }
    }

    #[test]
    fn an_episode_is_a_book_of_the_show_with_one_file() {
        let resolved = describe("lib_1", "The Show", &episode("pilot.mp3"));
        assert_eq!(resolved.author, "The Show");
        assert_eq!(resolved.title, "Pilot");
        assert_eq!(resolved.files.len(), 1);
        assert_eq!(resolved.files[0].ino, "99");
        assert_eq!(resolved.files[0].filename, "pilot.mp3");
        assert_eq!(resolved.seconds, 1800.);
    }

    #[test]
    fn a_file_with_no_name_is_named_by_the_title_and_its_extension() {
        let resolved = describe("lib_1", "The Show", &episode(""));
        assert_eq!(resolved.files[0].filename, "Pilot.mp3");
    }

    #[test]
    fn episodes_go_below_podcasts_and_are_pruned_up_to_that_folder() {
        use crate::audiobookshelf_sync::{Book, Manifest, PODCASTS_DIR};
        let root = std::env::temp_dir().join(format!("abs-episodes-{}", std::process::id()));
        let manifest = Manifest::default();
        let folder = manifest.plan_folder(&root, "li_1~ep_1", "The/Show", "Pilot: One");
        assert_eq!(folder, "Podcasts/The_Show/Pilot_ One");
        let book = Book {
            root: root.clone(),
            folder,
            ..Book::default()
        };
        assert!(book.contained());
        let outside = Book {
            folder: "Elsewhere/Show/Pilot".into(),
            ..book.clone()
        };
        assert!(!outside.contained());
        let dir = book.dir();
        std::fs::create_dir_all(&dir).unwrap_or_default();
        crate::audiobookshelf_sync::manifest::prune(&root, &dir);
        assert!(!dir.exists());
        assert!(!root.join(PODCASTS_DIR).join("The_Show").exists());
        assert!(root.join(PODCASTS_DIR).exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_episode_with_no_audio_file_has_no_files() {
        let mut bare = episode("a.mp3");
        bare.audio_file = None;
        assert!(describe("lib_1", "S", &bare).files.is_empty());
    }
}
