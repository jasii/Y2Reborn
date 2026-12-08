# Navidrome fork

This is a fork of [SchulzCode/Y2Reborn](https://github.com/SchulzCode/Y2Reborn) that adds a Navidrome (Subsonic)
client: browse, stream and sync albums and playlists from a Navidrome server. The plan is in
`.ai/tasks/navidrome/PLAN.md`. The version carries a `+navidrome` suffix so the build is easy to recognise.

## Official updates are off

Official Wi-Fi updates would replace this build with upstream Reborn, so they are disabled.
`reborn_core::OFFICIAL_UPDATES` is `false`: the update worker refuses the check and download tasks, the
background update watch never runs, and Settings → System → Software Update shows "Updates are off in this
build". To update the device, build a new image from this fork.

## Building into a Y2Linux image

Point Y2Linux at this checkout:

    Y2_REBORN_SOURCE=/path/to/Y2Reborn.navidrome <the usual Y2Linux build command>

Without it Y2Linux builds `../Y2Reborn`.

## Pulling upstream

    git fetch upstream
    git merge upstream/main

The fork's changes outside the Navidrome code are small (the `OFFICIAL_UPDATES` switch and the version suffix),
so conflicts should be rare. Keep `OFFICIAL_UPDATES = false` when resolving them.
