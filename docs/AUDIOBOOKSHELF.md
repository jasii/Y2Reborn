# Audiobookshelf on the Y2

Reborn can browse and play a self-hosted Audiobookshelf server over Wi-Fi: books, podcasts, series,
authors, narrators, collections and playlists. You can stream them or download them to listen with
Wi-Fi off. Your place, finished marks and bookmarks stay in step with the server and its web player.

Your server must be Audiobookshelf 2.26 or newer. Older servers are refused with a message saying
so.

## Setting up

Typing a password on the wheel is slow, so Reborn reads a small file instead. Make a file named
`Audiobookshelf.json` and copy it to the top folder of Internal Storage or the SD card:

    {"url": "https://abs.example.com", "alt_url": "http://100.64.0.5:13378",
     "user": "luca", "password": "secret"}

- `url` is the address of your server.
- `alt_url` is optional. Reborn tries it when `url` can't be reached, for example a home-network
  address as the first and a Tailscale address as the second. Whichever works is used first next
  time.
- `user` and `password` are your Audiobookshelf account.

Reborn waits quietly for Wi-Fi, signs in, saves a token and deletes the imported file.
A failed import leaves the file in place, including its password. Check Settings → Library →
Audiobookshelf for the import result. An existing account keeps working with its saved token.

If the server rejects the password, Reborn remembers the file path, size and modification
time to avoid repeating the same login at every boot. Correct the file and change its
modification time, or save credentials again in Web Setup to retry immediately. Remove an
obsolete setup file from the top folder of Internal Storage or the SD card if you no longer
need it.

You can also sign in with the on-screen keyboard: Settings, Library, Audiobookshelf.

Sign-in through a single-sign-on provider (OIDC) is not supported, because it needs a web browser.
Use an account that has a password.

## What Home, Audiobookshelf offers

The entry is hidden until you sign in. Then it shows, for the library you picked (a switcher appears
when the server has more than one):

- Continue Listening, Recently Added and Continue Series.
- Books, sortable by title, author, date added or length.
- Authors, Narrators, Series, Collections and Playlists.
- Downloaded, the books and episodes saved on the player.
- Search, with the on-screen keyboard.
- For a podcast library: Podcasts and Latest Episodes.

A book page shows the cover, author, narrator, series number, length and where you are ("Chapter 3
of 12, 45 %"). From it you can continue or play, start over, open the chapters and bookmarks,
download or remove the download, mark the book finished or not finished, take it off Continue
Listening, and add it to a playlist or collection.

## Streaming and downloading

Streaming starts a play session on the server. To resume a book or open a container such as M4B,
the player requests just the parts of the file it needs. This requires HTTP byte ranges through
any proxy between the player and your server. When a large file comes back in full instead,
the player prompts you to download the book. The next file can load ahead once the current one
is available locally. Wi-Fi stays on during streaming.

In Now Playing, press Select and choose Go to Book or Go to Podcast to return to Audiobookshelf.
Chapters, speed, the sleep timer and smart rewind work as they do for local books.

A download saves the book's files to the player, so it plays with Wi-Fi off. Books go to
`Audiobooks/<Author>/<Title>/` and podcast episodes to `Podcasts/<Podcast>/`, on Internal Storage or
the SD card (your choice in settings). Downloaded books also show up in the normal Audiobooks
screen, with their chapters. Downloads run one file at a time, carry on after a break, and stop when
less than 200 MB would be left. Remove Download deletes the files again.

## Listening offline

Before leaving Wi-Fi, check **Audiobookshelf → Downloaded** for the books you want.
The Audiobooks app can stay hidden. **Continue Listening** shows unfinished downloads
with a saved position when you are offline. **Downloaded Only** in Audiobookshelf settings
keeps the same view on Wi-Fi. It filters browsing and still lets the player send listening
progress and pending edits when the server is reachable. In a podcast library, open
**Downloaded** to play saved episodes. Offline, this is the only list for that library.

You can browse saved books by author, series and narrator or search for them. Playlists
and collections use the membership last retrieved from your server and show only books
on this player. Open a list on Wi-Fi before a trip to confirm the order. Start playback
from that list to keep its order when **Continue to Next Book** is on.

While offline you can add, rename or delete bookmarks and change a book's finished status.
The player keeps pending edits across restarts. Reconnect to sync them. When you mark
a book finished offline and then listen to it on another device, the Y2 checks for
newer server progress before sending the change. Keep the Y2 clock accurate for this
comparison. If you sign out, saved positions and unsent listening sessions stay on
the player for the same server and account.

## Progress and bookmarks

While you listen to a streamed book, your place is sent to the server about every 15 seconds and
when you pause, change chapter or stop. When you open a book, the newer of the server's place and
the player's place wins, so pausing on the player and opening the web player picks up at the same
spot.

Downloaded books also report your position about every 15 seconds while connected. Listening time
is saved separately and uploaded when you pause, switch books or finish. Offline sessions and
bookmarks wait for Wi-Fi. Hold Select on Now Playing to add a bookmark (named after
the chapter and time, and editable); the book page lists them for jumping, renaming and deleting.
Bookmarks made on the server or in the web player show up on the player, and the other way round.

## Podcasts

A podcast page lists episodes newest first, with a marker for the ones you've played. You can stream
or download an episode and mark it played. Latest Episodes gathers the newest across all your
podcasts.

Podcasts can download new episodes by themselves. Turn on Auto-download Podcasts in settings: when
the player is on Wi-Fi and the charger, it fetches the newest 3 episodes of the podcasts you chose.

## Playlists, collections and the next book

Playlists and collections play in order. Add or remove books from a book page. When a book ends,
Reborn carries on with the next book in its series, or else the next in the playlist or collection
it was started from (this can be turned off in settings). A book that was started earlier resumes
where you left it.

## Stats

Listening stats show total time, days listened, minutes this year, a seven-day bar row and your top
books, as the server reports them.

## Settings

Settings, Library, Audiobookshelf:

- Server, Alternate Address and User.
- Test Connection, which checks the server and your sign-in.
- Libraries: switch off any library you don't want to see.
- Cache Size (256 MB to 4 GB) and Clear Cache, for streamed files.
- Download Location: Internal Storage or SD Card.
- Keep Next Books Offline (0 to 3): after you finish a book, download the next ones in its series or
  playlist.
- Auto-download Podcasts (Wi-Fi and charger).
- Sign Out removes the sign-in from the player; your settings stay.

## Limits

- You can seek within a verified range stream or a downloaded file. A plain sequential stream
  started at the beginning must finish caching before you can scrub through it.
- No sign-in through single sign-on (OIDC).
- Server 2.26 or newer only.
- No ebooks, PDF reading or read-along; this is for listening.
