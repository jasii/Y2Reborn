# Receiver playback for music and books

This review covers server audio. The goal is to remove the Y2 from the
audio transfer when a receiver can fetch the same media safely. The Y2
still owns playback controls, progress, queue changes and recovery.

## Implemented in this pass

- Chromecast can fetch uncached, compatible Audiobookshelf files through
  the active session. A failed direct load or failed seek recovery switches
  the cast to the Y2 relay. Account-specific headers, downloads and local
  conversion keep their previous paths. An open session requests direct
  play. The firmware does not request HLS transcoding for audio.
- Large byte ranges for original Navidrome tracks and relayed books use a
  continuous upstream transfer after probing the file length. The relay
  checks the HTTP status, range and total length. Interrupted transfers
  resume with bounded requests starting at the first byte still owed.
- AirPlay 1 and 2 pack uncompressed ALAC frames without a temporary heap
  allocation for the encoded frame. Refilling a queue that already has
  a whole packet leaves the pacer's existing deadline in place. The Y2
  continues to send the audio. Video-capable receivers also have an experimental
  URL mode and optional temporary Navidrome shares.

## Audiobookshelf over Chromecast

The [Android client](https://github.com/advplyr/audiobookshelf-app/blob/4fd4e4f2e16983fad7d21d9b8ed46a293d88c238/android/app/src/main/java/com/audiobookshelf/app/data/PlaybackSession.kt#L195-L207)
uses `/public/session/{id}/track/{index}` for direct play on server versions
2.22.0 and up. For transcoding it uses the returned HLS path. Reborn's
minimum server version is 2.26.0. The [server handler](https://github.com/advplyr/audiobookshelf/blob/113bf03946e9b8058db4227a24b2ee669bb42b8a/server/controllers/SessionController.js#L270-L329)
requires an open session and finds the track by its server index. The URL
allows access to media in that session. Keep it out of logs and persistent
state. No user access token or refresh token needs to go to the TV.

[AudioBooth](https://github.com/AudioBooth/AudioBooth/blob/9704741f0c698b485665b31c9c8a316e04119010/AudioBooth/AudioBooth/Screens/BookPlayer/CastPlaybackController.swift#L118-L139)
loads remote tracks with their MIME types, a starting track and a position
within that track. It calculates book time by adding the track start offset.
Keep Reborn's current and next queue entries. A single M4B with 24 chapters
has one media URL. Changing chapters seeks within the file.

Use the active [book session](../../app/reborn/src/audiobookshelf_play.rs)
only for the matching book and account. Preserve the server base path.
Keep progress sync running and close the session when leaving the book.
On session renewal rebuild both URLs, including the queued next part.
The [server](https://github.com/advplyr/audiobookshelf/blob/113bf03946e9b8058db4227a24b2ee669bb42b8a/server/managers/PlaybackSessionManager.js#L497-L504)
checks for 36 hours since the last update. A long book can outlast that
interval while active. Server restarts and early closure can invalidate
URLs sooner.

## Navidrome and Subsonic over Chromecast

[Tempo](https://github.com/CappielloAntonio/tempo/blob/9cf62c8c0c8d90e26be971570c797836dcf0d575/app/src/tempo/java/com/cappielloantonio/tempo/service/MediaService.kt#L84-L90)
uses a Cast player. Its [stream URI builder](https://github.com/CappielloAntonio/tempo/blob/9cf62c8c0c8d90e26be971570c797836dcf0d575/app/src/main/java/com/cappielloantonio/tempo/util/MusicUtil.java#L28-L60)
includes Subsonic authentication. Reborn's [Subsonic client](../../crates/reborn-platform/src/subsonic.rs)
also uses a reusable username, salt and token. Keep these on the Y2.

### Other clients

| Client | How the audio reaches the receiver |
| --- | --- |
| [DSub](https://github.com/daneren2005/Subsonic/blob/449a6dc69180701cf14889c4f156d259488cc98d/app/src/main/java/github/daneren2005/dsub/service/RemoteController.java#L127-L176) | Chooses between serving a file, handing off the server URL and relaying the stream. The [Cast controller](https://github.com/daneren2005/Subsonic/blob/449a6dc69180701cf14889c4f156d259488cc98d/app/src/google/java/github/daneren2005/dsub/service/ChromeCastController.java#L287-L333) also routes cover art. |
| [Sublime Music](https://github.com/sublime-music/sublime-music/blob/96c9a4448b4aec4ab6fc9f9f0f6a45c74ef7575d/sublime_music/players/chromecast.py#L248-L287) | Serves local files under a random URL and passes remote URLs through. Its [Subsonic adapter](https://github.com/sublime-music/sublime-music/blob/96c9a4448b4aec4ab6fc9f9f0f6a45c74ef7575d/sublime_music/adapters/subsonic/adapter.py#L623-L634) adds authentication to audio and artwork URLs. |
| [Linthra](https://github.com/TheZupZup/Linthra/blob/e4ffc2583e01b53d5a36e3dcf4703fa3ac86e1b4/docs/features/cast.md#L192-L223) | Designs a local relay with per-item URLs and byte ranges. [Casting is disabled in this snapshot](https://github.com/TheZupZup/Linthra/blob/e4ffc2583e01b53d5a36e3dcf4703fa3ac86e1b4/lib/core/services/cast/cast_containment.dart#L44). Treat this as design evidence only. |
| [Music Assistant](https://github.com/music-assistant/server/blob/dd04057ff91fbfa138bbf52853fe99013a82f65e/music_assistant/providers/opensubsonic/sonic_provider.py#L921-L936) | Resolves Subsonic audio on a separate server. Its [Chromecast player](https://github.com/music-assistant/server/blob/dd04057ff91fbfa138bbf52853fe99013a82f65e/music_assistant/providers/chromecast/player.py#L327-L334) loads a URL and its [AirPlay player](https://github.com/music-assistant/server/blob/dd04057ff91fbfa138bbf52853fe99013a82f65e/music_assistant/providers/airplay/player.py#L868-L920) feeds PCM to a stream session. |
| Feishin Connect | A separate backend supplies an [MP3 stream to Chromecast](https://github.com/mihaitom/feishin-connect/blob/8af47734791c30d9486131cc20a000d9b165d4d4/connect/delivery/chromecast.py#L113-L119) and uses [pyatv audio streaming for AirPlay](https://github.com/mihaitom/feishin-connect/blob/8af47734791c30d9486131cc20a000d9b165d4d4/connect/delivery/airplay.py#L136-L166). |

### Navidrome public links on Chromecast

The [Subsonic routes](https://github.com/navidrome/navidrome/blob/71d97910e6bd395e89ecc0034fa9e85e148e1a4f/server/subsonic/api.go#L102-L218)
require account authentication even for `getTranscodeStream`. The transcode
decision token alone cannot authorize a TV. A different route exists on
Navidrome servers with sharing enabled. The experimental option is off by default. While casting a Navidrome song,
open Quick Menu > Cast, hold Select on the receiver and choose Public song links. Select twice within ten seconds.
This authorizes the current cast session to create anonymous links for
eligible songs, including the queued next song. Anyone with a link can
listen. The server may keep a record of shares. Stopping the session,
changing account or changing networks clears consent.

The Y2 only tries this on HTTPS Navidrome servers without custom headers,
for uncached original streams under 55 minutes. It requests one hour of
validity. The receiver initially requests a protected Y2 URL. On success the
Y2 redirects it to the signed URL. “Song redirect” reports the redirect,
not proof that the receiver decoded the audio. A rejected share falls back
to relaying. A receiver error after redirect disables sharing and reloads
through the Y2. Revocation is best effort. Power loss, lost replies or loss
of connectivity can leave a link accessible until server expiry.

The following server assumptions still need a live-device check.

1. Require explicit opt-in. Anyone with the public link can access the
   shared audio while valid. Create a [single-track share](https://github.com/navidrome/navidrome/blob/71d97910e6bd395e89ecc0034fa9e85e148e1a4f/server/subsonic/sharing.go#L54-L81)
   with a short explicit expiry and downloads disabled. Verify the returned
   expiry. Never rely on the server default.
2. Fetch [the share's M3U](https://github.com/navidrome/navidrome/blob/71d97910e6bd395e89ecc0034fa9e85e148e1a4f/server/public/handle_shares.go#L46-L62)
   at `/share/{id}/m3u` under the configured base path. Validate the expected
   server and single [signed stream URL](https://github.com/navidrome/navidrome/blob/71d97910e6bd395e89ecc0034fa9e85e148e1a4f/server/public/handle_shares.go#L91-L123)
   before handing that URL to Chromecast. Keep cover art on the existing
   Y2 artwork route. Avoid logging or persisting either URL.
3. Reuse the same URL through seeks and reconnects. Limit shares to the
   current and queued next tracks. Delete only shares created for this
   cast when retired or stopped. [Navidrome checks the share and expiry](https://github.com/navidrome/navidrome/blob/71d97910e6bd395e89ecc0034fa9e85e148e1a4f/server/public/handle_streams.go#L21-L63)
   on new requests. Test expiry during pause, cleanup after power loss,
   range support and repeated skips before shipping.

[Symfonium](https://docs.symfonium.app/faq/casting-issues-with-chromecast/)
documents a useful fallback for receivers that cannot reach the server.
Use the [existing relay](../../app/reborn/src/cast_play.rs) for custom headers,
incompatible formats, missing sessions or unreachable servers. Prefer a
cached file when serving locally. If a direct load fails, retry once via
the relay on the same receiver at the last confirmed position. Preserve
pause state and avoid retrying a user stop or another sender's takeover.

## AirPlay

[AudioBooth](https://github.com/AudioBooth/AudioBooth/blob/9704741f0c698b485665b31c9c8a316e04119010/AudioBooth/AudioBooth/Services/AudioSession.swift#L10-L23)
requests long-form audio when it can. [Amperfy](https://github.com/BLeeEZ/amperfy/blob/dd74c681e812caa73802b6092f4b786b1bb38b3c/AmperfyKit/Player/AudioSessionHandler.swift#L121)
uses Apple's audio session too. These clients leave the transport to iOS.
[Apple describes extended buffering](https://developer.apple.com/documentation/avfaudio/playing-custom-audio-with-your-own-player).
This gives no guarantee that a speaker fetches the original server URL.
[pyatv](https://pyatv.dev/development/stream/) separates URL playback from
real-time audio. Keep real-time audio as the default on Linux. Test URL
playback separately on video-capable receivers before enabling it.

## Quick Menu > Cast

The Y2 groups one Chromecast and one AirPlay service found at the same IPv4
address. Identical display names alone never identify a TV. A tap keeps the
selected protocol or prefers the last protocol that played successfully for
that pair. Chromecast is the initial choice. Hold Select on a receiver to
see its address, stream route and individual protocols. Selecting another
protocol changes the output. Select This Player to disconnect.

For AirPlay testing, select AirPlay on an idle TV, pair if prompted, then
hold Select on the TV and expand Audio tests. Each test serves six seconds
of silence. A pass requires a media request and advancing TV playback.
It can interrupt other content. Leaving Cast cancels a running test.
M4A and M4B use the same short AAC recording with different URL extensions.
These tests cannot establish support for every codec, chapter or seek.

AirPlay audio modes apply on the next load and persist per receiver.

- Real-time is the default and keeps the Y2 audio pipeline.
- Automatic tries URL playback for formats that passed on that TV.
- Direct tries supported URL formats even without a test. The TV controls
  volume. EQ and artwork may differ. Radio and variable-speed books stay
  real-time. If startup or a seek fails the Y2 attempts real-time playback
  and suppresses further attempts for that format until a retest, mode
  change or network change.

URL playback may still use a Y2 file or relay. A direct book uses the
Audiobookshelf session. Song redirects require separate confirmation.
Public link consent and failure suppression are temporary. For a Chromecast
book that fell back to relay, hold Select on the receiver and choose
Retry direct book.

## Device checks

1. Confirm the receiver's address in server access logs without recording
   the session URL. Check Y2 traffic during a long transfer as well.
2. Resume mid-chapter in an M4B, skip 30 seconds, seek while paused, cross
   a file boundary and verify the saved position from another client.
3. Test a server restart, unreachable hostname, custom headers and a
   switch from book to Plex and back. Check for duplicate playback and
   stale queued URLs.
4. On the LG TV check audio-only URL playback, title, artwork, pause,
   seek and fallback. Retest a speaker using real-time audio.
5. Compare screen-off drain with the [battery procedure](Y2-CAST-WIFI.md#screen-off-battery-use).
