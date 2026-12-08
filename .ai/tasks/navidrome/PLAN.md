# Navidrome client for the Reborn fork

Status: draft, awaiting Joseph's approval (2026-12-08).

## Goal

Reborn (Joseph's fork, no upstream OTA) browses a Navidrome server over Wi-Fi, streams its tracks, and syncs
albums and playlists to Internal Storage so they play offline through the normal library. Plays are scrobbled
back to Navidrome. Plex is out of scope.

## Decisions

- Fork of `SchulzCode/Y2Reborn` (MIT). Built into Y2Linux images via `buildroot/package/reborn`
  (`REBORN_SITE` = `../Y2Reborn` or `Y2_REBORN_SOURCE`). Official Wi-Fi updates would replace the fork, so the
  fork disables them (step 0).
- API: Subsonic 1.16.1 JSON (`f=json`), token auth `t = md5(password + salt)`, `s = salt`, client `c=reborn-y2`.
  No HTTP crate: spawned `/usr/bin/curl`, same pattern as `crates/reborn-platform/src/radio.rs:394-424`.
  Reuse the md5 helper in `lastfm.rs:39`.
- Credentials: never the plain password on disk. Store `{url, user, salt, token}` in
  `<root>/state/navidrome.json` (write `.tmp`, rename, like `lastfm.rs:133`).
- Setup without typing a URL on the wheel: Reborn imports `Navidrome.json` (`{"url","user","password"}`) from the
  root of Internal Storage or the SD card, converts it to salt+token, then deletes the file. The on-screen
  keyboard (`crates/reborn-ui/src/keyboard.rs:164`) is the fallback for editing.
- Sync target: `/media/internal/Navidrome/<Artist>/<Album>/<NN Title>.<ext>`, original format by default
  (`download` endpoint), optional transcode (`stream?format=opus|mp3&maxBitRate=`). Synced playlists become
  `.m3u8` files in the normal playlists location. A manifest `<root>/state/navidrome-sync.json` maps Subsonic
  track id to local path for removal, re-sync and scrobbling.
- Streaming: new `source_id = "navidrome"`. Playback pipes the `stream` response into
  `Decoder::open_stream` (`crates/reborn-media/src/native.rs:808`, not seekable), while a worker writes the
  same bytes to a bounded cache. The next queued track is prefetched into the cache, so it opens from a file:
  gapless and seekable. A seek on a track that is not yet cached restarts the request with `timeOffset`
  (transcoded streams only); otherwise seek is refused with a hint.
- Cache: `/media/internal/.navidrome-cache/` (hidden, excluded from the scan), LRU, cap set in settings
  (default 1 GB).

## Steps

### 0. Fork setup
- Forgejo repo for the fork (via `repo-keeper`), `upstream` remote = GitHub `SchulzCode/Y2Reborn`.
- Disable or hide Settings → System → Software Update in the fork, or point it at nothing, so an update can't
  overwrite the fork. Version suffix `+navidrome` in `Cargo.toml` for identification.
- Y2Linux side: document building with `Y2_REBORN_SOURCE=~/Y2Reborn`. No platform changes expected.
- Acceptance: `cargo test --workspace --locked --offline` passes unchanged; the update screen no longer offers
  official updates.

### 1. Subsonic client (`crates/reborn-platform/src/subsonic.rs`, new)
- Typed records (serde) for: `ping`, `getArtists`, `getArtist`, `getAlbum`, `getAlbumList2`, `getPlaylists`,
  `getPlaylist`, `search3`, `getCoverArt`, `stream`, `download`, `scrobble`. No raw `["field"]` lookups.
- Request builder (auth params, URL encoding), error mapping (`status: failed`, code 40 = wrong credentials,
  HTTP/curl errors, timeouts). JSON calls: `--fail --max-time 20`, larger size cap than radio's 4 MB.
  Downloads: no max-time, `--speed-limit`/`--speed-time` stall detection, resume with `--continue-at`.
- Worker struct + channel, run as `move || worker.run()`, like `app/reborn/src/runtime/radio.rs`.
- Acceptance: unit tests on recorded JSON fixtures for every record; an integration test, ignored by default,
  against a local Navidrome container (OrbStack on the Mac) with a few CC-licensed tracks.

### 2. Account and settings
- Import of `Navidrome.json`, state file, Settings → Navidrome page: server, user, Test Connection (ping),
  Sign Out, Streaming quality (Original / Opus 192 / MP3 320 / MP3 128), Sync format, cache cap, Clear Cache.
- Acceptance: wrong password shows "Wrong user name or password" (code 40); unreachable server shows a
  network message; the password is not on disk after import.

### 3. Browse UI
- Home entry "Navidrome" (`home_rows` `crates/reborn-ui/src/pages.rs:63`, `home_menu_places`
  `reorder.rs:71`, a `Screen` variant, a `Command`), orderable like Radio; hidden when no account.
- Pages: Artists → Albums → Tracks, Albums (Recently Added, Most Played, Random via `getAlbumList2`),
  Playlists, Search (keyboard, `search3`). Covers via `getCoverArt?size=` cached like radio logos.
- Requests/replies with a sequence number, dropping stale replies (`runtime/radio.rs:91` pattern).
- Item actions: Play, Play Next, Add to Queue, Sync to Player (album, playlist), Remove from Player.
- Synced items show a marker. Lists wrap and letter-scroll like local lists.
- Acceptance: `reborn-preview` renders every new page in Classic and two other skins; wheel navigation works
  on the device.

### 4. Streaming playback
- `Track` with `source_id = "navidrome"`, the Subsonic id in `path` (or a new field), `duration_ms` from
  metadata. New branch in `Source/Decoder::open` (`app/reborn/src/playback.rs:80-115`).
- Stream worker: curl → tee to cache file + pipe to decoder; reconnect once on drop. Prefetch of the next
  queue entry; when cached, the track opens via `Decoder::open_with`.
- Wi-Fi: refuse with "Connect to Wi-Fi to stream" when disconnected (as `runtime/radio.rs:136`). Find out how
  the power policy rests Wi-Fi during screen-off playback (Beta 9.3.58, F84) and keep Wi-Fi up while a
  Navidrome track streams or prefetches. If this needs a platform change, stop and report.
- Now Playing shows title/artist/album/cover from metadata, a "Streaming" quality line.
- Acceptance: an album plays start to end with the screen off; the second track onwards is gapless; seek
  works on cached tracks; pulling Wi-Fi mid-track ends the track with a message, not a hang.

### 5. Sync
- Sync job queue (one download at a time) for albums and playlists; progress in the Navidrome page and a
  status line; resume after interruption; skip already-synced ids; free-space check before each file
  (keep 200 MB free).
- After a job, write playlist `.m3u8` files and trigger a library rescan through the existing rescan path
  (find it from `Scanner::scan`, `crates/reborn-library/src/lib.rs:1396`).
- Remove from Player deletes the files and manifest entries, then rescans.
- Acceptance: a synced album shows in Music with cover and plays offline with Wi-Fi off; re-sync of the same
  album downloads nothing; removal leaves no empty folders.

### 6. Scrobbling
- On play start: `scrobble?submission=false` (now playing). After half the track or 4 minutes:
  `scrobble?submission=true&time=`. Synced local tracks map to ids through the manifest. Offline plays wait in
  a queue like Last.fm's and are sent later.
- Acceptance: play counts rise in Navidrome for streamed and synced tracks, including plays made offline.

### 7. Device qualification
- Build the Y2Linux image with the fork, flash with a personal data image (SSH key via
  `tools/production/first_owner.py`; note this wipes settings and the library database).
- Run steps 3–6 acceptance on the Y2; capture battery drain for 1 hour of streaming vs synced playback.

## Gate per commit

`cargo fmt --all`, `cargo clippy --workspace --all-targets` (no warnings), `cargo test --workspace`, Y2Linux
`tools/development/platform-gate.sh` prints `GATE OK` (code-quality ratchet: no `unwrap`/`expect` without
reason, no `panic!`/`todo!`, no lines over 100 columns, exhaustive `match`, no raw JSON field lookups).

## Open questions

- Where the Wi-Fi rest policy lives and whether keeping Wi-Fi up needs a platform change (step 4).
- How the scanner treats hidden folders (cache must be excluded) and where the rescan trigger is.
- Where Home order persists (new entry must default to hidden for upgrade safety).
