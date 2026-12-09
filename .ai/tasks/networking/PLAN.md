# Networking: Immich-style local/external endpoints for every service

Goal: every service (Plex, Jellyfin, Immich, Audiobookshelf, Navidrome, SubWave) is set up like
Immich's mobile app "Networking" page:
- Automatic URL switching toggle (default on).
- Local network: a Wi-Fi name (SSID) and a server URL used only while the player is on that Wi-Fi.
- External network: an ordered list of URLs tried top to bottom.
- Current server address: the address that last answered.
Web Setup (phone page) is where it is edited; the same optional fields go in the import files.

## Model (reborn-platform, new module `endpoints.rs`)
```rust
pub struct Endpoints { pub auto_switch: bool /*default true*/, pub local: Option<Local>, pub external: Vec<String> }
pub struct Local { pub ssid: String, pub url: String }
impl Endpoints {
    pub fn from_legacy(url: &str, alt_url: Option<&str>) -> Self; // url -> external[0], alt_url -> external[1]
    pub fn ordered(&self, ssid: Option<&str>) -> Vec<String>;     // local first when auto_switch && ssid == local.ssid (exact, case-sensitive), then external in order, no duplicates, trailing slash trimmed, empty dropped
    pub fn validate(&self) -> Result<(), String>;                 // http/https only, <= 8 external, each <= 512 chars, ssid 1..=32 bytes
}
pub struct Chooser { /* Mutex<Option<String>> last good */ }     // shared across clones of a client (Arc)
impl Chooser { pub fn order(&self, ep:&Endpoints, ssid:Option<&str>) -> Vec<String> /* last good first if still in list */; pub fn good(&self, url:&str); pub fn current(&self)->Option<String>; pub fn reset(&self) }
```
Serde: stored state keeps legacy `url`/`alt_url` readable (migration) and writes the new fields
(`auto_switch`, `local`, `external`). Reading an old file must give the same behavior as today.

## Layout revision (Joseph, 2026-12-09, Radarr-app style; supersedes card layout below)
Per service, sections in this order:
- CONNECTION: Primary address (= external[0]), credentials as today, Custom headers (optional, name/value pairs sent on EVERY request to that service, on every address). Extra fallback addresses (external[1..]) under "Backup addresses".
- Status box: "Connected to local address" / "Connected to primary address" / "Not connected", with URL and server version when known. "Test connection" button.
- LOCAL NETWORK: "Local connection switching" toggle (= auto_switch, default on; use local address while on home Wi-Fi), Local connection address (local.url), Local network SSID (local.ssid) with "Use current Wi-Fi" button (fills the Y2's SSID).
So add to the model: `headers: Vec<Header{name,value}>` (<= 8, name token chars only, no CR/LF in value, block Host/Content-Length/Transfer-Encoding/Connection; values are secret like tokens: never returned by /status, only names + masked flag). Clients apply headers on every request (Plex, Jellyfin, Immich, Audiobookshelf, Navidrome, SubWave, incl. image/stream fetches where practical). Import files get optional `headers: {"Name":"value"}`.
Step 4 adds `POST /test/<service>`: server-side probe from the Y2 of the ordered addresses; returns {ok, address, kind: "local"|"primary"|"backup", version?, error?}.

## Clients
Plex, Jellyfin, Immich, Audiobookshelf already iterate `bases: Vec<String>` (main then alt) in their
send loops. Replace the construction of `bases` with `Endpoints::ordered(current ssid)` through a shared
`Chooser`, call `chooser.good(base)` after a successful call, so the next call starts there.
Navidrome (subsonic.rs) and SubWave have a single URL today: give them the same endpoints + fallback
loop (network failure => next base; HTTP errors are not network failures).
Plex keeps its own discovery (plex/connections.rs): the typed endpoints feed the probe list as the
"typed" candidates instead of url+alt_url.
Current SSID: from the wifi module (crates/reborn-platform/src/wifi.rs, wpa status). Provide
`wifi::current_ssid() -> Option<String>` if missing (cheap, cached a few seconds). Clients must take it
via a small closure/trait so tests can fake it.

## Import files (Plex.json, Jellyfin.json, Immich.json, Audiobookshelf.json, Navidrome.json, SubWave.json)
Keep `url` and `alt_url`; add optional `local: {"ssid","url"}`, `external: [..]`, `auto_switch: bool`.
If `external` is present it wins over `url`/`alt_url`.

## Web Setup (stage 2, after stage 1 merges)
- /status (after PIN login) returns, per service, `{connected: bool, endpoints?: {auto_switch, local, external}, current?: url}`
  - never tokens/keys/passwords. Keep existing boolean keys for compatibility.
- Save/forget routes accept the endpoint fields for every service (Navidrome, SubWave included).
- setup.html card layout per service, like Immich's Networking page: Current server address line with
  status, "Automatic URL switching" toggle, Local network (Wi-Fi name, Server URL, button "Use current
  connection" fills the Wi-Fi name the Y2 is on), External network list (ordered, Add endpoint, remove,
  move up/down). Keep the 2026-12-09 patterns: in-place patching, labels, validation, aria-live, confirm
  Disconnect. Mobile first.

## Acceptance
- Old stored files and import files behave exactly as before.
- On the matching Wi-Fi, the local URL is tried first; elsewhere or with auto_switch off, external in order.
- After a success the working address is tried first next time; after a network failure the next one is tried.
- Navidrome and SubWave fall back too.
- Unit tests for ordered(), Chooser, migration from url+alt_url, import parsing; platform gate style checks pass
  (fmt, clippy -D warnings, tests in the Docker check image).

## Steps
1. [ ] platform: endpoints.rs + wifi::current_ssid + tests
2. [ ] wire Plex, Jellyfin, Immich, Audiobookshelf clients + credentials migration + import files
3. [ ] Navidrome + SubWave endpoints and fallback
4. [ ] Web Setup: /status, routes, setup.html cards, contract test
5. [ ] preview fixture / device Info page shows the current address where it shows the server today (check)
