# Navidrome fork

This is a fork of [SchulzCode/Y2Reborn](https://github.com/SchulzCode/Y2Reborn) that adds a Navidrome (Subsonic)
client: browse, stream and sync albums and playlists from a Navidrome server. The plan is in
`.ai/tasks/navidrome/PLAN.md`.

The version stays the upstream one: a `+navidrome` suffix changes `BUILD_LABEL`, which Y2Linux's
recorded contract goldens compare (`reborn_reads_the_platform_as_recorded`), so it is not used.

## Software updates

Wi-Fi updates are on. The platform's update feed is the fork's own signed releases
(jasii/Y2Linux, key `jasii-release-20261208`), so an update installs this fork, not upstream Reborn.
`reborn_core::OFFICIAL_UPDATES` is the switch: set it to `false` to refuse the check and download tasks
(`crates/reborn-platform/src/client.rs`), skip the background update watch (`app/reborn/src/main_loop.rs`)
and show "Updates are off in this build" in Settings.

## Building into a Y2Linux image

Point Y2Linux at this checkout:

    Y2_REBORN_SOURCE=/path/to/Y2Reborn.navidrome <the usual Y2Linux build command>

The Audiobookshelf client lives on branch `feat/audiobookshelf`; its checkout is
`Y2_REBORN_SOURCE=/Users/macserver/Y2Reborn.audiobookshelf`.

Without it Y2Linux builds `../Y2Reborn`.

## Pulling upstream

    git fetch upstream
    git merge upstream/main

The fork's changes outside the Navidrome code are small (the `OFFICIAL_UPDATES` switch),
so conflicts should be rare. Keep `OFFICIAL_UPDATES = false` when resolving them.

## Checking on Linux

Reborn links Linux-only libraries (D-Bus, DRM, ALSA, FFmpeg), so it does not build on macOS. Run
`tools/dev/check-docker.sh [tree]` instead: it builds the `reborn-check:1.99.0-ssl` image once (Rust 1.99.0 from
`rust-toolchain.toml` plus the dev libraries) and runs `cargo fmt --all --check`,
`cargo clippy --workspace --all-targets -- -D warnings -A clippy::unnecessary_cast` and `cargo test --workspace --locked --no-fail-fast`.

The Y2Linux code-quality ratchet must also pass (no unsafe, unwrap/expect, allow or long-line regressions). It keys
paths on a directory named `Y2Reborn`, so run it against this branch through that checkout, then restore main:
`cd /Users/macserver/Y2Reborn && git checkout -q --detach feat/casting && cd /Users/macserver/Y2Linux && python3 tools/development/code-quality.py; cd /Users/macserver/Y2Reborn && git checkout -q main`.

## Known container test failures

The clean upstream checkout (376aa2db) fails the same way in the container, so these are not caused by the fork.
Compare later steps against this list; anything else is new.

- clippy: `reborn-audio` `casting to the same type is unnecessary (u8 -> u8)` stops `-D warnings`. It stops the
  run before the other crates, so lints there stay hidden: check them with
  `cargo clippy --workspace --all-targets -- -D warnings -A clippy::unnecessary_cast` (clean). The script runs clippy with that allow, so the baseline upstream error no longer hides new warnings.
- `reborn` bin (20 tests, no sound device): the `playback::` tests, namely
  - `playback::stream_continuity_tests::a_pause_keeps_the_stream_started_with_silence_and_play_continues_in_it`
  - `playback::stream_continuity_tests::a_seek_holds_with_silence_and_restarts_in_the_open_stream`
  - `playback::stream_continuity_tests::every_codec_gets_its_cover_early_in_the_song_and_after_a_gapless_boundary`
  - `playback::stream_continuity_tests::quick_skips_and_slow_song_starts_never_run_the_stream_dry`
  - `playback::stream_continuity_tests::the_end_of_a_song_leaves_the_stream_running_for_the_next_one`
  - `playback::tests::a_held_pause_stops_writing_and_resumes_without_reopening`
  - `playback::tests::a_new_upcoming_list_changes_the_next_song_without_a_restart`
  - `playback::tests::a_wired_dac_that_takes_the_volume_gets_the_stream_unscaled`
  - `playback::tests::consecutive_streams_with_one_spec_open_the_sink_once`
  - `playback::tests::crossfade_is_separate_from_gapless_and_reduces_the_overlap_window`
  - `playback::tests::decoder_and_sink_agree_on_both_baseline_rates`
  - `playback::tests::failed_next_track_is_skipped_to_the_following_decodable_track`
  - `playback::tests::full_event_queue_cannot_extend_the_release_deadline`
  - `playback::tests::gapless_queue_is_contiguous_when_crossfade_is_off`
  - `playback::tests::live_volume_changes_queued_pcm_without_reopening_or_losing_frames`
  - `playback::tests::pinned_file_probe_preserves_fixture_metadata_and_pcm_without_extension`
  - `playback::tests::sink_failure_reaches_authoritative_model`
  - `playback::tests::stop_invalidates_pending_pcm_and_output_switch_reopens`
  - `playback::tests::wheel_clicks_sound_while_paused_and_never_over_the_music`
  - `playback::tests::wheel_clicks_without_a_song_open_the_output_once_and_a_song_plays_in_it`
- `reborn-media` lib (28 tests, FFmpeg fixtures) and `reborn-platform` lib (1 test, D-Bus):
  - `avrcp::tests::private_bus_registration_controls_properties_and_sender_authority`
  - `native::artwork_tests::embedded_art_is_decoded_to_fixed_rgba`
  - `native::metadata_tests::a_book_speed_plays_faster_without_moving_positions_off_the_source`
  - `native::metadata_tests::an_m4b_with_its_cover_as_a_video_track_plays_without_the_video`
  - `native::metadata_tests::container_headers_preserve_properties_without_audio_or_picture_decode`
  - `native::metadata_tests::corrupt_and_oversized_art_do_not_require_image_decode_during_ingest`
  - `native::metadata_tests::lossy_gapless_skip_side_data_preserves_the_expected_sample_count`
  - `native::metadata_tests::tags_and_source_precision_are_consistent_across_demux_and_playback`
  - `native::tests::a_16_bit_file_with_nothing_changing_it_reaches_s16_bit_exact`
  - `native::tests::a_full_profile_with_replaygain_stays_below_full_scale_at_24_and_16_bits`
  - `native::tests::a_read_fills_its_whole_block_with_the_first_sample_s_position`
  - `native::tests::a_reopened_file_seeks_from_the_points_an_earlier_decoder_found`
  - `native::tests::cancellation_and_seek`
  - `native::tests::crossfade_is_processed_by_ffmpeg_filter_graph`
  - `native::tests::decoded_fltp_to_s24_rounds_q31_and_keeps_exact_frame_count`
  - `native::tests::dither_goes_where_the_conversion_loses_information`
  - `native::tests::every_fixture_format_reports_an_average_bitrate`
  - `native::tests::fixture_formats_are_float_processed_and_s32_output`
  - `native::tests::float_dsp_s32_container_does_not_claim_32_bit_preservation`
  - `native::tests::limiter_only_when_the_graph_can_raise_a_peak`
  - `native::tests::packed24_decode_float_dsp_and_sink_packing_keep_bits_below_s16`
  - `native::tests::production_source_matrix_decodes_without_a_second_audio_stack`
  - `native::tests::profile_shelves_and_preamp_reach_the_ffmpeg_graph`
  - `native::tests::radio_streams_decode_from_a_pipe_without_seeking`
  - `native::tests::replaygain_volume_eq_and_headroom_share_the_ffmpeg_graph`
  - `native::tests::s24_crossfade_unpacks_and_repacks_24_valid_bits`
  - `native::tests::seek_discards_coarse_demuxer_prefix_before_resampling`
  - `native::tests::tags_and_no_metadata_are_distinguishable`
  - `video::tests::the_sound_and_the_picture_count_from_the_same_start`

## Navidrome account (Settings > Library > Navidrome)

Sign in by copying `Navidrome.json` to the root of Internal Storage or the SD card:

    {"url": "https://music.example.com", "user": "luca", "password": "secret"}

Reborn reads it at start and whenever a storage changes, turns the password into a salt and token, saves
`<root>/state/navidrome.json` (server, user, salt, token and the settings, never the password) and then deletes
the file. A file that can't be used is left in place and the reason is shown. The page also signs in with the
on-screen keyboard (server, user, password).

## Navidrome browse UI

Home has a "Navidrome" place (key `navidrome_library`), shown only when signed in and appended after the
saved order, so existing Home orders keep their positions. It opens Artists, Albums (Recently Added, Most
Played, Random, A-Z, 100 per batch as the list is scrolled), Playlists and Search. Covers are fetched by the
Navidrome worker into `<root>/cache/navidrome-covers/` and decoded like radio logos; sign-in, sign-out and
import clear that cache. A song plays (see below).

## Streaming playback

Code: `crates/reborn-platform/src/navidrome_stream.rs` (cache, downloads, stream), `app/reborn/src/navidrome.rs`
(Play requests, Wi-Fi, prefetch, setup), `app/reborn/src/playback.rs` and `playback/decode.rs` (the decoder
branch).

### Investigation

**a) Wi-Fi rest policy: Reborn alone is enough, no Y2Linux change.** The idle power-down is Reborn's own
(`runtime/idle.rs` `wifi_idle_tick`, `reborn_core::platform::wifi_idle_power_down`): it blocks the radio after the
screen has been dark and the player on battery for a while, unless something `in_use`. That flag was true for a
station and for Bluetooth headphones. It is now also true while a Navidrome song that is not in the cache plays or a
download runs (`Runtime::navidrome_needs_wifi`: `navidrome_stream::busy()` or the song playing is uncached). A cached
song with its successor already prefetched lets Wi-Fi power down as before. A start of an uncached song while Wi-Fi is
off from the idle power-down brings the radio back (`wifi_idle_restore`) and waits for it (network state
`Recovering`, a bounded wait in `Setup::open`); a start with Wi-Fi off by the listener is refused with
"Connect to Wi-Fi to stream". Wi-Fi lost while a song streams ends the downloads and the song ends with
"Wi-Fi lost. Streaming stopped".

**b) The scanner skips dot-folders.** `playlists::hidden_or_system` (the scanner's filter) skips names starting with
a dot, so `<music_dir>/.navidrome-cache` is never scanned. Test: `navidrome::tests::the_scan_skips_the_stream_cache_folder`.

**c) A non-file `source_id` through the player.** A Navidrome song is a `Track` with `source_id` "navidrome",
`path` = the Subsonic id, `codec` = the original's extension, and a negative id made from the Subsonic id
(`Track::navidrome`).
- Queue and session: ids below zero are stored whole (`queue::stored`), not as a library reference, so the song
  survives a restart with its tags; `rehydrate_queue` leaves it alone (`is_stub` excludes it). Test:
  `a_navidrome_song_survives_the_session_whole`.
- Source changes: `Event::SourceChanged` does not pause for it (it is on no storage); Now Playing's
  "SD card removed" note, the restored cover job (`track_art::restored_job`) and the pin on the file
  (`storage::pin_track`) skip it.
- Restored with no Wi-Fi: Play shows "Connect to Wi-Fi to stream" and nothing crashes (`friendly_error` lets the
  streaming messages through).
- Gapless: the decoder opens the next song through the same branch as the first (`open_at`): from the cache when
  the prefetch finished, else a stream.
- History and play counts: `note_played` only keeps a reference; `play_stats::counts` excludes the song, so Most
  Played and Recently Played (library lists) are not filled with ids.
- Scrobbling: `scrobble::play_of` builds the play from the song's tags (title, artist, album, album artist, track
  and length come from the server), so Last.fm and the scrobbler log get a complete record; it is not mistaken for
  a local file (no path is sent). Test: `a_navidrome_song_scrobbles_with_its_tags_but_is_not_a_local_play`.

### Behavior

- Select on a song plays its album, playlist or search results from that song; hold Select on a song, album or
  playlist for Play, Shuffle, Play Next, Add to Queue (Shuffle on a song only on an album or playlist page). An
  album or playlist is read from the server first (`Call::Songs`), a page's songs are queued as they are.
- Cached (`<music_dir>/.navidrome-cache/<id>.<ext>`): opened as a file, seekable, gapless.
- Not cached: `curl` writes the cache `.part` and the decoder reads the same bytes through a pipe
  (`Decoder::open_stream`, not seekable). A finished download is renamed into place; a failed or abandoned one
  deletes its `.part`; a drop is retried once (resuming where it was). Containers that need to seek (m4a, mp4, and
  other `SEEKING_FORMATS` sent as the original) arrive whole before they play.
- The next song is fetched into the cache while the one playing is whole, and the fetch is dropped (cancelled)
  when the queue changes.
- Seek: cached, free; transcoded and not cached, the stream restarts at the position (`timeOffset`); Original and
  not cached, refused with "Seek works once the song has loaded".
- The cache keeps to the Settings size (least recently used first, never the song playing or arriving); Clear Cache
  removes every song not in use. Leftover `.part` files go at the start.
- Now Playing shows the title, artist and album from the server, the cover (fetched by the worker, or the file's own
  picture once cached) and a STREAMING or CACHED tag beside the format.
- Not signed in: "Sign in to Navidrome to play this song".

Previews: `target-previews/navidrome/native/98a..98e`.

## Sync to the player

Hold Select on an album, playlist or artist (all its albums) and pick "Sync to Player"; "Remove from Player"
undoes it. Song rows on an album or playlist page sync the whole page. The root has "On This Player" (what is
synced, with Remove in its menu), a progress line such as "Syncing 3 of 12 · Night Drive", and "Cancel Sync".
Synced albums and playlists carry a check mark and "On this player" in browse lists.

Open **Navidrome → On This Player** to play saved copies even on Wi-Fi. You can hide the
Music app and still use this library. Turn on **Downloaded Only** in Navidrome settings to
limit browsing and search to saved music. The player also switches to saved music if it
loses Wi-Fi or detects that the server is unreachable. A streamed song can still stop
if the connection drops before the file is available locally.

In the same menu, select **Sync Format** to cycle through Original, Opus 192, MP3 320,
Opus 96 and MP3 128. Then choose **Sync to Player**. This changes the saved default
for new downloads. Streaming quality is separate. The server handles conversion.
An update reuses complete files, so changing the format leaves existing copies intact.

While offline, **Search** uses downloaded music. **Search Again** opens the current
query for editing. Submit a blank query to clear the results or cancel to keep them.
After leaving the results, opening Search starts with a blank field.

You can favorite songs and add them to existing playlists offline. Open **Playlists**
once while connected to remember the server's list of destinations. Synced playlists
are also available. The player saves changes per account and retries them after
reconnecting. A queued addition skips songs already in the destination playlist.
Creating or renaming playlists and removing entries require a connection.

When Wi-Fi goes away, paused Chromecast and AirPlay audio sessions release the output.
Starting a downloaded song or book also skips reconnecting to a previous video receiver.
The player restores the previous local output, including connected Bluetooth headphones.

With Downloaded Only off and the server available, hold Select on a saved item and choose
**Update Download** or **Repair Download**. **Sync All Downloads** checks all saved albums
and playlists. **Update Downloads Daily** is optional and off by default. The player checks
for downloads at least a day old while it is awake, online and free to sync. A missing or
truncated file makes the group incomplete. A repair fetches the missing music and reuses
valid copies.

- Code: `reborn_platform::navidrome_sync` (`engine.rs` the job engine, `manifest.rs` names, manifest and index),
  a worker thread driven from `app/reborn/src/navidrome.rs`.
- Layout: `<Internal Storage>/Navidrome/<Artist>/<Album>/<NN Title>.<ext>` (disc 2+ is `2-03 Title`) and
  `cover.jpg`. Names are sanitized (`/\:*?"<>|`, control characters, trailing dots, 120 bytes).
- One job at a time, cancellable. Files download to `<name>.part` and resume. A song already on disk is skipped;
  a complete streaming-cache file in the same format is copied instead of downloaded.
- Manifest `<root>/state/navidrome-sync.json`: song id -> path, group membership, pending queue (so the queue
  survives a restart and resumes). Removal is refcounted: a song shared by two groups stays until both go. Empty
  folders (and a lone `cover.jpg`) are pruned.
- Playlists also write `Playlists/<name>.m3u8` with relative `../Navidrome/...` entries. A playlist file the user
  made is never overwritten; the sync writes `<name> (Navidrome).m3u8` instead.
- 200 MB stays free. When the card is that full the job stops with "Storage is full. Sync stopped".
- The library is rescanned after a job that changed files and after Remove.
- Wi-Fi: syncing keeps it up (idle power-down and sleep preparation count it as busy). Without Wi-Fi the job
  shows "Waiting for Wi-Fi" and carries on when it returns.
- Playing a synced song uses the local file (`Setup::synced_file`), so it needs no network.

Previews: `target-previews/navidrome/{native,classic}/99a..99m`.

## Plays sent to Navidrome

Settings > Navidrome > "Send plays to Navidrome" (on by default). A song streamed from the server, or a synced
file (its path is mapped to the server's id through the sync manifest, `navidrome_scrobble::id_of`), reports to
the server's `scrobble` call.

- Play start: `submission=false` (Now Playing), only while the player is online anyway. A missed one is not sent
  late.
- Play counted: `submission=true` with `time=` the start in Unix milliseconds. The rule is Last.fm's
  (`reborn_core::scrobble::threshold_ms`: half the song, at most four minutes of heard time; seeks and pauses add
  nothing). A play that counts before the clock is trusted is stamped once it is.
- Offline: counted plays wait in `<root>/state/navidrome-scrobbles.json` (atomic rewrite, at most 1000, the oldest
  go first) and are sent in order when Wi-Fi is up. Nothing wakes Wi-Fi for a scrobble. A failure that may pass
  (network, server down) retries after a minute; a play the server refuses for good (song gone, not authorized) is
  dropped.
- Off: nothing is followed or queued. Songs that are not the server's are never reported.
- Code: `reborn_platform::navidrome_scrobble` (`Reporter`, `Queue`, `flush`), `app/reborn/src/navidrome_plays.rs`.

Previews: `target-previews/navidrome/{native,classic}/99n`.

## SUB/WAVE stations

Code: `reborn_platform::subwave` (state, import, feed record), `app/reborn/src/subwave.rs` (the worker, My
Stations, Remove), `reborn_core::redact` (address redaction). The plan is `.ai/tasks/subwave/PLAN.md`.

- **Import:** `SubWave.json` at the root of Internal Storage or the SD card, read at start and when a storage
  changes (like `Navidrome.json`):

      {"url": "https://radio.example.com", "password": "secret", "name": "Late Night", "format": "mp3"}

  For public stations omit `password` or leave the password blank on the player.
  The supported formats are mp3 (default), opus, aac and flac. The name defaults to the host. The station is saved to
  `<root>/state/subwave.json` (file mode 0600, written `.tmp` then renamed; up to 20 stations, the same address
  replaces its entry) and the import file is deleted only after the save. A file that can't be used stays and the
  reason is shown. An address with `user:pass@`, a query or a fragment is refused.
- **Station credentials** stay in `state/subwave.json`. My Stations, the queue, favorites and Track Info use
  the plain `<url>/stream.<format>`. The player supplies the encoded password as `?auth=` when it opens a
  private stream and as `x-station-auth` for lyrics. The stream URL and custom headers reach curl through
  standard input. A Chromecast receives a temporary URL on the player for a protected stream.
- **Remove:** My Stations > hold Select on the station > Remove deletes the saved station, its password and its
  favorite entry. A station that is playing keeps playing until stopped (the stream already has its address).
- **Now Playing:** while a saved station plays, Wi-Fi is up and the stream is playing, a worker thread asks
  `<url>/api/now-playing` every 15 s (one question at a time, an answer to an older one is dropped). The reply is
  a tolerant record (every field optional, wrong types and unknown fields ignored): `nowPlaying.{title, artist,
  album, subsonic_id}`, `dj.name`, `activeShow.name`. A song shows title, artist and "album · station", its cover
  (`<url>/api/cover/<subsonic_id>`, fetched through the radio logo path, the cover of the song before is deleted).
  A jingle or station id (no artist and no `subsonic_id`) or a null `nowPlaying` with a DJ shows "<DJ> is on air",
  the show and the station. An answer older than 40 s, a failed question, a feed with nothing to show or a stream
  that failed all hand Now Playing back to the stream's own ICY titles. The cover of a song that has none is the
  initials tile.
- **Wrong password:** a 401 from any station ends the stream with "Wrong station password" (`radio::WRONG_PASSWORD`),
  with no retries.
- **Redaction:** `reborn_core::redact::url_secrets` masks `user:pass@` and the values of `auth`, `password`,
  `pass`, `token`, `api_key` and `apikey` query keys. It runs in the observer's `safe_string` (every log message
  and field, and so the diagnostic bundle, which is sanitized as a whole), in `parse_playlist` (a station without a
  name is named by its host; names are masked), in Track Info and in the session writer (a radio entry's address).
  A hand-written station that keeps its password in the address therefore does not resume after a restart (the
  session holds `?auth=[redacted]`; start it again from My Stations). Favorites keep the address as written, so
  that a favorite plays.

Previews: `target-previews/subwave/{native,classic}/98s..98v` (Now Playing with a song and with the DJ, My
Stations, a station's menu with Remove).

### SubWave screen (`Screen::SubWave`, plan `.ai/tasks/subwave-app/PLAN.md` step 2)

- **Reached from:** Now Playing's hold-Select menu (a **SubWave** row while a SUB/WAVE station plays) and My
  Stations' station menu (starts the station unless it is on air, then opens the screen).
- **Rows:** cover (the song's cover, `RadioStation::favicon`), title, artist and album, or the DJ and show; then
  `Like · N` / `Liked · N` (heart icon), `Lyrics`, `Request`. `ui.subwave` (`SubWaveView`) decides which rows
  exist: Like is hidden when `GET /like` says disabled or no song is likeable. Lyrics and Request show when the
  station's `GET /state` says so (`lyrics.enabled`, and `requests.open`, which a station without the field
  leaves open); the state is asked on entry and then every 60 s while the SubWave screens are open. A fourth
  row, **Your name**, shows with Request.
- **Worker:** `app/reborn/src/subwave_like.rs` (`Likes`, own thread, `move || worker.run()`), request/reply with a
  sequence number, stale replies dropped. While the screen is open `GET /like` is asked on entry, when the song
  changes (never faster than every 10 s) and every 60 s. Select on Like sends `POST /like` with the song id the
  status named; 409 refreshes at once, 429 flashes "Try again in Ns", other refusals show the station's text.
- Previews: `target-previews/subwave-app/{native,classic}/98w..98za` (unliked, liked, likes off, DJ, the menu).

#### SubWave lyrics (`Screen::SubWaveLyrics`, plan step 3)

- **Row and page:** the Lyrics row opens the lyrics page of the song on air. It is the existing lyrics view
  (`reborn_ui::lyrics`: the same layout, wheel browsing, Centre to follow, the screen kept on while it plays), fed
  by `ui.station_lyrics` (`StationLyrics`: the view, the position and a song serial) instead of a local track.
- **Source:** `api::Client::lyrics(song_id)`, `song_id` being the feed's `subsonic_id` for the song shown (the
  station answers for the on-air song or one of the three before it, which covers the stream's buffer).
  `app/reborn/src/subwave_lyrics.rs` (`Lyricist`, own thread, `move || worker.run()`, sequence number, stale
  answers dropped; the layout is built on the worker). Nothing is asked on the main loop, and nothing until the
  lyrics page is open.
- **Timing:** `position = now - song start + offsetMs`. The start is the feed's `nowPlaying.startedAt` (epoch
  milliseconds, seconds, or an RFC 3339 text), compared with the player's clock; when the feed has none, or it is in
  the far future or more than 3 h back (a wrong clock), the time since the player first saw the song counts. Lines
  are `startMs` on the played timeline (the station has applied the dead-air trim); the offset is not folded in by
  the station, so the player adds it. Untimed lyrics are plain lines (no active line, browsed with the wheel).
  `SongClock::position_ms` is unit tested. The player does not know the stream's own buffer: lyrics can run ahead
  by what the stream buffers.
- **Answers:** `403` hides the Lyrics row; `409` (the song is not among the recent plays) asks again for whatever the
  feed names next, every 5 s up to 6 times; `503` / `429` ask again after `Retry-After` (1 to 60 s); `pending`
  (the station is still looking the song up) asks again every 5 s up to 6 times unless timed lyrics are there; a
  wrong password or no connection is said on the page (no connection is retried every 20 s). A new song starts
  the page from the top and asks for its lyrics.
- Preview: `target-previews/subwave-app/{native,classic}/98zb` (synced lyrics, the fourth line active).

#### SubWave requests (`Screen::SubWaveRequest`, plan step 4)

- **Typing:** the Request row opens the same full-screen keyboard as the Search pages (`keyboard::Purpose::SubWaveRequest`,
  up to 280 characters, a count shows beside the text while there is room; Send is hold Select or the Send key,
  Cancel or a held Back leaves). The text is trimmed; empty is refused with a flash. Sending opens the status page.
- **Name:** the **Your name** row (same screen) opens the keyboard for an optional requester name (at most 40
  characters, empty sends none), saved as `requester` in `state/subwave.json` (`State::set_requester`; written only
  when set, so an older file loads and an older build ignores it). It is sent as `name` with every request.
- **Sending and following:** `app/reborn/src/subwave_request.rs` (`Requests`, own thread, `move || worker.run()`, sequence
  number, stale answers dropped, nothing on the main loop). A successful `POST /request` without an ID ends
  the request immediately. With an ID the player polls `GET /request/<id>` every 3 s for up to 2 min (`due`), also while the page is not on screen. It stops
  on a final status (`resolved`, `failed`), on `404` (`unknown`), and at 2 min (the page then says "Still waiting").
  A poll that cannot connect is asked again; `429` on a poll waits the station's time (at most 30 s); any other
  refusal ends the asking. A newer request replaces the one being followed; a station change forgets it.
- **Status page** (a hero page with facts and two rows, **Request another** and **Back**): Sending; Request sent
  (with the DJ's `ack`); In the queue · N (with the matched song and `ack`); Request taken (answered without a
  song, as the DJ may); Not played (the failed `message`); Request lost (`404`); Still waiting. A refusal at
  once (503 closed or nobody listening, 429, 400, 401, no connection) shows the station's own text on the page:
  `Closed`, `Rejected` and `RetryAfter` messages as sent (bounded, control characters stripped), "Try again in Ns."
  when the station gives no text, and "Couldn't reach the station" for no connection.
- Tests: `after_submit` / `after_poll` for each outcome, `due` for the 3 s / 2 min timing, the keyboard limits,
  Select to keyboard to effect, the status page for each phase, the saved name and an old file without it.
- Previews: `target-previews/subwave-app/{native,classic}/98zc..98zf` (keyboard, waiting, queued, closed).

## Casting (Quick Menu > Cast)

Plan: `.ai/tasks/casting/PLAN.md`. Step 1 is discovery and the Cast page; step 2 is Chromecast control (below);
step 3 is the HTTP server for local songs (also below).

- **Quick Menu:** a **Cast** tile between Brightness and the lower row shows where the music goes ("This Player",
  or the receiver's name). Select (or hold Select) opens the Cast page (`Screen::Cast`); the panel is 46 px
  taller for the tile (`views_quick.rs`).
- **Cast page:** This Player, then the receivers found, each with its kind (Chromecast, AirPlay, AirPlay 2) and a
  check on the target. The last receiver used (`<root>/state/cast.json`, `{"last": {id, name, kind}}`) stands first,
  greyed while a scan has not seen it. The last row says what the scan is doing: "Searching…", "No devices found"
  (after 6 s with nothing) or "Connect to Wi-Fi first" (Wi-Fi not connected). Choosing a receiver stores it as
  `AppModel::cast_target` (`reborn_core::CastTarget`: `ThisPlayer`, `Chromecast`, `AirPlay1`, `AirPlay2`, one
  variant per kind so each later step matches exhaustively). The target is not saved across restarts.
- **Discovery:** `reborn_platform::cast_discovery` (std only, no new crates): mDNS questions over UDP to
  224.0.0.251:5353 for `_googlecast._tcp`, `_raop._tcp` and `_airplay._tcp` from a socket bound to the Wi-Fi
  address (`share::own_address`), asking for unicast answers, so nothing listens on port 5353 and no Avahi runs.
  Queries go at 0, 2 and 4 s, then every 10 s, while the page is open; each asks for the instances' missing SRV,
  TXT and A records by name as well, since an answer from an ordinary port need not carry them. PTR/SRV/TXT/A are
  parsed with name compression (backward pointers only, at most 16 jumps); a malformed packet is dropped.
- **Merging:** a Chromecast takes its name from TXT `fn` and its id from `id`. AirPlay's `_raop._tcp` instance is
  `<MAC>@<Name>`, `_airplay._tcp`'s is `<Name>` with TXT `deviceid`; the MAC pairs the two into one device. It is
  AirPlay 2 when the features (`ft` in RAOP, `features` in AirPlay: two hex words, low then high) have bit 38
  (SupportsUnifiedMediaControl) or bit 48 (SupportsTransientPairing) set, from the public AirPlay notes
  (openairplay's unofficial specification, Emanuele Cozzi's AirPlay 2 notes); otherwise AirPlay 1. An AirPlay 2
  device's `port` is the AirPlay service's, with the RAOP port kept as `raop_port` for a fallback.
- **Worker:** `app/reborn/src/cast.rs`, the shape of `navidrome.rs`: requests (`Scan { sequence }`, `Stop`) and
  replies carrying the sequence; an answer to an older scan than the one running is dropped. Scan starts when
  the page is open and Wi-Fi is connected, and stops when either ends.
- **Linux interface:** the socket is bound to the Wi-Fi address and Linux sends multicast out of the interface that
  address belongs to. `std` cannot set `IP_MULTICAST_IF`; on a Mac with several interfaces the route decides.
- **Host tool:** `crates/reborn-platform/examples/cast_scan.rs` includes the discovery file, so it builds on a Mac
  (where the platform crate cannot, because of D-Bus), without cargo:

      rustc --edition 2021 -O crates/reborn-platform/examples/cast_scan.rs -o cast-scan && ./cast-scan 8

  It prints each device with its kind, address, ports, id and TXT records. The module's tests run the same way
  with `rustc --edition 2021 --test crates/reborn-platform/examples/cast_scan.rs -o t && ./t`.
- **Ratchet:** run it from `/Users/macserver/Y2Reborn` detached at `feat/casting`, then restore main:
  `cd /Users/macserver/Y2Reborn && git checkout -q --detach feat/casting && cd /Users/macserver/Y2Linux && python3 tools/development/code-quality.py; cd /Users/macserver/Y2Reborn && git checkout -q main`.

Previews: `target-previews/casting/{native,classic}/96a..96f` (Quick Menu with the Cast row, with a receiver as the
target; the Cast page searching, with receivers, with none found, offline).

### Chromecast control (step 2)

Code: `reborn_platform::chromecast` (protocol and worker), `reborn_platform::cast_formats` (what a receiver can
play), `app/reborn/src/cast_play.rs` (the player side).

- **Protocol:** CASTV2 over TLS to port 8009, each message a 4-byte big-endian length and a hand-written protobuf
  `CastMessage` (`proto.rs`, unknown fields skipped, 1 MiB limit). Namespaces: connection, heartbeat, receiver,
  media. The Default Media Receiver (`CC1AD845`) is launched; `LOAD`/`QUEUE_LOAD` with
  `MusicTrackMediaMetadata` (title, artist, album, track, disc, cover images), the next song preloaded with
  `QUEUE_INSERT`, then `PLAY`/`PAUSE`/`SEEK`, `SET_VOLUME` and `STOP` on leaving. A station is a `LIVE` item.
  `PING` goes out every 5 s; three unanswered end the session (`Loss::Unreachable`).
- **Worker:** `chromecast::Worker { requests, replies, timing }`, run as `move || worker.run()`. Requests and
  replies carry an epoch, so a stale answer from an earlier session is dropped. The worker blocks on its channel
  while no session is open and ends when the sender is dropped.
- **Queue master:** while a Chromecast is the target `Runtime::load` hands the current song and the next to the
  receiver instead of the local output (`cast_play.rs`: `cast_load`, `cast_pause`, `cast_play`, `cast_seek`,
  `cast_volume`, `cast_next_changed`); pause, resume, seek, next/previous and the wheel volume go there too.
  Position and play state come from `MEDIA_STATUS`, moved on between reports; a state that contradicts a Play or
  Pause sent in the last 2.5 s is ignored. When the receiver goes on to the preloaded song, the queue moves on
  (`Event::TrackBoundary`); when it finishes its last song, `finish_track` decides (Repeat, end of queue).
- **Volume:** the wheel sets the receiver's volume. The player's own volume is kept aside and restored on leaving.
  A receiver with `controlType: "fixed"` (the Office TV) takes no volume, so no volume is read from it.
- **Leaving:** choosing This Player closes the receiver's player (`STOP`) and plays on here from the receiver's
  position, if it was playing. A receiver that is lost (no heartbeat, connection broken), closed from elsewhere
  or taken over puts the player back on This Player, paused, with a note ("Lost connection to Bedroom"). Now
  Playing says "Casting to <name>" (a CAST tag in the native view, the output line in skins).
- **Wi-Fi:** kept up while casting (`Runtime::casting` beside `navidrome_needs_wifi` in `idle.rs`), and the dark
  loop keeps its normal pace so the heartbeat runs.
- **What the receiver is given:** a Navidrome song, the stream address for the quality setting (`raw` for
  Original); ALAC, APE, WavPack, AIFF and unknown originals come as MP3 320 (`cast_formats::navidrome`; an `.m4a`
  above 400 kbit/s counts as ALAC). Public radio streams play directly. The player relays SUB/WAVE streams
  that need a password or custom headers. FM cannot be cast. A song the receiver cannot play is said ("Can't cast
  ALAC files") and skipped, at most once round the queue. Local files: see the next section.
- **TLS / OpenSSL:** the system OpenSSL through the `openssl` crate (0.10.82, `=` pinned; default features, not
  `vendored`; with openssl-sys 0.9.118, openssl-macros 0.1.1, foreign-types 0.3.2, foreign-types-shared 0.1.1),
  all in `vendor/`. The certificate is not checked (receivers sign for themselves), SNI and hostname checks are
  off. No rustls.
  - **Container:** `tools/dev/Dockerfile.check` installs `libssl-dev`; the image tag is now
    `reborn-check:1.99.0-ssl`.
  - **ARM build:** `tools/build/cross.sh` already sets `PKG_CONFIG_ALLOW_CROSS=1`,
    `PKG_CONFIG_SYSROOT_DIR=$sysroot` and `PKG_CONFIG_LIBDIR=$sysroot/usr/lib/pkgconfig:...`, so openssl-sys finds
    Buildroot's `openssl.pc` and libssl in the sysroot (the Y2Linux defconfig has `BR2_PACKAGE_OPENSSL=y`). The
    one change the Y2Linux recipe needs is `REBORN_DEPENDENCIES += openssl` in
    `buildroot/package/reborn/reborn.mk`, so OpenSSL is built and staged before Reborn. Not done here (Y2Linux
    is not edited from this branch). Nothing else: libssl and libcrypto are shared libraries already in the image.
- **Host tool:** `cast_status` connects, prints the `RECEIVER_STATUS` and closes. It launches nothing, loads
  nothing and sets no volume:
  `cargo run -q -p reborn-platform --example cast_status --locked -- 10.10.10.98`, run in the
  `reborn-check:1.99.0-ssl` container (on a Mac the platform crate does not build because of D-Bus; the container
  reaches the LAN).
  Office TV (10.10.10.123): `volume.controlType: "fixed"`, level 1.00, no app. Bedroom (10.10.10.98): `"master"`,
  level 0.18, no app.
- **Tests:** a fake receiver in `chromecast/fake_receiver_tests.rs` (a local TLS server, self-signed EC certificate
  made in the test) covers connect, launch, load, queue, advance, preload, end, failure, app closed, taken over,
  heartbeat loss and the transport; `session_tests.rs` the protobuf round trip and message shapes;
  `cast_formats.rs` the format table.
- **Not tried on a device:** nothing was launched, loaded or played on a real Chromecast (status only).

### Local songs (step 3)

Code: `reborn_platform::cast_http` (the server), `cast_play.rs::cast_local` (what is given out).

- **Server:** a `std` `TcpListener` on the Wi-Fi address (`share::own_address`) with port 0 (the system picks),
  started with the cast session (`Remote::spawn`) and dropped with it, so the port is open only while a
  Chromecast is the target. One accept thread polls a stop flag every 25 ms; each connection gets a thread, at
  most 4 at once (a fifth gets `503` with `Retry-After`). Requests time out after 5 s, responses after 30 s.
- **Addresses:** `/<token>/<queue entry>.<extension>`. The token is 128 random bits (`/dev/urandom`) made when the
  server starts. Only the song playing and the one after it are registered (`Server::retain`, called from
  `cast_load`, `cast_next_changed` and when the receiver advances). Anything else, a wrong token, entry or
  extension, a path with more parts, a method other than GET and HEAD, a head that is not complete, is a `404`
  with no body.
- **HTTP:** `Content-Type` from the extension, `Content-Length`, `Accept-Ranges: bytes`, `Connection: close`,
  and `Access-Control-Allow-Origin: *` (receivers fetch media as web content). One `Range`: `206` with
  `Content-Range`, or `416` with `Content-Range: bytes */<length>` when it lies outside the file; a suffix
  (`-N`) and an open end (`N-`) work; an end past the file is the end of the file. Several ranges, a unit
  other than `bytes` and a malformed header get the whole file (`200`), which the standard allows. HEAD sends
  the headers only. The file is opened on each request, so a song that was deleted is a `404`.
- **Formats** (`cast_formats::local`, from the scan's codec and the file's extension): MP3, AAC in `.m4a`/`.m4b`/
  `.aac`, FLAC, Vorbis and Opus in `.ogg`/`.oga`/`.opus`, WAV (PCM). ALAC in an `.m4a`, APE, WavPack, AIFF, WMA
  and anything else is refused: the player says "Can't cast ALAC files" (the format named) and goes on to the
  next song, at most once round the queue. A refused file that is a synced Navidrome song
  (`navidrome_sync::id_of_path`) is given as the server's stream instead, per the quality setting, when the
  player is signed in.
- **No Wi-Fi address:** the server does not start and local songs say "Connect to Wi-Fi to cast this song".
- **Covers:** a local song goes without a picture on the receiver's screen (the receiver would need a second
  address for it); Navidrome songs and stations carry theirs.
- **Tests:** `cast_http.rs` runs the server on 127.0.0.1: whole file, HEAD, each range form, 416, the 404 cases
  (token, entry, extension, method, path, garbage), retain and a deleted file, the URL, the connection limit
  (a fifth is turned away, served again once the four are gone), and the port closing on drop.

Previews: `target-previews/casting/{native,classic}/96g..96i` (Now Playing while casting, a refused-format note,
the receiver-lost note).

### AirPlay 1 output (step 4)

Choosing an AirPlay 1 (RAOP) receiver on the Cast page makes it the player's output, like a Bluetooth switch:
`AudioOutput::AirPlay(id)` beside Wired and Bluetooth. The player decodes, so ReplayGain, the equalizer and
crossfade apply, and the receiver gets 44.1 kHz 16-bit stereo PCM. AirPlay 2 receivers stay listed but are not
playable yet (a later step).

- **Code:** `reborn-platform` `raop.rs` (the handshake) with `raop/{rtsp,sdp,rtp,alac,crypto,stream}.rs`; the app's
  `airplay.rs` (the `Link`, the sink adapter and the runtime's cast rules); `SinkSpec::airplay` in `reborn-audio`.
- **Handshake:** OPTIONS, ANNOUNCE (SDP: ALAC `352 0 16 40 10 14 2 255 0 0 44100`), SETUP (control and timing
  ports), RECORD (RTP-Info, `Audio-Latency`), SET_PARAMETER (volume, progress), FLUSH, TEARDOWN, with an OPTIONS
  keepalive every 15 s. No Apple-Challenge (receivers that insist on it are not used).
- **Stream:** each 352-frame block is a verbatim ("escape") ALAC frame, 1412 bytes, so the sender does no
  compression and the receiver's decoder gets the PCM bit for bit. RTP seq/timestamp, a sync packet every second,
  a retransmit history answering resend requests, NTP timing replies. Encryption: unencrypted (`et` has 0) when the
  receiver takes it; otherwise AES-128-CBC per packet under a key wrapped by RSA-OAEP with Apple's AirPort Express
  public key (`et` 1). No other cipher is offered.
- **Password:** a receiver whose TXT says `pw=true` (or the `sf` password bit), or that answers 401, is refused with
  "This AirPlay device needs a password" and the player stays where it was.
- **Latency:** receivers buffer about 2 s (the `Audio-Latency` they answer, else 88200 frames; limited to 0.25..5 s).
  The sink's `delay()` is what was written and not yet heard (the pipe's queue and the receiver's buffer), so the
  displayed position is what was sent minus the latency. Pause is a FLUSH with nothing sent after it; the PCM the
  receiver had buffered but not played is kept and sent again on resume, so a pause loses no music. A skip flushes
  the receiver, then sends the new frames. Gapless is one continuous RTP stream (the sink stays open between songs).
- **Connection lives in the `Link`, not the sink:** a sink is opened and closed with every pause and stop; the
  RTSP session stays up while the receiver is the output. The sink thread opens it (connecting takes a second or
  two, within the sink open deadline); a failed open rolls the output back and says why.
- **Volume:** the PCM is not scaled (`sink_volume()` is 100 and the sink `applies_volume`); the wheel sends
  SET_PARAMETER `volume: <dB>` (0..100 maps to -30..0 dB, 0 is -144, mute). The receiver starts no louder than 40
  (`START_VOLUME_CAP`) whatever the player's volume was; the player's own volume is saved at the start and restored
  when the cast ends, however it ends.
- **Equalizer:** an AirPlay output uses the Jack equalizer profile (`EqOutput::current`): there is no per-receiver
  profile (a house has many receivers and none is headphones).
- **Leaving:** Cast > This Player, a Bluetooth peer taking over, a failed start, or the receiver going. The output
  returns to the automatic choice it had (Bluetooth headphones that are still ready, else the jack).
- **Receiver lost:** the RTSP connection closed, or no timing request for 10 s (twice that when none ever came):
  This Player, paused where it was, "Lost connection to <name>". Wi-Fi stays up while the output is a receiver
  (`idle.rs`).
- **Not saved:** a restart starts on the jack as ever; the target is not remembered across restarts.
- **Host tool and real receiver test:** `cargo run -p reborn-platform --example raop_send -- <ip> <port> <file.wav>
  [--rsa]` sends a 16-bit stereo 44.1 kHz WAV and waits for it to play out. Tested against shairport-sync 5.6.3
  (classic, pipe backend, in a Docker container on a private network, never a household device): the 3-second
  stereo tone came out as the same 529200 bytes, bit for bit, after 21973 frames of start silence; the receiver
  logged the timing and sync traffic and the TEARDOWN.
- **Not tried:** a real AirPort Express or Apple TV, a receiver with a password (401 is covered by the in-test
  receiver), and the `--rsa` path against a receiver that insists on et=1 (the key wrapping is covered by an RSA
  round trip with a generated key; Apple's public modulus is the published AirPort Express one and unverified here).
- **Tests:** `raop/` unit tests (ALAC frame bit-exact against a string-of-bits reference, packet layouts, RTSP
  parsing, SDP, the retransmit history, AES/RSA round trip, the latency math, the volume map) and the in-test fake
  receiver (`fake_receiver_tests.rs`): handshake order, encryption key, 401 and 453, the music whole and in order
  with syncs, delay, resend and timing replies, pause flush and rewind, skip discard, volume, progress, teardown and
  a hang-up. App tests: `airplay.rs` (password and unsupported refusals, the session and its restore, which errors
  end the cast, the sink spec); UI test for the output name and "Casting to".

Previews: `target-previews/casting/{native,classic}/96j..96k` (Now Playing with an AirPlay output, the
password-needed note).

## Step 5: AirPlay 2 output

AirPlay 2 receivers (HomePod, Apple TV, Sonos, Bose, shairport-sync with nqptp) are sent to on the AirPlay 1
architecture: the same `Link`/sink shape, ALAC framing (verbatim frames, 352 frames per packet), RTP ring and
retransmit, latency, volume and loss handling (`raop/stream.rs` is shared; `Cipher` and `Clock` say what differs).
`CastTarget::AirPlay2` is now selectable on the Cast page; AirPlay 1 is chosen for devices that only have `_raop`.

- **Files:** `crates/reborn-platform/src/raop/airplay2/`: `session.rs` (RTSP to `_airplay._tcp` port 7000, `GET /info`,
  pairing, SETUP, SETPEERS, RECORD, `PinSession`), `bplist.rs` (the binary plist subset, hand written; reads Apple's
  16-byte integers), `tlv8.rs`, `srp.rs` (SRP-6a 3072, SHA-512, "Pair-Setup"), `pairing.rs` (transient and PIN
  pair-setup, pair-verify), `channel.rs` (the HAP framed ChaCha20-Poly1305 control channel), `crypto.rs` (HKDF,
  X25519, Ed25519, audio sealing), `ptp.rs` (a minimal PTP master), `store.rs` (pairings), and the in-test fake
  accessory/receiver (`fake_accessory_tests.rs`). Host tool: `cargo run -p reborn-platform --example airplay2_send --
  <ip> <file.wav | --info> [--port N] [--volume N]`. App: `app/reborn/src/airplay.rs` (the AirPlay 2 target and
  fallback), `airplay_pin.rs` (the code entry), `cast.rs`.
- **Pairing:** a receiver that advertises features bit 48 (transient pairing) is paired with transient pair-setup
  (X-Apple-HKP 4, PIN "3939"); the SRP key is the control channel secret. A receiver that wants a code (an Apple TV)
  answers with an error: the player sends `POST /pair-pin-start`, the receiver shows a code, the Reborn keyboard
  asks for it (digits layer, "Pair"), M1..M6 follow, and the Ed25519 long-term keys are kept in
  `<root>/state/airplay-pairings.json` (0600, keyed by device id). Every later session runs pair-verify with them.
  A receiver that forgot the pairing drops it and asks for a code again. A wrong code says "Wrong code. Try again."
  on the keyboard and asks the receiver for a new one.
- **Errors in words:** "Wrong code. Try again.", "The device refused to pair.", "The device is busy. Try again in a
  minute.", the timing-unsupported sentence (what is missing, precisely) and "This AirPlay device needs a password".
- **Fallback:** AirPlay 2 is preferred when a device has both. If AirPlay 2 fails (not for a code, not for busy) and
  the device has `_raop`, the player logs `airplay_fallback` ("AirPlay 2 failed (...); using AirPlay 1") and connects
  with AirPlay 1.
- **Timing:** NTP is offered first. A receiver that refuses it (shairport-sync: "can not handle NTP streams") gets a
  second connection with PTP: the player is the PTP master (Announce, Sync, Follow_Up sent from UDP ports 319/320 to
  the receiver's 319/320) and tells the receiver with SETPEERS. Binding 319/320 needs root (the player runs as root)
  and no other PTP daemon on the host; otherwise the answer is "PTP port N is not available here: ...".
- **Audio:** RTP header, ChaCha20-Poly1305 of the verbatim ALAC frame under the 32-byte `shk`, the 16-byte tag and an
  8-byte nonce (a per-stream packet counter, little endian; the header bytes 4..12 are the AAD). Sync packets are
  0xd7 under PTP (latency 77175 frames), 0xd4 under NTP. `POST /feedback` every 2 s keeps the session (this replaces
  the OPTIONS keepalive of AirPlay 1). Volume, FLUSH and TEARDOWN as AirPlay 1.
- **Keepalive fix (also AirPlay 1):** the keepalive timer was reset on every loop turn, so it never fired. It resets
  only on a real request now.
- **Tests:** unit tests for the bplist round trip, TLV8, SRP (RFC 5054 vector and a test server), HKDF and the
  framing, pair-verify against the fake accessory, the sealed packet layout; the fake accessory and receiver cover
  transient pairing, a wrong code, the error codes, PIN pairing, pair-verify, an impostor, the whole session (ordered
  methods, SETUP plists, volume, sealed music that opens and matches the PCM, unique nonces, syncs, feedback,
  TEARDOWN), the NTP refusal and PTP retry, and a receiver that needs a code. App and UI tests: the AirPlay 2 target
  and fallback, the password refusal, the code keyboard (digits layer, short code kept, `Effect::AirPlayPin`), the
  output name and "Casting to" for AirPlay 2.
- **Real receiver test:** shairport-sync AirPlay 2 (with nqptp) in Docker on a private network (never a household
  device): `airplay2_send <ip> tone.wav` paired transiently, opened the HAP channel, ran as PTP master and sent the
  3-second 440 Hz (left) / 660 Hz (right) tone; the pipe backend received it with the same frequencies, duration and
  amplitude (after the receiver's own resampling to 48 kHz S32, so not checkable bit for bit). The receiver applies its
  own volume curve.
- **Bose `GET /info` (read only; nothing was streamed or paired):** supports transient pairing (bit 48) and PTP
  (bit 41), no PIN or password flags (statusFlags 4). It should work through transient pairing and PTP.
- **Not tried:** PIN pairing against a real device (only the fake accessory), the NTP-in-AirPlay-2 path against a real
  device (only the fake), the event channel (`eventPort` is not connected; shairport does not need it), a real Apple
  TV or HomePod, and PTP as non-root on the player.
- **Checks:** `tools/dev/check-docker.sh`: fmt and clippy clean; tests match the baseline (the same 20 `reborn`, 28
  `reborn-media` and 1 `reborn-platform` failures as above, nothing new). The ratchet passes.

Previews: `target-previews/casting/{native,classic}/96l..96o` (the code entry, a wrong code, pairing refused, Now
Playing on an AirPlay 2 device).

### Review fixes (casting)

A review pass over the Chromecast, HTTP, discovery and AirPlay code.

- **Credentials:** a Navidrome track and its cover are proxied through `cast_http` (a spawned curl) under the random
  token path; the receiver never sees the Subsonic `u=`, `t=`, `s=` or `p=` parameters. A test checks the LOAD URL.
- **Curl argv:** every Navidrome curl (JSON, stream, download, scrobble, cast proxy) gets its URL as a config on
  stdin (`--config -`), so the sign-in is not in `/proc/<pid>/cmdline`; one helper, `spawn_with_url`; a test checks the argv.
- **Persistence:** the cast target file is written by `atomic_write` (temp, fsync, rename, directory fsync); a failed
  `airplay_begin` rolls the target back; the receiver's volume is never saved into `settings.volume`; the AirPlay
  pairing store is saved off the main loop and keeps entries it cannot parse verbatim.
- **Chromecast:** a spawn failure leaves playback Paused; the Navidrome sign-in error is kept; Buffering and Paused are
  written only while the remote is still there; `set_next` without a media session is queued; a LOAD times out with a
  Failed event; the in-flight flag clears only on a status for the pending load. Bitrate 0 on m4a no longer chooses
  the Original path (it could send ALAC).
- **HTTP and discovery:** the 503 goes out on its own short-lived thread, the head is read under a total deadline,
  `Interrupted` reads retry; discovery drops senders off the local subnet and records that do not answer a query, and
  caps its maps.
- **AirPlay:** bplist has a node budget and a depth limit; RTSP lines and header counts are bounded; a stream result
  carries the device and a generation, so a stale one is dropped after a receiver switch; the pairing `Debug` redacts
  keys; SRP rejects u = 0; the AP2 requests echo the Session header; a failed thread start stops and joins the
  threads already running; a flush waits at most 100 ms; the pacer and resend answers send without holding the core
  lock; the long open runs on its own worker with a request sequence, not on the audio thread.

## Audiobookshelf API client

Code: `crates/reborn-platform/src/audiobookshelf.rs` (client), `audiobookshelf/records.rs` and `lists.rs`
(typed serde records; fields a server omits default instead of failing), `audiobookshelf/tests.rs` (unit
tests on JSON fixtures). Live test: `crates/reborn-platform/tests/audiobookshelf_live.rs`.

- **Transport:** the spawned `/usr/bin/curl`, as the Navidrome client does. The address, the bearer token and
  any request body go to curl as a config on stdin, never on the command line, so no local process can read
  them from `ps`. Error text is scrubbed of tokens. The client name sent to the server is `Reborn Y2`.
- **Sign-in:** `POST /login` with `x-return-tokens: true` returns an access token and a refresh token. The
  password is sent once and never kept. A `401` refreshes the access token once (`POST /auth/refresh`, header
  `x-refresh-token`) and retries; if that fails too the error is "Sign in again".
- **Minimum server:** 2.26.0 (refresh tokens), checked from `/status`; an older server is refused with a
  message naming the version. There is no legacy token path.
- **Alternate address:** when `alt_url` is set and the main address can't be reached, the alternate is tried;
  the one that worked is used first from then on.
- **Rate limit:** a `429` makes the client refuse further calls for 30 seconds and reports "rate limited"
  rather than hammering the server.
- **Covers and downloads** use the same stdin config; downloads resume with `--continue-at` and give up on a
  stalled transfer.
- **Live test:** ignored by default. With `ABS_URL`, `ABS_USER` and `ABS_PASS` only the read-only tests run.
  Tests that write (play sessions, progress, bookmarks) skip unless `ABS_WRITE=1` is set; use that only on a
  scratch server.

## Audiobookshelf account (Settings > Library > Audiobookshelf)

The fork can sign in to a self-hosted Audiobookshelf server (2.26 or newer). The plan is in
`.ai/tasks/audiobookshelf/PLAN.md`; this section covers the account and its settings.

Sign in by copying `Audiobookshelf.json` to the root of Internal Storage or the SD card:

    {"url": "https://abs.example.com", "alt_url": "http://100.64.0.5:13378", "user": "luca", "password": "secret"}

`alt_url` is optional: it is tried when `url` can't be reached (a LAN address and a Tailscale one, say).
Reborn reads the file at start, whenever a storage changes, and once Wi-Fi is up if it was not (the password
is traded for tokens, which needs the server). It signs in, saves `<root>/state/audiobookshelf.json`
(mode 0600: server, alternate address, user, the access and refresh tokens, the device id play sessions are
recorded under, the libraries and the settings; never the password) and only then deletes the file. A file that
can't be used, or a sign-in that fails, leaves the file in place and shows the reason ("Wrong user name or
password.", "Couldn't reach <address>.", "Audiobookshelf 2.26.0 or newer is needed."). The page also signs in with
the on-screen keyboard (server, user, password); the alternate address is its own row.

Settings > Library > Audiobookshelf, signed in:

- **Server**, **Alternate Address** (empty clears it), **User** (shown only; sign out to change it).
- **Test Connection**: checks the server version and the tokens, reads the libraries again and saves tokens a
  refresh renewed.
- **Libraries**: one switch per library of the server; a library switched off is left out of the browse pages.
  A library added later shows until it is switched off.
- **Cache Size** (256 MB to 4 GB) and **Clear Cache**: the streaming cache lives in `.audiobookshelf-cache`
  under the music storage, hidden from the scan like the Navidrome cache. Streaming itself arrives in step 4.
- **Download Location** (Internal Storage or SD Card), **Keep Next Books Offline** (0 to 3) and
  **Auto-download Podcasts** (Wi-Fi and charger): saved now, used by the download steps.
- **Sign Out** asks first, removes the tokens and the library list from the file and keeps the settings and the
  device id.

Code: `crates/reborn-platform/src/audiobookshelf_account.rs` (state file, import, device id; tests there),
`app/reborn/src/audiobookshelf.rs` (worker, sign-in, import, what the page shows),
`crates/reborn-ui/src/pages.rs` (`audiobookshelf`), `crates/reborn-ui/src/audiobookshelf_tests.rs`. Settings >
Library now holds eight rows.

## Audiobookshelf browse UI

Code: `crates/reborn-core/src/audiobookshelf.rs` (`AbsRead`, the one read each page asks for),
`crates/reborn-ui/src/audiobookshelf_browse.rs` (page state), `audiobookshelf_select.rs` (what Select, menus,
search and paging do), `pages/abs_browse.rs` (rows), `views_audiobookshelf.rs` (the cover lists and the book
header), `app/reborn/src/audiobookshelf_browse.rs` (the worker, record building, covers).

Home has an "Audiobookshelf" place (key `audiobookshelf_library`), shown once an account exists and unless
taken off in Customize > Home Menu; like Navidrome's it is appended after the saved order. It opens the root of
the first visible library (`State::visible_libraries()`); with more than one library the root's first row,
Library, switches (the pages of the old one are forgotten).

- Book library root: Continue Listening, Recently Added, Continue Series (the server's shelves), Books (sorted
  by Title, Author, Recently Added or Longest First, 100 per batch as the list is scrolled), Authors,
  Narrators, Series (in series order, from the sequence the book carries), Collections, Playlists, Search
  (keyboard; results by books, authors, series, narrators and episodes).
- Podcast library root: Podcasts (100 per batch) and Latest Episodes; a podcast opens its episodes.
- Book page: cover, title, author, narrator, series and place, length and progress (`Chapter 3 of 12 · 45 %`),
  Chapters (the chapter the listener is in is marked), Mark Finished / Mark Not Finished and Remove from
  Continue Listening. The same Mark Finished and Remove choices are on the hold menu of a book row. The pages
  show the change at once and the request goes to the server afterwards (`SetFinished`, `HideFromContinue`).
- A skin without a cover list shows a book's header as facts above the actions.
- Letters (hold-and-turn, A to Z) work on the Title sort, Authors, Narrators, Series, Collections and Podcasts.
- Every read is one `Effect::Audiobookshelf(Browse { library, read })`. The worker keeps the newest call per
  read and drops an older answer; each answer carries the account's tokens as the call left them and the tick
  saves a refresh. Pages stay in memory (32, the oldest touched dropped first) and are forgotten when the list
  of visible libraries changes or the account signs out.
- Covers: `audiobookshelf:item:ID` and `audiobookshelf:author:ID` addresses, fetched by the same worker into
  `<root>/cache/audiobookshelf-covers/` and decoded like radio logos; sign-out clears that cache. A cover that
  cannot be had is not asked for again.
- Preview: `app/reborn/src/bin/preview/audiobookshelf.rs` adds the `96a` to `96p` cases (Home, the roots,
  Continue Listening, Books, a book, its chapters, authors, an author, a series, search, loading, error,
  offline, the library picker and a row menu).

Hooks for the later steps: the book page's `book_actions` (`pages/abs_browse.rs`) and `abs_context_rows`
(`audiobookshelf_select.rs`) are where Download, Bookmarks and Add to Playlist go (Play, Continue and Start Over
are there, see below); `AbsBook::downloaded` draws the Downloaded mark on rows, and the Downloaded row of the root
comes with the download step (nothing sets the flag yet); an episode row has no Select action until podcast
playback exists. A playlist that holds episodes lists only its books for now.

## Audiobookshelf streaming and progress sync

Code: `crates/reborn-core/src/audiobookshelf_play.rs` (book keys, file tracks, chapter spans, where a book
resumes; no network), `crates/reborn-platform/src/audiobookshelf_stream.rs` (the stream path),
`audiobookshelf_progress.rs` (the listener's places on the player), `app/reborn/src/audiobookshelf_play.rs`
(the session, the reports, the Wi-Fi needs), `audiobookshelf_play/worker.rs` (the thread that talks to the
server) and `audiobookshelf_play/session.rs` (the accounting of one session).

- Play, Continue and Start Over are on a book's page and on its row menu (Continue when it was begun and not
  finished, Play otherwise; Start Over once begun; a podcast has none, its episodes wait for the podcast step).
  A chapter row starts the book there. All of them are `Effect::PlayBook("abs:ITEM", start)`; `start_book`
  hands such a key to `abs_play_request`, which opens a play session on the server (the worker, needs Wi-Fi:
  the page says "Connect to Wi-Fi first" and stays) and queues the session's files as the parts of a book
  (`Listening` with key `abs:ITEM`, chapters from the server). Each file is a `Track` with `source_id`
  "audiobookshelf", `path` holding its address on the server (`/api/items/ID/file/INO`), a negative id made
  from the address and `book` set, so it stays out of play counts, history and Recently Played. Playing the
  book that is already loaded only moves within it.
- Files play through the Navidrome stream path: a file in the cache opens as a file; one that is not is
  downloaded to `<music directory>/<cache folder>/` (the Audiobookshelf cache, sized by Settings >
  Audiobookshelf > Cache) and, when its container can be played while it arrives (MP3, AAC, Ogg, FLAC), also
  piped to the decoder. MP4 audio (M4B, M4A) and any start part way into a file wait until the whole file is
  there. The file after the one playing is fetched ahead into the cache. The cover comes from the server.
  Now Playing shows STREAMING or CACHED as it does for Navidrome.
- Chapters, speed, the sleep timer and Previous / Next Chapter are the player's own book features; a chapter
  that runs across two files is two chapters of the player (the second starts at 0 of the next file), so the
  index of a chapter in the player can differ from its place in the server's list for such a book. Resume
  rewinds a little as a book on the card does (5 s after a short pause, 15 s after ten minutes, 30 s after a
  day; none within 30 s), by the time since the place was written.
- Progress: while a book plays the server hears from the player every 15 s (`POST /api/session/ID/sync` with
  the seconds listened and the place in the whole book), when it is paused, when the chapter changes and when
  the session ends (`close`). The last file ending closes the session at the book's end and marks the book
  finished (`PATCH /api/me/progress/ID`). One report is on its way at a time; a failed report returns its
  seconds to what is owed and is tried again every 5 s while the book plays; a paused book gives up after 3
  failures. A report with no network waits for it. A session the server forgot (404) is opened again once the
  book plays, and what was owed goes with it.
- The listener's places are also written on the player (`state/audiobookshelf-progress.json`, at
  most once a minute while playing, at once on a pause, a new book and the end of one; 500 books). A
  book resumes from the newer of the server's place (`lastUpdate`) and the player's; the server's
  wins a tie, a place within a second of the end starts over, and a book the server has finished
  starts from the beginning unless it was listened to since. The speed of a book is kept with its
  place. Signing out clears them and ends the session.
- Wi-Fi: streaming keeps Wi-Fi on exactly as Navidrome does (`idle.rs`: the power-down is skipped
  while the file playing is not in the cache, a download runs or a report is on its way, and a dark
  start of a stream brings the radio back first). A cached book plays with Wi-Fi off; its reports
  wait. No Y2Linux platform change is needed.
- Known limits: a pause of more than 30 s on a file that is still arriving restarts its download (as
  for Navidrome); a seek in a file that is not whole is refused ("Seek works once the song has
  loaded"); episodes of podcasts (Episode Select) come with the podcast step.

## Audiobookshelf bookmarks

Code: `crates/reborn-ui/src/audiobookshelf_bookmarks.rs` (Add Bookmark, the Bookmarks page, its
menu; tests in `audiobookshelf_bookmarks_tests.rs`),
`crates/reborn-platform/src/audiobookshelf_bookmarks.rs` (the queue file),
`app/reborn/src/audiobookshelf_bookmarks.rs` (sending and the queue's tick). The client calls are
`Client::add_bookmark`, `rename_bookmark` and `delete_bookmark` in `audiobookshelf.rs`
(`/api/me/item/ID/bookmark`).

- Add: hold Select on Now Playing while a book of the server plays; the menu's last row is Add
  Bookmark. The keyboard opens with the chapter's name and the time in the book ("Chapter One
  11:40", up to 60 characters) to edit; Save adds it. A book on the card has no such row (bookmarks
  are the server's).
- Book page > Bookmarks (a book, not a podcast) lists the book's bookmarks with their time. The
  first row, Sort, switches between Time in Book and Date Added (newest first). Select plays the
  book from the bookmark (`BookStart::At(seconds)`, Wi-Fi needed, as Play); hold Select opens Play
  from Here, Rename and Delete. The list comes from `GET /api/me` (`bookmarks`, filtered to the
  book), so a bookmark made in the web UI shows on the player the next time the page is opened, and
  one made on the player is in the web UI.
- Offline: a new bookmark is written to `state/audiobookshelf-bookmarks.json` before anything else
  and removed once the server has it. Each tick, with Wi-Fi and an account, the oldest is sent.
  Anything but a definite refusal (no network, a curl error, a server error, 408, 429, a sign-in to
  renew) keeps the bookmark and tries again 30 s later, without limit. A refusal (any other 4xx, a
  gone book, no permission) drops it with a notice. At most 200 wait: past that the oldest is
  dropped, with a notice. A file that cannot be written also gives a notice. A page read meanwhile
  lists the waiting ones as "Waiting to sync". Renaming or deleting a waiting bookmark changes the
  queue; for a bookmark the server has they need Wi-Fi ("Connect to Wi-Fi first"). Only signing out
  clears the queue; a connection test without Wi-Fi leaves it.
- The server keeps one bookmark per second of a book: adding one at the same second as another is
  refused by the server (shown as "Bookmark not saved").

## Audiobookshelf downloads and offline progress

Offline, use **Search** in Audiobookshelf or the shared library search to find downloaded
books in the selected library. **Search Again** lets you edit the current search even
while results are loading. Submit an empty search to clear it. Bookmarks and progress
sync after reconnecting. Editing playlists and collections requires a connection.

A book can be downloaded to the player and played with Wi-Fi off. Code:
`crates/reborn-platform/src/audiobookshelf_sync.rs` (+ `audiobookshelf_sync/engine.rs`,
`manifest.rs`), `crates/reborn-platform/src/audiobookshelf_local.rs`,
`crates/reborn-ui/src/audiobookshelf_downloads.rs`, and `app/reborn/src/audiobookshelf_downloads.rs`,
`app/reborn/src/audiobookshelf_local.rs`. It mirrors the Navidrome sync: one worker thread, one
download at a time, an engine over a `Remote` trait for tests, a manifest written with
`atomic_write`.

- Layout: `<storage>/Audiobooks/<Author>/<Title>/NN <file name>` plus `cover.jpg`. The library takes
  the folder for a book like any book on the card (an author folder with two or more books reads as
  a series), so the existing Audiobooks screen lists it, with chapters, speed and the sleep timer.
  Storage is Internal Storage or the SD card (Settings > Audiobookshelf > Download location; a
  missing card refuses a new download).
- Manifest `state/audiobookshelf-sync.json` ties each folder to the server's item and keeps the
  title, author, narrator, series, chapters, file list and the jobs not done yet, so a restart goes
  on where it stopped and the Downloaded list and a book's page work without the server.
- Download: Book page > Download (Remove Download for a book that is on the player; also drops a
  waiting or running job). Jobs run in order. A half-written file is `<name>.part` and resumes (curl
  `-C -`); a file already whole (same size as the server's) is skipped, so downloading a finished
  book again fetches nothing. Each file needs its size plus 200 MB free ("Storage is full"
  otherwise). When a book is whole the library rescans. Wi-Fi is needed to run a job: with none the
  status line says so and the job waits; the player and Wi-Fi stay awake while a job is queued or
  running (`navidrome_syncing`). Remove deletes the files, the manifest entry and the folders left
  empty; a book playing cannot be removed. Status line and a percent show on the book page and the
  list rows (Cancel Downloads on the Downloaded page).
- Keep next books offline (Settings > Audiobookshelf, 0 to 5): after a book finishes, the next N in
  its series, else in a playlist holding it, are queued.
- Playing: Play on a downloaded book plays its files (the library's own book key, `source|folder`),
  also with Wi-Fi on. When the server's place for the book is newer than the player's
  (`lastUpdate`), Resume starts from the server's place.
- Offline progress: listening to a downloaded book is recorded as local sessions
  (`state/audiobookshelf-local.json`, written at most once a minute, at once on a pause and at the
  end; 200 sessions; play method 3). The place also goes into `state/audiobookshelf-progress.json`
  under the server's item, so the Continue Listening and book-page progress follow the server item.
  On the next Wi-Fi connection the sessions go in one `POST /api/session/local-all`; those the
  server answers (accepted or refused) are forgotten, the rest are tried again after a minute. A
  book finished offline is marked finished by its session (`currentTime` at the end).
- Known limits: one download runs at a time; a book listened to on two devices offline takes the
  server's newer place only at the start of a book; podcast episodes download too (see
  Audiobookshelf podcasts).
- Safety: a server file id names a file by its letters, digits, `-` and `_` only, and every path the
  worker writes or deletes must stay inside the book's folder below `Audiobooks`: a manifest entry
  that does not is dropped at load and never touched.
- Waiting work: a keep-next request made without Wi-Fi (or with the server out of reach) is saved in
  the manifest and made again, every 20 s, once the server answers. A manifest or local-sessions
  file that does not parse is renamed to `<name>.bad` (kept) and the player says so. At most 200
  offline sessions wait; past that the oldest is dropped and the player says so.

## Audiobookshelf listening stats

Code: `crates/reborn-ui/src/audiobookshelf_stats.rs` (the page: rows and text bars),
`app/reborn/src/audiobookshelf_stats.rs` (the server's counts turned into the numbers),
`AbsRead::Stats` (key `stats`), preview fixtures in
`app/reborn/src/bin/preview/audiobookshelf_stats.rs` (cases `96t` to `96v`).

- The Audiobookshelf root has a Stats row (podcast libraries too) before Search. It opens a list
  page read from `GET /api/me/listening-stats`; the user's stats do not depend on the library.
- Rows: Total Time (`totalTime`), Days Listened (days of `days` with any listening), This Year
  (the sum of the `days` of the current year), Today (`today`). Then Last 7 Days: one row
  a day, oldest first, ending today, each a weekday and a bar of `#` (up to 12, the busiest day of
  the week fills it, a day with any listening keeps at least one) with the length on the right. Then
  Top Books: up to 5 items by `timeListening`, longest first, with the length on the right.
- Dates are the server's `YYYY-MM-DD` keys and the player's clock read as UTC, so a listener far
  from UTC may see a day's bar one day off around midnight. A listener with no listening sees
  "No Listening Yet". Offline the page shows the usual Connect to Wi-Fi row (stats need the server).

## Audiobookshelf podcasts

Episodes of a podcast play, download and sync like books. Code:
`crates/reborn-core/src/audiobookshelf_episode.rs`,
`crates/reborn-ui/src/audiobookshelf_episodes.rs`,
`crates/reborn-platform/src/audiobookshelf_podcasts.rs`,
`crates/reborn-platform/src/audiobookshelf_sync/episodes.rs` and
`app/reborn/src/audiobookshelf_podcasts.rs`.

- One id for an episode: the player names an episode by its show and itself, `li_show~ep_episode`.
  A book's id has no `~`, so the same strings key the play session, the place on the player
  (`state/audiobookshelf-progress.json`), the download manifest and the offline sessions. The
  worker splits the id where it talks to the server: `POST /api/items/{show}/play/{episode}`,
  `/api/me/progress/{show}/{episode}` and a `podcast` local session with `episodeId`.
- Browse: Podcasts and Latest Episodes were there already; the podcast page lists the episodes
  newest first with a Played marker. Select on an episode plays it (resume, from the server's place
  when that is newer). The row menu (hold Select) has Play or Continue, Start Over, Download or
  Remove Download, and Mark Played or Mark Not Played. A finished episode is marked finished on
  the server when it ends.
- Download: an episode downloads like a book, into
  `<storage>/Podcasts/<Podcast>/<Episode>/NN <file name>` with the show's `cover.jpg`. The same
  name sanitizing, the free-space check and the containment rule apply (the folder must stay below
  `Audiobooks` or `Podcasts`). Remove Download prunes empty folders up to `Podcasts`. The Downloaded
  list also shows episodes (the show is the author), and their pages read from the player.
- Out of Music: `Podcasts` is a book folder name (`crates/reborn-core/src/books.rs`), so episodes
  are books in the Audiobooks screen, the show is their series when two are there, and the music
  library never lists them. The folder names are `Podcasts` and the singular `Podcast`, in any case,
  and so is any folder of yours with either name.
- Auto-download: the podcast page has "Auto-download New Episodes" (follow the show). With the
  Settings switch Auto-download Podcasts on, and only while Wi-Fi is up and a charger is
  connected, the server is asked for each followed show every 30 minutes (and at once when the
  charger is plugged in). The newest 3 episodes not played (`KEEP_EPISODES`) are queued; an
  episode that was brought automatically and has been played or fell behind the newest 3 is taken
  off again (never one playing, never one the listener downloaded by hand). A failed check is made
  again after 5 minutes, and an empty or failed read of a show plans nothing. Followed shows and the
  episodes the automatic download brought are in `state/audiobookshelf-podcasts.json` (a file that
  does not parse is kept as `.bad` and the player says so); signing out removes it.
- Known limits: Keep Next Books Offline does not apply to episodes; the number kept (3) is not a
  setting; a podcast is followed on the player, not by the server's own auto-download flag.

## Audiobookshelf playlists, collections and smart continue

Settings > Audiobookshelf > Continue to Next Book (on by default) and the book page's Add to rows.

- Book page: Add to Playlist and Add to Collection open a list of the library's playlists
  (collections). A check marks those that hold the book; Select adds it (`POST
  /api/playlists/{id}/batch/add`, `/api/collections/{id}/batch/add`) or takes it out
  (`batch/remove`).
  The first row, New Playlist (New Collection), asks for a name on the keyboard (60 characters) and
  makes the list with the book in it (`POST /api/playlists`, `/api/collections`). The pages change
  at once; a change the server refuses is said and the list reads again the next time it opens. A
  playlist whose last book is taken out is deleted by the server. Needs Wi-Fi.
- A playlist or collection page has a Play row first: it plays the first book not finished (else the
  first) and the books after it follow in the list's order.
- Smart continue: when the last file of a book ends, the next book starts at its saved place (or
  its start). The order is the playlist or collection the book was played from with Play, then
  the next book of its series (by sequence number, then title), then the first playlist, then the
  first collection that holds it. Streamed and downloaded books both continue; for a downloaded
  book the server decides when Wi-Fi is on, and without the server the next downloaded book of
  the same series follows. A book that needs Wi-Fi and has none says so. Nothing starts when the
  listener began another book (or pressed Play) after the book ended, or when the setting is off.
  Episodes of a playlist are left to the podcast pages.
- Files: `crates/reborn-platform/src/audiobookshelf/lists.rs` (client calls),
  `audiobookshelf_continue.rs` (the choice, with a fake server in its tests),
  `crates/reborn-ui/src/audiobookshelf_lists.rs` (rows and Select), `app/reborn/src/
  audiobookshelf_lists.rs` (calls on the browse worker) and `audiobookshelf_continue.rs` (the tick
  that starts the next book).
- Known limits: the list a book was played from is remembered until the player restarts or signs
  out; a book removed from a list on another device shows the old check until the picker reads
  again.
