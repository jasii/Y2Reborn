# AirPlay sender guide

Reviewed against jasii.35 with the pending sender changes. This is a maintenance guide based on source, simulated receivers and field reports. It cannot establish compatibility with a particular firmware. The [earlier investigation](#earlier-investigation) preserves the original findings.

## Where to start

| Symptom | First check | What to record |
| --- | --- | --- |
| Audio works, movies disconnect | Check the video route and whether the TV fetched the URL | Model, firmware, queue or /play, first status and media server response |
| Immich says photos are unsupported immediately | Check discovery and the selected endpoint | AirPlay model, features and RAOP ft |
| TV accepts a photo but stays blank | Distinguish JPEG acceptance from a video fallback | PUT status, local MP4 range requests, first active status |
| SET_PARAMETER refused | Identify the parameter before changing pairing | Volume, progress, artwork or metadata, status and actual TV volume |
| Video stops after about 25 seconds | Check feedback and terminal notifications | Elapsed wall time, last advancing position, screen state and TV behavior |

A saved resume position on the Y2 cannot prove playback reached the TV. Keep PINs, pairing records, signed URLs, query strings and personal media out of reports.

## Discovery and capability decisions

[Discovery](../../crates/reborn-platform/src/cast_discovery.rs) reads hexadecimal feature words low first. Keep AirPlay and RAOP endpoint roles distinct even when the menu groups them with Chromecast. Check the actual advertised ports. Pairing, remote video control and accepting a JPEG are separate capabilities.

| Bit | Interpretation used for troubleshooting |
| --- | --- |
| 0, 49 | Legacy video and newer video control respectively |
| 1, 13 | Photo display and photo caching respectively |
| 4, 7, 9 | HLS, mirroring and audio respectively |
| 38, 48 | Authentication hints used in paired route selection |

See the [observed flag map](https://openairplay.github.io/airplay-spec/features.html) and [paired video examples](https://github.com/postlund/pyatv/pull/2941). A [tvOS 26.3 AppleTV14,1 capture](https://github.com/postlund/pyatv/issues/2837) reports `0x4A7FDFD5,0x3C177FDE`. It sets bits 0 and 49 and clears both photo bits. This is a regression fixture. The sender reads `features` and `ft`. A receiver offering only extended `fex` data needs separate investigation.

## Audio

[Real-time audio](../../crates/reborn-platform/src/raop/stream.rs) sends packets from the Y2. Check timing, resend handling and track metadata independently. [Paired setup](../../crates/reborn-platform/src/raop/airplay2/session.rs) handles the encrypted session. Compare [pyatv](https://github.com/postlund/pyatv/blob/master/pyatv/protocols/raop/protocols/airplayv2.py) and [OwnTone](https://github.com/owntone/owntone-server/blob/master/src/outputs/airplay.c).

A [Samsung Q70 report](https://github.com/postlund/pyatv/issues/2660) describes volume taking effect despite a 500 reply. The reported Q6 needs its own test. Keep remote volume on that ambiguous initial response. For explicit unsupported volume responses (405, 451, 501), apply gain locally to outgoing audio. Never turn an authentication, busy or transport failure into success. Test at low TV volume, including mute and unmute.

[URL audio](../../app/reborn/src/airplay_audio.rs) lets eligible receivers fetch media, avoiding continuous decoding and transmission by the Y2. See [source and credential rules](AUDIO-CAST-ROUTING.md). Position must advance near the requested start. Acknowledge seeks against the current command serial. Poll at 350 ms during confirmation, 1 s while playing and 2 s while paused. Four consecutive status errors end the attempt even when paused. A ten-second progress guard applies during startup, pending commands and playback. Suppress unchanged position events. Receiver failure must never advance the queue as a completed track.

## Movies

The [worker](../../app/reborn/src/video_cast/airplay.rs) owns one presentation per session. Epochs isolate late commands and replies. [Status monitoring](../../app/reborn/src/video_cast/monitor.rs) and [seek tracking](../../app/reborn/src/video_cast/seeking.rs) belong to a movie. [Platform control](../../crates/reborn-platform/src/airplay_video.rs) owns transport and reply parsing.

- AirPlay 1 uses HTTP /play with fractional start position. Paired /play uses a binary plist with seconds. See the [historical protocol notes](https://nto.github.io/AirPlay.html).
- A v2-only receiver such as the [reported LG OLED](https://github.com/postlund/pyatv/pull/2941) always uses the [remote queue](../../crates/reborn-platform/src/airplay_video/remote.rs). SETUP negotiates stream type 130. Use the returned stream ID for /command, insert the item, set end behavior, control rate and seek, and monitor events. Preserve the distinction between HLS and file URLs.
- A dual-route Apple TV defaults to the queue. Learn a route from playback evidence. A [successful /play can still yield status 403 or 500](https://github.com/postlund/pyatv/issues/2906). Only an eligible unconfirmed Apple TV start may switch once on those numeric replies or sustained empty startup. A socket error, 401, active playback, user transport command or replacement movie must never trigger that replay.
- Queue status polls send feedback. A separate eight-second heartbeat covers delayed UI polling. Bound loading and lost contact separately. [tvOS field results](https://github.com/postlund/pyatv/pull/2846) vary by release. Longer playback needs a physical test even after startup succeeds.

## Immich stills

See the [Apple TV photo sender comparison](AIRPLAY-PHOTOS.md) for the reported five-minute player bar, measured transfer size and Apple TV mirroring implementation.

[Apple documents sharing photos](https://support.apple.com/guide/iphone/wirelessly-stream-videos-photos-apple-tv-4k-iphd29858fd3/ios) without promising the [legacy JPEG endpoint](https://openairplay.github.io/airplay-spec/photos/http_requests.html). [Luch](https://github.com/Luch-stream/luch-linux/blob/main/docs/airplay.md#videos-and-photos-by-link) also describes mirroring a still. The Y2 can use still mirroring on Apple TV and retains its movie player for compatibility.

1. In Automatic, try JPEG first except on a paired Apple TV advertising screen support without legacy photo flags or prior JPEG success. For paired PUT /photo, retry 404, 405 or 501 with RTSP framing. Explicit refusal including 413 or 415 permits a fallback. Preserve authentication and transport errors.
2. For Apple TV with screen capability, try one persistent type 110 session when JPEG is skipped or explicitly declined. Send only the selected image, then small heartbeats. See the [screen implementation](../../crates/reborn-platform/src/raop/airplay2/session/mirror.rs). Other receivers skip this step in Automatic. Hold Select in Cast to change [Photo Casting](AIRPLAY-PHOTOS.md#choosing-a-photo-route) per receiver.
3. [Encode one still](../../app/reborn/src/video_cast/still.rs) as a five-minute, one-frame-per-second silent MP4. One H.264 I_PCM picture is followed by tiny skipped frames. Write directly into the MP4 buffer and drop decoded pixels before publication. This trades a large first frame for low encoder cost. Check decoder limits on hardware.
4. [Slide management](../../app/reborn/src/video_cast/slides.rs) reuses the local HTTP listener for consecutive fallback slides, restricts access by receiver IP and rotates the random path. Range requests must work. A guest network can prevent reverse connections. This local link uses HTTP. Treat the path as sensitive.
5. Confirm active playback before acknowledging a fallback slide. Poll twice at 600 ms, then every three seconds until active, then every eight seconds. Stop after seven waiting responses or four consecutive misses. A single MP4 fallback slide expires after five minutes. Native JPEG gets a request acknowledgement only.

## Verification before claiming hardware support

Run `cargo test -p reborn-platform airplay` and `cargo test -p reborn video_cast` plus the workspace checks. Decode portrait and landscape MP4 samples to the end with FFmpeg. These checks cannot verify visible output, speaker levels or battery life.

| Receiver | Exercise | Success criteria |
| --- | --- | --- |
| LG webOS | Music → Plex → second movie → audiobook | Correct route, title, cover, sound and advancing position. No late stop |
| Apple TV | Plex and Jellyfin from zero and resume, seek both ways, sleep screen for two minutes | TV fetches each URL, advances past 30 seconds, seeks once and stays connected |
| Apple TV | Two portrait and landscape Immich photos, then video | Correct image, retired path inaccessible to new requests, no lingering listener after stop |
| Samsung Q6 | Start quietly, mute, unmute, change tracks | No startup abort on volume 500, no double attenuation or unexpected loudness |
| AirPlay 1 and audio-only speaker | Legacy playback, pause and remove Wi-Fi | No unsupported photo probe on speaker, bounded disconnect, offline playback usable |

Compare [screen-off Wi-Fi behavior](Y2-CAST-WIFI.md) under identical network and output conditions. Measure battery drain and bytes sent over equal intervals for real-time audio, direct URL, video and photos. Reduced polls and copies are implementation changes. Energy savings remain unmeasured.

## Earlier investigation

Reviewed 2026-12-15 against main bc16af10 (jasii.27) and the pending audio metadata
and video v2 changes. This is a source and test review. No receiver capture or LG
firmware version was available. The references describe observed implementations,
not an Apple certification test.

## Why the first review missed the failures

The [player checklist](PLAYER-PATHS.md) and [network review](Y2-CAST-WIFI.md)
exercise recovery, position and handoffs. The paired video test in bc16af10 expects
POST /play to work. The encrypted music test checks volume and decoded packets.
Neither requires a receiver display to change. Discovery recognized video v2 in
1334dc9d but playback still used /play. An encrypted connection and the choice of
video command protocol are separate decisions. A device playing audio also says
nothing about whether the sender supplied artwork.

The reported 404 is consistent with [pyatv's LG webOS investigation](https://github.com/postlund/pyatv/pull/2941).
Without a stage or trace we cannot identify the failing request on this TV.
The audio omission is confirmed directly in the released sender.

## Coverage at the start of the review

| Path | Pending checkout | Evidence and limits |
| --- | --- | --- |
| Discovery | Combines two 32-bit feature words correctly, including a short low word. Video filtering includes bit 49. | Compare [pyatv's flag parsing fix](https://github.com/postlund/pyatv/pull/2942). Filtering and selecting the connection still use different flags. |
| Audio | Legacy RAOP and paired audio share PCM, ALAC, progress and metadata. Audio can retry NTP setup with PTP. | The new encrypted test calls the stream directly. It never loads a real Navidrome track or Audiobookshelf chapter through the app. |
| Display | Sends title, artist, album and PNG with RTP timing. Coalesces changes and accepts late covers that match the queue entry. | The field layout agrees with [pyatv RTSP](https://github.com/postlund/pyatv/blob/master/pyatv/support/rtsp.py). [OwnTone](https://github.com/owntone/owntone-server/blob/master/src/outputs/airplay.c) also handles artwork and RTP timing. Acceptance and rendering are unverified. |
| Legacy video | Plain HTTP uses a fractional start. Paired /play uses seconds. Both poll /playback-info. | Compare the [legacy protocol notes](https://nto.github.io/AirPlay.html) and [pyatv paired sender](https://github.com/postlund/pyatv/blob/master/pyatv/protocols/raop/protocols/airplayv2.py). |
| Video v2 | Uses type 130, nested binary plists, queue insertion, rate, seek and status. Selected for v2-only /info or a 404, 405 or 501 from paired /play. | Matches the [LG report](https://github.com/postlund/pyatv/pull/2941). A new connection is used for replacement. A missed status retries on the original connection. A broken connection cannot be reattached by this path. |
| Plex and Jellyfin | Both prepare HLS URLs. The TV fetches the playlist and segments directly. | A successful command does not establish TV reachability, authentication, TLS trust or codec support. Test the first frame and actual position changes. |
| Photos | PUT /photo is separate from video. | No v2 video test exercises photo support or a new photo PIN challenge. |

## Original findings in priority order

1. **A completed episode can look like lost control.** In
   crates/reborn-platform/src/airplay_video.rs, playback_info sends feedback.
   In airplay_video/remote.rs, poll sends another command before reading pending
   events. In raop/rtsp.rs, exchange refuses a closed event channel, and the
   12-entry queue silently drops new events when full. A queued itemPlayedToEnd
   can therefore be stranded or dropped. Legacy parse_playback_info always sets
   ended to false. After normal playback, repeated inactive legacy polls can end
   as lost control in app/reborn/src/video_cast.rs. Exercise completion followed
   immediately by disconnect, event bursts, interruption and user stop. Only a
   confirmed finish should mark watched or advance, exactly once.
2. **Discovery can route a video v2 receiver down the wrong path.** In
   cast_discovery.rs, can_show_video recognizes bit 49 but airplay2 uses only
   bits 38 and 48. With bit 49 alone, video takes the plain HTTP path and never
   reaches the new fallback. In video_cast.rs, Play forwards an endpoint and
   mode but no TXT features or device ID. Remote::start requires deviceID from
   /info. Test a v2-only TXT record, incomplete /info and dual-mode receivers.
   Keep audio selection separate. This edge case is not established for the
   reported LG.
3. **A v2 session can start without a usable status channel.** In
   raop/airplay2/session.rs, start_session allows absent eventPort, but v2 status
   depends on events. VideoControl::begin only attempts NTP. Test no event port,
   an explicitly refused timing mode and paired v2 playback. Report the failing
   stage before queue insertion where possible.
4. **Optional display traffic can affect audio.** The sender ignores md, unlike
   [pyatv's parser](https://github.com/postlund/pyatv/blob/master/pyatv/protocols/raop/parsers.py)
   and [stream client](https://github.com/postlund/pyatv/blob/master/pyatv/protocols/raop/stream_client.py).
   raop/metadata.rs ignores refusal status while raop/stream.rs treats transport
   errors on the shared control connection as stream failures. Honor explicit
   text-only, artwork and progress subsets. Distinguish missing capabilities
   from an explicit refusal. Test a declined cover followed by uninterrupted
   audio and a working volume change. A timed-out shared socket cannot simply
   be assumed synchronized.
5. **The v2 fake predicts the first reply.** In raop/airplay2/fake_accessory_tests.rs,
   require_event sends playbackInfo with ID 1 during RECORD, before stream setup
   or the poll. The default handler accepts unknown requests. The test checks
   some emitted fields but cannot establish request-dependent status, a second
   poll or a completed seek. Make the fake validate the stream ID, item UUID,
   kind and message ID and respond on the encrypted event channel only after
   receiving each command. Reject unrecognized commands. Include an independently
   encoded fixture and a saved-PIN session.

## Changes following the review

1. The event reader records the first terminal notification before acknowledging
   it, separately from the bounded status queue. Video v2 checks that result on
   both sides of a poll. An explicit natural end advances the queue. An interruption
   stops playback. For legacy video, two successful empty dictionaries after
   active playback close the player without marking watched. An empty dictionary
   during initial buffering or a pending seek is insufficient.
2. Discovery uses bit 49 for video independently of audio. The worker carries
   the advertised features and normalized device ID through the PIN flow as
   fallbacks for incomplete /info. PIN validation uses the video endpoint.
   The cast_scan example prints those details alongside the audio address.
3. Video retries a timing refusal on a freshly authenticated PTP connection
   before sending the URL. The PTP master requires local UDP ports 319 and 320.
   The type 130 path checks the event channel before sending the queue item.
4. The sender respects explicit md lists for text, artwork and progress, tries
   all three when the list is absent and suppresses a refused metadata type for
   the session. Transport errors still retire the shared connection.
5. The encrypted fake now checks stream and item identities, request sequence,
   command types and seek times. It replies with its current state only when
   polled. Tests cover a stored PIN with sparse /info, a rejected cover followed
   by volume and audio, a text-only receiver, a second poll after seek, a full
   queue followed by immediate disconnect and an independently encoded event.

## Follow-up after the Chromecast review

The initial run passed 143 existing tests. Eight new checks failed on the
pre-fix tree. They now live alongside the code. Run the expanded set with
`cargo test -p reborn-platform -p reborn -- airplay raop:: video_cast::`.
The checks use a loopback HTTP server, injected binary plist events, the
encrypted fake accessory, and the metadata coalescer. The cases below
describe the failures before the follow-up fixes.

| Priority | Reproduction | Original impact and recommended change |
| --- | --- | --- |
| High | `review_ap_other_movie` establishes a paused 600 s film, then returns a 1,800 s film at 333 s over the healthy connection. | [The worker](../../app/reborn/src/video_cast/monitor.rs) accepts 333 s and replaces the expected duration. Subsequent reports can update the original Plex or Jellyfin item. Quarantine incompatible status even outside recovery. Verify identity when available, confirm persistent disagreement before detaching and never stop the new owner. Duration alone cannot identify a movie. |
| High | `other_item_status` and `other_item_end` supply another item's UUID in a matching response and an end notification. Both are accepted. | [Remote events](../../crates/reborn-platform/src/airplay_video/remote.rs) and the [early terminal latch](../../crates/reborn-platform/src/raop/rtsp.rs) need the same identity filter before they can change progress or advance. Keep handling receivers that omit identity. Check actual field placement on hardware. |
| High | `review_ap_missing_clock` and `review_ap_missing_rate` remove one field after a pause at 90 s. The player publishes zero or playing. `review_ap_loading` supplies false readiness and positive duration, which the player treats as playing. | [Legacy status](../../crates/reborn-platform/src/airplay_video.rs#L416) should retain absent fields as unknown. Preserve confirmed position and intent for the same item, accept explicit zero, and avoid reporting playback or retrying a seek on duration alone. |
| High | `review_ap_flush_refused` returns RTSP 455 after encrypted audio packets and pause. The stream still reports healthy. | [Shared audio control](../../crates/reborn-platform/src/raop/stream.rs) discards the status. Track rejection separately from timeout. Recover at the last audible position when a flush fails. Test a delayed reply behind artwork too. The 100 ms wait alone does not establish failure. |
| Medium | `review_ap_corrected_art` replaces one RGBA image with another under unchanged tags and queue ID. No update is queued. | [Metadata](../../crates/reborn-platform/src/raop/metadata.rs) compares presence only. Include an artwork generation or revision. Avoid hashing full images on every UI tick. This concerns replacement, not first arrival. |

### Follow-up fixes and limits

- The [video monitor](../../app/reborn/src/video_cast/monitor.rs) checks
  duration on healthy and recovering sessions. It withholds mismatched progress
  and commands, allows a matching poll to clear suspicion, and detaches on a
  second mismatch. Same-duration films without IDs remain indistinguishable.
  Both the terminal latch and v2 status parser reject contradictory item UUIDs.
- A legacy status with no clock or rate retains confirmed values. Explicit zero
  is valid. Loading and duration-only replies do not establish playback.
  The sender waits for two stale samples before resending a seek once and
  suppresses resends on a matching v2 seek acknowledgement.
- After four failed video polls the Y2 offers Play to resume from the last
  confirmed position. Play initiates a new connection using the selected
  receiver and previous media URL. Expired URLs may require reopening the
  video. No URL is replayed automatically on a broken type 130 socket.
- A rejected FLUSH retires the audio stream under the bounded restart budget.
  The 100 ms audio-thread wait alone does not trigger a restart. A paused
  seek updates progress, and a new artwork revision can replace an existing
  cover without hashing the image on every UI tick.
- The LG path selects a type 130 stream for video v2 alone and can fall back
  after explicit unsupported /play responses. The command sequence matches
  [the webOS report and follow-up tests](https://github.com/postlund/pyatv/pull/2941).
  The original Y2 404 lacks a request stage. TV playback and rendering still
  require a device test.

## Device acceptance checks

- Record TV model, firmware, negotiated audio path, video endpoint type, failing
  stage and numeric status. Omit media URLs, tokens, PINs and pairing material.
- Play Navidrome A then B, switch to a downloaded book, cross a chapter and seek
  while paused. Check text, matching artwork, stale cover removal, time and sound.
- Start Plex and Jellyfin separately at zero and at a saved offset. Confirm first
  frame, advancing clock, pause, two quick skips, resume and next episode.
- Repeat music to video to second video to music. Test natural end, manual stop,
  another sender taking over, screen off and a brief network interruption.
- Repeat on a legacy receiver. Record unsupported features separately from
  failures. A passing simulated receiver is only evidence for the cases it checks.
