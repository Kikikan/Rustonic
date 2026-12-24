# Decisions

Choices made along the way that the plan leaves open, or where it was not followed to the letter.

## Milestone 1

- **Crate name.** The package stays `Rustonic`, as IntelliJ created it. The program and the image are called `rustonic`.
- **Environment variables.** `RUSTONIC_` plus the setting in capitals, with `__` after the section name. Unknown `RUSTONIC_` variables are logged and ignored, because engines such as Kubernetes add some of their own. Music folders are a list of tables and can only be set in the file.
- **Unknown settings in the file** stop startup, so that a typing error cannot go unnoticed.
- **Secret files** are read at startup. A missing or empty one stops startup, even before the milestone that uses it.
- **An unavailable music folder** is only a warning, because the disk may be mounted later.
- **First migration.** It creates only `users`, whose columns the plan lists. Each later table arrives with the milestone that uses it.
- **Alpine Linux** is the base image, because its ffmpeg package is small. The program is therefore linked against musl.
- **Stopping.** Open requests get 5 seconds to finish, then their connections are closed. The whole stop stays under the 10 seconds of the contract.
- **SQLite temporary files** are kept in memory, because the container has no writable `/tmp`.
- **Extra crates.** `serde`, `serde_path_to_error`, `toml` and `tracing-subscriber` are not in the plan's table. They read the configuration, name the setting in error messages and print the log.

## Milestone 2

- **Accepted advisory.** `openidconnect` 4.1 depends on `rsa` 0.9, which has RUSTSEC-2023-0071. It leaks private keys through timing, but the server only checks signatures with the provider's public keys. The owner approved ignoring this one advisory on 2026-12-20. Remove the exception when `openidconnect` moves to `rsa` 0.10.
- **The state is also kept in a cookie**, so a sign-in can only be finished in the browser that started it. The database holds only its hash.
- **Starting a sign-in is a POST request**, because it changes the database. The origin check covers it like every other form.
- **Shared-secret signatures** are refused because the token verifier is never given the client secret, whatever the provider's discovery document offers.
- **Signing keys** are loaded with the discovery document and loaded once more when a signature cannot be verified, because providers change their keys. Other changes to the discovery document need a restart.
- **A failing userinfo request refuses the sign-in.** Continuing without it could miss the groups.
- **A groups claim that is neither a string nor a list** counts as missing.
- **Display name.** It is the username claim, updated at every sign-in. The username in the database never changes.
- **Taken usernames** are compared without regard to ASCII case, so `Ann` and `ann` cannot both exist. A user without a username claim is called `user`, with a number if needed.
- **Refused, disabled and deleted users.** A refusal because of a group ends all sessions and sets `sign_in_refused`, and the next successful sign-in clears it. Signing in does not bring back a disabled or deleted user.
- **Signing out** ends the session here, not at the provider.
- **Certificates** are checked against the system's certificate store, so a provider with a private certificate authority can be used.
- **Extra crates.** `reqwest`, in the version `openidconnect` uses, and `serde_json`. Tests also use `rsa` to create keys for the fake providers.

## Milestone 3

- **Response attributes.** `version` is `1.16.1`, the newest Subsonic API version, and `type` is `rustonic`. XML carries the Subsonic namespace. JSON keeps real booleans and numbers, although some examples in the spec put them in quotes.
- **`v` and `c` are not required.** The spec lists them as required, but refusing requests without them would only break careless apps.
- **Formats.** An unknown `f` gets XML. `f=jsonp` without a valid function name for `callback` gets error 10 in JSON, so nothing the client sent reaches a script.
- **`getOpenSubsonicExtensions` needs no API key**, as the spec requires. Every other method checks the key first.
- **Methods that are not there yet** answer error 0 with a message that names the method. `createUser`, `updateUser`, `deleteUser` and `changePassword` answer error 50 with a `helpUrl`.
- **Order of the sign-in checks.** `apiKey` with any of `u`, `p`, `t` or `s` is error 43. Without `apiKey`, `t` or `s` is error 41 and `p` is error 42, both with a `helpUrl`. Nothing at all is error 10.
- **Error 44** covers unknown and revoked keys, disabled, deleted and refused users, and paused keys. The message says which, because only the key's holder can see it. A paused key's error links to the account page.
- **Failed attempts.** Only unknown keys count, because the other errors guess nothing. After 10 in a minute from one address, every request from it gets HTTP 429 with `Retry-After: 60` until the minute ends, even one with a correct key. The count lives in memory, so a restart clears it.
- **Client address.** From a trusted proxy, `X-Forwarded-For` is read from the right, and the first address that is not a trusted proxy is the client. Anything to its left could be made up.
- **Last use.** It is written at most once an hour per key, so that music apps do not write to the database with every request. The account page shows the date.
- **Revoked keys** keep their row with `revoked_at`, and the account page no longer lists them. Key names are 1 to 100 characters and need not be unique.
- **Paused keys.** With `max_login_age`, keys pause at the moment the last sign-in is exactly that old. The account page shows the date, or that the keys are paused.
- **`getUser` and `getUsers`.** Usernames are compared without regard to ASCII case. The roles are the same for everyone: streaming, downloading, cover art, playlists and scrobbling are on, and features of later milestones are off. `settingsRole` is off, because nothing can be changed through the API. `email` is not sent, and `folder` is left out until music folders get IDs in milestone 4. `getUsers` lists disabled users too, but not deleted ones.
- **Not yet: schema tests against the OpenAPI file.** The plan's testing section asks for them. The responses so far are checked field by field instead. The schema tests should come with the browsing responses of milestone 5, when there is more to check.
- **Extra crates.** `form_urlencoded` reads repeated parameters from queries and form bodies; it was already in the build through `axum`. The `form` feature of `axum` reads the account page's form.

## Milestone 4

- **Paths are stored relative to their music folder**, so moving the whole folder to another mount point keeps every ID. Music folders keep their ID by name. A folder removed from the configuration has its tracks hidden, and they come back if it is added again within 30 days.
- **Moved files** are recognized by a fingerprint: a hash of the size and of 64 KiB from the start, middle and end of the file. The plan asks for a hash of the audio data, but finding the audio data differs for every format, and for a moved file the whole file is the same anyway. A file retagged in place keeps its ID by its path. A file moved and retagged at the same time gets a new ID.
- **Stars and playlist entries** follow the track ID, but their tables arrive in milestone 7. The test that they survive a move and a retag belongs there; milestone 4 tests that the ID survives.
- **Vanished files** are hidden at once and come back with the same ID if they reappear. After 30 days they are removed, and then so are albums, artists, genres and images that nothing refers to any more.
- **A folder is left as it was** when it cannot be read, or when it has no audio files although tracks were known in it. Files below a subfolder that cannot be read keep their state as well.
- **Unreadable files** are logged and skipped, and remembered with their size and modification time, so that they are read again only when they change.
- **What is scanned.** Files with the extensions mp3, flac, ogg, oga, opus, m4a, m4b, aac, wav, aif, aiff, wv, ape and mpc; the format itself is recognized from the content. Names starting with a dot are skipped. Links to files are followed, links to folders are not, so that a loop cannot occur. Names that are not valid text are skipped with a warning.
- **Albums.** Grouped by the MusicBrainz release ID if there is one, otherwise by album artist, album name and year, without regard to case. Without an album artist, the track artists are used, unless the compilation flag is set: then the album artist is `Various Artists`. Missing tags become `[Unknown Artist]` and `[Unknown Album]`, and a missing title becomes the file name.
- **Several artists** come from multi-value tags only: `ARTISTS` and `ALBUMARTISTS`, or repeated artist tags. Text such as `A & B` or `A feat. B` is not split, because names like `Simon & Garfunkel` would break. The text as written is kept for display.
- **Sort names** drop one leading article (`The`, `El`, `La`, `Los`, `Las`, `Le`, `Les`, the Subsonic default) and accents, and are in lower case. Sort tags such as `ARTISTSORT` are not used yet.
- **Covers.** In each folder, an image named `cover`, `folder`, `front` or `album` is preferred, in that order, then any other image. Only JPEG, PNG and WebP count, recognized from the content. Embedded pictures prefer the front cover. An album's cover is its folder's image, otherwise an embedded picture. Each distinct image is stored once, by its hash, with the place it was last seen.
- **When scans run.** At startup, after `scan.interval`, when an administrator calls `startScan`, and 3 seconds after the last change in a watched folder. One scan runs at a time. A folder that cannot be watched is scanned on the interval only.
- **`startScan` is for administrators.** The spec does not say who may call it. `getScanStatus` is for everyone: during a scan, `count` is the number of files looked at; between scans, the number of tracks.
- **`getUser` lists the user's music folders** in `folder`. See "Access to music folders" below.
- **Licences.** `notify` is CC0-1.0 and one of its dependencies is BSL-1.0. Both are compatible with AGPL-3.0-or-later and are now allowed in `deny.toml`.
- **Extra crate.** `unicode-normalization` removes accents for sorting.
- **Speed.** With a release build on Windows, a first scan of 20,000 small MP3 files took about 100 seconds, and a scan without changes took half a second.

## Milestone 5

- **Migration 0005** adds totals to albums and artists (songs, duration, first genre, number of albums), and folded text for search to tracks, albums and artists. The scanner fills them in. To fill them for libraries scanned before, the migration resets every track's modification time, so the first scan after the upgrade reads all tags again. Migration 0004 was already in use and is unchanged.
- **IDs** have a type prefix: `ar-`, `al-`, `tr-`, `dir-`, and `ca-` for cover art. Music folders keep their whole-number IDs, as the spec requires. An ID of the wrong type, or one that names nothing, gives error 70.
- **Two views of one library.** The folder endpoints (`getIndexes`, `getMusicDirectory`) show the real folders. `getMusicDirectory` also opens `al-` and `ar-` IDs, because `getAlbumList` and `search2` return albums as folders with album IDs, like other servers do. The tag endpoints list album artists. An artist who only appears on other artists' albums can be found by search, and `getArtist` then shows those albums.
- **Missing files** are hidden everywhere: tracks that are missing, albums without shown tracks, and artists without such albums.
- **Indexes** go by the first letter of the sort name, so `The Beatles` is under B and `Ákos` under A. Names that do not start with a letter are under `#`. `lastModified` is the time of the last change to any track. `sortName` shows the name without its leading article, such as `Beatles`.
- **Album lists.** `frequent`, `recent`, `highest` and `starred` return empty lists until play counts, ratings and stars arrive in milestone 7. `byYear` from a later year to an earlier one lists the newest first, as the spec describes.
- **Limits.** Counts and sizes above 500 are lowered to 500. Negative numbers and anything that is not a whole number give error 0. An unknown `musicFolderId` gives error 70. An offset past the end gives an empty list.
- **Search.** Each word of the query must appear in the title, artist or album, without regard to case or accents, so `akos` finds `Ákos`. Quotes around the whole query are ignored, so `""` and an empty query list everything, ordered by sort name and ID so that pages do not overlap. Words match anywhere in a word, through `LIKE`, which reads every row. This is fast enough for tens of thousands of tracks; a full-text index can come later if large libraries need it. The old `search` method combines its fields into one query, and `newerThan` is in milliseconds.
- **Song details.** `genre` is the first genre of a song, and an album's genre is the first genre of its first song. Durations are rounded to whole seconds. `created` is when the track was first scanned, in UTC.
- **Cover art.** `getCoverArt` accepts cover IDs and also album, song, folder and artist IDs. A song's cover is its folder's image, then its embedded picture, then its album's cover. An artist's cover is the cover of their newest album, as servers have no artist images.
  - Without `size`, the original file is sent. With `size`, the image is made to fit in a square of that size, at most 1200 pixels, keeping its proportions, and sent as JPEG. Images are never enlarged: if the original already fits, it is sent as it is.
  - Resized copies are kept in `cache_dir/covers`, named by the image's hash and size, written to a temporary file first. The cache has no size limit: it holds at most one copy per image and requested size, and can be deleted at any time.
  - Memory: image files over 32 MiB are refused. Images wider or taller than 10,000 pixels, or needing more than 64 MiB to decode, are not resized; their original is sent. At most 2 images are resized at once.
  - Only JPEG, PNG and WebP are decoded, through the `image` crate with its other formats turned off.
- **`getAvatar`** gives error 70: users sign in through the identity provider, which does not share pictures.
- **Schema checks.** `tests/schema/openapi.json` is a pinned copy of the OpenSubsonic API description, version 1.16.1 (Apache-2.0). The integration tests check every JSON answer against it, so all earlier endpoints are now checked as well. Empty lists are sent as `[]`, which the schema allows.
- **New crates.** `image` resizes covers, and `jsonschema` is used by the tests only.
- **MusicBrainz IDs in MP3 files** are also read from ID3 frames with the Vorbis names `MUSICBRAINZ_ALBUMID` and `MUSICBRAINZ_TRACKID`, which ffmpeg writes when it converts a FLAC file. Without them such an MP3 became an album of its own next to the FLAC album. lofty only knows the names MusicBrainz Picard writes, such as `MusicBrainz Album Id`.
- **Speed.** With a release build on Windows and 20,000 tracks by 500 artists, `getArtists` took about 1 ms, searches 6 to 10 ms, a page of 500 songs from `search3` 40 ms, and the other lists between 1 and 25 ms.

## Milestone 6

- Both media endpoints serve the original bytes with the catalogue's audio type. `download` marks the response as an attachment. The stream options for bitrate, format and offset are described under milestone 9.
- `stream` and `download` return XML for Subsonic errors, regardless of `f`, as the endpoint docs specify. A range failure uses HTTP 416 and reports the file length in `Content-Range`. [Stream](https://opensubsonic.github.io/docs/endpoints/stream/) [Download](https://opensubsonic.github.io/docs/endpoints/download/)
- `tower-http` serves single byte ranges on GET. A request for multiple ranges, an unknown range unit, or a request with `If-Range` gets the whole representation. HEAD returns the full file's headers without a body. Form POST also returns the full file. [HTTP range semantics](https://www.rfc-editor.org/rfc/rfc9110.html#section-14.2)
- **Missing permissions** are the most common problem in containers, so they are explained wherever the server opens files: the configuration, secrets, `/data`, `/cache`, music and covers. The log names the server's user, the owner and mode of what is in the way, and what to change. A scan gives one such message with a count, not one per file, and the administrator page shows it too. A song that may not be read gives error 0 and says so, not error 70.
- Files that may not be read are tried again with every scan. Other unreadable files are remembered until they change, but correcting permissions does not change a file's modification time.
- `scripts/container-check.sh` stops the server during a real stream, and checks the messages for missing permissions.

## Milestone 7

- Migration 0006 adds user-scoped annotations, playlists, queues, bookmarks and now-playing state. Foreign keys remove references when a track is purged. While a track is marked missing, it is hidden and can return with its existing references. Playlist and queue entries keep duplicates and order.
- Catalogue responses and personal album lists use the caller's stars, ratings and play history. Album play counts and last-played times come from the user's visible tracks on that album. `getTopSongs` accepts an artist ID or name and ranks by the caller's local play counts. The legacy endpoint documentation describes Last.fm as the source. [getTopSongs](https://opensubsonic.github.io/docs/endpoints/gettopsongs/)
- `averageRating` is the average of all users' ratings, rounded to two decimals, and is left out without any. Users who are disabled, refused or deleted do not count, as in `getNowPlaying`. On a server with few users, it can reveal what the others rated. The `highest` album list still uses the caller's own ratings. Added on 2026-12-24 at the owner's request.
- `getNowPlaying` returns what all users play, as the spec describes. Stars, ratings and play counts in it are the caller's own. Users who are disabled, refused or deleted are left out. The playlist username filter is available to admins and still applies the current caller's visibility rules. All signed-in users can read public playlists, and only the owner can edit or delete one. [getPlaylists](https://opensubsonic.github.io/docs/endpoints/getplaylists/) [NowPlayingEntry](https://opensubsonic.github.io/docs/responses/nowplayingentry/)
- `scrobble` accepts repeated IDs and times. A submission counts each play and retains the most recent listening time. A now-playing notification updates the display. `reportPlayback` tracks one song timeline per player and estimates position during playback. A player is an API key together with the app's name (`c`), so two apps, or two devices with their own keys, do not disturb each other. A matching stop counts once after half the track or four minutes of playback, whichever is shorter. Any report marked `ignoreScrobble` suppresses counting for that timeline. A playing timeline stops accepting updates 30 minutes beyond its estimated end. A paused one can always be resumed, but `getNowPlaying` hides it after 30 minutes. Timelines without news for 7 days are removed. [scrobble](https://opensubsonic.github.io/docs/endpoints/scrobble/) [reportPlayback](https://opensubsonic.github.io/docs/endpoints/reportplayback/)
- The two queue formats share one saved queue. The index-based endpoint can select a particular occurrence of a repeated track. If the current track goes missing, reads select the first remaining track at position zero. `scrobble` and the queue endpoints skip songs that were purged and save the rest, because apps send them later, when some songs may be gone. Songs whose files are only missing are kept. Error 70 is left for requests in which no song is known. Form requests can be up to 1 MiB so clients can send large playlists and queues. [savePlayQueueByIndex](https://opensubsonic.github.io/docs/endpoints/saveplayqueuebyindex/)
- Corrected tags can give an album a new ID. When the old album shows no more tracks, its stars and ratings move to the album its last track went to. If both have one, the earlier star and the new album's rating are kept. The same goes for an artist whose name is corrected: the artist at the same place in the tags takes over. If the number of artists changed, it is unclear who that is, and nothing moves.

## Milestone 8

- SCIM is mounted when `scim.token_file` is set. It uses a bearer token from that file, with a fixed-length digest comparison through `subtle`. Discovery advertises full replacements and no PATCH, filters, sorting, password changes, ETags, or bulk operations. Both resource collections page in stable ID order, at most 100 records at a time. Groups store user memberships for provisioning. Since 2026-12-24 they also give roles; see "Roles from the user sync". [SCIM protocol](https://www.rfc-editor.org/rfc/rfc7644) · [SCIM core schema](https://www.rfc-editor.org/rfc/rfc7643)
- A SCIM user matches an account by the configured issuer and exact `externalId` / OpenID Connect `sub`. Pocket ID can find previously signed-in users in its initial listing. Authentik can adopt a matching OIDC-only account on its first POST. A second POST for an already provisioned user returns 409. Usernames used by music apps stay stable through upstream renames. A user’s `externalId` is immutable after creation. [Pocket ID provisioning](https://pocket-id.org/docs/configuration/scim) · [authentik SCIM provider](https://docs.goauthentik.io/add-secure-apps/providers/scim/)
- A provider disable ends sessions and blocks existing keys until access is restored. Deletion also revokes those keys, removes group memberships and hides the account. Provisioning the same subject again restores the account and its personal library data. The user must sign in and create new keys.
- The administrator page shows account and scan status and the last successful SCIM request recorded by this server. SCIM has no notification for completion of a whole synchronization run. A local disable persists independently of the provider’s active flag. While SCIM is on, re-enabling clears only the local disable. With SCIM off, the provider can no longer undo its own disable or deletion, so the page also lists deleted users, and re-enabling restores the account. Turning SCIM off alone restores nobody. Administrators can change access for other accounts.
- While SCIM is on, the display name of a provisioned user comes from SCIM, and signing in does not change it. For everyone else it is the username claim, as in milestone 2.

## Milestone 9

- **Formats**: the server converts to MP3 and to Opus in Ogg, with one or two channels. Other targets, such as AAC or FLAC, and HLS are not offered.
- **When `stream` converts**: if the app asks for MP3 or Opus and the song is something else, if the song has a higher bitrate than `maxBitRate`, or if `timeOffset` is not zero. Without a usable `format`, the result is MP3, or Opus for an Opus song. An unknown `format` is only a preference and is ignored. `format=raw` always returns the original, whatever else is asked for. [stream](https://opensubsonic.github.io/docs/endpoints/stream/)
- **Bitrates** come from a fixed list, 32 to 320 kbit/s for MP3 and 32 to 160 for Opus. A lossy song is not converted to more than the next step above its own bitrate.
- **Jobs**: ffmpeg writes into a file in `/cache/transcodes` as fast as it can, and requests read that file while it grows. So a paused app does not occupy one of the `max_jobs` places for the length of a song. Equal requests share one job. Further requests wait for a place. When the last reader leaves, ffmpeg is killed and the unfinished file removed.
- **Cache**: finished results are kept, also those that start at an offset, and answer byte ranges. The key contains the song's path, fingerprint and modification time, so a changed song is converted again. After each job, the results that were not used for the longest time are removed until `cache_size` is kept. Running jobs and covers do not count. The default is 500 MB, not the 2 GB of the plan, to keep the server light: converting a song again takes only seconds.
- **Unknown length**: a running conversion has no `Content-Length` and answers a range request with the whole result. With `estimateContentLength=true`, the length is estimated a little too high and filled up with zeros, because HTTP needs the exact number of bytes. HEAD never starts a conversion.
- **Safety**: `transcodeParams` is text such as `mp3-192-44100-2`. It is checked against the fixed lists, and nothing a client sends reaches ffmpeg as text. ffmpeg may only open files, and only as the audio formats that the scanner knows, so a playlist disguised as a song cannot make it read other files.
- **`getTranscodeDecision`** looks into the file for the codec, because the database does not have it and `m4a` stands for several. It returns a conversion only if the app cannot play the song as it is. The spec does not say what an optional limitation means. As in Navidrome, only required ones prevent direct play. Conversions follow optional ones if possible.
- **`getTranscodeStream`** reports errors as HTTP status codes with plain text, as its page asks. Missing or wrong API keys give 401.
- The server warns at startup if it cannot run ffmpeg. Everything else still works then.
- `futures-util` was added for the response body that reads a growing file. It was already in the dependency tree.

## Milestone 10

- **Scope.** Lyrics, internet radio, and artist and album information, as the plan confirms. Shares were on hold until 2026-12-24, because anyone with a link could listen without signing in; see below. Podcasts, the jukebox and similar songs are not built. The methods of all of these still answer error 0 with a message that names the method.
- **No lyrics in the database.** The plan lists a `lyrics` table. Instead, the server reads lyrics from the files when an app asks for them. The database stays small, no library has to be scanned again, and a changed `.lrc` file counts at once.
- **Where lyrics come from.** The file with the song's name and the ending `.lrc` or `.LRC`, then the tags: `USLT` and `SYLT` in ID3, `SYNCEDLYRICS`, `LYRICS` and `UNSYNCEDLYRICS` in Vorbis comments, and the lyrics fields of the other formats. Any of them, except `SYLT`, may hold LRC or plain text. Everything found is returned, synced lyrics first and equal ones once. `SYLT` frames that count MPEG frames instead of milliseconds are ignored.
- **LRC files.** A line may have several times. Lines without a time continue the line before. The `offset` tag is applied by the server, because not every app does it, so the answer has no `offset`. The times of single words are removed. The language comes from the `la` tag, otherwise it is `und`. Files are UTF-8, or UTF-16 with a byte order mark, and anything else is read as Latin-1. Files over 1 MiB are ignored.
- **`songLyrics`** is advertised in version 1. Version 2 adds the times of single words, translations and singers. Without it, `enhanced` is ignored, as the spec allows. [songLyrics](https://opensubsonic.github.io/docs/extensions/songlyrics/)
- **Songs without lyrics** give an empty list, and an unknown song error 70. The spec says neither. If lyrics are there but may not be read, the app gets error 0 and the log explains what to change.
- **`getLyrics`** needs the exact title, and the exact artist if one is sent, both without regard to case and accents. It returns the first lyrics as plain text. Nothing found, or no title, gives an empty text.
- **Radio stations** are in migration 0008, with IDs such as `ir-1` that are never used again. Any administrator can change them through the API and on the administrator page. Others get error 50 before anything else about the request is checked.
- **Station addresses** must be `http` or `https` and are stored in their normal form. The server never opens them, so it cannot say whether a station works. In `updateInternetRadioStation`, a missing `homepageUrl` keeps the homepage and an empty one removes it, because the spec does not say.
- **No new crate.** Addresses are checked with the URL type that `reqwest` already contains.
- **Artist and album information** comes from the library only: the MusicBrainz ID and addresses of the cover, in 250, 500 and 1200 pixels. An artist's picture is the cover of their newest album, as for `getCoverArt`. There are no biographies, notes or similar artists, and `count` and `includeNotPresent` are ignored. Information from the internet is milestone 11.
- **Picture addresses carry the API key** that the app sent, because apps load them as they are and `getCoverArt` needs a key. An address that an app passes on, for example to show the cover in a chat status, gives that key away. The other way would be addresses that work without a key, which changes the authentication design.
- **IDs for information.** Artist methods take artist, album and song IDs, album methods album and song IDs, as the spec lists. Both also take folder IDs, for apps that browse by folder. A song or album stands for its first artist.
- **Artist MusicBrainz IDs** are read from the tags, and migration 0009 makes the next scan read every file again. They are used only if there are as many IDs as names, so that no artist gets another's ID. A file without the ID keeps the one that another file gave, so an ID removed from all tags stays.

## Milestone 11

- **Setting.** `online.enabled` is off by default. Then the part of the server that talks to the services is not even created. `online.cache_size` limits the pictures and their smaller copies together, 200 MB by default. `online.test_url` is only for tests and sends every request to one fake server.
- **Wikidata is a fifth service**, next to the four in the plan. MusicBrainz mostly links to Wikidata, which names the article and the artist's picture. A direct link from MusicBrainz to the English Wikipedia is used as well.
- **When services are asked.** Only `getArtistInfo`, `getAlbumInfo` and their ID3 forms start a lookup, and only for valid MusicBrainz IDs from the tags. Lists, searches and `getCoverArt` never do, so scrolling through a library causes no lookups. `getCoverArt` only loads a picture again that was found before and was removed from the cache.
- **Waiting.** An app waits at most 3 seconds and then gets the local information. The lookup goes on, and the next request has the result. At most 100 lookups are open at once; for further artists, the app has to ask again.
- **MusicBrainz** gets one request at a time, and the next one a second after the last answer. It often answers that it is busy, so each lookup tries up to three times. One request covers an album and its release group, which has the links to the article.
- **Keeping answers.** Migration 0010 stores texts and picture addresses for 30 days, also if nothing was found. If a service fails, the rest is stored, older information stays, and the services are asked again after 10 minutes at the earliest. Answers that expired more than 90 days ago are removed.
- **Pictures of artists** replace the cover of the newest album once they are known, also in `getCoverArt`. Apps may show the old picture for up to a day, because they keep images that long.
- **Album covers** from the Cover Art Archive are used only if the library has none, for this release or otherwise another edition. They appear in the album information and in `getCoverArt` with the album's ID. Album lists still show no `coverArt` for such albums. If a local cover is removed later, the archive is asked when the stored answer expires.
- **Sources.** Below the text are the addresses of the Wikipedia article and of the picture's page, which names the author, with their licences. This is plain text, because apps differ in whether they show HTML. If there is only a picture, the text has only its source.
- **Language.** Texts come from the English Wikipedia only.
- **No paid services.** The owner decided on 2026-12-22 not to add any. Last.fm has required a Pro subscription for API keys since 2026-12-01. TheAudioDB had pictures of the three artists without one in the trial below, but no further texts, and its terms offer the free key only for development projects. So there are no similar artists, and `lastFmUrl` is not filled in.
- **Safety.** Only the services' own domains are contacted, over HTTPS and also after redirects. Answers are limited to 4 MB and pictures to 10 MB, and only JPEG, PNG and WebP images are kept. The User-Agent has the version and the project page.
- **Trial.** On 2026-12-22 with a small folder of the owner's music: 21 songs, mostly Japanese singles. The owner accepted the result for services that are free.

  | | With an ID | Text | Picture |
  |---|---|---|---|
  | Artists | 7 of 8 | 6 of 7 | 4 of 7 |
  | Albums | 7 of 7 | 1 of 7 | 7 of 7 |

  All seven albums have their own covers, which were hidden for the trial, so in daily use the archive would not be asked for them. The six albums without a text have no link to Wikidata or Wikipedia at MusicBrainz. Links that are added there appear here when the stored answer expires.

### ListenBrainz

- **Added on 2026-12-22** at the owner's request, after checking that tokens are still free. They come with a free account.
- **No setting.** Users connect their own account with a token on the account page, and nothing is sent for anyone else. This does not depend on `online.enabled`, which is only about artists and albums.
- **The token** is checked with ListenBrainz before it is stored. It is in the database as plain text, because every request needs it, so a copy of the database contains it. No page or log shows it, and redirects are not followed.
- **What is sent** is every play that also raises the play count, and what a user has just started. Each has the names and MusicBrainz IDs from the tags, the length, the track number and the name of the app. Songs without an artist are left out, and so are plays from before October 2002, which ListenBrainz refuses. Plays from before the account was connected are not sent.
- **The time of a play** is its start, as ListenBrainz wants it. It is what the app sends, otherwise when the app reported that the song started, otherwise the time of the request.
- **Waiting plays** are in the database until ListenBrainz confirms them. There is at most one request per second for all users together. After a failure, the next try is a minute later, then twice as long each time, up to an hour. If a request with several plays is refused as invalid, they are sent one by one and only the invalid ones are dropped. If the server stops between sending and the confirmation, the same play is sent again with the same time. The ListenBrainz documentation does not say whether it then counts twice.
- **A refused token** stops the sending, and the account page says so. Plays wait for a new token. They are deleted if the user disconnects or connects a different account, and when SCIM deletes the user.

## Milestone 12

- **Endpoint list.** On 2026-12-23 the published API description had the same 87 methods as the pinned copy. The only change that matters is a renamed field of the jukebox, which is not supported, so the copy stays as it is. A test calls every method in it, and fails if a later copy has a method that nobody decided about or that is missing in `docs/compatibility.md`.
- **Access test.** Every method is called without a key, with a revoked key and as a disabled user, through GET and form POST. Only `getOpenSubsonicExtensions` answers.
- **`rustonic backup FILE`** is new. The plan asks for SQLite's online backup, and the image has no SQLite program. The command uses the `backup` feature of `rusqlite`, so there is no new crate. It copies everything in one step, checks the copy, never replaces a file, and only the server's user may read the result. `docs/backup.md` explains restoring.
- **Restoring** is tested twice: by the integration tests, in a new folder with the music at another path, and by `scripts/container-check.sh`, on an empty data volume. It has not been tried on a second real machine.
- **Dependencies.** `cargo deny check` passed on 2026-12-23 with current advisories. The only exception is RUSTSEC-2023-0071, approved in milestone 2.
- **Search.** `search2` and `search3` missed the target when an app pages through a large library: 129 ms. SQLite collected the details of every song and album before it chose the page. It now chooses the page first. The database is unchanged.
- **Performance**, measured on 2026-12-23 with a release build, 50,000 generated songs by 500 artists, on the owner's Windows computer and in an Alpine container on it. Response times are the 95th percentile of 200 requests in a row. To repeat it: `cargo test --release -- --ignored --nocapture performance`.

  | | Target | Windows | Alpine |
  |---|---|---|---|
  | Memory after the scans | 50 MB | 18 MB | 18 MB |
  | `getArtists` | 100 ms | 1.3 ms | 2.0 ms |
  | `search3`, pages of 500 songs | 100 ms | 43 ms | 45 ms |
  | `search3`, words | 100 ms | 19 ms | 16 ms |
  | Scan without changes | 30 s | 2.4 s | 0.7 s |
  | First scan | none | 29 s | 24 s |

- **Security review.** A new Claude session, which had not written milestones 1 to 11, read the code for sign-in, sessions, API keys, SCIM and personal data on 2026-12-23. It found nothing serious. Two small points were left as they are:
  - Anyone can start sign-ins without limit, and each one is a small row in the database for 10 minutes. The reverse proxy can limit requests to `/auth/login`.
  - Wrong SCIM tokens are not limited. With a random token, as `docs/providers.md` asks for, guessing is hopeless.

## Shares

- **Added on 2026-12-24** at the owner's request. `shares.access` is `off` by default. `signed_in` needs an account to open a link, and `public` does not. The spec describes only public links.
- **A share remembers how it was made.** One made under `signed_in` still needs a sign-in after the setting changes to `public`, because its owner did not expect strangers. While the setting is `signed_in`, all shares need one.
- **Links** are 16 random bytes and their HMAC-SHA256 with a key in `/data/share.key`. Apps ask for the link again with every `getShares`, so it cannot be stored as a hash only, like API keys. This way the server can compute it, and a copy of the database opens no share. Deleting the key and restarting the server ends all links at once.
- **Every share expires**, after 7 days if the app names no time, and after 30 at most. Both can be set, up to a year. `expires=0`, which means "never" in the spec, gives the default in `createShare` and the longest time in `updateShare`. The answer has the real time. Owners can extend an expired share for 30 days, then it is removed when someone creates the next one.
- **What a link opens** is the page, one cover and the songs by their position in the share. IDs of the library are not accepted, and the page names neither the owner nor any ID or path. The songs are fixed when the share is made, at most 1000.
- **Checked with every request**, also for each song: the share has not expired or been deleted, and its owner is not disabled, deleted or refused, is still in `shares.allowed_group`, and has signed in within `max_login_age`. A download that is already running goes on. For every reason, visitors get the same answer with status 404. When SCIM deletes a user, the shares are deleted.
- **`shares.allowed_group`** is checked at sign-in, like the administrator group. The name of the group is stored, so after the setting changes, users have to sign in again before they can share. They can always list and delete what they shared.
- **Only original files** are sent. So visitors cannot keep ffmpeg busy, but a browser may not know the format.
- **Signing in from a link** leads back to it. A cookie holds the token for 10 minutes, and only something in the form of a token is accepted, so it cannot lead to another site.
- **Administrators** see all shares on their page, without the links, and can delete them. Through the API they manage only their own.
- **What remains.** Anyone who gets a public link can use it until it expires, and can keep the songs. Links are in the browser's history and in the log of a reverse proxy. The server's own log does not have them.
- **`hmac`** is a new direct dependency. It was already in the build through `openidconnect`.

## ReplayGain

- **Added on 2026-12-24** at the owner's request. The scanner reads the track and album gain and peak from the tags, and every song has them in `replayGain`. As the spec asks, the field is always there and leaves out what is unknown. Migration 0013 makes the next scan read every file again.
- **Every tag of a file is searched**, because `mp3gain` writes its values in an APE tag next to the ID3 one.
- **Opus** has `R128_TRACK_GAIN` and `R128_ALBUM_GAIN`, which come first. They aim at -23 LUFS and ReplayGain 2 at -18, so 5 dB are added. Opus's output gain is not sent as `baseGain`, because decoders already apply it.
- **Impossible values** are ignored: gains beyond 64 dB, peaks that are not above 0, and anything that is not a number.
- **The sound is not changed.** The app applies the gain, also to converted songs, which carry no tags. Shared pages play songs without it.

## Access to music folders

- **Added on 2026-12-24** at the owner's request. Navidrome has the same feature, with checkboxes for each user. Here the identity provider owns the accounts, so `groups` of a music folder names groups instead. Without it, the folder is open to every user. Administrators may use every folder, like in Navidrome.
- **Groups are read at sign-in**, like the administrator group. Only those named by a music folder are stored, so a newly named group counts from the next sign-in. With SCIM, the sync counts too; see "Roles from the user sync".
- **Hidden means not found.** Songs, albums, artists, folders and covers that only a hidden folder has give error 70, and so does its `musicFolderId`. Lists, searches, genres and what others are playing leave them out.
- **One place for the filter.** Every query for a user takes a `Viewer`. For users who may not use every folder, it puts filtered versions of the tables `tracks`, `directories`, `albums` and `artists` in front of the query, under the same names, so subqueries cannot miss them. Totals, genres and covers of albums that have songs in several folders are then calculated from the songs that the user may see. Everyone else gets the totals that the scanner stored.
- **Personal data stays.** Stars, ratings, bookmarks and entries of queues and playlists are hidden while the user may not use the folder, and come back with it. An app that replaces a whole playlist or queue also removes its hidden entries, like those of missing files.
- **Shares** show what their owner may see. If the owner may no longer use a folder, its songs leave the share. Visitors need no access of their own, because giving access is what a share is for.
- **`lastModified` in `getIndexes`** is never earlier than the start of the server, the last sign-in and the last change by the user sync, because each can change the user's folders. Apps then load the lists again.
- **What remains.** A public playlist with nothing but hidden songs is still listed, by name and empty. The scan status counts the songs of all folders.

## Roles from the user sync

- **Added on 2026-12-24** at the owner's request. Before, someone who left `admin_group` or the group of a music folder kept the access until the next sign-in. Now synced groups decide about administrators, `oidc.allowed_group`, `shares.allowed_group` and music folders.
- **The last word counts.** Each sync and each sign-in is what the provider says at that moment, so the newer one wins. The roles stay stored with the user, so requests are as fast as before, and turning SCIM off brings nothing back.
- **A sign-in also corrects the synced group.** Pocket ID compares its groups with ours and sends only differences. Without the correction, someone who joins, signs in and is removed before the next sync would keep the role, because Pocket ID would find nothing to change.
- **Groups are matched by name**, because the configuration and the claim have only that. Pocket ID syncs the friendly name but claims the name (read in its source on 2026-12-24), so both must be the same. A name that the sync does not have changes nothing, and the administrator page shows it.
- **A deleted or renamed group has no members.** Its roles are taken away, not left to an old sign-in.
- **Who is affected.** Only users whom the sync has created, updated or put into a group. Others keep what their sign-in gave them, so a sync that covers only some people does not lock out the rest.
- **Leaving `allowed_group`** has the effect of a refused sign-in, and also ends the web sessions. Coming back undoes it without a sign-in, but not a disable by an administrator.
- **At the start**, the synced groups are applied again, because providers do not repeat unchanged groups and the configuration may name others than before.
- **Without a groups claim**, a sign-in uses the synced groups. Only `allowed_group` still needs the claim.
- **What remains.** authentik syncs only direct members, but its claim also has the parents of their groups. Such people lose the role at the next sync of the group.
