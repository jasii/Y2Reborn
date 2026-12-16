# Wi-Fi interruptions during casting on the Innioasis Y2

13 December 2026 · The original review started on Reborn 38133cee. No loss trace from the reporting player was available.

## Diagnosing a slow wake

A quick display wake can keep an existing connection. With playback stopped and no other activity, Reborn can request suspend after 60 seconds of darkness. The separate idle policy can turn off an unused radio after five minutes of darkness on battery while the system is awake. Active casts defer both.

On [jasii.30](https://github.com/jasii/Y2Linux/blob/v1.0.0-jasii.30/platform/crates/y2-radiod/src/arbiter.rs), a headset connected before suspend can take priority on the shared radio for up to 12 seconds. Check for `wifi_held` and `wifi_released` in `/data/system/platform/bluetooth-journal.jsonl`. The [connection hook](https://github.com/jasii/Y2Linux/blob/v1.0.0-jasii.30/buildroot/board/y2/production-overlay/usr/libexec/y2/wpa-event) starts DHCP after association.

Compare several idle wakes on the same access point with no headset, with a headset that returns, and with one switched off during sleep. Leave SSH and Web Setup off during the test. Afterward, look for `restore_observed` in Reborn's Wi-Fi events. The times start when the worker receives the wake or power-on request.

- `associated_ms` is the first observed completed association. A long delay here includes radio startup, any headset hold, scanning and authentication.
- `elapsed_ms` is the observed time to a usable connection or the end of the faster checks. When `online` is true, a large gap after association suggests checking address assignment and platform readiness.
- `online: false` means the observation window expired. Normal monitoring and the platform's reconnection attempts continue.

These are sampled times. Reborn checks every 400 ms with the radio on, backing off to one second while off or still searching after five seconds. The normal three-second cadence resumes once online or after 20 seconds. The checks never request an access point scan.

## Recovery on the casting-fixes branch

- The Y2 uses the IP network for AirPlay audio, video control and receiver discovery. It has no Bluetooth fallback for AirPlay. [Apple's peer-to-peer mode](https://support.apple.com/en-sg/guide/deployment/dep9151c4ace/web) can use Bluetooth for discovery and a direct Wi-Fi link for media on supported Apple devices.
- A recognized cast defers automatic sleep, idle Wi-Fi shutdown and the ten-minute idle Bluetooth shutdown. Bluetooth stays off if already off. Deferring a power transition on the shared chip is a precaution. It may cost battery when Bluetooth is enabled. No device trace has established that this transition interrupts Wi-Fi.
- Chromecast tries the last address first. Two short mDNS searches during backoff can find a new address using an explicit matching Cast TXT id. The worker checks the receiver app session, media session and content URL. Stop and receiver changes cancel recovery. The retry budget is about 20 seconds, though a socket operation can run longer.
- After a verified music reconnect, a changed Y2 address causes the HTTP server to bind a new listener and keep its protected paths. The player updates affected queue URLs and reloads locally served media at the receiver's reported position with its play or pause intent. A live source rejoins the live edge. An unchanged address needs no reload. Direct server video retains its original URL. Recovery cannot repair a session that the receiver has already discarded.
- AirPlay audio allows up to three restarts per rolling minute at least five seconds apart for network, timing or address failures during playback. A failed restart can still end the cast. A pause, explicit disconnect or closed control socket does not start another session. Contiguous resend history uses direct packet lookup across sequence wrap, with a bounded scan after gaps. The limit stays at 128 packets per request, paced in groups of 16.
- The Navidrome and Audiobookshelf download pipes can accumulate up to 64 KiB before playback or wait 600 ms, whichever comes first. An Audiobookshelf range read retries a transient connection failure once. Radio and cast stream readers gather a small initial block, checking a 750 ms target between reads. A blocking read can exceed this target. The added startup delay is a tradeoff for more audio ready when a short interruption occurs.
- AirPlay video accepts XML and binary status, allows one outstanding poll, and refreshes legacy paired control after a missed poll. A [video v2](AIRPLAY.md) stream belongs to its original connection, so a missed poll retries on that same connection. Four consecutive misses end control. It does not reload the video. Duration alone cannot distinguish two videos of the same length.

## AirPlay media changes

Songs and audiobooks share the selected audio stream. When changing between audio and video, the playback workers wait up to six seconds for the other protocol to release the receiver. This keeps network waits off the UI thread. A slow TV can still show its home screen or pause briefly during the change.

For consecutive videos on the same receiver, AirPlay 1 keeps a session ID across HTTP requests and uses the advertised video endpoint when available. Paired /play checks the existing encrypted connection before reusing it. Video v2 opens a fresh session for each replacement. If that check fails, the worker opens a fresh session before sending the replacement video. It never retries an ambiguous `/play` automatically.

The Y2 retires the previous video's UI updates while Plex or Jellyfin prepares the next URL. It allows up to six startup polls for an empty status or a duration that still matches the previous film alone. Test by starting a book, playing two films of different lengths in succession, then starting a song. Check the selected output, displayed title, position and pause controls after each change. Repeat with a stored PIN pairing and a slow-loading video.

## Chromecast media changes

The [Cast sender guide](https://developers.google.com/cast/docs/web_sender/integrate) loads media through the current Cast session. The [media protocol](https://developers.google.com/cast/docs/media/messages) gives each playback a `mediaSessionId`. Replacing media can produce an `IDLE` status with reason `INTERRUPTED` for the previous playback.

Music, books, photos and video share one connection to the same receiver ID and address. The Y2 stops accepting the old video's replies as soon as it starts preparing a replacement. This also covers the time Plex or Jellyfin spends resolving a stream. Old media and queue item IDs cannot close the new video. An interruption of the current playback still yields to another sender.

If a load acknowledgement goes missing, the Y2 polls for status. After a socket failure during a load, it can rejoin only if the same app session reports the requested content in an active state with a media ID outside the recent history. It does not resend the load. A media change can still take time to buffer.

On hardware, select the TV once and play a song, an Audiobookshelf book, two different Plex videos and another song. Try the second video both mid-playback and just as the first ends. Check that Now Playing stays on the new selection, that pause and seek affect only that selection and that Stop releases the TV. Repeat with Jellyfin and compare the receiver events below. The simulated receiver covers protocol ordering. This device test also exercises server response times and the Now Playing screen.

## Screen-off battery use

| Playback path | Work on the Y2 |
| --- | --- |
| Plex video to AirPlay or Chromecast | Sends a media URL to the receiver. The receiver fetches video from Plex. The Y2 maintains controls and reports progress. |
| AirPlay audio | Decodes audio and sends timed packets to the receiver. Online sources also require inbound Wi-Fi traffic. |
| Chromecast music and books | Serves local files or relays authenticated streams. Downloads can eliminate the upstream transfer. |
| Downloaded music and books on speaker or wired headphones | Decodes locally. On battery, unused Wi-Fi can shut down after five minutes with the screen off. Bluetooth playback keeps an enabled Wi-Fi radio available to avoid interruptions on the shared chip. |

The Chromecast worker waits for commands, receiver traffic or the heartbeat
during steady playback. Setup and recovery retain shorter deadlines. The
local media listener waits for a connection or shutdown. These changes
remove the regular 100 ms and 25 ms idle checks respectively. Discovery
pauses with the display off. Active casts and paused sessions still keep
Wi-Fi available. Select This Player after a session to release the receiver.

To compare firmware builds, repeat each path for at least an hour unplugged
with Web Setup and SSH off. Match the starting battery range, volume, track
or episode, receiver, access point and screen timeout. Compare downloaded
and streamed copies of the same book. For Plex, verify the receiver fetches
the stream and record the server's playback mode. Record battery percentage
points lost per hour and any dropouts. Repeat runs if the difference is
near the battery gauge's resolution. Test pause, seek and wake separately
so the display stays dark during the measurement.

## Diagnostics and verification

The `airplay_network` loss event includes send errors, requested, resent, missing and truncated packets, the last control operation and elapsed milliseconds. `airplay_restart` records an attempt. Chromecast and AirPlay video emit events on reconnect attempts and resumed status. Network summaries count association and Bluetooth power transitions observed during casting, report whether the address changed, and include uptime, Wi-Fi readiness and dark time. No scan is needed. These counters cannot see a radio transition that happens between platform updates.

The Windows isolation tests use TCP in place of Cast TLS, simulated receivers and mock services. They cover address replacement with a paused queue, takeover and disconnect handling, packet history and buffering. Encrypted audio, real AirPlay 2 transport, full Linux integration and the hardware tests below remain unverified.

## Findings before recovery changes

A brief failure of the controller can end Reborn's session while the receiver is still playing. The first useful distinction is whether the receiver went silent, the Y2 lost control, or both. Only some casts carry media over the Y2's Wi-Fi link.

| Playback path | What depends on the player | Current reaction to loss |
| --- | --- | --- |
| AirPlay music | The Y2 sends continuous timed audio packets and separate control messages. Streaming music can also depend on inbound Wi-Fi. | The sender can resend missing packets. One failed RTSP request can end the session and leave local output paused. |
| Chromecast local music and proxied streams | The receiver fetches bytes from the Y2's HTTP server. | Losing control calls `cast_stop`, which gives up the serving session too. Local files support byte ranges. Some proxy streams cannot resume by range. |
| Jellyfin video on Chromecast | The receiver fetches the HLS playlist and segments from Jellyfin directly. The Y2 sends controls and watch progress. | A lost controller clears the UI and reports a stop even if playback survives on the TV. |
| Jellyfin video on AirPlay | The Y2 hands the receiver a Jellyfin URL. The receiver needs its own access to the server. | Failed status polls are silently ignored. The UI and watch reports can remain stale indefinitely. |

Relevant code includes [AirPlay audio](../../crates/reborn-platform/src/raop/stream.rs), [audio output loss](../../app/reborn/src/airplay.rs), [Cast audio](../../app/reborn/src/cast_play.rs), [HTTP serving](../../crates/reborn-platform/src/cast_http.rs), [video control](../../app/reborn/src/video_cast.rs) and [AirPlay video](../../crates/reborn-platform/src/airplay_video.rs).

## Evidence specific to the Y2

- The [Y2 setup guide](https://innioasis.app/y2reborn_wifibt.html) directs owners to 2.4 GHz. The [platform install guide](https://github.com/SchulzCode/Y2Linux/blob/main/docs/INSTALL.md) describes the shared MediaTek radio and firmware. Compare a quiet access point near the player with the usual location. Keep the receiver and server in place.
- [Y2Linux issue 83 and the wake recovery fix](https://innioasis.app/post-install/schulzcode-y2linux-docs-validation-y2-linux-1.0-beta-9.2.5.html) concern a saved network disappearing from scans after wake. Reborn commit `5305f2eb` also retries a failed join once. This is evidence for a discovery failure after a radio transition. It does not establish packet loss during an established session.
- [Reborn commit 5d2089ea](https://github.com/SchulzCode/Y2Reborn/commit/5d2089ea) records 0.4–0.7 second Bluetooth stalls when Wi-Fi starts. That direction matters. The reverse effect on Wi-Fi during Bluetooth shutdown is worth testing, but remains unproven.
- The [Y2Linux power study](https://innioasis.app/post-install/schulzcode-y2linux-docs-validation-y2-platform-v1-power-battery-final.html) compared three 180-second windows with the screen off, playback paused and USB attached. Wi-Fi power saving raised average gateway latency from 2.1 to 15.5 ms with a 100.8 ms peak and no observed gateway loss in the power-saving window. The [platform review](https://innioasis.app/post-install/schulzcode-y2linux-docs-planning-roadmap-gap-audit.html) retained the always-awake radio mode. This was a short test on a different build. Verify the running policy before tuning it.
- [Current Reborn idle policy](../../app/reborn/src/runtime/idle.rs) and [timer definitions](../../crates/reborn-core/src/platform.rs) provide three useful timestamps. Automatic sleep can start after 60 idle seconds, idle Wi-Fi can power down after 300 dark seconds on battery, and unused Bluetooth can power down after 600 dark seconds on battery. The current branch defers all three during a recognized cast. Charging alone does not rule out every suspend path.

## What other implementations do

[OwnTone AirPlay](https://github.com/owntone/owntone-server/blob/master/src/outputs/airplay.c) and [OwnTone RAOP](https://github.com/owntone/owntone-server/blob/master/src/outputs/raop.c) retain 1,000 packets for retransmission. [pyatv](https://github.com/postlund/pyatv/blob/master/pyatv/protocols/raop/stream_client.py) looks up the requested packet range in its backlog. On the receiving side [Shairport Sync](https://github.com/mikebrady/shairport-sync/blob/master/scripts/shairport-sync.conf) spaces retries and stops asking near the playout deadline. Extra history helps only while the receiver has time to use it.

Reborn already sends up to 500 ms ahead, with two seconds of default AirPlay 1 latency subject to receiver negotiation and [1.75 seconds for AirPlay 2](../../crates/reborn-platform/src/raop/airplay2/session.rs). These are timing parameters, not guaranteed outage tolerance. The 700-packet history cap represents up to 5.59 seconds at 352 frames per packet and 44.1 kHz. Old packets are trimmed earlier. A single request gets at most 64 packets, about 511 ms. A receiver may make multiple requests. The sender ignores UDP send errors and searches history once per requested packet. A [three-second control socket timeout](../../crates/reborn-platform/src/raop/rtsp.rs) can independently terminate a stream even when retransmission works.

[Google's Cast sender](https://developers.google.com/cast/docs/android_sender/integrate#automatic_reconnection) explicitly supports recovery from temporary Wi-Fi loss and device sleep. [PyChromecast](https://github.com/home-assistant-libs/pychromecast/blob/master/pychromecast/socket_client.py) resets expired connections, retries discovery with backoff and refreshes receiver state. Reborn's [Cast session](../../crates/reborn-platform/src/chromecast/session.rs) checks every five seconds and tolerates three missed intervals, but a broken socket can fail earlier. The [worker](../../crates/reborn-platform/src/chromecast.rs) discards the session on loss.

## Original recommendations

1. Record a small, bounded diagnostic summary. Include monotonic time, dark duration, Wi-Fi readiness and association changes, address changes as a boolean, Bluetooth power transitions, control round-trip time, failures by operation, audio send errors, and requested, served, missed and truncated retransmissions. Count locally and emit on failure or recovery. Never log URLs, keys, SSIDs, or packet contents. Use existing [Wi-Fi status](../../crates/reborn-platform/src/wifi.rs) without starting scans. A cached scan signal is not a live reading.
2. Recover Cast control before loading media again. On a transport error keep the HTTP server and last position alive. Try the known address first, then rediscover by receiver ID. A starting trial schedule is immediate, then 1, 2, 4 and 8 seconds with jitter and a 20-second total deadline including connection time. Check app, session and current content before rejoining. Match the item as well as the default receiver app ID. Refresh progress from the receiver. Never relaunch on explicit stop, takeover or an unrelated session. Cancel pending retries on a new playback generation. If the Y2 address changed, old local URLs need replacement before any confirmed reload.
3. Handle AirPlay audio loss separately. Measure the actual request sizes before increasing the resend cap. Test a bounded sequence-indexed lookup and paced replies if requests get truncated. On a failed control exchange, preserve the last audible position and establish a fresh session only for the same receiver and still-current playback intent. Avoid replaying commands on a partially read or encrypted connection. A fresh session can resume after a gap but cannot restore audio whose playout deadline passed.
4. For AirPlay video, coalesce polls, track the age of the last valid response, stop reporting stale progress and attempt a status refresh on a fresh connection. A missing poll should never trigger an unconditional second play command. Show a disconnected state if ownership cannot be verified.

## How to distinguish the causes

- Run a 15-minute baseline on battery with Wi-Fi SSH and Web Setup disabled. Either can keep the device awake and mask the idle path. Collect logs after the run. Use a local music file to AirPlay, the same file to Chromecast, then Jellyfin video to each receiver. Record the time of blanking, receiver behavior and whether the Y2 still responds to playback controls.
- Repeat the failing path with the screen lit, then with Bluetooth disabled before playback. Compare manual blanking with display timeout. Change one variable at a time. Correlate `screen_blank`, `idle_power_down` by subsystem, `airplay_lost`, `cast_lost`, `video_cast_failed` and `jellyfin_playback_info_failed` with access-point association events and Jellyfin segment requests. Include `video_cast_lost` and `airplay_network` in the trace.
- In a controlled test network, interrupt only the Y2 link for 250 ms, 750 ms, 3 seconds and 15 seconds. Keep the receiver-to-server route intact. Measure audible gap, return of controls, duplicate starts, incorrect watch progress and whether the local HTTP server survives. Repeat while paused and while another controller takes over. Recovery must respect a stop or takeover and must never start playback on the Y2 speaker.
- Move the receiver to a new DHCP address while preserving its Cast session. Separately change the Y2 lease during local music. Check that only a verified session receives updated URLs and that a paused track stays paused. Try a second sender during recovery.
- For AirPlay, compare the same local file with Bluetooth already off and already on, across the ten-minute mark. Check for a Bluetooth power event and compare battery drain. Repeat on a streamed file to isolate the inbound Wi-Fi path.
- If Jellyfin keeps serving segments and the TV keeps playing, prioritize control reconnection. If the TV stops requesting segments with a healthy Y2 link, check the receiver's own access to the server and transcoder. If a local AirPlay file works but Internet music breaks, inspect the incoming stream buffer separately.
