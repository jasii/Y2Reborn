# Casting: Chromecast and AirPlay from the Quick Menu

Status: approved by Joseph (2026-12-08). Starts after the Navidrome task (steps 5–7) and the SubWave task
(`.ai/tasks/subwave/PLAN.md`) are done.

## Goal

Hold Power → Quick Menu → **Cast** lists Chromecast and AirPlay devices on the Wi-Fi network. Picking one sends
the music there; **This Player** brings it back. Works for local songs, synced Navidrome songs and streamed
Navidrome songs. The wheel, Play/Pause, skip, seek and volume keep working while casting.

## Two different models

| | Chromecast | AirPlay |
|---|---|---|
| Who decodes | The Chromecast fetches the file and plays it itself | The Y2 decodes, sends audio |
| Protocol | CASTV2: TLS to port 8009, protobuf frames, Default Media Receiver (`CC1AD845`) | RAOP (AirPlay 1): RTSP + RTP, ALAC frames, NTP-style timing |
| Y2 work | Serves the song over HTTP; a remote control | A new audio output next to Wired and Bluetooth |
| EQ / ReplayGain / crossfade | Not applied (receiver plays the file) | Applied (same pipeline as Bluetooth) |
| Gapless | Near-gapless via the Cast queue (preload next) | Gapless (one continuous stream) |
| Latency | Controls act on the receiver directly | About 2 s audio delay (normal for AirPlay) |
| Formats | MP3, AAC, FLAC, Opus/Vorbis, WAV. ALAC, APE, WavPack, AIFF: refused with a message, or cast via a Navidrome transcode when it is a Navidrome song | Everything Reborn plays |

## Decisions

- **Discovery:** mDNS (`_googlecast._tcp`, `_raop._tcp`) done in Reborn with a small UDP multicast query; no
  Avahi on the device. Scan only while the Cast page is open, plus the last-used device remembered.
- **Crypto/TLS:** link Buildroot's OpenSSL (already in the image, `BR2_PACKAGE_OPENSSL=y`) through the `openssl`
  crate, vendored. Covers Chromecast TLS (receiver certificates are self-signed: no verification, LAN only) and
  RAOP's RSA/AES for receivers that require encryption. No new Y2Linux packages expected; if cross-linking OpenSSL
  needs a Buildroot change, it goes into Joseph's Y2Linux fork (`jasii/Y2Linux`).
- **Local files to Chromecast:** a small HTTP server in Reborn, on the Wi-Fi interface only, running only while
  casting, serving only the current and next queued songs under a random per-session path, with Range support for
  seeking. Navidrome songs: the Chromecast gets the Navidrome stream URL directly.
- **AirPlay scope (Joseph, 2026-12-08): AirPlay 1 and 2.** AirPlay 1 (RAOP) first (step 4), then AirPlay 2
  (step 5) for HomePods and AirPlay 2-only speakers. OwnTone's AirPlay 2 sender is the reference (read only;
  GPL, no code copied into the MIT fork).
- **Volume:** wheel volume sets the receiver's volume (Cast `SET_VOLUME`, RAOP `volume` parameter).
- **Wi-Fi:** stays up while casting (`navidrome_needs_wifi` pattern from Navidrome step 4).
- **Screen off:** casting continues with the screen off; Power buttons behave as configured for screen-off.

## Steps

### 1. Discovery and the Cast page
- mDNS query/parse (PTR/SRV/TXT/A), device list with names (`fn=` for Cast, the RAOP service name / `am=`).
- Quick Menu row **Cast** (shows the current target, e.g. "Living Room"), page listing This Player plus found
  devices, "Searching…" and "No devices found" states.
- Acceptance: on the home network the page lists Chromecasts and AirPlay receivers within 3 s.

### 2. Chromecast control
- CASTV2 connection (TLS, length-prefixed protobuf `CastMessage`, hand-written encoder/decoder), namespaces
  connection/heartbeat/receiver/media; launch Default Media Receiver; LOAD, QUEUE_LOAD/QUEUE_INSERT (preload),
  PLAY/PAUSE/SEEK/STOP, SET_VOLUME, status updates.
- Reborn's queue stays the master: the Cast queue gets the current and next song; when the receiver advances,
  Reborn advances.
- Now Playing shows "Casting to <name>"; position comes from receiver status.
- Acceptance: an album casts start to end, skip/seek/pause/volume work, losing the receiver returns to This
  Player paused with a message.

### 3. HTTP server for local songs
- Minimal HTTP/1.1 (GET/HEAD, Range), bound to the Wi-Fi address, random path per cast session, current + next
  song only, correct `Content-Type`, stopped when casting ends.
- Format check with the Chromecast list above.
- Acceptance: local FLAC and MP3 cast with seeking; an ALAC file gives a clear message.

### 4. AirPlay output
- `AudioOutput::AirPlay(id)` beside Wired/Bluetooth, a sink that takes the post-EQ PCM (44.1 kHz/16-bit stereo,
  resampled if needed) and sends RAOP: RTSP ANNOUNCE/SETUP/RECORD/FLUSH/TEARDOWN, RTP audio with uncompressed ALAC
  frames, timing and control ports, optional RSA/AES encryption, retransmit on request.
- Progress and pause/skip account for the receiver's latency.
- Acceptance: gapless album over AirPlay to shairport-sync and one real speaker; EQ audible; pause/skip/volume
  work; receiver loss returns to the jack paused.

### 5. AirPlay 2 output
- Discovery from `_airplay._tcp` TXT features; prefer AirPlay 2 when a device has both.
- Pairing: transient pair-setup (SRP-6a 3072, PIN 3939) for HomePods and speakers without a code; PIN pairing
  (code shown on the TV) for Apple TVs, keys kept in `<root>/state/airplay-pairings.json`; pair-verify
  (Curve25519, Ed25519) each session; HKDF-derived ChaCha20-Poly1305 for control and audio. All through OpenSSL.
- Realtime audio stream (type 96) with encrypted RTP, ALAC; PTP/NTP timing as the receiver asks.
- Acceptance: gapless album to a HomePod (or an AirPlay 2-only speaker) with pause/skip/volume; pairing survives a
  restart; an unpairable device gives a clear message.

### 6. Device qualification
- Battery over 1 h casting (both kinds); screen-off casting; switching Cast ↔ Bluetooth ↔ wired.

## Open questions

- Whether Chromecast should also get EQ by having the Y2 transcode (costly on the Cortex-A7; not planned).
