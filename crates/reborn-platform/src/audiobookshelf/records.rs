//! Typed replies of the Audiobookshelf API.
//!
//! Servers differ by version and by how much of an item a call returns (the list calls send a
//! "minified" item, `?expanded=1` the full one), and many fields can be `null` or missing. Every
//! record therefore derives `Default`, reads absent fields as their default and accepts `null`
//! for text, lists and numbers; unknown fields are ignored.

use serde::de::{Deserializer, IgnoredAny};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

// ---------------------------------------------------------- field readers

/// `null` reads as the default (`""`, `[]`, `0`).
fn nullable<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

/// A moment or size as a whole number: an integer, a float (`1700000000000.5`) or `null`.
fn whole<'de, D: Deserializer<'de>>(d: D) -> Result<i64, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Number {
        Int(i64),
        Float(f64),
        Other(IgnoredAny),
    }
    Ok(match Option::<Number>::deserialize(d)? {
        Some(Number::Int(n)) => n,
        Some(Number::Float(n)) if n.is_finite() => n.round() as i64,
        _ => 0,
    })
}

/// Like [`whole`], but `None` when absent or `null`.
fn whole_opt<'de, D: Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Number {
        Int(i64),
        Float(f64),
        Other(IgnoredAny),
    }
    Ok(match Option::<Number>::deserialize(d)? {
        Some(Number::Int(n)) => Some(n),
        Some(Number::Float(n)) if n.is_finite() => Some(n.round() as i64),
        _ => None,
    })
}

/// Text that the server sometimes sends as a number (`"sequence": 2`); `None` for `null`.
fn text_or_number<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Shape {
        Text(String),
        Int(i64),
        Float(f64),
        Other(IgnoredAny),
    }
    Ok(match Option::<Shape>::deserialize(d)? {
        Some(Shape::Text(text)) => Some(text),
        Some(Shape::Int(n)) => Some(n.to_string()),
        Some(Shape::Float(n)) => Some(n.to_string()),
        _ => None,
    })
}

/// A list of `T`, a single `T` (older servers) or `null`.
fn one_or_many<'de, D, T>(d: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Shape<T> {
        Many(Vec<T>),
        One(T),
        Other(IgnoredAny),
    }
    Ok(match Option::<Shape<T>>::deserialize(d)? {
        Some(Shape::Many(list)) => list,
        Some(Shape::One(one)) => vec![one],
        _ => Vec::new(),
    })
}

// ------------------------------------------------------- status and sign-in

/// `GET /status`: no sign-in needed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ServerStatus {
    pub app: Option<String>,
    pub server_version: Option<String>,
    pub is_init: bool,
    pub language: Option<String>,
    /// `["local", "openid"]`; absent on old servers (local only).
    #[serde(deserialize_with = "nullable")]
    pub auth_methods: Vec<String>,
}

impl ServerStatus {
    /// Password sign-in works: `local` listed, or no list at all.
    pub fn supports_local(&self) -> bool {
        self.auth_methods.is_empty() || self.auth_methods.iter().any(|m| m == "local")
    }
}

/// Role of a user.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UserType {
    Root,
    Admin,
    User,
    Guest,
    #[default]
    #[serde(other)]
    Unknown,
}

/// What the user may do with items.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Permissions {
    pub download: bool,
    pub update: bool,
    pub delete: bool,
}

fn linked_progress<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<MediaProgress>, D::Error> {
    let mut rows: Vec<MediaProgress> = nullable(d)?;
    rows.retain(|p| !p.library_item_id.is_empty());
    Ok(rows)
}

/// Browsing only needs progress. Do not decode unrelated bookmarks or account fields.
#[derive(Deserialize)]
pub(super) struct ProgressList {
    #[serde(rename = "mediaProgress", deserialize_with = "linked_progress")]
    pub rows: Vec<MediaProgress>,
}

/// The user in `/login`, `/api/authorize` and `/api/me`. Tokens are present only after `/login`
/// (and a refresh); the debug text hides them.
#[derive(Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct User {
    pub id: String,
    pub username: String,
    #[serde(rename = "type")]
    pub kind: UserType,
    pub is_active: bool,
    /// The access token (a JWT) on servers with refresh tokens.
    pub access_token: Option<String>,
    pub refresh_token: Option<String>,
    /// The legacy API token, which older servers return as `token`.
    pub token: Option<String>,
    #[serde(deserialize_with = "linked_progress")]
    pub media_progress: Vec<MediaProgress>,
    #[serde(deserialize_with = "nullable")]
    pub bookmarks: Vec<Bookmark>,
    #[serde(deserialize_with = "nullable")]
    pub permissions: Permissions,
}

impl std::fmt::Debug for User {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("User")
            .field("id", &self.id)
            .field("username", &self.username)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ServerSettings {
    pub id: Option<String>,
    pub version: Option<String>,
    pub sorting_ignore_prefix: bool,
}

/// `POST /login` and `POST /api/authorize`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Authorize {
    #[serde(deserialize_with = "nullable")]
    pub user: User,
    pub user_default_library_id: Option<String>,
    #[serde(deserialize_with = "nullable")]
    pub server_settings: ServerSettings,
}

/// The new tokens in a `POST /auth/refresh` reply.
#[derive(Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Refreshed {
    pub user: RefreshedUser,
}

#[derive(Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RefreshedUser {
    pub access_token: Option<String>,
    pub refresh_token: Option<String>,
}

impl std::fmt::Debug for Refreshed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Refreshed { .. }")
    }
}

// --------------------------------------------------------------- libraries

/// What a library holds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MediaType {
    Podcast,
    /// Also what a kind this client does not know reads as.
    #[default]
    #[serde(other)]
    Book,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Library {
    pub id: String,
    pub name: String,
    pub media_type: MediaType,
    #[serde(deserialize_with = "whole")]
    pub display_order: i64,
}

/// `GET /api/libraries`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Libraries {
    #[serde(deserialize_with = "nullable")]
    pub libraries: Vec<Library>,
}

// ----------------------------------------------------------- library items

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Person {
    pub id: String,
    pub name: String,
}

/// A series an item belongs to, with its place in it (`"2"`, `"1.5"`, empty when none).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct SeriesRef {
    pub id: String,
    pub name: String,
    #[serde(deserialize_with = "text_or_number")]
    pub sequence: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Metadata {
    pub title: String,
    pub title_ignore_prefix: Option<String>,
    pub subtitle: Option<String>,
    /// Full author objects: `?expanded=1` and single-item calls only.
    #[serde(deserialize_with = "nullable")]
    pub authors: Vec<Person>,
    /// Names: full items only.
    #[serde(deserialize_with = "nullable")]
    pub narrators: Vec<String>,
    /// A list (full items), an object (some servers) or absent (list calls send `series_name`).
    #[serde(deserialize_with = "one_or_many")]
    pub series: Vec<SeriesRef>,
    /// `"A, B"`: list calls and full items.
    pub author_name: Option<String>,
    pub narrator_name: Option<String>,
    /// `"Saga #2"`: list calls.
    pub series_name: Option<String>,
    #[serde(deserialize_with = "text_or_number")]
    pub published_year: Option<String>,
    pub publisher: Option<String>,
    pub description: Option<String>,
    pub description_plain: Option<String>,
    #[serde(deserialize_with = "nullable")]
    pub genres: Vec<String>,
    pub isbn: Option<String>,
    pub asin: Option<String>,
    pub language: Option<String>,
    pub explicit: bool,
    pub abridged: bool,
    /// Podcasts: the show's author.
    pub author: Option<String>,
    pub feed_url: Option<String>,
    pub image_url: Option<String>,
    #[serde(rename = "type")]
    pub podcast_type: Option<String>,
    pub release_date: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FileMetadata {
    pub filename: String,
    pub ext: String,
    pub path: String,
    pub rel_path: String,
    #[serde(deserialize_with = "whole")]
    pub size: i64,
}

/// A file on the server (`media.audioFiles[]`): `ino` names it in a download address.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AudioFile {
    pub index: u32,
    pub ino: String,
    #[serde(deserialize_with = "nullable")]
    pub metadata: FileMetadata,
    /// Seconds.
    #[serde(deserialize_with = "nullable")]
    pub duration: f64,
    pub codec: Option<String>,
    pub mime_type: Option<String>,
    /// Bits per second.
    #[serde(deserialize_with = "whole")]
    pub bit_rate: i64,
    pub channels: Option<u32>,
}

/// A playable piece: a book's file at its offset in the whole book, or an episode's file.
/// `content_url` is relative to the server (`/api/items/<id>/file/<ino>`).
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AudioTrack {
    pub index: u32,
    /// Seconds into the whole book where this file starts.
    #[serde(deserialize_with = "nullable")]
    pub start_offset: f64,
    #[serde(deserialize_with = "nullable")]
    pub duration: f64,
    pub title: Option<String>,
    pub content_url: Option<String>,
    pub mime_type: Option<String>,
    pub codec: Option<String>,
    pub ino: Option<String>,
    pub metadata: Option<FileMetadata>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Chapter {
    pub id: i64,
    /// Seconds from the start of the book.
    #[serde(deserialize_with = "nullable")]
    pub start: f64,
    #[serde(deserialize_with = "nullable")]
    pub end: f64,
    pub title: String,
}

/// What the server holds of a book or podcast. List calls fill only the counts and metadata.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Media {
    #[serde(deserialize_with = "nullable")]
    pub metadata: Metadata,
    pub cover_path: Option<String>,
    #[serde(deserialize_with = "nullable")]
    pub tags: Vec<String>,
    /// Seconds (books; list calls and full items).
    #[serde(deserialize_with = "nullable")]
    pub duration: f64,
    #[serde(deserialize_with = "whole")]
    pub size: i64,
    pub num_tracks: Option<u32>,
    pub num_audio_files: Option<u32>,
    pub num_chapters: Option<u32>,
    pub ebook_format: Option<String>,
    /// Full items only.
    #[serde(deserialize_with = "nullable")]
    pub chapters: Vec<Chapter>,
    #[serde(deserialize_with = "nullable")]
    pub audio_files: Vec<AudioFile>,
    #[serde(deserialize_with = "nullable")]
    pub tracks: Vec<AudioTrack>,
    /// Podcasts: the show's episodes (full items) and how many there are (list calls).
    #[serde(deserialize_with = "nullable")]
    pub episodes: Vec<PodcastEpisode>,
    pub num_episodes: Option<u32>,
    pub auto_download_episodes: bool,
    pub max_episodes_to_keep: Option<u32>,
    pub max_new_episodes_to_download: Option<u32>,
}

/// A series that a list call folded several books into (`collapseseries=1`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CollapsedSeries {
    pub id: String,
    pub name: String,
    pub name_ignore_prefix: Option<String>,
    #[serde(deserialize_with = "text_or_number")]
    pub sequence: Option<String>,
    pub num_books: u32,
    #[serde(deserialize_with = "nullable")]
    pub library_item_ids: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LibraryFile {
    pub ino: String,
    #[serde(deserialize_with = "nullable")]
    pub metadata: FileMetadata,
    pub file_type: Option<String>,
}

/// A book or a podcast.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LibraryItem {
    pub id: String,
    pub library_id: String,
    pub media_type: MediaType,
    #[serde(deserialize_with = "nullable")]
    pub media: Media,
    /// Milliseconds since the Unix epoch.
    #[serde(deserialize_with = "whole")]
    pub added_at: i64,
    #[serde(deserialize_with = "whole")]
    pub updated_at: i64,
    #[serde(deserialize_with = "nullable")]
    pub library_files: Vec<LibraryFile>,
    pub collapsed_series: Option<CollapsedSeries>,
    /// Podcasts in "Continue Listening" / "Latest Episodes" sections.
    pub recent_episode: Option<PodcastEpisode>,
    pub num_episodes_incomplete: Option<u32>,
    /// Continue Series sections: this book's place in the series.
    pub series_sequence: Option<String>,
}

impl LibraryItem {
    pub fn title(&self) -> &str {
        &self.media.metadata.title
    }

    /// `"A, B"`, from the name the server sends or the author list; podcasts: the show's author.
    pub fn author(&self) -> String {
        let metadata = &self.media.metadata;
        if let Some(name) = metadata.author_name.as_deref().filter(|n| !n.is_empty()) {
            return name.to_owned();
        }
        if !metadata.authors.is_empty() {
            return metadata
                .authors
                .iter()
                .map(|a| a.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
        }
        metadata.author.clone().unwrap_or_default()
    }

    /// The book's length in seconds (the sum of the tracks when the server sent no total).
    pub fn duration(&self) -> f64 {
        if self.media.duration > 0. {
            self.media.duration
        } else {
            self.media.tracks.iter().map(|t| t.duration).sum()
        }
    }
}

// ---------------------------------------------------------------- episodes

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PodcastEpisode {
    pub id: String,
    pub library_item_id: Option<String>,
    pub index: Option<u32>,
    pub season: Option<String>,
    pub episode: Option<String>,
    pub episode_type: Option<String>,
    pub title: String,
    pub subtitle: Option<String>,
    pub description: Option<String>,
    /// Milliseconds since the Unix epoch.
    #[serde(deserialize_with = "whole_opt")]
    pub published_at: Option<i64>,
    #[serde(deserialize_with = "whole")]
    pub added_at: i64,
    /// Seconds; read from the audio file when the episode has no total of its own.
    #[serde(deserialize_with = "nullable")]
    pub duration: f64,
    #[serde(deserialize_with = "whole")]
    pub size: i64,
    pub audio_track: Option<AudioTrack>,
    pub audio_file: Option<AudioFileRef>,
    #[serde(deserialize_with = "nullable")]
    pub chapters: Vec<Chapter>,
}

/// An episode's audio file: just what the client needs.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AudioFileRef {
    pub ino: String,
    #[serde(deserialize_with = "nullable")]
    pub metadata: FileMetadata,
    #[serde(deserialize_with = "nullable")]
    pub duration: f64,
}

impl PodcastEpisode {
    /// Seconds: the episode's own total, else its audio file's.
    pub fn length(&self) -> f64 {
        if self.duration > 0. {
            self.duration
        } else {
            self.audio_file.as_ref().map_or(0., |f| f.duration)
        }
    }
}

/// `GET /api/libraries/{id}/recent-episodes`: an episode and the show it belongs to.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RecentEpisode {
    #[serde(flatten)]
    pub episode: PodcastEpisode,
    #[serde(deserialize_with = "nullable")]
    pub podcast: ShowRef,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct ShowRef {
    #[serde(deserialize_with = "nullable")]
    pub metadata: Metadata,
}

/// `GET /api/libraries/{id}/recent-episodes`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct RecentEpisodes {
    #[serde(deserialize_with = "nullable")]
    pub episodes: Vec<RecentEpisode>,
    pub total: u32,
    pub page: u32,
}

// ----------------------------------------------------------------- browsing

/// Some endpoints echo the query's page and limit as decimal strings.
fn page_number<'de, D: Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Number {
        Integer(u32),
        Text(String),
    }
    match Option::<Number>::deserialize(d)? {
        Some(Number::Integer(n)) => Ok(n),
        Some(Number::Text(n)) => n.parse().map_err(serde::de::Error::custom),
        None => Ok(0),
    }
}

/// One page of a list call.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, bound(deserialize = "T: Deserialize<'de>"))]
pub struct Page<T> {
    /// `authors` on the author list.
    #[serde(alias = "authors", deserialize_with = "nullable")]
    pub results: Vec<T>,
    #[serde(deserialize_with = "page_number")]
    pub total: u32,
    #[serde(deserialize_with = "page_number")]
    pub limit: u32,
    #[serde(deserialize_with = "page_number")]
    pub page: u32,
}

impl<T> Default for Page<T> {
    fn default() -> Self {
        Page {
            results: Vec::new(),
            total: 0,
            limit: 0,
            page: 0,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Author {
    pub id: String,
    pub name: String,
    pub last_first: Option<String>,
    pub description: Option<String>,
    pub image_path: Option<String>,
    pub num_books: Option<u32>,
    pub library_id: Option<String>,
}

/// An author with books and series (`?include=items,series`).
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AuthorDetail {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub image_path: Option<String>,
    pub library_id: Option<String>,
    #[serde(deserialize_with = "nullable")]
    pub library_items: Vec<LibraryItem>,
    #[serde(deserialize_with = "nullable")]
    pub series: Vec<AuthorSeries>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct AuthorSeries {
    pub id: String,
    pub name: String,
    #[serde(deserialize_with = "nullable")]
    pub items: Vec<LibraryItem>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Narrator {
    pub id: String,
    pub name: String,
    pub num_books: Option<u32>,
}

/// `GET /api/libraries/{id}/narrators`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Narrators {
    #[serde(deserialize_with = "nullable")]
    pub narrators: Vec<Narrator>,
}

/// A series with its books. Search results nest it (`{"series": {..}, "books": [..]}`); every
/// other call sends it flat; both read the same.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(from = "SeriesWire")]
pub struct Series {
    pub id: String,
    pub name: String,
    pub name_ignore_prefix: Option<String>,
    /// Seconds.
    pub total_duration: f64,
    pub books: Vec<LibraryItem>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct SeriesWire {
    id: String,
    name: String,
    name_ignore_prefix: Option<String>,
    #[serde(deserialize_with = "nullable")]
    total_duration: f64,
    #[serde(deserialize_with = "nullable")]
    books: Vec<LibraryItem>,
    series: Option<Box<SeriesWire>>,
}

impl From<SeriesWire> for Series {
    fn from(wire: SeriesWire) -> Series {
        match wire.series {
            Some(head) => Series {
                id: head.id,
                name: head.name,
                name_ignore_prefix: head.name_ignore_prefix,
                total_duration: head.total_duration,
                books: wire.books,
            },
            None => Series {
                id: wire.id,
                name: wire.name,
                name_ignore_prefix: wire.name_ignore_prefix,
                total_duration: wire.total_duration,
                books: wire.books,
            },
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Collection {
    pub id: String,
    pub library_id: String,
    pub name: String,
    pub description: Option<String>,
    #[serde(deserialize_with = "nullable")]
    pub books: Vec<LibraryItem>,
    #[serde(deserialize_with = "whole")]
    pub last_update: i64,
    #[serde(deserialize_with = "whole")]
    pub created_at: i64,
}

/// An entry of a playlist: a book, or one episode of a podcast.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PlaylistItem {
    pub library_item_id: String,
    pub episode_id: Option<String>,
    #[serde(deserialize_with = "nullable")]
    pub library_item: LibraryItem,
    pub episode: Option<PodcastEpisode>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Playlist {
    pub id: String,
    pub library_id: String,
    pub user_id: String,
    pub name: String,
    pub description: Option<String>,
    #[serde(deserialize_with = "nullable")]
    pub items: Vec<PlaylistItem>,
    #[serde(deserialize_with = "whole")]
    pub last_update: i64,
    #[serde(deserialize_with = "whole")]
    pub created_at: i64,
}

/// `GET /api/libraries/{id}/playlists`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Playlists {
    #[serde(deserialize_with = "nullable")]
    pub results: Vec<Playlist>,
}

// ------------------------------------------------------------ personalized

/// What one section of the personalized shelves holds.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum Shelf {
    Books(Vec<LibraryItem>),
    Series(Vec<Series>),
    Authors(Vec<Author>),
    Podcasts(Vec<LibraryItem>),
    /// Podcasts with a `recent_episode`.
    Episodes(Vec<LibraryItem>),
    /// A kind of section this client does not know.
    #[default]
    Unknown,
}

/// One section: `continue-listening`, `recently-added`, `continue-series`, `discover`, ...
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(try_from = "SectionWire")]
pub struct Section {
    pub id: String,
    pub label: String,
    pub shelf: Shelf,
}

#[derive(Deserialize)]
#[serde(default)]
struct SectionWire {
    id: String,
    label: String,
    #[serde(rename = "type", deserialize_with = "nullable")]
    kind: String,
    entities: serde_json::Value,
}

impl Default for SectionWire {
    fn default() -> Self {
        SectionWire {
            id: String::new(),
            label: String::new(),
            kind: String::new(),
            entities: serde_json::Value::Null,
        }
    }
}

impl TryFrom<SectionWire> for Section {
    type Error = String;

    fn try_from(wire: SectionWire) -> Result<Section, String> {
        fn list<T: for<'de> Deserialize<'de>>(value: serde_json::Value) -> Result<Vec<T>, String> {
            match value {
                serde_json::Value::Null => Ok(Vec::new()),
                other => serde_json::from_value(other).map_err(|e| e.to_string()),
            }
        }
        let shelf = match wire.kind.as_str() {
            "book" => Shelf::Books(list(wire.entities)?),
            "series" => Shelf::Series(list(wire.entities)?),
            "authors" => Shelf::Authors(list(wire.entities)?),
            "podcast" => Shelf::Podcasts(list(wire.entities)?),
            "episode" => Shelf::Episodes(list(wire.entities)?),
            _ => Shelf::Unknown,
        };
        Ok(Section {
            id: wire.id,
            label: wire.label,
            shelf,
        })
    }
}

// ------------------------------------------------------------------ search

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SearchItem {
    #[serde(deserialize_with = "nullable")]
    pub library_item: LibraryItem,
    pub match_key: Option<String>,
    pub match_text: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NameCount {
    pub name: String,
    pub num_books: Option<u32>,
    pub num_items: Option<u32>,
}

/// `GET /api/libraries/{id}/search`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct SearchResults {
    #[serde(deserialize_with = "nullable")]
    pub book: Vec<SearchItem>,
    #[serde(deserialize_with = "nullable")]
    pub podcast: Vec<SearchItem>,
    #[serde(deserialize_with = "nullable")]
    pub episodes: Vec<SearchItem>,
    #[serde(deserialize_with = "nullable")]
    pub series: Vec<Series>,
    #[serde(deserialize_with = "nullable")]
    pub authors: Vec<Author>,
    #[serde(deserialize_with = "nullable")]
    pub narrators: Vec<NameCount>,
    #[serde(deserialize_with = "nullable")]
    pub tags: Vec<NameCount>,
    #[serde(deserialize_with = "nullable")]
    pub genres: Vec<NameCount>,
}

// ---------------------------------------------------------- play sessions

/// `POST /api/items/{id}/play[/{episodeId}]`: the tracks to stream and where to resume.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PlaySession {
    pub id: String,
    pub user_id: String,
    pub library_item_id: String,
    pub episode_id: Option<String>,
    pub media_type: Option<String>,
    pub display_title: Option<String>,
    pub display_author: Option<String>,
    pub cover_path: Option<String>,
    #[serde(deserialize_with = "nullable")]
    pub duration: f64,
    /// Seconds into the whole book to resume at.
    #[serde(deserialize_with = "nullable")]
    pub current_time: f64,
    #[serde(deserialize_with = "nullable")]
    pub audio_tracks: Vec<AudioTrack>,
    #[serde(deserialize_with = "nullable")]
    pub chapters: Vec<Chapter>,
    pub library_item: Option<LibraryItem>,
}

/// One entry of `local-all`'s reply.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct LocalSessionResult {
    pub id: String,
    pub success: bool,
    pub error: Option<String>,
    pub progress: Option<MediaProgress>,
}

/// `POST /api/session/local-all`'s reply.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct LocalSessionResults {
    #[serde(deserialize_with = "nullable")]
    pub results: Vec<LocalSessionResult>,
}

// -------------------------------------------------------- progress, marks

/// Where the user stands in an item (or in one episode of a podcast).
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MediaProgress {
    pub id: String,
    // getOldMediaProgress returns null when the referenced item is gone.
    #[serde(deserialize_with = "nullable")]
    pub library_item_id: String,
    pub episode_id: Option<String>,
    #[serde(deserialize_with = "nullable")]
    pub duration: f64,
    /// 0.0 to 1.0.
    #[serde(deserialize_with = "nullable")]
    pub progress: f64,
    /// Seconds.
    #[serde(deserialize_with = "nullable")]
    pub current_time: f64,
    pub is_finished: bool,
    pub hide_from_continue_listening: bool,
    /// Milliseconds since the Unix epoch; the newer side wins when progress is compared.
    #[serde(deserialize_with = "whole")]
    pub last_update: i64,
    #[serde(deserialize_with = "whole")]
    pub started_at: i64,
    #[serde(deserialize_with = "whole_opt")]
    pub finished_at: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Bookmark {
    pub library_item_id: String,
    /// Seconds.
    #[serde(deserialize_with = "nullable")]
    pub time: f64,
    pub title: String,
    #[serde(deserialize_with = "whole")]
    pub created_at: i64,
}

// ------------------------------------------------------------------- stats

/// `GET /api/me/listening-stats`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ListeningStats {
    /// Seconds, all time.
    #[serde(deserialize_with = "nullable")]
    pub total_time: f64,
    /// `"2026-12-08"` to seconds listened that day.
    #[serde(deserialize_with = "nullable")]
    pub days: HashMap<String, f64>,
    /// `"Monday"` to seconds.
    #[serde(deserialize_with = "nullable")]
    pub day_of_week: HashMap<String, f64>,
    /// Seconds.
    #[serde(deserialize_with = "nullable")]
    pub today: f64,
    /// Item id to what was listened of it.
    #[serde(deserialize_with = "nullable")]
    pub items: HashMap<String, ListenedItem>,
    #[serde(deserialize_with = "nullable")]
    pub recent_sessions: Vec<ListenedSession>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ListenedItem {
    pub id: String,
    /// Seconds.
    #[serde(deserialize_with = "nullable")]
    pub time_listening: f64,
    #[serde(deserialize_with = "nullable")]
    pub media_metadata: Metadata,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ListenedSession {
    pub id: String,
    pub library_item_id: String,
    pub display_title: Option<String>,
    pub display_author: Option<String>,
    #[serde(deserialize_with = "nullable")]
    pub time_listening: f64,
    #[serde(deserialize_with = "whole")]
    pub updated_at: i64,
}

// ------------------------------------------------------------- requests

/// A play session or local session's device, as the server records it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceInfo {
    pub device_id: String,
    pub client_name: String,
    pub client_version: String,
    pub manufacturer: String,
    pub model: String,
}

/// A listening session made without the server, sent later in `local-all`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalSession {
    /// A unique id made on the device.
    pub id: String,
    pub library_item_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub episode_id: Option<String>,
    /// `"book"` or `"podcast"`.
    pub media_type: String,
    pub duration: f64,
    pub start_time: f64,
    pub current_time: f64,
    pub time_listening: f64,
    /// 3 = local playback.
    pub play_method: u8,
    pub media_player: String,
    pub device_info: DeviceInfo,
    /// Milliseconds since the Unix epoch.
    pub started_at: i64,
    pub updated_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_author: Option<String>,
}
