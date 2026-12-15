# Player and Now Playing review

Reviewed the casting-fixes working tree based on e595c245. This covers firmware behavior.
Host tests and a local HTTP server exercise software paths. Timing, battery use and radio behavior
on a physical Y2 remain unmeasured.

## What happens when you press Play

| Source | Playback and controls | Check on the player |
| --- | --- | --- |
| Local music and synced files | The decoder opens a pinned file. The output worker reports the position heard after sink delay. Local favorites, playlists, lyrics and library navigation stay available. | Play an album gaplessly, reorder Up Next and switch between headphones and Bluetooth. Verify the title, cover, volume and position across each change. |
| Navidrome and Subsonic | Synced files and complete cache entries take precedence for local playback. Uncached originals can use a pipe. Some containers and original-file resumes wait for a complete file. A format conversion can restart at a server time offset. | Play from search, choose Go to Artist and Go to Album, then repeat with a different Up Next entry. Check the selected server IDs with two albums of the same name. |
| Local audiobooks | Book order overrides music repeat. Chapters and part-relative times determine resume. Crossfade is disabled. | Finish the last part with Repeat All enabled. The book should finish once. Test Previous at a chapter boundary and smart rewind after a pause. |
| Audiobookshelf and podcasts | A session supplies progress and parts. M4B and resumed streams use bounded range reads. Go to Book and Go to Podcast use the listening key. Download status is sent during the transfer. | Resume midway, seek, pause and compare the server position. Download one large file and check that the percentage changes before completion. Test with Wi-Fi off after downloading. |
| Internet radio and SubWave | Live stations do not seek or pre-open another station. The station feed can override stream metadata. The radio tick reads one coherent snapshot of connection state and title. | Change stations during a reconnect, check title and artwork, then open SubWave and return to playback. |
| FM | The tuner supplies frequency and stereo status. FM is excluded from the Chromecast URL relay. | Verify tuning and station changes on hardware with the antenna connected. |
| Local video | Audio drives the picture clock. Leaving Now Playing or turning the screen off stops picture decoding. Local resume is kept after ten seconds with more than fifteen seconds left. | Pause, scrub and wake the screen. Check sound and picture alignment, then reopen the film. |
| Plex and Jellyfin | Native app control and direct video casting have separate state. Direct casts correlate loads with a sequence and details with service and item. Receiver reports update Now Playing and the server. | Switch services and Plex servers during loading. Check title, position, pause, stop, next episode and resume on the server. |
| Immich | Photos and video share receiver ownership with other casts. A slideshow may reuse the current receiver session. | Start a slideshow during a video cast, switch back to music and confirm the previous controls disappear. |

## Output and efficiency checks

- The decoder checks for a cached next song before pre-opening it. At the boundary it checks again
  in case prefetch finished. An uncached song may still introduce a gap on slow networks.
- The menu, receiver and prefetch workers use the same borrowed queue lookahead. Repeat All cannot
  schedule a nonexistent entry on an empty queue. Only active local playback prefetches.
- The Chromecast relay can use a compatible cached Navidrome file and cover, or cached Audiobookshelf
  audio. A cache guard stays alive through in-flight requests. A format requiring conversion still
  uses the conversion path. Test seeking and clearing the cache during playback.
- AirPlay music uses the audio output path. Video uses receiver control. Exercise both protocols
  separately with the screen off, interrupt Wi-Fi briefly, then verify reconnect and the saved position.
- For a Chromecast handoff, pause and immediately switch to This Player. A delayed playing or idle
  report must not move the paused position. Also test the external transport controls for volume,
  resume, seek and stop. Stop closes the Chromecast playback session.
- For Bluetooth, disconnect a headset during playback and check that the speaker does not start
  unexpectedly. Repeat with a wired headset inserted.

## Evidence and limits

After the Navidrome changes, the workspace suite passed 2,044 tests with 19 ignored. The ignored large-playlist profile also
passed when run separately. On the host it opened 20,002 rows in 130 ms and measured 3.6 µs
for a subsequent frame's lookups. The debug build and host CPU differ from the Y2.

A counting allocator compared 10,000 calls to `upcoming(1)` and `next_entry()` on a queue of
5,000 synthetic Navidrome tracks at position 17. The copying call made 110,000 allocations and
the borrowed call made zero. This excludes artwork, cache checks and the rest of the UI loop.

A local HTTP server served a synthetic two-hour M4B to the host decoder. Seeking to 90 minutes
produced PCM at 5,400,010 ms after eight requests totaling 1,888,693 bytes of an 81,580,469-byte
file. This measures transfer volume for one file layout. It does not predict startup time on Wi-Fi.

## Navidrome library controls

A loopback server exercised 15 HTTP requests with the host client and curl. It checked favorites,
playlist creation, renaming, duplicate removal, permission denial and fallback to plain lyrics
after an HTTP 404. No real account was used.

The client follows the OpenSubsonic documentation for [favorites](https://opensubsonic.github.io/docs/endpoints/getstarred2/),
[creating playlists](https://opensubsonic.github.io/docs/endpoints/createplaylist/),
[playlist edits](https://opensubsonic.github.io/docs/endpoints/updateplaylist/),
[structured lyrics](https://opensubsonic.github.io/docs/endpoints/getlyricsbysongid/)
and [legacy lyrics](https://opensubsonic.github.io/docs/endpoints/getlyrics/).

- Choose **Navidrome → Favorites** to play the account's starred songs. In Now Playing, Up Next
  or a server song menu, add or remove a favorite. Check the heart and other copies of the song
  in the queue after the server confirms the change.
- Choose **Add to Playlist** and select an existing server playlist or **New Playlist**.
  Hold Select on a playlist to rename it. Hold Select on a song in a playlist to remove that
  occurrence. Check that removing a duplicate leaves the other copy in place. Owners can edit
  their playlists. A server can reject edits to shared or generated lists.
- If a write times out, reopen the list before trying again. The player avoids automatically
  repeating an edit on a backup address. A playlist could still change between the position check
  and the write. Synced local copies are separate from the edited server playlist.
- Choose **Lyrics** on a Navidrome song. Test a timed song and a plain one, then skip while the
  server is answering. The old lyrics should never replace the new song's text.

An older queue without server links falls back to name search. A synced song selected from the local library keeps local navigation.
A range request already in progress can delay cancellation until the current network call returns.
Test with the actual server, reverse proxy, speakers and receivers before treating the results as
a hardware sign-off.

## Audiobookshelf stream startup

Use an uncached M4B with a saved position. Choose Continue from the book page and
check that Now Playing advances from that position. The server should see an audio
range request after it answers the play-session request. Cover requests alone do
not establish that the decoder started. Repeat with the next book already downloaded
and automatic continuation enabled. The local copy should start without an audio
request.

The server reply arrives after the button action has finished. Playback that
starts from this reply or from automatic continuation needs a new
`with_model_action` so the main loop polls the audio output and dispatches the
decoder. A pending output with no pending reconfiguration leaves Now Playing at
`Opening audio output` before the first audio request.
