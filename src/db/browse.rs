//! Reading the library for browsing, lists and search. Only what is not missing is shown.

use std::collections::HashMap;

use super::personal::{Annotation, Media, average_ratings};
use super::viewer::Viewer;
use crate::library::tags::ReplayGain;
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, Row, params_from_iter};

/// An ID and a name, such as an artist of a track.
pub type Named = (i64, String);

pub struct TrackRow {
    pub id: i64,
    pub directory_id: i64,
    pub title: String,
    pub album_id: i64,
    pub album: String,
    pub artist_name: String,
    pub album_artist_name: String,
    pub track_number: Option<i64>,
    pub disc_number: Option<i64>,
    pub year: Option<i64>,
    pub duration_ms: i64,
    pub bitrate: Option<i64>,
    pub sample_rate: Option<i64>,
    pub bit_depth: Option<i64>,
    pub channels: Option<i64>,
    pub replay_gain: ReplayGain,
    pub suffix: String,
    pub content_type: String,
    pub size: i64,
    pub path: String,
    pub created_at: i64,
    pub musicbrainz_id: Option<String>,
    /// The folder's image, the embedded picture or the album's cover.
    pub artwork_id: Option<i64>,
    pub artists: Vec<Named>,
    pub album_artists: Vec<Named>,
    pub genres: Vec<String>,
    pub annotation: Annotation,
}

pub struct AlbumRow {
    pub id: i64,
    pub name: String,
    pub artist_name: String,
    pub year: Option<i64>,
    pub compilation: bool,
    pub musicbrainz_id: Option<String>,
    pub artwork_id: Option<i64>,
    pub created_at: i64,
    pub song_count: i64,
    pub duration_ms: i64,
    pub genre: Option<String>,
    pub artists: Vec<Named>,
    pub genres: Vec<String>,
    pub annotation: Annotation,
}

pub struct ArtistRow {
    pub id: i64,
    pub name: String,
    pub musicbrainz_id: Option<String>,
    pub album_count: i64,
    pub annotation: Annotation,
}

pub struct DirectoryRow {
    pub id: i64,
    pub parent_id: Option<i64>,
    pub name: String,
    pub artwork_id: Option<i64>,
    pub created_at: Option<i64>,
}

pub struct GenreRow {
    pub name: String,
    pub song_count: i64,
    pub album_count: i64,
}

const TRACK_COLUMNS: &str = "SELECT tracks.id, tracks.directory_id, tracks.title,
        tracks.album_id, albums.name, tracks.artist_name, albums.artist_name,
        tracks.track_number, tracks.disc_number, tracks.year, tracks.duration_ms,
        tracks.bitrate, tracks.sample_rate, tracks.bit_depth, tracks.channels, tracks.suffix,
        tracks.content_type, tracks.size, tracks.path, tracks.created_at,
        tracks.musicbrainz_id,
        coalesce(directories.artwork_id, tracks.artwork_id, albums.artwork_id),
        tracks.track_gain, tracks.album_gain, tracks.track_peak, tracks.album_peak,
        personal.starred_at, personal.rating, nullif(personal.play_count, 0), personal.last_played
    FROM tracks JOIN albums ON albums.id = tracks.album_id
        JOIN directories ON directories.id = tracks.directory_id";

const ALBUM_COLUMNS: &str = "SELECT albums.id, albums.name,
        albums.artist_name, albums.year, albums.compilation, albums.musicbrainz_id,
        albums.artwork_id, albums.created_at, albums.song_count, albums.duration_ms,
        albums.genre, personal.starred_at, personal.rating,
        (SELECT sum(p.play_count) FROM tracks AS t JOIN annotations AS p ON p.track_id = t.id
         WHERE t.album_id = albums.id AND t.missing_since IS NULL
            AND p.user_id = personal_user.id AND p.play_count > 0) AS personal_plays,
        (SELECT max(p.last_played) FROM tracks AS t JOIN annotations AS p ON p.track_id = t.id
         WHERE t.album_id = albums.id AND t.missing_since IS NULL
            AND p.user_id = personal_user.id) AS personal_played
    FROM albums";

const ARTIST_COLUMNS: &str = "SELECT artists.id, artists.name,
        artists.musicbrainz_id, artists.album_count, personal.starred_at, personal.rating, NULL, NULL
    FROM artists";

/// Shown tracks, for `WHERE` clauses.
pub const VISIBLE_TRACK: &str = "tracks.missing_since IS NULL";
/// Albums with shown tracks.
pub const VISIBLE_ALBUM: &str = "albums.song_count > 0";
/// Albums with a shown track in the music folder `?{n}`, or in any folder if it is null.
pub fn album_in_folder(n: usize) -> String {
    format!(
        "(?{n} IS NULL OR EXISTS (SELECT 1 FROM tracks AS t WHERE t.album_id = albums.id
             AND t.missing_since IS NULL AND t.folder_id = ?{n}))"
    )
}

/// Tracks matching `rest`, a `WHERE` clause with ordering and limits.
pub fn tracks(
    connection: &Connection,
    viewer: &Viewer,
    rest: &str,
    values: &[Value],
) -> rusqlite::Result<Vec<TrackRow>> {
    let query = personal_query(
        viewer,
        TRACK_COLUMNS,
        "tracks",
        Media::Track,
        rest,
        values.len(),
    );
    let mut statement = connection.prepare_cached(&query)?;
    let rows = statement.query_map(
        bound_values(values, &Value::Integer(viewer.user())),
        track_row,
    )?;
    let mut tracks = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    if tracks.is_empty() {
        return Ok(tracks);
    }
    let ids = id_list(tracks.iter().map(|track| track.id));
    let album_ids = id_list(tracks.iter().map(|track| track.album_id));
    let mut artists = named_lists(
        connection,
        &format!(
            "SELECT track_id, artists.id, artists.name FROM track_artists
             JOIN artists ON artists.id = artist_id
             WHERE track_id IN ({ids}) ORDER BY track_id, position"
        ),
    )?;
    let album_artists = named_lists(
        connection,
        &format!(
            "SELECT album_id, artists.id, artists.name FROM album_artists
             JOIN artists ON artists.id = artist_id
             WHERE album_id IN ({album_ids}) ORDER BY album_id, position"
        ),
    )?;
    let mut genres = text_lists(
        connection,
        &format!(
            "SELECT track_id, genres.name FROM track_genres JOIN genres ON genres.id = genre_id
             WHERE track_id IN ({ids}) ORDER BY track_id, position"
        ),
    )?;
    let ratings = average_ratings(connection, Media::Track, &ids)?;
    for track in &mut tracks {
        track.annotation.average_rating = ratings.get(&track.id).copied();
        track.artists = artists.remove(&track.id).unwrap_or_default();
        track.album_artists = album_artists
            .get(&track.album_id)
            .cloned()
            .unwrap_or_default();
        track.genres = genres.remove(&track.id).unwrap_or_default();
    }
    Ok(tracks)
}

fn track_row(row: &Row<'_>) -> rusqlite::Result<TrackRow> {
    Ok(TrackRow {
        id: row.get(0)?,
        directory_id: row.get(1)?,
        title: row.get(2)?,
        album_id: row.get(3)?,
        album: row.get(4)?,
        artist_name: row.get(5)?,
        album_artist_name: row.get(6)?,
        track_number: row.get(7)?,
        disc_number: row.get(8)?,
        year: row.get(9)?,
        duration_ms: row.get(10)?,
        bitrate: row.get(11)?,
        sample_rate: row.get(12)?,
        bit_depth: row.get(13)?,
        channels: row.get(14)?,
        suffix: row.get(15)?,
        content_type: row.get(16)?,
        size: row.get(17)?,
        path: row.get(18)?,
        created_at: row.get(19)?,
        musicbrainz_id: row.get(20)?,
        artwork_id: row.get(21)?,
        replay_gain: ReplayGain {
            track_gain: row.get(22)?,
            album_gain: row.get(23)?,
            track_peak: row.get(24)?,
            album_peak: row.get(25)?,
        },
        artists: Vec::new(),
        album_artists: Vec::new(),
        genres: Vec::new(),
        annotation: Annotation::read(row, 26)?,
    })
}

/// Albums matching `rest`, a `WHERE` clause with ordering and limits.
pub fn albums(
    connection: &Connection,
    viewer: &Viewer,
    rest: &str,
    values: &[Value],
) -> rusqlite::Result<Vec<AlbumRow>> {
    let query = personal_query(
        viewer,
        ALBUM_COLUMNS,
        "albums",
        Media::Album,
        rest,
        values.len(),
    );
    let mut statement = connection.prepare_cached(&query)?;
    let rows = statement.query_map(
        bound_values(values, &Value::Integer(viewer.user())),
        |row| {
            Ok(AlbumRow {
                id: row.get(0)?,
                name: row.get(1)?,
                artist_name: row.get(2)?,
                year: row.get(3)?,
                compilation: row.get(4)?,
                musicbrainz_id: row.get(5)?,
                artwork_id: row.get(6)?,
                created_at: row.get(7)?,
                song_count: row.get(8)?,
                duration_ms: row.get(9)?,
                genre: row.get(10)?,
                artists: Vec::new(),
                genres: Vec::new(),
                annotation: Annotation::read(row, 11)?,
            })
        },
    )?;
    let mut albums = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    if albums.is_empty() {
        return Ok(albums);
    }
    let ids = id_list(albums.iter().map(|album| album.id));
    let mut artists = named_lists(
        connection,
        &format!(
            "SELECT album_id, artists.id, artists.name FROM album_artists
             JOIN artists ON artists.id = artist_id
             WHERE album_id IN ({ids}) ORDER BY album_id, position"
        ),
    )?;
    let mut genres = text_lists(
        connection,
        &viewer.query(&format!(
            "SELECT album_id, genres.name FROM tracks
             JOIN track_genres ON track_id = tracks.id JOIN genres ON genres.id = genre_id
             WHERE album_id IN ({ids}) AND {VISIBLE_TRACK}
             GROUP BY album_id, genres.id ORDER BY album_id, min(track_genres.position), genres.name"
        )),
    )?;
    let ratings = average_ratings(connection, Media::Album, &ids)?;
    for album in &mut albums {
        album.annotation.average_rating = ratings.get(&album.id).copied();
        album.artists = artists.remove(&album.id).unwrap_or_default();
        album.genres = genres.remove(&album.id).unwrap_or_default();
    }
    Ok(albums)
}

/// Artists matching `rest`, a `WHERE` clause with ordering and limits.
pub fn artists(
    connection: &Connection,
    viewer: &Viewer,
    rest: &str,
    values: &[Value],
) -> rusqlite::Result<Vec<ArtistRow>> {
    let query = personal_query(
        viewer,
        ARTIST_COLUMNS,
        "artists",
        Media::Artist,
        rest,
        values.len(),
    );
    let mut statement = connection.prepare_cached(&query)?;
    let rows = statement.query_map(
        bound_values(values, &Value::Integer(viewer.user())),
        |row| {
            Ok(ArtistRow {
                id: row.get(0)?,
                name: row.get(1)?,
                musicbrainz_id: row.get(2)?,
                album_count: row.get(3)?,
                annotation: Annotation::read(row, 4)?,
            })
        },
    )?;
    let mut artists = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    if artists.is_empty() {
        return Ok(artists);
    }
    let ids = id_list(artists.iter().map(|artist| artist.id));
    let ratings = average_ratings(connection, Media::Artist, &ids)?;
    for artist in &mut artists {
        artist.annotation.average_rating = ratings.get(&artist.id).copied();
    }
    Ok(artists)
}

fn personal_query(
    viewer: &Viewer,
    columns: &str,
    table: &str,
    media: Media,
    rest: &str,
    parameters: usize,
) -> String {
    let subject = media.column();
    let tables = viewer
        .tables()
        .map_or_else(String::new, |tables| format!(", {tables}"));
    format!(
        "WITH personal_user(id) AS (VALUES (?{})){tables}
         {columns} CROSS JOIN personal_user
         LEFT JOIN annotations AS personal
            ON personal.{subject} = {table}.id AND personal.user_id = personal_user.id
         {rest}",
        parameters + 1
    )
}

fn bound_values<'a>(values: &'a [Value], user: &'a Value) -> impl rusqlite::Params + use<'a> {
    params_from_iter(values.iter().chain(std::iter::once(user)))
}

/// Album artists of shown albums, in the music folder `?{folder}` or in any if it is null.
pub fn artist_has_albums(folder: usize) -> String {
    format!(
        "artists.album_count > 0 AND (?{folder} IS NULL OR EXISTS (
             SELECT 1 FROM album_artists JOIN tracks ON tracks.album_id = album_artists.album_id
             WHERE album_artists.artist_id = artists.id AND tracks.missing_since IS NULL
                 AND tracks.folder_id = ?{folder}))"
    )
}

pub fn directory(
    connection: &Connection,
    viewer: &Viewer,
    id: i64,
) -> rusqlite::Result<Option<DirectoryRow>> {
    let mut found = directories(
        connection,
        viewer,
        "WHERE directories.id = ?1 AND directories.missing_since IS NULL",
        &[Value::Integer(id)],
    )?;
    Ok(found.pop())
}

/// Folders matching `rest`, a `WHERE` clause with ordering and limits.
pub fn directories(
    connection: &Connection,
    viewer: &Viewer,
    rest: &str,
    values: &[Value],
) -> rusqlite::Result<Vec<DirectoryRow>> {
    // The oldest track tells when a folder appeared.
    let mut statement = connection.prepare_cached(&viewer.query(&format!(
        "SELECT directories.id, directories.parent_id, directories.name, directories.artwork_id,
             (SELECT min(created_at) FROM tracks WHERE directory_id = directories.id)
         FROM directories {rest}"
    )))?;
    let rows = statement.query_map(params_from_iter(values), |row| {
        Ok(DirectoryRow {
            id: row.get(0)?,
            parent_id: row.get(1)?,
            name: row.get(2)?,
            artwork_id: row.get(3)?,
            created_at: row.get(4)?,
        })
    })?;
    rows.collect()
}

/// The roots of the shown music folders: all, or only the one given.
pub fn root_directories(connection: &Connection, folders: &[i64]) -> rusqlite::Result<Vec<i64>> {
    let mut statement = connection.prepare(&format!(
        "SELECT id FROM directories
         WHERE path = '' AND missing_since IS NULL AND folder_id IN ({})",
        id_list(folders.iter().copied())
    ))?;
    let rows = statement.query_map([], |row| row.get(0))?;
    rows.collect()
}

pub fn genres(connection: &Connection, viewer: &Viewer) -> rusqlite::Result<Vec<GenreRow>> {
    let mut statement = connection.prepare_cached(&viewer.query(
        "SELECT genres.name, count(DISTINCT tracks.id), count(DISTINCT tracks.album_id)
         FROM genres JOIN track_genres ON genre_id = genres.id
             JOIN tracks ON tracks.id = track_id
         WHERE tracks.missing_since IS NULL
         GROUP BY genres.id ORDER BY genres.name",
    ))?;
    let rows = statement.query_map([], |row| {
        Ok(GenreRow {
            name: row.get(0)?,
            song_count: row.get(1)?,
            album_count: row.get(2)?,
        })
    })?;
    rows.collect()
}

/// When the library last changed, in Unix seconds.
pub fn last_change(connection: &Connection) -> rusqlite::Result<i64> {
    connection.query_row(
        "SELECT max(coalesce(max(updated_at), 0), coalesce(max(missing_since), 0)) FROM tracks",
        [],
        |row| row.get(0),
    )
}

/// The image of an album, track, folder or artist, after the same choices as in lists.
pub fn artwork_of(
    connection: &Connection,
    viewer: &Viewer,
    kind: ArtworkOwner,
    id: i64,
) -> rusqlite::Result<Option<i64>> {
    let sql = match kind {
        // The image of something that is shown.
        ArtworkOwner::Artwork => {
            "SELECT id FROM artwork WHERE id = ?1
                 AND (EXISTS (SELECT 1 FROM tracks WHERE artwork_id = ?1)
                     OR EXISTS (SELECT 1 FROM directories WHERE artwork_id = ?1))"
        }
        ArtworkOwner::Album => "SELECT artwork_id FROM albums WHERE id = ?1",
        ArtworkOwner::Track => {
            "SELECT coalesce(directories.artwork_id, tracks.artwork_id, albums.artwork_id)
             FROM tracks JOIN albums ON albums.id = album_id
                 JOIN directories ON directories.id = directory_id
             WHERE tracks.id = ?1"
        }
        ArtworkOwner::Directory => "SELECT artwork_id FROM directories WHERE id = ?1",
        // The cover of the newest album the artist made.
        ArtworkOwner::Artist => {
            "SELECT albums.artwork_id FROM album_artists JOIN albums ON albums.id = album_id
             WHERE artist_id = ?1 AND albums.artwork_id IS NOT NULL AND albums.song_count > 0
             ORDER BY albums.year DESC, albums.id DESC LIMIT 1"
        }
    };
    let found: Option<Option<i64>> = connection
        .query_row(&viewer.query(sql), [id], |row| row.get(0))
        .optional()?;
    Ok(found.flatten())
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ArtworkOwner {
    Artwork,
    Album,
    Track,
    Directory,
    Artist,
}

/// Where an image is.
pub struct ArtworkSource {
    /// The music folder's path.
    pub folder: String,
    /// The image file, or the audio file it is embedded in, inside the music folder.
    pub path: String,
    pub embedded: bool,
    pub hash: Vec<u8>,
}

pub fn artwork_source(connection: &Connection, id: i64) -> rusqlite::Result<Option<ArtworkSource>> {
    connection
        .query_row(
            "SELECT music_folders.path, artwork.path, artwork.embedded, artwork.hash
             FROM artwork JOIN music_folders ON music_folders.id = folder_id
             WHERE artwork.id = ?1",
            [id],
            |row| {
                Ok(ArtworkSource {
                    folder: row.get(0)?,
                    path: row.get(1)?,
                    embedded: row.get(2)?,
                    hash: row.get(3)?,
                })
            },
        )
        .optional()
}

fn named_lists(connection: &Connection, sql: &str) -> rusqlite::Result<HashMap<i64, Vec<Named>>> {
    let mut statement = connection.prepare(sql)?;
    let mut lists: HashMap<i64, Vec<Named>> = HashMap::new();
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        lists
            .entry(row.get(0)?)
            .or_default()
            .push((row.get(1)?, row.get(2)?));
    }
    Ok(lists)
}

fn text_lists(connection: &Connection, sql: &str) -> rusqlite::Result<HashMap<i64, Vec<String>>> {
    let mut statement = connection.prepare(sql)?;
    let mut lists: HashMap<i64, Vec<String>> = HashMap::new();
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        lists.entry(row.get(0)?).or_default().push(row.get(1)?);
    }
    Ok(lists)
}

/// IDs for an `IN (...)` list. They are numbers, so they need no quoting.
fn id_list(ids: impl Iterator<Item = i64>) -> String {
    ids.map(|id| id.to_string()).collect::<Vec<_>>().join(",")
}
