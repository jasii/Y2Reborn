# Chromecast continuity and photo review

Reviewed the working tree based on `fddbdb07`, including the pending AirPlay work.
The [previous audit](CHROMECAST.md) describes an older baseline. Its eight failures
already have regression coverage. The findings below describe the original behavior.

## Changes after the review

- Queue loads use a one-time resume position. Queue repair and relay address changes
  carry forward the newest seek target and pause intent. Still images ignore seeks.
- The sender checks the receiver's command mask when present, correlates speed
  replies and shows the reported book speed in Cast details. Plex and Jellyfin
  keep server stream selection. TV audio and subtitle choices appear separately
  for editable tracks reported by the receiver.
- A finished or failed video releases its controller when no next episode is
  pending. A release from a previous owner cannot close a newer handoff.
- Hold Select on a Cast target and open **Chromecast Photos**. **Use Immich**
  follows the app preference (Relay by default) and can remember a successful
  scaled JPEG recovery. **Relay** keeps the key on the player. **JPEG Relay**
  requests conversion up front. **Direct** shares the Immich key with the TV.
  These settings are separate from the AirPlay settings on a dual-protocol TV.
- A failed photo load can retry once through the Y2, using a scaled JPEG for
  compatibility when appropriate. A swipe invalidates the old attempt. After
  rejoining the same session, the relay updates its allowed peer and replaces
  its address if necessary. Cast details show the route and retry reason.
- The sender drops optional display metadata if the encoded message exceeds
  the limit and refuses oversized content that still cannot fit.

## Original review

## Findings reproduced with the TLS receiver

| Priority | Reproduction and result | Recommended behavior |
| --- | --- | --- |
| High | Start an audio item at 10 s, hold the response to a seek to 90 s, then reject inserting the next item. The replacement queue started at **10.01 s**. | Serialize queue repair with pending seeks, or carry the newest target, pause intent and rate into the replacement. Handle a newer seek and an intervening track change too. |
| Medium | Resume a book at 42 s. The sender set the first item's `startTime` to 42 and omitted queue `currentTime`. | Use the queue-level position for the first play and keep normal item boundaries at zero. An offset relay that already trimmed the source still starts at zero. |
| Medium | Advertise pause only, then request 1.5×. The worker sent `SET_PLAYBACK_RATE`. | Respect an explicit unsupported mask, tolerate a missing mask, correlate rate responses and show the rate the receiver actually applied. |
| Low | Load JPEG, report PLAYING without a command mask and inject skip +30 s directly into the worker. It sent `SEEK`. | Guard photo transport inside the worker. Keep slide changes in Immich. This probe did not establish a physical button path. |

The first failure occurs because [queue repair](../../crates/reborn-platform/src/chromecast/session.rs#L432)
uses the old clock and then clears pending seek state. The same risk exists in
[address changes](../../crates/reborn-platform/src/chromecast/session/recovery.rs#L49).
This probe used audio. Single Plex and Jellyfin movie loads do not use queue insertion.
Google distinguishes the one-time resume position from a persistent item boundary.
The test proves the wire values. Replay behavior still depends on the receiver.
[QueueLoadRequestData](https://developers.google.com/cast/docs/reference/web_receiver/cast.framework.messages.QueueLoadRequestData)

## Findings from inspection

1. **Release idle video connections.** [Video cleanup](../../app/reborn/src/video_cast.rs#L1294)
   clears the target. For Immich it clears it before detach can close that target.
   After remote stop or failure the [worker](../../crates/reborn-platform/src/chromecast.rs#L249)
   can retain a connection without a media session, waking at 100 ms intervals
   and polling the receiver every five seconds. After natural end it can retain a
   session and continue media polls. Release control without stopping the receiver
   when no handoff or next episode is pending. Verify that a late close cannot
   reach the next owner. No battery drain was measured.
2. **Give Immich a bounded retry.** [Direct photo validation](../../crates/reborn-platform/src/immich.rs#L344)
   checks the MIME type from the Y2. The TV may still fail to fetch the URL.
   [Load failure](../../app/reborn/src/video_cast.rs#L999) clears the slideshow.
   Retry the same generation once through the receiver-restricted relay on a
   confirmed fetch failure. Keep Relay as the default and never promote it to
   Direct automatically. Direct URLs contain the Immich API key. Keep secrets
   out of diagnostics. After a network address change, republish the current
   relayed photo or video only after verifying the same receiver and session.
   Audio already has a rebind path.
3. **Expose useful receiver information.** The AirPlay route subtitle has no
   equivalent Chromecast photo history. Show Direct or Relay, format, last
   receiver error and retry outcome on the right endpoint of a combined TV.
   A per-TV Relay preference is useful. Keep Direct an explicit opt-in.
4. **Improve compatibility before adding more transports.** Cast already uses
   native JPEG, PNG and WebP with photo metadata and no duration. The slide
   clock waits for PLAYING or PAUSED. Measure large previews before adding
   conversion on a battery-powered Y2. Google recommends at most 1280×720.
   Try a scaled JPEG on explicit decode failure. Avoid a blanket MP4 fallback.
   [Google supported media](https://developers.google.com/cast/docs/media)
5. **Keep Plex and Jellyfin receiver-first.** Plex requests a delegated token
   and checks its server decision. Jellyfin negotiates H.264/AAC HLS. Success
   on the player cannot prove that the TV can resolve the address or fetch
   every playlist and segment with CORS. Test with a remote server, alternate
   audio and subtitles. Y2 uses server-side stream selection. Both
   [PyChromecast](https://github.com/home-assistant-libs/pychromecast/blob/master/pychromecast/controllers/media.py)
   and [node-castv2-client](https://github.com/thibauts/node-castv2-client/blob/master/lib/controllers/media.js)
   also expose explicit track IDs. Offer receiver-side selection only for
   tracks the receiver actually reports.
6. **Bound outbound messages.** [Connection::send](../../crates/reborn-platform/src/chromecast/connection.rs#L101)
   writes the encoded frame without a Cast-size check. The inbound parser's
   1 MiB allocation ceiling serves a different purpose. Check the serialized
   message against Google's 64 KB limit and drop optional metadata first.
   Never truncate a signed URL. [Google playback messages](https://developers.google.com/cast/docs/media/messages)

## Verification and device checks

Before the changes, the focused platform suite passed 144 tests serially and the app passed 35.
The parallel platform run had one failure in `dropping_the_server_closes_the_port`.
It passed 20 isolated repeats. The test reconnects to an ephemeral port after
drop and cannot distinguish port reuse from the original listener. Root cause
unconfirmed. Separately, the four temporary expectation tests above failed
against the original sender. They now run as regression tests in the repository.

On a Google TV Streamer and a Cast-enabled LG, test a downloaded book at
1.5×, seek during a queue change, pause and resume, then switch to Plex,
a second Plex movie, Jellyfin, several Immich photos and back to Navidrome.
Repeat with Wi-Fi interrupted and with a new Y2 address. Check the actual
receiver clock, saved server progress, artwork and ownership after another
sender takes over. After stopping from the TV verify polling ceases. Test the
same LG over AirPlay separately. No physical receiver was used in this review.
