//! Which artist or album an ID stands for, and what the library knows about it.

use rusqlite::{Connection, OptionalExtension};

use super::browse::{ArtworkOwner, artwork_of};
use super::personal::Media;
use super::viewer::Viewer;

/// What an ID names.
#[derive(Clone, Copy)]
pub enum Item {
    Artist(i64),
    Album(i64),
    Track(i64),
    Directory(i64),
}

pub struct Info {
    /// The artist or album that was found.
    pub id: i64,
    pub musicbrainz_id: Option<String>,
    pub has_image: bool,
}

/// The first shown track in a folder or below it.
const TRACK_IN_DIRECTORY: &str = "SELECT tracks.id FROM directories AS top
    JOIN directories AS below ON below.folder_id = top.folder_id
        AND (top.path = '' OR below.path = top.path
            OR substr(below.path, 1, length(top.path) + 1) = top.path || '/')
    JOIN tracks ON tracks.directory_id = below.id
    WHERE top.id = ?1 AND tracks.missing_since IS NULL
    ORDER BY tracks.path LIMIT 1";

fn number(
    connection: &Connection,
    viewer: &Viewer,
    sql: &str,
    id: i64,
) -> rusqlite::Result<Option<i64>> {
    connection
        .query_row(&viewer.query(sql), [id], |row| row.get(0))
        .optional()
}

/// The artist itself, the first artist of a song or album, or the album artist of a folder.
pub fn artist(
    connection: &Connection,
    viewer: &Viewer,
    item: Item,
) -> rusqlite::Result<Option<Info>> {
    let of_album = "SELECT artist_id FROM album_artists JOIN albums ON albums.id = album_id
        WHERE album_id = ?1 AND song_count > 0 ORDER BY position LIMIT 1";
    let found = match item {
        Item::Artist(id) => Media::Artist.visible(connection, viewer, id)?.then_some(id),
        Item::Album(id) => number(connection, viewer, of_album, id)?,
        Item::Track(id) => number(
            connection,
            viewer,
            "SELECT artist_id FROM track_artists JOIN tracks ON tracks.id = track_id
             WHERE track_id = ?1 AND missing_since IS NULL ORDER BY position LIMIT 1",
            id,
        )?,
        Item::Directory(id) => match album_in_directory(connection, viewer, id)? {
            Some(album) => number(connection, viewer, of_album, album)?,
            None => None,
        },
    };
    let Some(id) = found else {
        return Ok(None);
    };
    describe(connection, viewer, "artists", ArtworkOwner::Artist, id).map(Some)
}

/// The album itself, or the album of a song or folder. An artist has no single album.
pub fn album(
    connection: &Connection,
    viewer: &Viewer,
    item: Item,
) -> rusqlite::Result<Option<Info>> {
    let found = match item {
        Item::Album(id) => Media::Album.visible(connection, viewer, id)?.then_some(id),
        Item::Track(id) => number(
            connection,
            viewer,
            "SELECT album_id FROM tracks WHERE id = ?1 AND missing_since IS NULL",
            id,
        )?,
        Item::Directory(id) => album_in_directory(connection, viewer, id)?,
        Item::Artist(_) => None,
    };
    let Some(id) = found else {
        return Ok(None);
    };
    describe(connection, viewer, "albums", ArtworkOwner::Album, id).map(Some)
}

fn album_in_directory(
    connection: &Connection,
    viewer: &Viewer,
    id: i64,
) -> rusqlite::Result<Option<i64>> {
    let Some(track) = number(connection, viewer, TRACK_IN_DIRECTORY, id)? else {
        return Ok(None);
    };
    number(
        connection,
        viewer,
        "SELECT album_id FROM tracks WHERE id = ?1",
        track,
    )
}

fn describe(
    connection: &Connection,
    viewer: &Viewer,
    table: &str,
    owner: ArtworkOwner,
    id: i64,
) -> rusqlite::Result<Info> {
    let musicbrainz_id = connection.query_row(
        &format!("SELECT musicbrainz_id FROM {table} WHERE id = ?1"),
        [id],
        |row| row.get(0),
    )?;
    Ok(Info {
        id,
        musicbrainz_id,
        has_image: artwork_of(connection, viewer, owner, id)?.is_some(),
    })
}
