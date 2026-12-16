# Upstream build 323 integration

The [upstream changes](https://github.com/SchulzCode/Y2Reborn/compare/93f6aa00...ddad8e05)
were merged into [jasii.28](https://github.com/jasii/Y2Reborn/commit/90071ba1)
in fc0cf100. The tips shared ancestor 93f6aa00. A merge preserves the IDs of all
182 fork-only commits and brings in the 13 upstream commits through ddad8e05
(1.0.0-beta.9.3.70). Keep the follow-up compatibility fixes with the merge.
The merge alone fails to compile.

## What changes on the player

| Area | What to try | Upstream commits |
| --- | --- | --- |
| Skins | Try Classic, Mono, Colour and Video. Classic fills the right half of Home with a moving cover. Skins can show song lengths, coordinate scrolling text and supply a separate Storage Usage page. | a1cd5f69, 73daa047, 31579dd9, e90359a5 |
| Seeking | Assign **Scrub Track** to a button. On Now Playing, turn the wheel to choose a time and press Select to seek. | a1cd5f69 |
| Artwork | Change songs. The previous cover can stay visible for up to three seconds while the next loads. A confirmed missing picture clears it earlier. Cover Flow and lists support skin pictures for missing covers, Play All and Shuffle All. Late artwork and library changes clear stale missing-cover flags. | 31579dd9, e90359a5, 021468d5 |
| Navigation | Leave Artists and reopen it from Home. Supported library and radio lists remember the row and scroll offset for up to 32 screen/filter combinations during the session. Album views without alphabetical sections suppress the misleading letter bubble. Favorites actions show a heart. | 81d920a5, 8f147e4e |

See the [skin reference](../skins.md) for layout details. List memory applies to
the screens named in [navigation.rs](../../crates/reborn-ui/src/navigation.rs).
The service browsers still manage their own navigation.

## Fork compatibility

- Six upstream commits record release versions 65 through 70. The workspace,
  lockfile and platform contract fixture retain 1.0.0-jasii.28. This integration
  creates no release and leaves the fork's update channel unchanged.
- Bluetooth and F89 fixes mentioned in upstream release subjects require the
  corresponding Y2Linux work. This branch changes only Y2Reborn.
- Absolute and relative seeks share the fork's cast seek delay, radio exclusions
  and stream checks. The button picker offers all 36 commands.
- Restored local tracks wait for library details. Streamed tracks can still
  request artwork without a local file size. New art clears the held cover and
  advances the fork's artwork revision. The production cast paths retain the
  ownership check so a held picture cannot be sent as the next song's cover.
- Both UI test suites are retained. The compatibility fixes and rustfmt changes
  follow the merge so the two source histories remain identifiable.

## Validation

The integrated sources passed `cargo fmt --all -- --check`, workspace Clippy
with all targets and warnings denied, and the optimized ARM build via
`tools/build/cross.sh`. The workspace run with one test thread passed 2,192
tests with 19 ignored. A previous two-thread run hit a directory cleanup
error in `readiness_and_recovery_preserve_pcm_frame_accounting`. That test
passed on the first and serial runs. The audio crate is unchanged.

The [jasii.28 platform](https://github.com/jasii/Y2Linux/commit/e34e5af)
returned `GATE OK` from `tools/development/platform-gate.sh`. These checks
do not exercise physical hardware.

## On-device checks before release

1. Switch among the four skins. Check Home, Cover Flow, missing artwork and long
   titles. Compare an alphabetic album list with one ordered by artist.
2. Reopen a local artist list and check its selection. Verify Settings still
   starts at the top and a changed library cannot leave focus outside the list.
3. Restart paused on a Navidrome song and a downloaded Audiobookshelf book.
   Check the restored cover before pressing Play, then change to a track without art.
4. Scrub local and streamed audio. Repeat on AirPlay and Chromecast, checking
   the receiver position, cover and connection after a track change.
