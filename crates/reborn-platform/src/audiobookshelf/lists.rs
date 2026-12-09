//! Playlists and collections the listener changes: create one, add books to it, take them out.
//!
//! The server keeps a playlist per user and a collection per library. Removing the last entry of
//! a playlist deletes it on the server (the answer is the playlist as it was).

use super::{Client, Collection, Error, Playlist, Request};
use crate::subsonic;
use serde::Serialize;

/// One entry of a playlist: a book, or an episode of a podcast.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistEntry {
    pub library_item_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub episode_id: Option<String>,
}

impl PlaylistEntry {
    /// A book of the server.
    pub fn book(item: &str) -> PlaylistEntry {
        PlaylistEntry {
            library_item_id: item.to_owned(),
            episode_id: None,
        }
    }

    /// One episode of a podcast.
    pub fn episode(item: &str, episode: &str) -> PlaylistEntry {
        PlaylistEntry {
            library_item_id: item.to_owned(),
            episode_id: Some(episode.to_owned()),
        }
    }
}

fn playlist_path(id: &str, tail: &str) -> String {
    format!("/api/playlists/{}{tail}", subsonic::encode(id))
}

fn collection_path(id: &str, tail: &str) -> String {
    format!("/api/collections/{}{tail}", subsonic::encode(id))
}

impl Client {
    /// `POST /api/playlists`: a new playlist of `library` holding `items`.
    pub fn create_playlist(
        &self,
        library: &str,
        name: &str,
        items: &[PlaylistEntry],
    ) -> Result<Playlist, Error> {
        let request = Request::new("POST", "/api/playlists".into()).json(&serde_json::json!({
            "libraryId": library,
            "name": name,
            "items": items,
        }))?;
        self.json_call(request)
    }

    /// `POST /api/playlists/{id}/batch/add`: the playlist as it is now.
    pub fn add_to_playlist(&self, id: &str, items: &[PlaylistEntry]) -> Result<Playlist, Error> {
        let request = Request::new("POST", playlist_path(id, "/batch/add"))
            .json(&serde_json::json!({ "items": items }))?;
        self.json_call(request)
    }

    /// `POST /api/playlists/{id}/batch/remove`: the playlist as it is now.
    pub fn remove_from_playlist(
        &self,
        id: &str,
        items: &[PlaylistEntry],
    ) -> Result<Playlist, Error> {
        let request = Request::new("POST", playlist_path(id, "/batch/remove"))
            .json(&serde_json::json!({ "items": items }))?;
        self.json_call(request)
    }

    /// `DELETE /api/playlists/{id}`.
    pub fn delete_playlist(&self, id: &str) -> Result<(), Error> {
        self.run(Request::new("DELETE", playlist_path(id, "")))
    }

    /// `POST /api/collections`: a new collection of `library` holding the books `books`.
    pub fn create_collection(
        &self,
        library: &str,
        name: &str,
        books: &[String],
    ) -> Result<Collection, Error> {
        let request = Request::new("POST", "/api/collections".into()).json(&serde_json::json!({
            "libraryId": library,
            "name": name,
            "books": books,
        }))?;
        self.json_call(request)
    }

    /// `POST /api/collections/{id}/batch/add`: the collection as it is now.
    pub fn add_to_collection(&self, id: &str, books: &[String]) -> Result<Collection, Error> {
        let request = Request::new("POST", collection_path(id, "/batch/add"))
            .json(&serde_json::json!({ "books": books }))?;
        self.json_call(request)
    }

    /// `POST /api/collections/{id}/batch/remove`: the collection as it is now.
    pub fn remove_from_collection(&self, id: &str, books: &[String]) -> Result<Collection, Error> {
        let request = Request::new("POST", collection_path(id, "/batch/remove"))
            .json(&serde_json::json!({ "books": books }))?;
        self.json_call(request)
    }

    /// `DELETE /api/collections/{id}`.
    pub fn delete_collection(&self, id: &str) -> Result<(), Error> {
        self.run(Request::new("DELETE", collection_path(id, "")))
    }
}

#[cfg(test)]
mod tests;
