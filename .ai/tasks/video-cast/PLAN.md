# Video Cast & Remote: Jellyfin, Plex & Plezy over Native Apps, Chromecast, and AirPlay 1/2

Status: approved by Joseph (2026-12-08).

## Goal

Add **Jellyfin** and **Plex** as Home apps (`JELLYFIN_PLACE`, `PLEX_PLACE`) on the Innioasis Y2 without playing video on the Y2 itself. The Y2 acts as a dedicated browse/remote controller that casts video (and audio) to:
1. **Native Apps:** Jellyfin (`/Sessions`), Plex Companion (GDM + `/clients`), and **Plezy Companion** (`edde746/plezy`).
2. **Universal Cast Targets:**
   - **Chromecast** (audio + video): extends `Y2Reborn`'s existing `cast_v2` / `CC1AD845` stack with video URLs (direct MP4 or HLS) + server progress reporting.
   - **AirPlay 1 & AirPlay 2** (audio + video): extends `Y2Reborn`'s existing AirPlay 1 & AirPlay 2 (HAP/pairing) stack in `reborn-platform` to send `/play` video URLs (HLS/MP4) over HTTP (AirPlay 1) or the encrypted HAP channel (AirPlay 2), plus `/scrub`, `/rate`, `/stop` and progress polling.

## Architecture (matching `audiobookshelf` & `navidrome`)

- **`reborn-core`:**
  - `JELLYFIN_PLACE` / `PLEX_PLACE` in `home.rs` + `Accounts` flags.
  - Shared `MediaProvider` / `CastTarget` / `MediaItem` / `TransportCommand` / `CastSessionState` types.
- **`reborn-platform`:**
  - `curl`-based HTTP clients (`jellyfin.rs`, `plex.rs`, `plezy.rs`), JSON config import (`Jellyfin.json`, `Plex.json`).
  - Video Cast backends:
    - `jellyfin` `/Sessions` remote
    - `plex` Companion (`/playQueues`, `/player/playback/playMedia`, GDM UDP 32412) + `plezy` Companion
    - Existing `cast_v2` (`CC1AD845`) for Chromecast video
    - Existing `airplay` (1 & 2) extended for AirPlay `/play` video
- **`reborn-ui`:**
  - Browse pages: Continue Watching, Libraries (Movies, TV Shows → Seasons → Episodes), Search, Target Picker.
  - Item detail page: `Resume (HH:MM:SS)`, `Play from Beginning`, `Target: <Device>`.
  - Dedicated **Remote Control** screen:
    - Wheel: Volume up/down (or Scrub timeline when toggled)
    - Center: Play / Pause
    - Next / Prev: Skip ±15–30s (or Next/Prev Episode)
    - Menu/Back: Return to browsing without stopping playback
- **`app/reborn`:**
  - Background worker thread (`std::thread` + `mpsc`) for server browsing, cover thumbnails (server-resized `maxWidth=120`), cast dispatch, and 2–5s session progress polling + watch-state sync.

## Build Phases

1. **Phase 1 — Jellyfin Remote:** `Jellyfin.json` auth, Continue Watching, Movies/Shows/Seasons/Episodes browsing, `/Sessions` discovery & remote control, Remote Control screen.
2. **Phase 2 — Plex & Plezy Companion:** `Plex.json` (`X-Plex-Token`), `/hubs/continueWatching`, library browsing, GDM + `/clients` + Plezy Companion target.
3. **Phase 3 — Chromecast Video:** Extend existing `cast_play.rs` / `cast_v2` to send Jellyfin/Plex video URLs to `CC1AD845` + report progress back to Jellyfin/Plex.
4. **Phase 4 — AirPlay 1 & 2 Video:** Extend existing AirPlay 1 & 2 stack in `reborn-platform` to send `/play` HLS/MP4 video URLs + transport/scrub/volume controls + progress sync back to Jellyfin/Plex.
