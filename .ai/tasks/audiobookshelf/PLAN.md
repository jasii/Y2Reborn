# Audiobookshelf client for the Reborn fork

Status: approved 2026-12-08 (Joseph). Branch `feat/audiobookshelf` (from `feat/subwave-app`
cec92b3d), worktree `/Users/macserver/Y2Reborn.audiobookshelf`. Builders: Sonnet. Never push to `upstream`.

## Goal

Home → **Audiobookshelf** browses a self-hosted Audiobookshelf server over Wi-Fi: libraries, Continue
Listening, books, authors, narrators, series, collections, playlists, podcasts and search. Books and episodes
stream or download for offline listening. Progress, finished state and bookmarks sync both ways, also for plays
made offline. Downloaded books also appear in the existing Audiobooks screen with their chapters.

## Decisions

- **No third-party branding.** The feature list and API usage were studied from an open-source iOS
  Audiobookshelf client; nothing of it is copied and no UI text, code comment, doc or commit names it. UI text
  says only "Audiobookshelf" (the server product). Client name sent to the server: `Reborn Y2`.
- **Pattern = the Navidrome feature** (`.ai/tasks/navidrome/PLAN.md`, `docs/FORK.md`): spawned `/usr/bin/curl`
  with URL and secrets on stdin config (never argv, see 0f6c41c4), worker + channel with sequence numbers and
  stale-reply drop, typed serde records (no raw `["field"]` lookups), JSON fixtures, ignored-by-default live test.
- **Out of scope (no hardware or screen for them):** ebook/PDF reader, read-along/transcripts, camera page match,
  watch/car/voice-assistant integrations, widgets, OIDC/SSO sign-in (needs a browser), EQ (Reborn has its own),
  sending ebooks by email.
- **Auth:** `POST /login` `{username,password}` with header `x-return-tokens: true` → access token (JWT) +
  refresh token. Refresh with `POST /auth/refresh` and header `x-refresh-token`. Older servers without refresh
  tokens: use `user.token` (legacy API token). Store `{url, alt_url, user, access, refresh, user_id}` in
  `<root>/state/audiobookshelf.json` mode 0600 (`.tmp` + rename). Never the password. Rate-limit (429) backs off.
- **Setup without typing on the wheel:** import `Audiobookshelf.json` (`{"url","alt_url"?,"user","password"}`)
  from the root of Internal Storage or SD, log in, delete the file. On-screen keyboard is the fallback. Optional
  `alt_url` is tried when `url` fails (LAN vs Tailscale), and the working one is remembered per session.
- **Streaming:** `POST /api/items/{id}/play[/{episodeId}]` with `forceDirectPlay`, `supportedMimeTypes` (what
  FFmpeg in the image decodes), `mediaPlayer`, `deviceInfo` → play session with `audioTracks[]`
  (`contentUrl`, `startOffset`, `duration`), `chapters[]`, `currentTime`. Tracks play through the Navidrome stream
  path (`source_id = "audiobookshelf"`, cache + prefetch of the next track, seek on cached tracks, refuse
  "Connect to Wi-Fi to stream" when offline). Bearer token in a curl header via stdin config.
- **Progress sync:** while streaming, `POST /api/session/{id}/sync` `{timeListened, currentTime}` every 15 s of
  play and on pause/chapter change/stop; `POST /api/session/{id}/close` at the end. Offline plays of downloaded
  books are recorded as local sessions and sent later with `POST /api/session/local-all`. On opening a book,
  `GET /api/me/progress/{id}` wins over local when newer (`lastUpdate`). Mark finished / reset:
  `PATCH /api/me/progress/{id}` and `DELETE /api/me/progress/{id}`; remove from Continue Listening via
  `GET /api/me/progress/{id}/remove-from-continue-listening`.
- **Downloads:** `GET /api/items/{id}/file/{ino}/download` per audio file (resume with `--continue-at`, stall
  detection) into `/media/internal/Audiobooks/<Author>/<Title>/` (no extra level, so the scanner takes the author folder as
  today; decided 2026-12-08, Joseph left it to me); podcasts into `/media/internal/Podcasts/<Podcast>/`. Cover saved as `cover.jpg`. Manifest
  `<root>/state/audiobookshelf-sync.json` maps server item id ↔ local folder (so local progress maps back).
  Check that the extra `Audiobookshelf` folder level is not taken as an author; if it is, the downloader writes
  album-artist/album tags or the scanner learns the level. Keep 200 MB free.
- **Reuse Reborn's own player features:** chapters, speed, sleep timer, smart rewind on resume, Next/Previous
  chapter rules (`docs/AUDIOBOOKS.md`) apply to server books unchanged. Server chapters come from the play
  session, not tags, when streaming.

## Steps

### 1. Audiobookshelf API client (`crates/reborn-platform/src/audiobookshelf.rs`, new)
- Records for: `/status`, `/login`, `/auth/refresh`, `/api/authorize`, `/api/libraries`,
  `/api/libraries/{id}/personalized` (Continue Listening, Recently Added, Discover, Continue Series),
  `/items` (sort, filter, paging), `/series`, `/authors`, `/narrators`, `/collections`, `/playlists`,
  `/search`, `/recent-episodes`, `/api/items/{id}?expanded=1`, `/api/authors/{id}?include=items,series`,
  `/api/collections/{id}`, `/api/playlists/{id}`, play session, session sync/close/local-all, me/progress,
  bookmarks, listening-stats, covers (`/api/items/{id}/cover?width=`, author image).
- Token refresh on 401 once, then "Sign in again". Error mapping: wrong credentials, server unreachable,
  rate-limited, server too old (`/status` version).
- Acceptance: unit tests on recorded fixtures for every record, including servers that omit optional fields;
  ignored live test against a local Audiobookshelf container (OrbStack) with a CC-licensed LibriVox book and a
  podcast.

### 2. Account and settings (Settings → Library → Audiobookshelf)
- Import of `Audiobookshelf.json`, state file, server + user, alternate address, Test Connection, Sign Out,
  library picker (which libraries show), streaming cache cap + Clear Cache, download location
  (Internal/SD), "Keep next books offline" (0–3), auto-download new podcast episodes on Wi-Fi + charger.
- Acceptance: wrong password → "Wrong user name or password"; unreachable → network message naming the
  address tried; password never on disk; Sign Out removes tokens.

### 3. Browse UI
- Home entry "Audiobookshelf" (hidden by default for upgrade safety, orderable, hidden without account).
- Root: library switcher (when more than one), Continue Listening, Recently Added, Continue Series, Books
  (A–Z, sort: title/author/added/duration), Authors, Narrators, Series, Collections, Playlists, Downloaded,
  Search (keyboard). Podcast libraries: Podcasts, Latest Episodes.
- Book page: cover, title, author, narrator, series #, duration, progress (`Chapter 3 of 12 · 45 %`), Continue
  / Play, Start Over, Chapters, Bookmarks, Download / Remove Download, Mark Finished / Not Finished, Remove from
  Continue Listening, Add to Playlist / Collection. Series page in series order; author page with books + series.
- Covers cached like radio logos/Navidrome covers. Downloaded marker on rows. Letter-scroll on long lists.
- Acceptance: `reborn-preview` renders each new page in Classic and two other skins; tests for row building.

### 4. Streaming playback and progress sync
- Play session → queue of tracks with offsets; Now Playing shows chapter/book/author/cover from the session;
  chapter navigation over track boundaries.
- Session sync timer, close, local progress write-through; resume position from server when newer.
- Keep Wi-Fi up while an Audiobookshelf track streams or prefetches (same hook as Navidrome step 4).
- Acceptance: a multi-file book plays across files with the screen off; progress on the server moves within
  20 s of play; pausing on the Y2 and opening the web player resumes at the same place (±15 s).

### 5. Downloads and offline progress
- Job queue (one file at a time), progress on the book page and a status line, resume, free-space check,
  rescan when done, Remove Download deletes files + manifest entry + empty folders.
- Downloaded books play from local files; plays become local sessions sent on the next Wi-Fi connection.
  Existing Audiobooks screen shows them; their progress stays tied to the server item.
- "Keep next books offline": after a book is finished, download the next N in its series or playlist.
- Acceptance: a downloaded book plays with Wi-Fi off; after reconnecting, server progress matches the device;
  re-download of a finished file downloads nothing.

### 6. Bookmarks
- Hold Select on Now Playing → Add Bookmark (default title = chapter name + time, editable). Book page →
  Bookmarks: jump, rename, delete; sort by time / added. Offline adds queue and sync later.
- Acceptance: a bookmark made on the Y2 appears in the web UI and vice versa.

### 7. Podcasts
- Podcast page with episodes (newest first, played marker), Latest Episodes across podcasts, play/stream,
  download, mark played. Auto-download new episodes of chosen podcasts (Wi-Fi + charger, keep last N).
  Episodes stay out of Music like books.
- Acceptance: a new episode on the server appears and downloads on the next charge with Wi-Fi.

### 8. Playlists, collections, smart continue
- Play a playlist/collection in order; Add to Playlist / Collection (`batch/add`), remove. When a book ends:
  continue with the next in its series, else playlist/collection (setting, default on).
- Acceptance: finishing book 1 of a series starts book 2 at its start (or its saved place).

### 9. Listening stats
- Settings → Audiobookshelf → Stats (or a root row): total time, days listened, this-year minutes, a 7-day
  bar row and top books, from `/api/me/listening-stats`. Text and simple bars only.
- Acceptance: numbers match the web UI's stats page.

### 10. Docs and device qualification
- `docs/FORK.md` section per step (behavior, files, how to set up), user doc for the import file.
- Build the Y2Linux image with the fork, run steps 3–8 acceptance on the Y2, capture battery for 1 h streamed vs
  downloaded playback. Y2Linux side: roadmap/gap audit per `AGENTS.md` before flashing.

## Gate per commit

`cargo fmt --all`, `cargo clippy --workspace --all-targets` (no warnings), `cargo test --workspace`
(Linux container check `tools/dev/check-docker.sh` for device-only crates), Y2Linux
`tools/development/platform-gate.sh` prints `GATE OK` (code-quality ratchet).

## Decisions by Joseph (2026-12-08)

- Scanner/folder question: his call to me; downloads go to `Audiobooks/<Author>/<Title>/` (no `Audiobookshelf`
  level), the manifest ties them to the server item.
- Older servers not supported: minimum Audiobookshelf 2.26 (refresh tokens). No legacy token path.

## Task state (conductor)

Task id: audiobookshelf · Host: Mac mini · Status: building · Default branch for merges: `feat/audiobookshelf`

| id | step | depends on | status | branch |
|----|------|------------|--------|--------|
| s1 | API client | - | merged | audiobookshelf-s1 |
| s2 | Account and settings | s1 | merged | audiobookshelf-s2 |
| s3 | Browse UI | s2 | merged | audiobookshelf-s3 |
| s4 | Streaming + progress sync | s3 | merged | audiobookshelf-s4 |
| s5 | Downloads + offline progress | s4 | merged | audiobookshelf-s5 |
| s6 | Bookmarks | s4 | merged | audiobookshelf-s6 |
| s7 | Podcasts | s5 | merged | audiobookshelf-s7 |
| s8 | Playlists, collections, smart continue | s5 | merged | audiobookshelf-s8 |
| s9 | Stats | s3 | merged | audiobookshelf-s9 |
| s10 | Docs + device qualification | s1-s9 | building | audiobookshelf-s10 |

Steps share `reborn-core`/`reborn-ui` files, so they run mostly in series.

## Log

- 2026-12-08 plan approved; scanner and old-server questions answered.
- 2026-12-08 s1 merged (API client; checker FAIL on one test-only expect, fixed). Builds/tests run in Docker via tools/dev/check-docker.sh volumes; Mac lacks dbus.
- 2026-12-08 s2 merged (one 102-col line fixed). Length ratchet warnings accepted (warn only): context_menus `entry`, selects `setting`, pages.rs, reborn-core lib.rs grew; later steps should put new arms in helpers.
- 2026-12-08 s3 merged. Home entry shows with an account (like Navidrome). Hooks left: Play/Continue/Start Over in pages/abs_browse.rs::book_actions + abs_context_rows (s4); AbsBook.downloaded + Downloaded root row (s5); bookmarks (s6); episode Select (s7); Add to Playlist (s8). Mark Finished is optimistic, no rollback on failure.
- 2026-12-08 s4 merged. Limits (FORK.md): pause >30 s on a file still arriving restarts its download; seeks refused until the file is whole; episode Select still open (s7). No platform change for Wi-Fi keep-up. s5 and s6 run in parallel.
- 2026-12-08 s6 merged after 2 checker rounds (offline queue dropped bookmarks on network errors; Test Connection wiped queue; test module lost cfg(test)). Open: a bookmark the server keeps answering 5xx stalls the queue head (retried every 30 s, no cap).
- 2026-12-08 s5 merged after 2 checker rounds (path traversal via server ino, offline keep_next lost, corrupt JSON silently reset). Downloaded books always play locally; server session not opened. s7 and s8 in parallel, own Docker volumes (shared volume gave stale artifacts).
- 2026-12-08 s9 merged (stats; days are UTC; numbers not yet compared with the web UI).
- 2026-12-08 s7 merged. Episodes download to Podcasts/<Podcast>/<Episode>/; scanner treats Podcasts/Podcast folders as book folders (out of Music). Auto-download keeps newest 3 unplayed (constant), only prunes its own downloads.
- 2026-12-08 s8 merged (fixes: superseded continue answers still save refreshed tokens; duplicate playlist entries no longer loop). Limits: remove from playlist only via picker toggle; failed list change not rolled back; runtime continue state machine has no automated test.
- 2026-12-08 integration check: workspace fmt/clippy/tests clean except known container failures; previews render. Fix in s10: FORK.md section for s1, 3 long test lines. Joseph: live test against homelab read-only; device: I build the image, Joseph flashes.
