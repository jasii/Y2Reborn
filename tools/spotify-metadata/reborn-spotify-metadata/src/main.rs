//! Spotify library browsing for Y2Reborn, without the public Web API.
//!
//! Ported from PiPod-OS's `pipod-spotify-metadata`. One-shot CLI:
//! `reborn-spotify-metadata <command> [arg] [cursor]`. It reads
//! `REBORN_SPOTIFY_CACHE_DIR` for the credentials housecat-core needs to
//! connect (the *same* directory Reborn writes for spotifyd at sign-in, so
//! one device-grant login covers playback and browsing), prints one JSON
//! object to stdout, and exits. The player instead passes --session for
//! a series of private line-framed queries over the same connection.
//!
//! Why not the Web API: Spotify's Development Mode Web API cannot read a
//! playlist the account only follows, and Extended Quota Mode is closed to
//! projects like this one. Spotify's own client protocol, which the official
//! app uses with the same session, has no such restriction.
//!
//! Output shape, the same for every command:
//!   `{"items": [{"label": "...", "uri": "spotify:...", "id": "base62-or-absent"}, ...], "next": "opaque-cursor-or-absent", "context": "spotify:...-or-absent"}`
//! `next`, when present, is passed back verbatim as the `cursor` argument
//! of the following call. `context`, only for "liked-songs", is a context
//! URI for the whole list.

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

use housecat_core::auth::cache::CacheDir;
use housecat_core::{Error, IdKind, Session, SpotifyId};
use housecat_metadata::{Album, Artist, Catalog, Metadata, Page, Paging, Saved, Track};

#[derive(serde::Serialize)]
struct Row {
    image: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    artist_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    owned: Option<bool>,
    label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    uri: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
}

#[derive(serde::Serialize)]
struct Output {
    items: Vec<Row>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next: Option<String>,
    /// A ready-made Spirc context URI covering this *entire* list, not
    /// just one row -- only ever set for "liked-songs" below. Lets Reborn
    /// give PlayContextTrack a real "spotify:user:<id>:collection" context
    /// (the same one Spotify's own official app uses for its Liked
    /// Songs screen) instead of falling back to a tapped track's own
    /// *album* as context, which made Next/Previous walk that album
    /// instead of the rest of Liked Songs. Every row's own `id` field
    /// still carries the track's own album id (main.rs's track_row(),
    /// unchanged) since other views (artist-top-tracks, etc.) still
    /// need it as their own fallback context.
    #[serde(skip_serializing_if = "Option::is_none")]
    context: Option<String>,
}

const PAGE: usize = 100;

fn chunk<T>(items: impl Iterator<Item=T>, cursor: &str) -> (Vec<T>, Option<String>) {
    let start = cursor.parse::<usize>().unwrap_or(0);
    let mut rows: Vec<_> = items.skip(start).take(PAGE + 1).collect();
    let next = (rows.len() > PAGE).then(|| {
        rows.pop();
        (start + PAGE).to_string()
    });
    (rows, next)
}

fn art(images: &[housecat_metadata::Image]) -> Option<String> {
    images.iter().min_by_key(|i| i.width.unwrap_or(300).abs_diff(96)).map(|i| i.url())
}

fn fail(msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("[reborn-spotify-metadata] {msg}");
    ExitCode::FAILURE
}

fn parse_id(kind: IdKind, arg: &str) -> Result<SpotifyId, Error> {
    SpotifyId::from_base62(kind, arg).map_err(|e| Error::protocol("id", e.to_string()))
}

/// `cursor` is either empty (first page) or a decimal offset this same
/// process previously returned as `next` -- see the module doc comment.
fn parse_paging(cursor: &str, limit: u32) -> Paging {
    Paging { offset: cursor.parse().unwrap_or(0), limit }
}

/// `id` carries the track's own containing album's id, not the track's
/// own -- Reborn uses it as the Spirc context for views with no better-known
/// container of their own (artist-top-tracks, artist-all-tracks), pairing it
/// with the track's own URI (not a numeric position) via the
/// PlayContextTrack D-Bus method that Y2Linux adds to spotifyd.
/// Unused for playlist-tracks/album-tracks rows, which already have their
/// own real container id (the caller's `arg`).
fn track_row(t: Track) -> Row {
    let artist = t.artists.first().map(|a| a.name.as_str()).unwrap_or("");
    let label = if artist.is_empty() { t.name } else { format!("{} - {}", t.name, artist) };
    Row { image: art(&t.album.images), duration_ms: Some(t.duration.as_millis() as u64), artist_id: t.artists.first().map(|a| a.id.to_base62()), owned: None, label, uri: Some(t.id.to_uri()), id: Some(t.album.id.to_base62()) }
}

fn album_row(a: Album) -> Row {
    let artist = a.artists.first().map(|x| x.name.as_str()).unwrap_or("");
    let label = if artist.is_empty() { a.name.clone() } else { format!("{} - {}", a.name, artist) };
    Row { image: art(&a.images), duration_ms: None, artist_id: a.artists.first().map(|x| x.id.to_base62()), owned: None, label, uri: Some(a.id.to_uri()), id: Some(a.id.to_base62()) }
}

fn artist_row(a: Artist) -> Row {
    Row { image: art(&a.images), duration_ms: None, artist_id: None, owned: None, label: a.name, uri: Some(a.id.to_uri()), id: Some(a.id.to_base62()) }
}

fn saved_page<T>(page: Page<Saved<T>>, row: impl Fn(T) -> Row) -> Output {
    let items = page.items.into_iter().map(|s| row(s.item)).collect();
    Output { items, next: page.next.map(|p| p.offset.to_string()), context: None }
}

async fn run(metadata: &Metadata, catalog: &Catalog, me: &str, command: &str, arg: &str, cursor: &str) -> Result<Output, Error> {
    match command {
        // The user's playlists and folders, flattened (folder structure itself
        // isn't surfaced yet -- Reborn's Playlists list is flat).
        // Unlike the public Web API, this covers playlists the account
        // *follows* but didn't create just as fully as its own -- there is
        // no ownership restriction on this internal channel.
        "search" => {
            use housecat_metadata::SearchKinds as K;
            let next = None;
            let found = catalog.search(arg, K::TRACKS | K::ARTISTS | K::ALBUMS | K::PLAYLISTS, 12).await?;
            let items = found.tracks.into_iter().map(track_row)
                .chain(found.artists.into_iter().map(artist_row))
                .chain(found.albums.into_iter().map(album_row))
                .chain(found.playlists.into_iter().map(|p| Row {
                    image: p.image.map(|i| i.url()), duration_ms: None, artist_id: None,
                    owned: Some(p.owner == me), label: p.name, uri: Some(p.id.to_uri()), id: Some(p.id.to_base62())
                })).collect();
            Ok(Output { items, next, context: None })
        }
        "playlists" => {
            let entries = metadata.rootlist().await?;
            let (entries, next) = chunk(entries.into_iter(), cursor);
            let items = entries.into_iter()
                .map(|e| {
                    let owned = e.owner.as_ref().filter(|o| !o.is_empty()).map(|o| o == me);
                    let label = match e.owner.filter(|o| !o.is_empty() && o != me) {
                        Some(owner) => format!("{} ({})", e.playlist.name, owner),
                        None => e.playlist.name,
                    };
                    Row { image: e.image.map(|i| i.url()), duration_ms: None, artist_id: None, owned, label, uri: Some(e.playlist.id.to_uri()), id: Some(e.playlist.id.to_base62()) }
                })
                .collect();
            Ok(Output { items, next, context: None })
        }

        "playlist-tracks" => {
            let id = parse_id(IdKind::Playlist, arg)?;
            // Keep first paint small, then amortize subsequent session setup.
            let offset = cursor.parse::<u32>().unwrap_or(0);
            let limit = if offset == 0 { 40 } else { PAGE as u32 };
            let (ids, next) = metadata.playlist_tracks_page(id, offset, limit).await?;
            let next = next.map(|pos| pos.to_string());
            let tracks = metadata.tracks(&ids).await?;
            let items = tracks.into_iter().flatten().map(track_row).collect();
            Ok(Output { items, next, context: None })
        }

        "liked-songs" => {
            let mut output = saved_page(catalog.saved_tracks(parse_paging(cursor, 50)).await?, track_row);
            output.context = Some(format!("spotify:user:{me}:collection"));
            Ok(output)
        }
        "saved-albums" => Ok(saved_page(catalog.saved_albums(parse_paging(cursor, 50)).await?, album_row)),
        "followed-artists" => Ok(saved_page(catalog.followed_artists(parse_paging(cursor, 50)).await?, artist_row)),

        // Same thin-reference issue as artist-albums/artist-top-tracks:
        // Album.discs' own TrackRefs turned out to carry ids without
        // populated names too (confirmed: artist-all-tracks re-fetches
        // full tracks from this same per-album discs list and works;
        // this command trusted the TrackRef directly and didn't). Batch-
        // hydrate the real Track entities instead.
        "album-tracks" => {
            let id = parse_id(IdKind::Album, arg)?;
            let album = metadata.album(id).await?;
            let (ids, next) = chunk(album.discs.into_iter().flatten().map(|t| t.id), cursor);
            let tracks = metadata.tracks(&ids).await?;
            let items = tracks.into_iter().flatten().map(track_row).collect();
            Ok(Output { items, next, context: None })
        }

        // artist.albums/singles are thin references embedded in the
        // artist's own extended-metadata response -- just enough to carry
        // an id, not a populated name (confirmed empirically: real
        // responses came back with the right item count but an empty
        // `label` on every row). Re-fetch the full, definitive Album
        // entities by id instead of trusting the embedded name, the same
        // "cheap id list, then batch-hydrate" shape catalog.saved_albums()
        // and playlist-tracks already use.
        "artist-albums" => {
            let id = parse_id(IdKind::Artist, arg)?;
            let artist = metadata.artist(id).await?;
            let (ids, next) = chunk(artist
                .albums
                .into_iter()
                .flatten()
                .chain(artist.singles.into_iter().flatten())
                .map(|a| a.id)
                , cursor);
            let albums = metadata.albums(&ids).await?;
            let items = albums.into_iter().flatten().map(album_row).collect();
            Ok(Output { items, next, context: None })
        }

        // Same thin-reference issue as artist-albums above: artist.top_tracks
        // carries ids without populated names. Re-fetch the full Track
        // entities instead.
        "artist-top-tracks" => {
            let id = parse_id(IdKind::Artist, arg)?;
            let artist = metadata.artist(id).await?;
            let (ids, next) = chunk(artist.top_tracks.into_iter().flatten().map(|t| t.id), cursor);
            let tracks = metadata.tracks(&ids).await?;
            let items = tracks.into_iter().flatten().map(track_row).collect();
            Ok(Output { items, next, context: None })
        }

        // Resume within a large album without refetching earlier albums.
        "artist-all-tracks" => {
            let artist = metadata.artist(parse_id(IdKind::Artist, arg)?).await?;
            let albums: Vec<_> = artist.albums.into_iter().flatten().chain(artist.singles.into_iter().flatten()).collect();
            let (mut index, mut skip) = cursor.split_once(':').and_then(|(i,n)| Some((i.parse::<usize>().ok()?, n.parse::<usize>().ok()?))).unwrap_or_default();
            let mut ids = Vec::new();
            let end = albums.len().min(index.saturating_add(10));
            while index < end && ids.len() < PAGE {
                let album = metadata.album(albums[index].id).await?;
                let mut tracks = album.discs.into_iter().flatten().skip(skip).peekable();
                let before = ids.len();
                ids.extend(tracks.by_ref().take(PAGE - before).map(|t| t.id));
                if tracks.peek().is_some() {
                    skip += ids.len() - before;
                    break;
                }
                index += 1;
                skip = 0;
            }
            let next = (index < albums.len()).then(|| format!("{index}:{skip}"));
            let items = metadata.tracks(&ids).await?.into_iter().flatten().map(track_row).collect();
            Ok(Output { items, next, context: None })
        }

        other => Err(Error::protocol("command", format!("unknown command '{other}'"))),
    }
}

#[test]
fn pagination_reaches_the_last_item_and_stops() {
    assert_eq!(chunk(0..301, "200").1.as_deref(), Some("300"));
    assert_eq!(chunk(0..301, "300"), (vec![300], None));
    assert_eq!(chunk(0..300, "200").1, None);
}

fn failure(error: &Error) -> &'static str {
    match error {
        Error::AuthRequired(_) => "auth",
        Error::Disconnected | Error::Timeout(_) | Error::Transport { .. } => "offline",
        _ => "failed",
    }
}

// The parent owns the idle timer, the absolute request deadline and the
// child's lifetime. Only the main thread blocks on stdin. Tokio workers
// keep servicing the AP connection between requests.
async fn serve(cache_dir: PathBuf) -> ExitCode {
    use std::io::{self, BufRead, Write};
    use housecat_core::SessionState;

    let mut input = io::stdin().lock().lines();
    let Some(Ok(mut line)) = input.next() else { return ExitCode::SUCCESS };
    let Ok(credentials) = CacheDir::new(&cache_dir).load_credentials() else {
        println!("auth");
        return ExitCode::FAILURE;
    };
    let session = match Session::builder().cache_dir(cache_dir).device_name("Y2Reborn").connect(credentials).await {
        Ok(s) => s,
        Err(e) => {
            println!("{}", failure(&e));
            return ExitCode::FAILURE;
        }
    };
    let metadata = Metadata::new(&session);
    let catalog = Catalog::new(&session);
    loop {
        let Ok([command, arg, cursor]) = serde_json::from_str::<[String; 3]>(&line) else { break };
        let reply = match session.current_state() {
            SessionState::Connected => match run(&metadata, &catalog, session.username(), &command, &arg, &cursor).await {
                Ok(output) => serde_json::to_string(&output).unwrap_or_else(|_| "failed".into()),
                Err(e) => failure(&e).to_owned(),
            },
            SessionState::AuthRequired => "auth".into(),
            _ => "offline".into(),
        };
        if writeln!(io::stdout(), "{reply}").and_then(|_| io::stdout().flush()).is_err()
            || matches!(reply.as_str(), "auth" | "offline")
        {
            break;
        }
        let Some(Ok(next)) = input.next() else { break };
        line = next;
    }
    session.close();
    ExitCode::SUCCESS
}

#[tokio::main(worker_threads = 2)]
async fn main() -> ExitCode {
    let args: Vec<String> = env::args().collect();
    let Some(command) = args.get(1) else {
        return fail("usage: reborn-spotify-metadata <command> [arg] [cursor]");
    };
    let arg = args.get(2).map(String::as_str).unwrap_or("");
    let cursor = args.get(3).map(String::as_str).unwrap_or("");
    eprintln!("[reborn-spotify-metadata] {command} page requested");

    let cache_dir = match env::var("REBORN_SPOTIFY_CACHE_DIR") {
        Ok(v) if !v.is_empty() => PathBuf::from(v),
        _ => return fail("REBORN_SPOTIFY_CACHE_DIR is not set"),
    };

    if command == "--session" {
        return serve(cache_dir).await;
    }

    let credentials = match CacheDir::new(&cache_dir).load_credentials() {
        Ok(credentials) => credentials,
        Err(error) => return fail(format!("no stored session in {}: {error}", cache_dir.display())),
    };

    let session: Session = match Session::builder().cache_dir(cache_dir).device_name("Y2Reborn").connect(credentials).await
    {
        Ok(session) => session,
        Err(error) => return fail(format!("connect failed: {error}")),
    };

    let metadata = Metadata::new(&session);
    let catalog = Catalog::new(&session);
    let result = run(&metadata, &catalog, session.username(), command, arg, cursor).await;
    session.close();

    match result {
        Ok(output) => match serde_json::to_string(&output) {
            Ok(json) => {
                eprintln!(
                    "[reborn-spotify-metadata] {command} -> {} item(s), next={:?}",
                    output.items.len(),
                    output.next
                );
                println!("{json}");
                ExitCode::SUCCESS
            }
            Err(error) => fail(format!("could not serialize the result: {error}")),
        },
        Err(error) => fail(error),
    }
}
