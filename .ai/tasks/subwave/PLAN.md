# SubWave client

Status: approved by Joseph (2026-12-08). Runs after the Navidrome task (steps 5–7), before casting.

## Goal

Listen to a password-protected SUB/WAVE station (github.com/perminder-klair/subwave) without the password showing
anywhere, and see what the station is really playing.

## Facts from SubWave's docs (docs/private-station.md, docs/api.md)

- Stream mounts: `/stream.mp3` (always), `/stream.opus`, `/stream.aac`, `/stream.flac` (when enabled).
- Stream password: HTTP Basic (any user) or `?auth=PASSWORD`. Don't combine the two forms.
- `/listen.pls` and `/listen.m3u` return 403 while the stream password is on.
- `/api/now-playing` and `/api/state` stay public on a private station.
- A plain `.m3u` with `https://host/stream.mp3?auth=PASSWORD` already plays in Reborn today.

## Step 1 (one commit)

1. **Import:** `SubWave.json` (`{"url","password","name"?,"format"?}`, format mp3|opus|aac|flac, default mp3) at
   the root of Internal Storage or the SD card, read at start and on storage change like `Navidrome.json`.
   The station is saved in `<root>/state/subwave.json` (password kept, as the stream needs it; file mode 0600),
   shown under Radio → My Stations, and the import file is deleted only after the save.
2. **Playback:** the stream URL is built at play time (`<url>/stream.<format>?auth=<password>`) through the
   existing radio `Stream` path; the saved `Station.url` never holds the password.
3. **Now playing:** while a SubWave station plays, poll `<url>/api/now-playing` every 15 s (only with Wi-Fi up
   and the stream playing), typed serde record, and show title/artist/album/cover on Now Playing; DJ segments
   show as such. Fall back to ICY titles when the API fails.
4. **Redaction:** remove `auth=` values and `user:pass@` from station URLs everywhere they can appear: station
   names (the host fallback in `parse_playlist`), Track Info, logs, error reports, the session file. Applies to
   hand-written `.m3u`/`.pls` stations too.
5. **Remove:** the station's menu has Remove (deletes the saved station and password).

Out of scope: song requests, DJ/admin controls.

## Acceptance

- A private station plays from `SubWave.json`; the password is not on Internal Storage afterwards.
- Now Playing shows the API's song within 15 s of a change; with the API down, ICY titles still show.
- `grep` of logs, error report bundle and session file after a session finds no password.
- Wrong password: the 401 gives "Wrong station password", not a generic stream error.
- Check script matches the `docs/FORK.md` baseline; previews for Now Playing (SubWave) in native + classic.
