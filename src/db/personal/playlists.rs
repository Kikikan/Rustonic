use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::db::viewer::Viewer;

pub struct Playlist {
    pub id: i64,
    pub owner_id: i64,
    pub owner: String,
    pub name: String,
    pub comment: String,
    pub public: bool,
    pub created: i64,
    pub changed: i64,
    pub count: i64,
    pub duration: i64,
}

const SUMMARY: &str =
    "SELECT p.id, p.user_id, u.username, p.name, p.comment, p.public, p.created_at, p.changed_at,
         count(t.id), coalesce(sum(t.duration_ms), 0)
     FROM playlists AS p JOIN users AS u ON u.id = p.user_id
     LEFT JOIN playlist_tracks AS pt ON pt.playlist_id = p.id
     LEFT JOIN tracks AS t ON t.id = pt.track_id AND t.missing_since IS NULL
     WHERE u.deleted_at IS NULL AND (p.user_id = ?1 OR p.public = 1)";

fn row(row: &Row<'_>) -> rusqlite::Result<Playlist> {
    Ok(Playlist {
        id: row.get(0)?,
        owner_id: row.get(1)?,
        owner: row.get(2)?,
        name: row.get(3)?,
        comment: row.get(4)?,
        public: row.get(5)?,
        created: row.get(6)?,
        changed: row.get(7)?,
        count: row.get(8)?,
        duration: row.get(9)?,
    })
}

pub fn list(
    connection: &Connection,
    viewer: &Viewer,
    owner: Option<&str>,
) -> rusqlite::Result<Vec<Playlist>> {
    let mut statement = connection.prepare_cached(&viewer.query(&format!(
        "{SUMMARY}
        AND (?2 IS NULL OR u.username = ?2 COLLATE NOCASE)
        GROUP BY p.id ORDER BY p.name COLLATE NOCASE, p.id"
    )))?;
    statement
        .query_map(params![viewer.user(), owner], row)?
        .collect()
}

pub fn get(
    connection: &Connection,
    viewer: &Viewer,
    id: i64,
) -> rusqlite::Result<Option<Playlist>> {
    connection
        .query_row(
            &viewer.query(&format!("{SUMMARY} AND p.id = ?2 GROUP BY p.id")),
            params![viewer.user(), id],
            row,
        )
        .optional()
}

pub fn owner(connection: &Connection, user: i64, id: i64) -> rusqlite::Result<Option<i64>> {
    connection
        .query_row(
            "SELECT user_id FROM playlists JOIN users ON users.id = user_id
         WHERE playlists.id = ?1 AND users.deleted_at IS NULL AND (user_id = ?2 OR public = 1)",
            params![id, user],
            |row| row.get(0),
        )
        .optional()
}

pub fn entries(
    connection: &Connection,
    viewer: &Viewer,
    playlist: i64,
) -> rusqlite::Result<Vec<(i64, i64)>> {
    let mut statement = connection.prepare_cached(&viewer.query(
        "SELECT pt.position, pt.track_id FROM playlist_tracks AS pt
         JOIN tracks ON tracks.id = pt.track_id AND tracks.missing_since IS NULL
         WHERE pt.playlist_id = ?1 ORDER BY pt.position",
    ))?;
    statement
        .query_map([playlist], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect()
}

pub fn create(connection: &Connection, user: i64, name: &str, now: i64) -> rusqlite::Result<i64> {
    connection.query_row(
        "INSERT INTO playlists (user_id, name, created_at, changed_at) VALUES (?1, ?2, ?3, ?3)
         RETURNING id",
        params![user, name, now],
        |row| row.get(0),
    )
}

pub fn clear(connection: &Connection, playlist: i64) -> rusqlite::Result<()> {
    connection.execute(
        "DELETE FROM playlist_tracks WHERE playlist_id = ?1",
        [playlist],
    )?;
    Ok(())
}

pub fn append(connection: &Connection, playlist: i64, tracks: &[i64]) -> rusqlite::Result<()> {
    if tracks.is_empty() {
        return Ok(());
    }
    let start: i64 = connection.query_row(
        "SELECT coalesce(max(position) + 1, 0) FROM playlist_tracks WHERE playlist_id = ?1",
        [playlist],
        |row| row.get(0),
    )?;
    let mut statement = connection.prepare_cached(
        "INSERT INTO playlist_tracks (playlist_id, position, track_id) VALUES (?1, ?2, ?3)",
    )?;
    for (position, track) in (start..).zip(tracks) {
        statement.execute(params![playlist, position, track])?;
    }
    Ok(())
}

pub fn remove(connection: &Connection, playlist: i64, positions: &[i64]) -> rusqlite::Result<()> {
    let mut statement = connection
        .prepare_cached("DELETE FROM playlist_tracks WHERE playlist_id = ?1 AND position = ?2")?;
    for position in positions {
        statement.execute(params![playlist, position])?;
    }
    Ok(())
}

pub struct Changes {
    pub name: Option<String>,
    pub comment: Option<String>,
    pub public: Option<bool>,
}

pub fn update(
    connection: &Connection,
    user: i64,
    playlist: i64,
    changes: &Changes,
    now: i64,
) -> rusqlite::Result<()> {
    connection.execute(
        "UPDATE playlists SET name = coalesce(?3, name), comment = coalesce(?4, comment),
            public = coalesce(?5, public), changed_at = ?6 WHERE id = ?1 AND user_id = ?2",
        params![
            playlist,
            user,
            changes.name,
            changes.comment,
            changes.public,
            now
        ],
    )?;
    Ok(())
}

pub fn delete(connection: &Connection, user: i64, playlist: i64) -> rusqlite::Result<()> {
    connection.execute(
        "DELETE FROM playlists WHERE id = ?1 AND user_id = ?2",
        params![playlist, user],
    )?;
    Ok(())
}
