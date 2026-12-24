use rusqlite::{Connection, OptionalExtension, params};

use crate::db::viewer::Viewer;

#[derive(Default)]
pub struct SavedQueue {
    pub current: Option<i64>,
    pub position: i64,
    pub changed_at: i64,
    pub client: String,
}

pub fn save(
    connection: &Connection,
    user: i64,
    queue: &SavedQueue,
    tracks: &[i64],
) -> rusqlite::Result<()> {
    connection.execute(
        "INSERT INTO play_queues (user_id, current_index, position_ms, changed_at, changed_by)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT (user_id) DO UPDATE SET current_index = excluded.current_index,
         position_ms = excluded.position_ms, changed_at = excluded.changed_at, changed_by = excluded.changed_by",
        params![user, queue.current, queue.position, queue.changed_at, queue.client],
    )?;
    connection.execute("DELETE FROM play_queue_tracks WHERE user_id = ?1", [user])?;
    let mut statement = connection.prepare_cached(
        "INSERT INTO play_queue_tracks (user_id, position, track_id) VALUES (?1, ?2, ?3)",
    )?;
    for (position, track) in (0_i64..).zip(tracks) {
        statement.execute(params![user, position, track])?;
    }
    Ok(())
}

pub fn get(connection: &Connection, user: i64) -> rusqlite::Result<SavedQueue> {
    Ok(connection.query_row(
        "SELECT current_index, position_ms, changed_at, changed_by FROM play_queues WHERE user_id = ?1",
        [user],
        |row| Ok(SavedQueue { current: row.get(0)?, position: row.get(1)?,
            changed_at: row.get(2)?, client: row.get(3)? }),
    ).optional()?.unwrap_or_default())
}

pub fn entries(connection: &Connection, viewer: &Viewer) -> rusqlite::Result<Vec<(i64, i64)>> {
    let mut statement = connection.prepare_cached(&viewer.query(
        "SELECT q.position, q.track_id FROM play_queue_tracks AS q
         JOIN tracks ON tracks.id = q.track_id AND tracks.missing_since IS NULL
         WHERE q.user_id = ?1 ORDER BY q.position",
    ))?;
    statement
        .query_map([viewer.user()], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect()
}

pub struct Bookmark {
    pub track: i64,
    pub position: i64,
    pub comment: String,
    pub created: i64,
    pub changed: i64,
}

pub fn bookmarks(connection: &Connection, viewer: &Viewer) -> rusqlite::Result<Vec<Bookmark>> {
    let mut statement = connection.prepare_cached(&viewer.query(
        "SELECT b.track_id, b.position_ms, b.comment, b.created_at, b.changed_at FROM bookmarks AS b
         JOIN tracks ON tracks.id = b.track_id AND tracks.missing_since IS NULL
         WHERE b.user_id = ?1 ORDER BY b.changed_at DESC, b.track_id",
    ))?;
    statement
        .query_map([viewer.user()], |row| {
            Ok(Bookmark {
                track: row.get(0)?,
                position: row.get(1)?,
                comment: row.get(2)?,
                created: row.get(3)?,
                changed: row.get(4)?,
            })
        })?
        .collect()
}

pub fn save_bookmark(
    connection: &Connection,
    user: i64,
    bookmark: &Bookmark,
) -> rusqlite::Result<()> {
    connection.execute(
        "INSERT INTO bookmarks (user_id, track_id, position_ms, comment, created_at, changed_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?5)
         ON CONFLICT (user_id, track_id) DO UPDATE SET position_ms = excluded.position_ms,
            comment = excluded.comment, changed_at = excluded.changed_at",
        params![
            user,
            bookmark.track,
            bookmark.position,
            bookmark.comment,
            bookmark.changed
        ],
    )?;
    Ok(())
}

pub fn delete_bookmark(connection: &Connection, user: i64, track: i64) -> rusqlite::Result<()> {
    connection.execute(
        "DELETE FROM bookmarks WHERE user_id = ?1 AND track_id = ?2",
        params![user, track],
    )?;
    Ok(())
}
