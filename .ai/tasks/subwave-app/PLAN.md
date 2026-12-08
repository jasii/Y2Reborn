# SubWave app: cover, lyrics, likes and requests

Status: approved 2026-12-08. Branch `feat/subwave-app` (from `feat/casting` 0f6c41c4), worktree
`/Users/macserver/Y2Reborn.subwave-app`. Builders: Sonnet. Never push to `upstream`.

## Goal

When a SUB/WAVE station plays, the player shows a SubWave screen: cover, title/artist, DJ or
show, a **Like** row (with count), a **Lyrics** row and a **Request** row. Only what the station
has switched on is shown.

## SubWave listener API (perminder-klair/subwave, controller/src/routes)

All under `<station>/api`. Station password goes in the `x-station-auth` header, passed to curl
through the stdin config (`--config -`), never in argv, URL or logs. Send it on every call.

| Call | Notes |
| --- | --- |
| `GET /state` | public. `privacy.{privatePlayer,listenerAuth}`, `lyrics.enabled`, `current`, `history`, `upcoming`. No likes/requests flags on the live station. |
| `GET /now-playing` | existing use; keep. |
| `GET /cover/:id` | existing `cover_url`. |
| `GET /lyrics/current?songId=` | station auth. `{songId, synced, offsetMs, lines:[{startMs|null,text}], source, pending}`. 403 lyrics off; 409 `{songId}` track no longer on air; 503 + `Retry-After`; 401 bad password; 429. |
| `GET /like` | `{enabled:false}` or `{enabled:true, songId, liked, count}`. |
| `POST /like` `{songId}` | `{ok, songId, liked, alreadyLiked, count}`. 403 likes off; 409 `{error, songId?}` track ended / nothing likeable; 429 `Retry-After` (2 s cooldown, 60/h). |
| `POST /request` `{text 1..280, name 0..40}` | 400 `{error}`; 503 `{success:false, message}` closed or nobody listening; 429 `{message, retryAfter}`. Success shape: read request.ts (returns an id to poll). |
| `GET /request/:id` | `{status, success, ack, track, queuePosition, outcome, message}`; 404 `{status:"unknown"}` stop polling. |

Show server `message`/`error` text as is (bounded length, control chars stripped).

## Steps

### 1. Platform client (crates/reborn-platform/src/subwave.rs or subwave/ module)
- Typed serde structs for the replies above; tolerant of extra fields, missing optional ones.
- Calls via the existing curl path (`spawn_with_url` style), header in the stdin config.
- Errors as an enum (Off, Gone{song_id}, RetryAfter{secs}, Unauthorized, Closed{message},
  Rejected{message}, Network) so the UI can say the right thing.
- Fixture tests with the fake curl; argv must hold no password (extend the existing test).
- Acceptance: all calls covered by fixtures incl. each error status.

### 2. SubWave screen (app + ui)
- Opens from Now Playing when the source is a SubWave station (and from My Stations).
- Rows: cover + title/artist (+ DJ/show if now-playing has it), **Like** (`♥ Like · N` /
  `♥ Liked · N`), **Lyrics**, **Request**. Like row hidden when `GET /like` says disabled.
- Like: `POST /like` with the shown songId; 409 refreshes the screen; 429 shows wait time.
- Network calls on a worker (struct + `move || worker.run()`), request/reply with sequence
  stale-drop; poll `GET /like` + now-playing on song change, not faster than every 10 s.
- Acceptance: previews (native + classic) of the screen in liked/unliked/disabled states.

### 3. Lyrics
- Reuse the existing lyrics view. Feed it `/lyrics/current` lines; position = now − song start
  (now-playing start) + `offsetMs`; unsynced shows plain lines.
- Refetch on song change; 409 → refetch for the new song; 503 → retry after `Retry-After`;
  403 → hide the Lyrics row.
- Acceptance: timing unit tests; preview of synced lyrics.

### 4. Requests
- Request row opens the Search wheel keyboard (reuse) for text ≤280; requester name set once
  in SubWave settings (≤40, optional), saved in `state/subwave.json`.
- Submit → poll `GET /request/:id` every 3 s up to 2 min; show ack, queue position, outcome,
  played/declined; 404 stops. 429/503/400 show the server message.
- Acceptance: tests for polling and each outcome; previews of keyboard and status.

### 5. Wrap-up
- `tests/subwave_live.rs` `#[ignore]`, reads `SUBWAVE_URL` / `SUBWAVE_PASS` from env: state,
  now-playing, lyrics, `GET /like` only (no POST like/request against the live station).
- docs/FORK.md section; `tools/dev/check-docker.sh` = baseline; ratchet rc 0; review; push
  `origin`; image rebuild on Unraid (y2build container).

## Rules

Coding standard (no unwrap/expect outside tests incl. bins/examples, no new unsafe, no
#[allow], ≤100 cols, exhaustive match, typed serde, no TODO/FIXME). Don't edit Y2Linux. The
station password never in the repo, logs, argv, URLs or Debug output.
