# Immich photos on Apple TV

## What the field report establishes

The tester saw a photo on Apple TV, a slow transition and a stationary five-minute bar.
The [Y2 fallback](../../app/reborn/src/video_cast/slides.rs) sends a silent 300-second MP4.
That duration is a strong fingerprint of the fallback. The report gives us neither the
original JPEG response code nor the TV's playback rate. The still looks identical at
every position, so we cannot diagnose the stationary clock from the image alone.

## Why an Apple TV can display photos without advertising Photo

[Apple's iPhone guide](https://support.apple.com/guide/iphone/wirelessly-stream-videos-photos-apple-tv-4k-a-iphd29858fd3/ios)
describes AirPlay from Photos. [Apple's developer documentation](https://developer.apple.com/documentation/uikit/presenting-content-on-a-connected-display)
also lets apps put different content on an external display. Neither source specifies
which transport Apple's Photos app selects for a given receiver, promises a JPEG
upload endpoint, or explains why Apple changed the advertised bits.

The [observed feature map](https://openairplay.github.io/airplay-spec/features.html)
and [pyatv's parser](https://github.com/postlund/pyatv/blob/master/pyatv/protocols/airplay/utils.py)
distinguish several services. These are examples from individual receivers, not a
model allowlist. The four bits below all fit in the first 32-bit word.

| Receiver report | Low word | JPEG (1) | Slideshow (5) | Screen (7) | Cache (13) |
| --- | --- | --- | --- | --- | --- |
| [AppleTV3,1 server-info](https://github.com/ConnectSDK/Connect-SDK-iOS/issues/157), decimal 61647880183 | 0x5A7FFFF7 | Yes | Yes | Yes | Yes |
| [AppleTV6,2, OS 14.5](https://github.com/postlund/pyatv/blob/master/docs/documentation/protocols.md) | 0x4A7FDFD5 | No | No | Yes | No |
| [AppleTV14,1, tvOS 26.3](https://github.com/postlund/pyatv/issues/2837) | 0x4A7FDFD5 | No | No | Yes | No |
| [LG webOS](https://github.com/postlund/pyatv/pull/2942) | 0x007F8AD0 | No | No | Yes | No |

The older sample comes from a server query. The others come from discovery.
For the tvOS 26.3 sample, AirPlay features and RAOP ft agree. Decoding fex from
Base64 gives D5 DF 7F 4A DE 7F 17 3C 38 A1 8E 7C. The first eight bytes reproduce
the same two words in little-endian order. There is no missing legacy photo flag
in that sample. Y2 reads the low 64 bits of fex when the usual words are unavailable.

Discovery precedes pairing. Y2 already looks up both services and verifies a
paired or transient session before sending the encrypted AirPlay 2 photo request.
[Apple's deployment guide](https://support.apple.com/guide/deployment/use-airplay-dep9151c4ace/web)
discusses discovery, access policy and encryption. It does not establish a
universal FairPlay requirement for still images. [Luch's device notes](https://github.com/Luch-stream/luch-linux/blob/25d299ba86fc4aee1c36cb32ea3c39530eb34c1e/docs/airplay.md)
report paired screen mirroring on tvOS 26 without a separate FairPlay exchange.
This observation covers the screen route only. It cannot establish support for
direct JPEG or the behavior of Apple's own Photos app.

[Caching](https://openairplay.github.io/airplay-spec/photos/photo_caching.html) reuses
PUT /photo. A [receiver-managed slideshow](https://openairplay.github.io/airplay-spec/photos/slideshows.html)
uses reverse HTTP to fetch images. Neither is a universal replacement for a declined
JPEG. [Kodi](https://github.com/xbmc/xbmc/blob/master/xbmc/network/AirPlayServer.cpp#L1056)
is an example of a receiver that explicitly implements the upload and cache operations.

## Choosing a photo route

In Cast, hold Select on a receiver and press **Photo Casting** to cycle modes.
The choice applies to the next photo, survives a restart and belongs to that
AirPlay receiver even when the same TV also offers Chromecast.

| Setting | Behavior |
| --- | --- |
| Automatic | Prefer mirroring on paired Apple TV with screen bit 7 but neither photo bit and no previous successful JPEG. Otherwise try JPEG first. LG and Samsung retain JPEG then video. |
| Native Photos | Try only the JPEG endpoint. A successful upload allows Automatic to try JPEG first next time. |
| Screen Mirroring | Require a paired receiver advertising screen bit 7. Send only the selected photo. |
| Video Compatibility | Open the silent five-minute MP4 directly. Use this if the screen stays blank despite successful heartbeats. |

Automatic remembers the current fallback through slide changes. After a new
connection it reevaluates the receiver. One temporary failure cannot pin a TV
to video permanently. Forced modes never silently switch to another transport.

## What other senders actually send

| Approach | Evidence | Implication for Y2 |
| --- | --- | --- |
| JPEG upload | [libairplay](https://github.com/firebolt55439/libairplay/blob/eb51a6de285276641593faf820413e5b49e84064/src/airplay_device.cpp#L72) and [CometCast](https://github.com/wi-wissen/CometCast/blob/d6daf084783cc486754ffede22ba8e93399fa433/crates/cc-airplay-sender/src/client.rs#L359-L370) use PUT /photo. CometCast supplies an asset key and transition. | Keep this cheap route for receivers that accept it. Test these headers on legacy receivers. There is no evidence that adding them enables a missing endpoint on tvOS. |
| Legacy preload and slideshow | [AirPlay photo caching](https://openairplay.github.io/airplay-spec/photos/photo_caching.html) and [Plays' capability table](https://github.com/velocityzen/Plays/blob/53d9fc03893450581636c7f1838af57b135fb8bf/docs/airplay.md#photos) separate display, cache and receiver-driven slideshows. | Cache requests still depend on the photo service. A [tvOS 26.3 capture](https://github.com/postlund/pyatv/issues/2837) lacks bits 1, 13 and 5. This is one sample, not the tester's discovery record. |
| App-rendered second display | [Glimpse](https://github.com/denmanjohn-maker/glimpse/blob/b5d5ba673f9241d3bda9c5c5a1d3ec34f93ada1a/App/Glimpse/ExternalDisplay.swift) and [Neutrino Photos](https://github.com/wcherry/neutrino_photos_ios_mobile/blob/5f4978572e0e8c0a2c87567f6b83740303ee3dce/NeutrinoPhotos/Views/ExternalDisplayView.swift) render a separate slideshow view using [Apple's display APIs](https://developer.apple.com/documentation/uikit/presenting-content-on-a-connected-display). | Keep navigation private to the handheld. The OS handles transport, so this is no evidence of a JPEG endpoint. |
| Still-frame mirroring | [Luch's Linux implementation](https://github.com/Luch-stream/luch-linux/blob/25d299ba86fc4aee1c36cb32ea3c39530eb34c1e/luchd/src/airplay/still.rs) and [device notes](https://github.com/Luch-stream/luch-linux/blob/25d299ba86fc4aee1c36cb32ea3c39530eb34c1e/docs/airplay.md) describe a persistent type 110 screen stream. It sends a keyframe per selection, refreshes on request and periodically, and alternates frame IDs. | Closest fit for Linux. A photo-only display has no movie timeline. Receiver behavior and resource use need testing on Y2. |
| Still MP4 or HLS | [AllCast's research](https://github.com/ToftMalone/AllCast/blob/168282d6e346138af0983e89248de91c823b50fd/docs/research/airplay.md) predicts video-player controls for the MP4 approach and labels raw JPEG queue playback unverified. | Our tester observed the predicted UI. Changing duration only changes the displayed timeline. Live HLS still uses a media player and introduces buffering. |

## Measured limits

On 4c9048da a synthetic solid-red 1280×720 RGBA input to [still::encode](../../app/reborn/src/video_cast/still.rs)
produced 1,394,464 bytes. The first H.264 picture payload was 1,389,604 bytes, over 99% of
the file. FFmpeg decoded all 300 frames. The movie index began at byte 1,392,638.
Moving it to the front could avoid a tail request. Removing 299 repeated frames alone
would barely reduce transfer size. The [worker](../../app/reborn/src/video_cast/airplay.rs)
also stops and reconnects the movie session for each fallback slide even though it
reuses the HTTP listener. These are possible sources of delay, not measured TV timings.

The jasii.35 release's metadata/buildroot.config has no FFmpeg encoders selected and
neither x264 nor OpenH264 installed. Y2 emits raw I_PCM blocks inside H.264.
At this size, blindly copying Luch's ten-second refresh interval would send about
8.3 MB per minute for one stationary image, before protocol overhead. Test keyframe
requests and idle behavior before choosing a cadence. Luch reports decoder buffer
limits on some Android receivers. Keep the working MP4 path available.

## Implemented Apple TV route

The [Y2 photo worker](../../app/reborn/src/video_cast/slides.rs) combines discovery and live capabilities.
For native photos it attempts HTTP PUT /photo over paired control and retries with
RTSP framing only after 404, 405 or 501. A final 404, 405 or 501 indicates a missing
or unsupported request. A 413 or 415 instead points to size or media type. Both can
lead to a fallback, so seeing an MP4 alone does not establish that /photo is absent.
The legacy cache uses that same endpoint. The receiver-driven slideshow protocol
also requires distinct capability support.

In Automatic, only paired AirPlay 2 sessions identified as Apple TV and advertising screen bit 7
in discovery or live /info use [still mirroring](../../crates/reborn-platform/src/raop/airplay2/session/mirror.rs).
It negotiates NTP, the companion audio descriptor and type 110 picture stream.
No audio or handheld UI is sent. The Y2 sends an AVC configuration and one encrypted
IDR per selected picture on a fixed 1280×720 canvas with centered black padding. A one-second heartbeat and two-second feedback cadence
keep the connection active. An explicit forceKeyFrame request resends the current
picture with an alternate ID. There is no periodic large frame upload or movie duration.

In Automatic, if setup, initial transmission or the first heartbeat fails for a compatibility reason, the sender
opens a fresh paired control connection for the MP4 path. Busy and access errors
remain visible. A later heartbeat failure ends the session. A successful send and
control response do not prove the TV displayed the picture.

Native uploads use one asset key per image, including an RTSP retry, and request
no transition. Only 2xx counts as success. For automatic slideshows on receivers
advertising both photo and cache bits, the worker can stage the next JPEG with
cacheOnly. It uses displayCached only for matching bytes on that session. A 412
triggers a normal upload. The current picture remains selected during staging.

## Hardware checks

Hold Select on the receiver in Cast to inspect the last route. Mirror means the
screen transport, Play queue or HTTP video means MP4, and JPEG without a fallback
means direct upload. A code after JPEG describes the refusal. Two different codes
appear in HTTP then RTSP order. For example, Mirror • JPEG 404 means the upload
endpoint was unavailable and the sender switched to mirroring.

1. Record the model, firmware, route and JPEG response. Exclude URLs, tokens, image
   data and pairing secrets. Time visible display separately from sender success.
2. Confirm that Apple TV shows only the selected photo with no movie controls. Turn
   the wheel through several pictures. No menus or unrelated images should appear.
3. Compare cold start and ten swipes against MP4. Check portrait orientation,
   colors, sharpness, remote controls, a six-minute hold with the screen asleep,
   bytes transmitted, and photo → movie → music. Confirm that Stop releases the stream.
4. Retest JPEG and MP4 fallback with LG and Samsung. Verify that Chromecast still
   receives an image and that an audio-only speaker is never used as a screen.
