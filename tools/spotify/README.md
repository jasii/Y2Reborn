# Spotify on the Y2

Adapted from [daavid-codes/Y2Reborn](https://github.com/daavid-codes/Y2Reborn/commit/3b44c147)
and its [previews](https://github.com/daavid-codes/Y2Reborn/commit/b728c3ce).
The original integration draws on [PiPod-OS](https://github.com/daavid-codes/PiPod-OS).

| Part | PiPod-OS | Y2Reborn |
| --- | --- | --- |
| Sign-in | Device Authorization Grant, QR code (`spotify_streaming_auth-pipod.c`) | The same, in Rust (`crates/reborn-platform/src/spotify.rs`), QR drawn by `reborn-ui` |
| Playback | `spotifyd` writes to ALSA itself | `spotifyd` writes PCM into a FIFO; Reborn decodes it as a streamed WAV, so the equalizer, volume, Bluetooth and the jack apply |
| Control | `busctl --user` (session bus) | the `dbus` crate on the **system** bus |
| spotifyd's life | a `systemd --user` unit | a child of Reborn, started when Spotify is first used |
| Library | `pipod-spotify-metadata` | the same helper, renamed `reborn-spotify-metadata` (`tools/spotify-metadata`) |

## Building the firmware

Use matching Y2Linux and Y2Reborn checkouts. Y2Linux's production build runs
`tools/production/spotify.py` after Buildroot prepares the Reborn SDK. It checks
the pinned spotifyd archive, applies both patches from Y2Linux's
`tools/production/spotifyd` directory (also home to the D-Bus policy),
fetches both locked Cargo dependency sets and cross-compiles offline. A first
build needs network access to GitHub and crates.io. Reborn's own Cargo workspace
continues to use its vendored dependencies.

The production post-build script copies the binaries, the root-only system
D-Bus rules and license notices from `spotify-root/usr`. Older players skip
this step and stale files are removed. Updating only the Reborn executable on
an older system leaves Spotify hidden. No credentials belong in an image.

## Sign in from Web Setup

1. Connect the player to Wi-Fi and open **Settings → Web Setup**. Start the server,
   open its address on your phone or computer and enter the six-digit Y2 PIN.
2. Expand **Spotify** and choose **Sign in with Spotify**. Follow **Open Spotify**
   and enter the Spotify pairing code if prompted. Keep Web Setup running on the
   Y2 until the badge changes to **Signed in**.
3. Choose **Test Connection** to have the Y2 request your playlists. This checks
   library access without starting playback. Play a song to check audio output.

You can also sign in directly from **Home → Spotify**. Both methods use the same
saved account. If the Y2 is still synchronizing its clock, leave sign-in open.
It continues automatically when the clock is ready, for up to 90 seconds.
You can cancel the wait. To switch accounts on the player, choose
**Spotify → Account → Disconnect**, confirm, then sign in
again. Spotify requires Premium, Wi-Fi and the Spotify helpers in Y2Linux.
Playback is streaming-only.

## Using the center button

Tap Select to play a song or open a collection. Hold Select for actions on
the highlighted item. You can keep listening while editing a different song.

- **Song or Now Playing** — Like Song, Add to Playlist, and links to the
  album and artist when the Y2 has their IDs. If the Y2 knows the song is
  liked, it offers Remove from Liked Songs.
- **Album** — Play All, Open Album, save or remove the album, and go to
  the artist when available.
- **Playlist** — Play All or Open Playlist.
- **Artist** — open the artist page to follow or unfollow them.
- **Playback** — hold Select on another song for Add to Queue. Hold Select
  in Now Playing for Toggle Shuffle. Start Spotify on the Y2 first.

Choose **Spotify → Search** to type a query or use the microphone. From
global search, choose **Search Spotify Online** to go beyond loaded lists.
The Albums and Artists lists support fast letter jumps. Large lists load
more as you scroll. If Wi-Fi drops, the player keeps the current page
visible and refreshes when the connection returns.

Edits go to your Spotify account. If an addition times out, check the
playlist before trying again. The Y2 does not automatically repeat an
addition because that could add the song twice.

See the [Spotify UX review](../../docs/review/SPOTIFY-UX.md) for remaining
limitations and device checks.

## On the player

- **State:** `/data/reborn/state/spotify/` (0700): `account.json` (refresh
  and access tokens, 0600), `cache/` (spotifyd's reusable credentials; `no_audio_cache`, so
  no music is stored), `spotifyd.conf` (written by Reborn each start) and the FIFO
  `audio.pcm`. Disconnect removes all of it.
- **spotifyd's configuration:** `backend = "pipe"` into the FIFO, 320 kbit/s,
  `volume_controller = "none"` (Reborn's volume applies), `use_mpris` on the
  system bus, `disable_discovery` (no Zeroconf; the player is still a Spotify
  Connect device of the signed-in account, so the phone app can control it).
- **Sound path:** spotifyd → FIFO → `spotify-pump` thread → a pipe that starts
  with a WAV header (sizes unknown) → `reborn_media::Decoder::open_stream`. With
  no decoder attached the pump stops reading, so spotifyd waits instead of
  racing through the song. A new song chosen on the player drops what was still
  buffered from the one before.
- **Following spotifyd:** about once a second the control thread reads
  `PlaybackStatus`, `Position` and `Metadata`; Now Playing shows the song, its
  length, position and cover (fetched like a station logo). Pausing or skipping
  from the phone is followed after it has lasted two seconds.
- **Logs:** subsystem `spotify` (sign-in, spotifyd starting, stopping and
  refusing commands). No token is ever logged.

## Licences

Y2Linux's `0001-add-playcontexttrack-dbus-method.patch` changes spotifyd's source and is
under spotifyd's licence (GPL-3.0); spotifyd runs as its own program, not linked
into Reborn. housecat (`tools/spotify-metadata/vendor/housecat`) is MIT.

## Casting

Pick a receiver in Quick Menu → Cast before or during playback. Keep the Y2 on
Wi-Fi. Spotifyd remains the Spotify Connect player and owns the queue, current
song and playhead. Neither route needs the Spotify app on the receiver.

- **AirPlay 1 and 2** use Reborn's real-time audio output. Song changes update
  the title, artist, album, artwork and progress where the receiver supports them.
- **Chromecast** requests a live WAV stream from the Y2 (44.1 kHz, 16-bit
  stereo, about 1.41 Mbit/s before overhead). The server checks the session URL
  and receiver address. Only a GET attaches an audio reader. The stream stays
  live across automatic track changes, so the TV may retain the initial title.
  Seek and skip on the Y2. A receiver seek bar cannot address a live stream.

The Y2 remains active as an audio source with its display off. Battery use
will differ from handing a direct media URL to a TV. Spotifyd's online cache
does not implement Spotify Premium offline downloads.

## Device checks

Use a Spotify Premium account and Wi-Fi. Open Home → Spotify, approve the code
on a phone, then select a track. Global text and voice searches include matching
items on previously loaded Spotify pages while connected.

Confirm that spotifyd registers `rs.spotifyd.instance<pid>` on the system bus,
the sign-in creates `cache/oauth/credentials.json`, the helper lists playlists
and the selected track starts in context. Check
pause, resume, seeking, Next, headphones, sleep timer, switching to local music,
reboot and Disconnect. Confirm that no account remains after Disconnect.

### Receiver test checklist

Run once per receiver. Check Chromecast, an AirPlay TV and an Apple TV separately.

- [ ] Start a song locally. Select the receiver and check for continuous audio.
- [ ] Select another song from a playlist. Check the opening notes and verify
      that the Y2 clock follows the new track.
- [ ] Pause and resume with the Y2 and receiver. Seek forward and back on the Y2.
- [ ] Let a song advance automatically with the screen off. Check audio and
      the next song's position. On AirPlay check the title and artwork.
- [ ] Switch to Navidrome, then Plex, then Spotify. Check for overlapping sound.
- [ ] Disconnect the receiver during playback. Check that playback pauses and
      that Play resumes on the intended output.
- [ ] Sign out while paused. Check that the old receiver can no longer read audio.
