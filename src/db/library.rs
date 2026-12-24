//! Folders, tracks, albums, artists, genres and artwork, as the scanner writes them.

use std::collections::HashMap;

use rusqlite::{Connection, OptionalExtension, Row, params};

use super::personal::Media;
use super::viewer::Viewer;
use crate::library::names::{fold, sort_name};
use crate::library::tags::{Image, ReplayGain};

/// The names, disk location and audio properties of a track that is visible in the library.
pub struct OriginalTrack {
    pub folder: String,
    pub path: String,
    pub content_type: String,
    pub suffix: String,
    pub duration_ms: i64,
    pub bitrate: Option<i64>,
    pub sample_rate: Option<i64>,
    pub bit_depth: Option<i64>,
    pub channels: Option<i64>,
    /// These two change when the file's content does.
    pub mtime: i64,
    pub fingerprint: Vec<u8>,
    pub title: String,
    /// The artists as written in the tags, for display.
    pub artist_name: String,
    pub artists: Vec<String>,
}

const ORIGINAL_TRACK: &str = "SELECT music_folders.path, tracks.path, content_type, suffix,
        duration_ms, bitrate, sample_rate, bit_depth, channels, mtime, fingerprint, title,
        artist_name,
        (SELECT group_concat(artists.name, char(31)) FROM track_artists
         JOIN artists ON artists.id = artist_id WHERE track_id = tracks.id)
    FROM tracks JOIN music_folders ON music_folders.id = tracks.folder_id
    WHERE tracks.missing_since IS NULL";

impl OriginalTrack {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        let artists: Option<String> = row.get(13)?;
        Ok(Self {
            folder: row.get(0)?,
            path: row.get(1)?,
            content_type: row.get(2)?,
            suffix: row.get(3)?,
            duration_ms: row.get(4)?,
            bitrate: row.get(5)?,
            sample_rate: row.get(6)?,
            bit_depth: row.get(7)?,
            channels: row.get(8)?,
            mtime: row.get(9)?,
            fingerprint: row.get(10)?,
            title: row.get(11)?,
            artist_name: row.get(12)?,
            artists: artists
                .unwrap_or_default()
                .split('\u{1f}')
                .map(str::to_owned)
                .collect(),
        })
    }
}

pub fn original_track(
    connection: &Connection,
    viewer: &Viewer,
    id: i64,
) -> rusqlite::Result<Option<OriginalTrack>> {
    connection
        .query_row(
            &viewer.query(&format!("{ORIGINAL_TRACK} AND tracks.id = ?1")),
            [id],
            OriginalTrack::from_row,
        )
        .optional()
}

/// Tracks with exactly this title, which must be folded.
pub fn tracks_with_title(
    connection: &Connection,
    viewer: &Viewer,
    title: &str,
) -> rusqlite::Result<Vec<OriginalTrack>> {
    // The search text begins with the title. What follows it is checked below.
    let mut statement = connection.prepare(&viewer.query(&format!(
        "{ORIGINAL_TRACK} AND substr(search_text, 1, length(?1)) = ?1 ORDER BY tracks.id"
    )))?;
    let rows = statement.query_map([title], OriginalTrack::from_row)?;
    rows.filter(|track| {
        track
            .as_ref()
            .map_or(true, |track| fold(track.title.trim()) == title)
    })
    .collect()
}

/// Missing files are removed after this many seconds, 30 days.
pub const PURGE_AFTER: i64 = 30 * 24 * 60 * 60;

/// What the scanner stores about albums and artists. Users who may not use every music folder get
/// the same from the songs that they may see.
pub const ALBUM_ARTWORK: &str = "(SELECT coalesce(directories.artwork_id, tracks.artwork_id)
    FROM tracks JOIN directories ON directories.id = tracks.directory_id
    WHERE tracks.album_id = albums.id AND tracks.missing_since IS NULL
    ORDER BY coalesce(directories.artwork_id, tracks.artwork_id) IS NULL,
        coalesce(tracks.disc_number, 0), coalesce(tracks.track_number, 0), tracks.path
    LIMIT 1)";
pub const ALBUM_SONG_COUNT: &str = "(SELECT count(*) FROM tracks
    WHERE tracks.album_id = albums.id AND tracks.missing_since IS NULL)";
pub const ALBUM_DURATION: &str = "(SELECT coalesce(sum(tracks.duration_ms), 0) FROM tracks
    WHERE tracks.album_id = albums.id AND tracks.missing_since IS NULL)";
pub const ALBUM_GENRE: &str = "(SELECT genres.name FROM tracks
    JOIN track_genres ON track_id = tracks.id JOIN genres ON genres.id = genre_id
    WHERE tracks.album_id = albums.id AND tracks.missing_since IS NULL
    ORDER BY coalesce(tracks.disc_number, 0), coalesce(tracks.track_number, 0), tracks.path,
        track_genres.position
    LIMIT 1)";
pub const ARTIST_ALBUM_COUNT: &str = "(SELECT count(DISTINCT album_id) FROM album_artists
    JOIN albums ON albums.id = album_id
    WHERE artist_id = artists.id AND albums.song_count > 0)";

/// Track artists and album artists.
const ROLE_ARTIST: &str = "artist";
const ROLE_ALBUM_ARTIST: &str = "albumartist";

/// Stores the configured folders, keeping the ID of a known name. Returns the IDs in order.
pub fn sync_folders(
    connection: &Connection,
    folders: &[(String, String)],
) -> rusqlite::Result<Vec<i64>> {
    let mut statement = connection.prepare(
        "INSERT INTO music_folders (name, path) VALUES (?1, ?2)
         ON CONFLICT (name) DO UPDATE SET path = excluded.path
         RETURNING id",
    )?;
    folders
        .iter()
        .map(|(name, path)| statement.query_row([name, path], |row| row.get(0)))
        .collect()
}

/// Hides everything in folders that are no longer configured.
pub fn hide_other_folders(
    connection: &Connection,
    configured: &[i64],
    now: i64,
) -> rusqlite::Result<()> {
    let ids = id_list(configured);
    for table in ["tracks", "directories"] {
        connection.execute(
            &format!(
                "UPDATE {table} SET missing_since = ?1
                 WHERE missing_since IS NULL AND folder_id NOT IN ({ids})"
            ),
            [now],
        )?;
    }
    Ok(())
}

/// A track as the scanner last saw its file.
pub struct KnownTrack {
    pub id: i64,
    pub size: i64,
    pub mtime: i64,
    pub missing: bool,
}

pub fn known_tracks(
    connection: &Connection,
    folder_id: i64,
) -> rusqlite::Result<HashMap<String, KnownTrack>> {
    let mut statement = connection.prepare(
        "SELECT path, id, size, mtime, missing_since IS NOT NULL FROM tracks WHERE folder_id = ?1",
    )?;
    let rows = statement.query_map([folder_id], |row| {
        let track = KnownTrack {
            id: row.get(1)?,
            size: row.get(2)?,
            mtime: row.get(3)?,
            missing: row.get(4)?,
        };
        Ok((row.get(0)?, track))
    })?;
    rows.collect()
}

pub struct KnownDirectory {
    pub id: i64,
    pub cover: Option<(String, i64, i64)>,
}

pub fn known_directories(
    connection: &Connection,
    folder_id: i64,
) -> rusqlite::Result<HashMap<String, KnownDirectory>> {
    let mut statement = connection.prepare(
        "SELECT path, id, cover_path, cover_size, cover_mtime FROM directories
         WHERE folder_id = ?1",
    )?;
    let rows = statement.query_map([folder_id], |row| {
        let cover = match (row.get(2)?, row.get(3)?, row.get(4)?) {
            (Some(path), Some(size), Some(mtime)) => Some((path, size, mtime)),
            _ => None,
        };
        let directory = KnownDirectory {
            id: row.get(1)?,
            cover,
        };
        Ok((row.get(0)?, directory))
    })?;
    rows.collect()
}

/// Creates the folder or shows it again. Returns its ID.
pub fn upsert_directory(
    connection: &Connection,
    folder_id: i64,
    path: &str,
    name: &str,
    parent_id: Option<i64>,
) -> rusqlite::Result<i64> {
    connection.query_row(
        "INSERT INTO directories (folder_id, path, name, parent_id) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (folder_id, path) DO UPDATE
             SET name = excluded.name, parent_id = excluded.parent_id, missing_since = NULL
         RETURNING id",
        params![folder_id, path, name, parent_id],
        |row| row.get(0),
    )
}

/// The cover image of a folder: path, size, modification time and artwork, or none.
pub fn set_directory_cover(
    connection: &Connection,
    id: i64,
    cover: Option<(&str, i64, i64, i64)>,
) -> rusqlite::Result<()> {
    let (path, size, mtime, artwork) = match cover {
        Some((path, size, mtime, artwork)) => (Some(path), Some(size), Some(mtime), Some(artwork)),
        None => (None, None, None, None),
    };
    connection.execute(
        "UPDATE directories SET cover_path = ?2, cover_size = ?3, cover_mtime = ?4, artwork_id = ?5
         WHERE id = ?1",
        params![id, path, size, mtime, artwork],
    )?;
    Ok(())
}

pub fn hide_directories(connection: &Connection, ids: &[i64], now: i64) -> rusqlite::Result<()> {
    connection.execute(
        &format!(
            "UPDATE directories SET missing_since = ?1
             WHERE missing_since IS NULL AND id IN ({})",
            id_list(ids)
        ),
        [now],
    )?;
    Ok(())
}

pub fn hide_tracks(connection: &Connection, ids: &[i64], now: i64) -> rusqlite::Result<()> {
    connection.execute(
        &format!(
            "UPDATE tracks SET missing_since = ?1 WHERE missing_since IS NULL AND id IN ({})",
            id_list(ids)
        ),
        [now],
    )?;
    Ok(())
}

/// A file that is back, unchanged, where it was.
pub fn show_track(connection: &Connection, id: i64) -> rusqlite::Result<()> {
    connection.execute("UPDATE tracks SET missing_since = NULL WHERE id = ?1", [id])?;
    Ok(())
}

/// A missing track with the same content, which a new path may be the new place of.
pub fn find_moved(
    connection: &Connection,
    fingerprint: &[u8; 32],
) -> rusqlite::Result<Option<i64>> {
    connection
        .query_row(
            "SELECT id FROM tracks WHERE fingerprint = ?1 AND missing_since IS NOT NULL
             ORDER BY id LIMIT 1",
            [fingerprint],
            |row| row.get(0),
        )
        .optional()
}

/// Stores an image by its content. Points the row at the latest place it was seen.
pub fn upsert_artwork(
    connection: &Connection,
    image: &Image,
    folder_id: i64,
    path: &str,
    embedded: bool,
) -> rusqlite::Result<i64> {
    connection.query_row(
        "INSERT INTO artwork (hash, folder_id, path, embedded, mime_type) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT (hash) DO UPDATE SET folder_id = excluded.folder_id, path = excluded.path,
             embedded = excluded.embedded, mime_type = excluded.mime_type
         RETURNING id",
        params![image.hash, folder_id, path, embedded, image.mime_type],
        |row| row.get(0),
    )
}

/// Everything the scanner knows about one file.
pub struct TrackRecord {
    pub folder_id: i64,
    pub directory_id: i64,
    pub path: String,
    pub size: i64,
    pub mtime: i64,
    pub fingerprint: [u8; 32],
    pub title: String,
    pub artists: Vec<String>,
    /// The MusicBrainz ID of each artist, or nothing if the tags do not say which is whose.
    pub artist_ids: Vec<String>,
    pub artist_name: String,
    pub album: AlbumRecord,
    pub genres: Vec<String>,
    pub track_number: Option<u32>,
    pub disc_number: Option<u32>,
    pub year: Option<u16>,
    pub duration_ms: i64,
    pub bitrate: Option<u32>,
    pub sample_rate: Option<u32>,
    pub bit_depth: Option<u8>,
    pub channels: Option<u8>,
    pub replay_gain: ReplayGain,
    pub suffix: String,
    pub content_type: String,
    pub musicbrainz_id: Option<String>,
    pub picture: Option<Image>,
}

pub struct AlbumRecord {
    pub group_key: String,
    pub name: String,
    pub artists: Vec<String>,
    pub artist_ids: Vec<String>,
    pub artist_name: String,
    pub year: Option<u16>,
    pub compilation: bool,
    pub musicbrainz_id: Option<String>,
}

/// Inserts the track, or updates the one with this ID. Returns the ID.
pub fn write_track(
    connection: &Connection,
    id: Option<i64>,
    track: &TrackRecord,
    now: i64,
) -> rusqlite::Result<i64> {
    let previous_album: Option<i64> = connection
        .query_row("SELECT album_id FROM tracks WHERE id = ?1", [id], |row| {
            row.get(0)
        })
        .optional()?;
    let old_artists = match id {
        Some(id) => linked_artists(connection, "track_artists WHERE track_id", id)?,
        None => Vec::new(),
    };
    let old_album_artists = match previous_album {
        Some(album) => linked_artists(connection, "album_artists WHERE album_id", album)?,
        None => Vec::new(),
    };
    let album_id = upsert_album(connection, &track.album, now)?;
    let artwork_id = match &track.picture {
        Some(image) => Some(upsert_artwork(
            connection,
            image,
            track.folder_id,
            &track.path,
            true,
        )?),
        None => None,
    };
    // Without an ID, SQLite picks a new one.
    let id: i64 = connection.query_row(
        "INSERT INTO tracks (folder_id, directory_id, path, size, mtime, fingerprint, album_id,
             title, sort_title, artist_name, track_number, disc_number, year, duration_ms,
             bitrate, sample_rate, bit_depth, channels, suffix, content_type, musicbrainz_id,
             artwork_id, created_at, updated_at, id, search_text,
             track_gain, album_gain, track_peak, album_peak)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17,
             ?18, ?19, ?20, ?21, ?22, ?23, ?23, ?24, ?25, ?26, ?27, ?28, ?29)
         ON CONFLICT (id) DO UPDATE SET folder_id = excluded.folder_id,
             directory_id = excluded.directory_id, path = excluded.path, size = excluded.size,
             mtime = excluded.mtime, fingerprint = excluded.fingerprint,
             album_id = excluded.album_id, title = excluded.title,
             sort_title = excluded.sort_title, artist_name = excluded.artist_name,
             track_number = excluded.track_number, disc_number = excluded.disc_number,
             year = excluded.year, duration_ms = excluded.duration_ms,
             bitrate = excluded.bitrate, sample_rate = excluded.sample_rate,
             bit_depth = excluded.bit_depth, channels = excluded.channels,
             suffix = excluded.suffix, content_type = excluded.content_type,
             musicbrainz_id = excluded.musicbrainz_id, artwork_id = excluded.artwork_id,
             updated_at = excluded.updated_at, search_text = excluded.search_text,
             track_gain = excluded.track_gain, album_gain = excluded.album_gain,
             track_peak = excluded.track_peak, album_peak = excluded.album_peak,
             missing_since = NULL
         RETURNING id",
        params![
            track.folder_id,
            track.directory_id,
            track.path,
            track.size,
            track.mtime,
            track.fingerprint,
            album_id,
            track.title,
            sort_name(&track.title),
            track.artist_name,
            track.track_number,
            track.disc_number,
            track.year,
            track.duration_ms,
            track.bitrate,
            track.sample_rate,
            track.bit_depth,
            track.channels,
            track.suffix,
            track.content_type,
            track.musicbrainz_id,
            artwork_id,
            now,
            id,
            fold(&format!(
                "{} {} {} {}",
                track.title,
                track.artist_name,
                track.artists.join(" "),
                track.album.name
            )),
            track.replay_gain.track_gain,
            track.replay_gain.album_gain,
            track.replay_gain.track_peak,
            track.replay_gain.album_peak,
        ],
        |row| row.get(0),
    )?;

    connection.execute("DELETE FROM track_artists WHERE track_id = ?1", [id])?;
    for (position, name) in track.artists.iter().enumerate() {
        let artist = upsert_artist(connection, name, track.artist_ids.get(position))?;
        connection.execute(
            "INSERT INTO track_artists (track_id, artist_id, role, position)
             VALUES (?1, ?2, ?3, ?4)",
            params![id, artist, ROLE_ARTIST, position],
        )?;
    }
    connection.execute("DELETE FROM track_genres WHERE track_id = ?1", [id])?;
    for (position, name) in track.genres.iter().enumerate() {
        let genre: i64 = connection.query_row(
            "INSERT INTO genres (name) VALUES (?1)
             ON CONFLICT (name) DO UPDATE SET name = excluded.name
             RETURNING id",
            [name],
            |row| row.get(0),
        )?;
        connection.execute(
            "INSERT INTO track_genres (track_id, genre_id, position) VALUES (?1, ?2, ?3)",
            params![id, genre, position],
        )?;
    }
    if let Some(previous) = previous_album.filter(|&previous| previous != album_id) {
        move_album_annotations(connection, previous, album_id)?;
    }
    let artists = linked_artists(connection, "track_artists WHERE track_id", id)?;
    let album_artists = linked_artists(connection, "album_artists WHERE album_id", album_id)?;
    move_artist_annotations(connection, &old_artists, &artists)?;
    move_artist_annotations(connection, &old_album_artists, &album_artists)?;
    Ok(id)
}

/// The artists of a track or an album, in order.
fn linked_artists(connection: &Connection, link: &str, id: i64) -> rusqlite::Result<Vec<i64>> {
    let mut statement = connection.prepare_cached(&format!(
        "SELECT artist_id FROM {link} = ?1 ORDER BY role, position"
    ))?;
    statement.query_map([id], |row| row.get(0))?.collect()
}

/// A corrected name is a new artist. Once the old one shows no more tracks, its stars and
/// ratings follow to the artist that took its place in the tags. If the number of artists
/// changed, it is unclear which one that is, and they stay.
fn move_artist_annotations(
    connection: &Connection,
    old: &[i64],
    new: &[i64],
) -> rusqlite::Result<()> {
    if old.len() != new.len() {
        return Ok(());
    }
    for (&old, &new) in old.iter().zip(new) {
        // The scanner sees every folder, and no user has the ID 0.
        if old != new && !Media::Artist.visible(connection, &Viewer::new(0, None), old)? {
            move_annotations(connection, Media::Artist, old, new)?;
        }
    }
    Ok(())
}

/// Corrected tags can give an album a new row. Once the old one shows no more tracks, its stars
/// and ratings follow the last track to the new one.
fn move_album_annotations(connection: &Connection, old: i64, new: i64) -> rusqlite::Result<()> {
    let still_shown: bool = connection.query_row(
        "SELECT EXISTS (SELECT 1 FROM tracks WHERE album_id = ?1 AND missing_since IS NULL)",
        [old],
        |row| row.get(0),
    )?;
    if still_shown {
        return Ok(());
    }
    move_annotations(connection, Media::Album, old, new)
}

/// If both have one, the earlier star and the new item's rating win.
fn move_annotations(
    connection: &Connection,
    media: Media,
    old: i64,
    new: i64,
) -> rusqlite::Result<()> {
    let subject = media.column();
    connection.execute(
        &format!(
            "INSERT INTO annotations (user_id, {subject}, starred_at, rating)
             SELECT user_id, ?2, starred_at, rating FROM annotations WHERE {subject} = ?1
             ON CONFLICT ({subject}, user_id) DO UPDATE SET
                 starred_at = coalesce(min(annotations.starred_at, excluded.starred_at),
                     annotations.starred_at, excluded.starred_at),
                 rating = coalesce(annotations.rating, excluded.rating)"
        ),
        [old, new],
    )?;
    connection.execute(
        &format!("DELETE FROM annotations WHERE {subject} = ?1"),
        [old],
    )?;
    Ok(())
}

/// Finds the album by its group key, and updates it from the track that was read last.
fn upsert_album(connection: &Connection, album: &AlbumRecord, now: i64) -> rusqlite::Result<i64> {
    let id: i64 = connection.query_row(
        "INSERT INTO albums (group_key, name, sort_name, artist_name, year, compilation,
             musicbrainz_id, created_at, search_text)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT (group_key) DO UPDATE SET name = excluded.name,
             sort_name = excluded.sort_name, artist_name = excluded.artist_name,
             year = excluded.year, compilation = excluded.compilation,
             musicbrainz_id = excluded.musicbrainz_id, search_text = excluded.search_text
         RETURNING id",
        params![
            album.group_key,
            album.name,
            sort_name(&album.name),
            album.artist_name,
            album.year,
            album.compilation,
            album.musicbrainz_id,
            now,
            fold(&format!("{} {}", album.name, album.artist_name)),
        ],
        |row| row.get(0),
    )?;
    connection.execute("DELETE FROM album_artists WHERE album_id = ?1", [id])?;
    for (position, name) in album.artists.iter().enumerate() {
        let artist = upsert_artist(connection, name, album.artist_ids.get(position))?;
        connection.execute(
            "INSERT INTO album_artists (album_id, artist_id, role, position)
             VALUES (?1, ?2, ?3, ?4)",
            params![id, artist, ROLE_ALBUM_ARTIST, position],
        )?;
    }
    Ok(id)
}

/// A file without the artist's MusicBrainz ID keeps the one that another file gave.
fn upsert_artist(
    connection: &Connection,
    name: &str,
    musicbrainz_id: Option<&String>,
) -> rusqlite::Result<i64> {
    connection.query_row(
        "INSERT INTO artists (name, sort_name, search_text, musicbrainz_id)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (name) DO UPDATE SET sort_name = excluded.sort_name,
             search_text = excluded.search_text,
             musicbrainz_id = coalesce(excluded.musicbrainz_id, artists.musicbrainz_id)
         RETURNING id",
        params![name, sort_name(name), fold(name), musicbrainz_id],
        |row| row.get(0),
    )
}

/// After a scan: chooses album covers, removes files missing for too long, and removes
/// albums, artists, genres and images that nothing refers to any more.
pub fn finish(connection: &Connection, now: i64) -> rusqlite::Result<()> {
    connection.execute_batch(&format!("UPDATE albums SET artwork_id = {ALBUM_ARTWORK};"))?;
    let limit = now - PURGE_AFTER;
    connection.execute("DELETE FROM tracks WHERE missing_since <= ?1", [limit])?;
    connection.execute(
        "DELETE FROM directories WHERE missing_since <= ?1
             AND NOT EXISTS (SELECT 1 FROM tracks WHERE tracks.directory_id = directories.id)",
        [limit],
    )?;
    connection.execute_batch(&format!(
        "UPDATE albums SET song_count = {ALBUM_SONG_COUNT}, duration_ms = {ALBUM_DURATION},
             genre = {ALBUM_GENRE};
         UPDATE artists SET album_count = {ARTIST_ALBUM_COUNT};
         DELETE FROM albums WHERE NOT EXISTS
             (SELECT 1 FROM tracks WHERE tracks.album_id = albums.id);
         DELETE FROM artists WHERE
             NOT EXISTS (SELECT 1 FROM track_artists WHERE artist_id = artists.id)
             AND NOT EXISTS (SELECT 1 FROM album_artists WHERE artist_id = artists.id);
         DELETE FROM genres WHERE NOT EXISTS
             (SELECT 1 FROM track_genres WHERE genre_id = genres.id);
         DELETE FROM artwork WHERE
             NOT EXISTS (SELECT 1 FROM tracks WHERE artwork_id = artwork.id)
             AND NOT EXISTS (SELECT 1 FROM albums WHERE artwork_id = artwork.id)
             AND NOT EXISTS (SELECT 1 FROM directories WHERE artwork_id = artwork.id);",
    ))
}

/// Tracks that are not missing.
pub fn count_tracks(connection: &Connection) -> rusqlite::Result<u64> {
    connection.query_row(
        "SELECT count(*) FROM tracks WHERE missing_since IS NULL",
        [],
        |row| row.get(0),
    )
}

/// Files that failed to read, with the size and modification time they had then.
pub fn unreadable_files(
    connection: &Connection,
    folder_id: i64,
) -> rusqlite::Result<HashMap<String, (i64, i64)>> {
    let mut statement = connection
        .prepare("SELECT path, size, mtime FROM unreadable_files WHERE folder_id = ?1")?;
    let rows = statement.query_map([folder_id], |row| {
        Ok((row.get(0)?, (row.get(1)?, row.get(2)?)))
    })?;
    rows.collect()
}

/// Replaces the folder's list of files that failed to read.
pub fn set_unreadable_files(
    connection: &Connection,
    folder_id: i64,
    files: &[(String, i64, i64)],
) -> rusqlite::Result<()> {
    connection.execute(
        "DELETE FROM unreadable_files WHERE folder_id = ?1",
        [folder_id],
    )?;
    let mut statement = connection.prepare(
        "INSERT INTO unreadable_files (folder_id, path, size, mtime) VALUES (?1, ?2, ?3, ?4)",
    )?;
    for (path, size, mtime) in files {
        statement.execute(params![folder_id, path, size, mtime])?;
    }
    Ok(())
}

/// IDs for an `IN (...)` list. They are numbers, so they need no quoting.
pub(super) fn id_list(ids: &[i64]) -> String {
    ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",")
}
