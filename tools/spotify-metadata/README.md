# reborn-spotify-metadata

The helper Reborn runs to list a Spotify library (playlists, Liked Songs, saved
albums, followed artists and their songs): `crates/reborn-platform/src/spotify.rs`
(`browse`) is its only caller. Ported unchanged in substance from PiPod-OS's
`pipod-spotify-metadata`, over the vendored [housecat](https://github.com/ambb205/housecat)
crates (`vendor/housecat`, MIT).

Its own Cargo workspace, outside Reborn's: see `../spotify/README.md` for why and
how to build and install it. To try it against a signed-in player's state:

```sh
REBORN_SPOTIFY_CACHE_DIR=/data/reborn/state/spotify/cache/oauth \
    reborn-spotify-metadata playlists
```

## Browsing sessions

The player runs the helper with `--session` on a private socket pair. Each
line is a JSON array of three strings (command, argument and cursor). The
response is one listing JSON line or an error line (`auth`, `offline` or
`failed`). A single connection handles successive pages, searches and
library views. Playback uses a separate spotifyd connection.

Reborn expires the helper after 45 idle seconds and closes it on suspend,
Wi-Fi loss or an account change. Install matching versions of the helper
and player together. The one-shot commands above remain available.

## Tests

From the parent of Y2Reborn, run
`cargo test --locked --workspace --manifest-path Y2Reborn/tools/spotify-metadata/Cargo.toml`.
This keeps Cargo outside the firmware workspace's vendored dependency configuration.
The seven [Housecat fixtures](https://github.com/ambb205/housecat/tree/5c23494c8cbf4c85d2af2c26c922a4ffcfec2fe8/crates/housecat-metadata/tests/fixtures)
restore the sample responses used by the metadata tests. They stay on the build host.
