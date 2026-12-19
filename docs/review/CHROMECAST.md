# Chromecast sender review

See the [follow-up continuity and photo review](CHROMECAST-CONTINUITY.md) for the current findings.

15 December 2026 · main bc16af10 (jasii.27) · Default Media Receiver

The review used the committed tree in WSL, isolated from the pending AirPlay
changes. All 98 existing platform tests selected by chromecast::, cast_http::,
cast_formats:: and cast_discovery:: passed. Eight additional behavior checks
failed both together and serially against the TLS fake. These are synthetic
receiver sequences. There was no physical receiver, Plex/Jellyfin server or
Google TV Streamer trace in this run.

## Follow-up implementation

The findings below describe the baseline. The eight reproductions now live in
[the TLS receiver tests](../../crates/reborn-platform/src/chromecast/fake_receiver_tests.rs).
Run them from the current tree with
`cargo test -p reborn-platform --lib -- audit_ --test-threads=1`.

- **Playback.** The worker tracks play intent, reported rate, seek permissions
  and position separately. It waits through extended loading, checks the seek
  clock, and can reload once on a rejection. The Y2 sends book speed changes
  without reloading. Cancellation and repeated empty statuses stop playback
  without marking the movie watched. A missing clock preserves the position.
- **Ownership and recovery.** A changed item with missing content triggers a
  status query. Unrelated media ends local control. Queue changes wait for
  correlated replies. A rejected or timed-out edit can rebuild the queue at
  the current position. Reconnect checks the running app, media session and
  content before reconciling an outstanding edit. Rebuilding can briefly
  interrupt audio. The fake covers a lost insert reply during paused playback.
- **Relay and metadata.** Successful range probes live with their resource.
  Bounded retries repeat the same byte interval and reject changed lengths.
  Failed seeks cannot fall back to a full stream. The fake reads a byte range
  of generated audio and PNG artwork over loopback before accepting playback.
  Local and Audiobookshelf artwork is prepared on a relay thread. Book chapter
  changes use [queue item updates](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.messages.QueueUpdateRequestData).
  Receivers may ignore these. Live HLS stations use music metadata. Explicit
  TS hints still require a matching container declaration in the URL.
- **Authentication.** [Device authentication](../../crates/reborn-platform/src/chromecast/auth.rs)
  requires an RSA/SHA-256 signature over a fresh nonce and the TLS certificate,
  with a chain to Google's Cast or Eureka root. This runs before sending
  media URLs on both connect and rejoin. The Y2 clock must be correct. Older
  SHA-1-only or unofficial receivers can fail authentication. The optional
  Cast revocation bundle is not checked. Authentication establishes a trusted
  Cast credential and does not bind the advertised friendly name to that key.

The fake does not decode audio, render artwork, access a real Plex or Jellyfin
HLS playlist, or prove compatibility with production receiver certificates.
Plex and Jellyfin URLs still go directly to the authenticated receiver and
may include a temporary Plex token or the Jellyfin account token. Use a
trusted destination. The device checklist below remains outstanding.

## Baseline findings reproduced against the worker

The cases below are named after the temporary tests in
target/chromecast-review-bc16af10.patch. The patch is a local artifact. The
sequences here are sufficient to recreate it. To replay in a disposable checkout
at the reviewed commit, apply that patch and run
`cargo test -p reborn-platform --lib -- audit_ --test-threads=1`.

| Test suffix | Input after a successful load | Observed behavior | Required behavior |
| --- | --- | --- | --- |
| seek_loading | Seek from 60 to 120 seconds. Send IDLE with extendedStatus.playerState LOADING, then IDLE ERROR. | The first status clears pending_seek. The second yields Failed and bypasses the one-reload recovery. | Preserve pending seek across loading. Verify ownership, then recover once at the newest target on error. |
| seek_ack | Answer a seek to 120 with its request ID and PLAYING at 60. | The old position is accepted. | Distinguish command acknowledgement from arrival. Poll the clock, allow segment rounding, then reconcile a confirmed refusal without looping. |
| buffering_after_pause | Pause, receive BUFFERING, then reject a seek. | Recovery LOAD has autoplay true. | Preserve the last explicit play/pause intent through buffering and recovery. |
| cancelled | Send IDLE CANCELLED for the active movie. | No terminal event in 450 ms. The idle branch ignores this reason. | Stop once, save the last position, and keep the receiver available. Do not auto-advance or mark watched. |
| other_content | With two songs queued, send an unfamiliar item ID and unrelated content URL in the same media session. | The update is attributed to our queue. | Check content before inferring a repeated song. Reconcile an external edit without assigning its progress to our item or stopping the other sender. |
| missing_clock | Pause a book at 90 seconds with no currentTime field. | The worker publishes zero. | Carry forward the last valid clock for the same item. Distinguish an explicit zero from a missing field. |
| wrong_seek_capability | Advertise supportedMediaCommands = 1 (pause only), then request a seek. | A SEEK is still sent. | Honor explicit restrictions and handle missing capabilities separately. Keep source-specific offset and range support. |
| playback_rate | At 40 seconds and rate 2, wait one second and skip 30. | The target is near 71 seconds instead of 72. | Interpolate using confirmed rate, freeze while paused or buffering, and reapply speed after a replacement load where supported. |

The first two cases are candidates for the reported Plex skip failure. Neither
identifies the actual sequence on that TV. Google documents
[media commands and idle reasons](https://developers.google.com/cast/docs/media/messages)
and [initial loading inside IDLE](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.messages.MediaStatus).
The loading test deliberately stresses an unusual transition during a seek.
[PyChromecast](https://github.com/home-assistant-libs/pychromecast/blob/master/pychromecast/controllers/media.py)
retains missing status fields and uses the reported rate. A seek can omit
resumeState to preserve state, as in [node-castv2-client](https://github.com/thibauts/node-castv2-client/blob/master/lib/controllers/media.js).
The pause defect occurs in our replacement LOAD.

### Where to fix first

- [Status parsing](../../crates/reborn-platform/src/chromecast/messages.rs) currently
  omits rate, extended loading and supported commands. Preserve absent vs zero.
- [Session](../../crates/reborn-platform/src/chromecast/session.rs) maps every
  unknown player state to Idle. It clears pending seek before interpreting most idle
  reasons. In entry_of, any new ID can select the next item even for an unrelated
  URL. Verify identity before processing position, completion, or failure.
- [Seek recovery](../../crates/reborn-platform/src/chromecast/session/seeking.rs)
  accepts a matching request ID regardless of distance. Expiry after ten seconds
  clears the seek without distinguishing success and refusal. Buffering is used
  to infer autoplay. Keep a separate last confirmed position and playback intent.
- [Audio UI](../../app/reborn/src/cast_play.rs) also extrapolates at 1x.
  cast_failed steps to the next track, so cancellation needs a separate outcome.
  [Video UI](../../app/reborn/src/video_cast.rs) flashes Failed but leaves its
  target and source active. End server reporting on terminal failure, keep a
  retry position and distinguish that from a recoverable load or seek.

## Other findings from source inspection

These items need integration or device tests before attributing user symptoms.

- **Receiver trust.** [Connection](../../crates/reborn-platform/src/chromecast/connection.rs)
  encrypts the channel with certificate and hostname verification disabled.
  No Cast device authentication exchange was found. Compare
  [Google Open Screen sender authentication](https://chromium.googlesource.com/openscreen/%2B/refs/heads/main/cast/sender/channel/cast_auth_util.cc).
  Discovery IDs and media-session checks are continuity checks. They cannot prove
  receiver identity. Plex delegates a temporary token, while Jellyfin may place
  the signed-in API token in the receiver URL. Prioritize device authentication
  and credential minimization. Keep full URLs, headers and tokens out of logs.
- **Relay reliability.** [HTTP relay](../../crates/reborn-platform/src/cast_http.rs)
  probes one byte on every upstream ranged request. If the probe fails, it falls
  back to a whole stream even for a nonzero range. A later failed 512 KiB chunk
  breaks the loop and returns success after announcing a longer Content-Length.
  Test bounded retries at the exact byte, a changed length and a server that
  ignores Range. OPTIONS currently receives 404. Verify actual preflight needs
  before changing it. See [Google media requirements](https://developers.google.com/cast/docs/media).
- **Artwork and titles.** Navidrome proxies a cover when a cover ID exists.
  Local and Audiobookshelf builders populate no images. Book display uses
  generic track fields and has no chapter-change metadata update. HLS radio
  also matches the video MIME classifier, selecting generic video metadata.
- **Queue continuity.** Insert and remove mutate the local queue before the
  receiver confirms them. Their errors have no dedicated reconciliation path.
  Empty status arrays produce no update on a healthy channel, while rejoin
  treats them as AppClosed. A receiver can keep answering heartbeats with no
  usable media. Test definitive stop versus transient empty status during load.
- **Recovery.** [Worker](../../crates/reborn-platform/src/chromecast.rs) budgets
  roughly 20 seconds and uses rediscovery. [Rejoin](../../crates/reborn-platform/src/chromecast/session/recovery.rs)
  checks the app session, media session and URL and avoids blind reloads. It
  considers the first media status only, clears pending queue edits and seeks,
  and can return success with no status event. Exercise loss during an edit,
  pause or seek and a changed Y2 address. See [Google sender recovery](https://developers.google.com/cast/docs/android_sender/integrate#automatic_reconnection).
- **Media delivery.** Plex and Jellyfin provide HLS URLs the receiver fetches
  directly. An accepted LOAD does not verify playlist access, segments, compatibility
  or successful playback. Explicit TS hints are only emitted for one MIME spelling
  and a SegmentContainer=ts query. Verify the actual playlist before declaring
  the container. See [Cast media information](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.messages.MediaInformation).

## Coverage and device acceptance

Keep the existing same-TV handoff, retired-session filtering, lost-ack recovery,
range, pause and duplicate-song tests. The [TLS fake](../../crates/reborn-platform/src/chromecast/fake_receiver_tests.rs)
uses real TLS and framing but never fetches media. It accepts unknown messages
silently and its normal seek response echoes the requested time immediately.
Add strict media-session and destination checks, request-dependent responses,
receiver-side HTTP reads, missing fields and independently captured redacted
messages. Test recovery when an external remote or second sender changes state.

On a Google TV Streamer and a second receiver, run local song → Navidrome →
Audiobookshelf → Plex → second Plex video → Jellyfin → song. Repeat with
cached and streamed books. At normal and accelerated speed, pause, skip twice,
seek backwards and check both the TV clock and the saved position. Test a remote
stop, natural end, takeover, screen-off Wi-Fi interruption, and address change.
Record state transitions, relative times, request and media-session IDs, idle
reasons, capability masks and redacted error codes. Verify server-side watched
state, next episode and the first audible frame after returning to music.
