# Spotify on the click wheel

This review compares the player controls and default 480 × 360 previews with
Music, Navidrome and Audiobookshelf. The previews use sample metadata. They
cannot establish server permissions, response times or physical button timing.

## What changed

| Task | Previous experience | Current experience |
| --- | --- | --- |
| Keep listening while browsing | Little to do with a highlighted song except play it | Hold Select to like it or add it to a personal playlist. Tap still plays. |
| Act on the playing song | Spotify, Sleep Timer and Stop Spotify | Song actions appear first. The playlist picker keeps the chosen track if playback advances. |
| Start an album or playlist | Open it, then select Play All | Hold Select on the collection and choose Play All. Albums also have library actions. |
| Recognize a song | Artist competed with the title for horizontal space | Artist and available duration share a second line, as in Navidrome. |
| Manage the account | Disconnect sat beside everyday listening actions | Account contains Web Setup and Disconnect. Confirmation starts on Cancel. |
| Sign in after boot | The user had to guess when to try again | Web Setup and the player explain the clock wait and continue automatically. |

## Browsing and playback

- **Spotify → Search** uses the shared keyboard and microphone. The query goes
  to Spotify on submission. Each search requests up to 12 songs, albums,
  artists and playlists per category. Global search matches the pages already
  loaded on the player and offers **Search Spotify Online** for the full catalog.
- **Albums and Artists** sort alphabetically across loaded pages. Spin the
  wheel quickly to jump by letter. Songs in a playlist keep the server order.
  [Indexed rows](../../crates/reborn-ui/src/spotify_menu.rs) format the visible
  slice. The list still retains metadata for the pages already fetched in RAM.
- **Artwork** uses the shared thumbnail cache. A missing image leaves the
  initials visible. Playlist artwork depends on the picture supplied by Spotify.
- **Large lists** use a [continuation cursor](../../tools/spotify-metadata/reborn-spotify-metadata/src/main.rs)
  instead of stopping at 300 rows or 60 albums. The helper hydrates at most
  100 songs per slice and visits up to ten albums per All Songs request. It
  can still read the full playlist ID list to preserve order.
- **Refresh** keeps rows visible while rechecking a list on Wi-Fi recovery or
  when returning after a minute. The player tries to preserve focus by URI.
  Hold Select to check the saved state of a song or album. An artist page
  offers Follow or Unfollow.
- **Add to Queue** appends to Spotify's queue. **Toggle Shuffle** changes
  Spotify's playback state. Both check the active device and send its ID
  with the request. A second Y2 with the same Connect name on the same
  account cannot be distinguished by name. These controls require Spotify
  Premium, an active session and permission to control playback.
- Spotify remains streaming-only. The player does not cache audio for offline use.

## Spotify references

- [Check saved items](https://developer.spotify.com/personal/documentation/web-api/reference/check-library-contains)
- [Add to queue](https://developer.spotify.com/personal/documentation/web-api/reference/add-to-queue)
- [Toggle shuffle](https://developer.spotify.com/business/documentation/web-api/reference/toggle-shuffle-for-users-playback)

## Device checks

- Start Web Setup just after boot. Cancel during clock sync, then start again.
  Check that the code arrives without repeated taps once time is trusted.
- Play A, highlight B, hold Select and like B. Verify B in the phone app and
  confirm A keeps playing. Remove B from Liked Songs and verify the list.
- Open Add to Playlist for A. Advance to B on the phone, then select a test
  playlist. Confirm only A was added once. Repeat with Back to check cancellation.
- Hold an album, choose Play All, then navigate to its artist from a song.
  Check long titles and missing artwork in the default and Classic skins.
- Disconnect Wi-Fi while loading More. Confirm the current page remains
  readable and Retry More recovers after reconnecting.
- Open Account → Disconnect and tap Select on the default Cancel option.
  Confirm playback and sign-in survive.

- Search Spotify for an artist by voice before opening any library lists.
  Select a song, then try an album, artist and playlist from the same results.
- Scroll beyond song 300 in a playlist. Open a large artist discography.
  Verify that newly loaded rows preserve order and do not reset focus.
- While Spotify plays on the Y2, add another song to Queue. Toggle shuffle from
  Now Playing. Confirm both changes on the phone. Switch playback to the phone
  and verify that the Y2 does not edit the phone's queue.
