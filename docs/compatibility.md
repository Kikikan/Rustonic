# Compatibility

Rustonic implements the [OpenSubsonic API](https://opensubsonic.github.io/docs/), Subsonic version
1.16.1. This page was compared with the published API description on 2026-12-23. A test calls every
method below and checks the answer against that description.

**Works** means a valid answer. **Error** means a deliberate Subsonic error, with its code. All methods
work with and without `.view`, through GET and form POST, and in XML, JSON and JSONP.

## Signing in

- Apps sign in with an API key (`apiKey`), which users create on the account page. Apps that only know
  a username and password cannot connect: `t` and `s` give error 41, and `p` gives error 42.
- Every method needs a key, except `getOpenSubsonicExtensions`, which the spec makes public.
- After 10 wrong keys in a minute, an address gets HTTP 429 until the minute ends.

## Methods

### System and accounts

| Method | Status | Notes |
|---|---|---|
| `ping` | Works | |
| `getLicense` | Works | Always valid |
| `getOpenSubsonicExtensions` | Works | Without a key |
| `tokenInfo` | Works | |
| `getUser` | Works | Others only for administrators. No `email` |
| `getUsers` | Works | Administrators only |
| `createUser` | Error 50 | The identity provider owns the accounts |
| `updateUser` | Error 50 | As above |
| `deleteUser` | Error 50 | As above |
| `changePassword` | Error 50 | As above |
| `startScan` | Works | Administrators only |
| `getScanStatus` | Works | |

### Browsing and search

| Method | Status | Notes |
|---|---|---|
| `getMusicFolders` | Works | Only the folders that the caller may use, as in every other method |
| `getIndexes` | Works | The real folders |
| `getMusicDirectory` | Works | Also opens album and artist IDs |
| `getGenres` | Works | |
| `getArtists` | Works | Album artists; others are found by search |
| `getArtist` | Works | |
| `getAlbum` | Works | |
| `getSong` | Works | |
| `getAlbumList` | Works | At most 500 entries |
| `getAlbumList2` | Works | At most 500 entries |
| `getRandomSongs` | Works | At most 500 entries |
| `getSongsByGenre` | Works | At most 500 entries |
| `search` | Works | Combines its fields into one query |
| `search2` | Works | |
| `search3` | Works | An empty query lists everything |
| `getArtistInfo` | Works | No similar artists, no `lastFmUrl`. Texts only with `online.enabled` |
| `getArtistInfo2` | Works | As above |
| `getAlbumInfo` | Works | No `lastFmUrl`. Texts only with `online.enabled` |
| `getAlbumInfo2` | Works | As above |
| `getSimilarSongs` | Error 0 | No free source for this information |
| `getSimilarSongs2` | Error 0 | As above |
| `getSonicSimilarTracks` | Error 0 | Needs a separate audio analysis service |
| `findSonicPath` | Error 0 | As above |

### Playing

| Method | Status | Notes |
|---|---|---|
| `stream` | Works | Converts to MP3 and Opus only. Errors are always XML |
| `download` | Works | Errors are always XML |
| `getTranscodeDecision` | Works | |
| `getTranscodeStream` | Works | Reports errors as HTTP status codes, as specified |
| `hls.m3u8` | Error 0 | |
| `getCoverArt` | Works | JPEG, PNG and WebP; resized to at most 1200 pixels |
| `getAvatar` | Error 70 | The identity provider does not share pictures |
| `getLyrics` | Works | Exact title, and exact artist if one is sent |
| `getLyricsBySongId` | Works | `enhanced` is ignored |

### Personal data

| Method | Status | Notes |
|---|---|---|
| `star` | Works | |
| `unstar` | Works | |
| `setRating` | Works | `averageRating` is the average of all users |
| `getStarred` | Works | |
| `getStarred2` | Works | |
| `scrobble` | Works | |
| `reportPlayback` | Works | |
| `getNowPlaying` | Works | What all users play, as specified |
| `getTopSongs` | Works | By the caller's own play counts, not Last.fm |
| `getPlaylists` | Works | `username` is for administrators, and shows no private playlists of others |
| `getPlaylist` | Works | |
| `createPlaylist` | Works | |
| `updatePlaylist` | Works | The owner only, also for public playlists |
| `deletePlaylist` | Works | The owner only |
| `getPlayQueue` | Works | |
| `savePlayQueue` | Works | |
| `getPlayQueueByIndex` | Works | |
| `savePlayQueueByIndex` | Works | |
| `getBookmarks` | Works | |
| `createBookmark` | Works | |
| `deleteBookmark` | Works | |

### Internet radio, podcasts, shares and the rest

| Method | Status | Notes |
|---|---|---|
| `getInternetRadioStations` | Works | Apps play the stations directly |
| `createInternetRadioStation` | Works | Administrators only |
| `updateInternetRadioStation` | Works | Administrators only |
| `deleteInternetRadioStation` | Works | Administrators only |
| `getPodcasts` | Error 0 | No podcasts |
| `getPodcastEpisode` | Error 0 | No podcasts |
| `getNewestPodcasts` | Error 0 | No podcasts |
| `refreshPodcasts` | Error 0 | No podcasts |
| `createPodcastChannel` | Error 0 | No podcasts |
| `deletePodcastChannel` | Error 0 | No podcasts |
| `deletePodcastEpisode` | Error 0 | No podcasts |
| `downloadPodcastEpisode` | Error 0 | No podcasts |
| `getShares` | Works | The caller's own. Error 0 while `shares.access` is `off`, the default |
| `createShare` | Works | Songs and albums. Every share expires. Error 0 as above |
| `updateShare` | Works | The owner only. `expires=0` gives the longest time allowed. Error 0 as above |
| `deleteShare` | Works | The owner only. Error 0 as above |
| `jukeboxControl` | Error 0 | The server plays no sound itself |
| `getVideos` | Error 0 | Music only |
| `getVideoInfo` | Error 0 | Music only |
| `getCaptions` | Error 0 | Music only |
| `getChatMessages` | Error 0 | No chat |
| `addChatMessage` | Error 0 | No chat |

## Extensions

| Extension | Status |
|---|---|
| `apiKeyAuthentication` | Version 1 |
| `formPost` | Version 1 |
| `indexBasedQueue` | Version 1 |
| `playbackReport` | Version 1 |
| `songLyrics` | Version 1. Version 2, with the times of single words, is not supported |
| `topSongsByArtistId` | Version 1 |
| `transcodeOffset` | Version 1 |
| `transcoding` | Version 1 |
| `getPodcastEpisode` | Not supported |
| `sonicSimilarity` | Not supported |

## Known gaps

- Conversions give MP3 or Opus with one or two channels, not AAC or FLAC.
- `ARTISTSORT` and similar tags are not used for sorting.
- Artists are only split if the file has several artist tags. `A & B` in one tag is one artist.
- Shared songs are played as they are, so a browser cannot play formats it does not know, such as ALAC in most browsers.
- ReplayGain comes from the tags of the files. The server does not measure songs without them, does not
  send `baseGain` or `fallbackGain`, and leaves the volume to the app.
- Texts about artists and albums come from the English Wikipedia only.
- **Not compared with gonic yet.** The plan wants a comparison by hand on the same library, with each
  difference explained here.

Why it works this way is explained in [decisions.md](decisions.md).
