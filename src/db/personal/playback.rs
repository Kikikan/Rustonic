use rusqlite::{Connection, OptionalExtension, params};

pub struct Playing {
    pub track: i64,
    pub player: String,
    pub updated: i64,
    pub position: i64,
    pub state: String,
    pub rate: f64,
    pub listened: i64,
    pub timeline: bool,
    pub ignore_scrobble: bool,
}

pub fn get(connection: &Connection, user: i64) -> rusqlite::Result<Option<Playing>> {
    connection
        .query_row(
            "SELECT track_id, player, updated_ms, position_ms, state, rate,
            listened_ms, timeline, ignore_scrobble FROM now_playing WHERE user_id = ?1",
            [user],
            |row| {
                Ok(Playing {
                    track: row.get(0)?,
                    player: row.get(1)?,
                    updated: row.get(2)?,
                    position: row.get(3)?,
                    state: row.get(4)?,
                    rate: row.get(5)?,
                    listened: row.get(6)?,
                    timeline: row.get(7)?,
                    ignore_scrobble: row.get(8)?,
                })
            },
        )
        .optional()
}

pub fn save(connection: &Connection, user: i64, report: &Playing) -> rusqlite::Result<()> {
    connection.execute(
        "INSERT INTO now_playing (user_id, track_id, player, updated_ms,
            position_ms, state, rate, listened_ms, timeline, ignore_scrobble)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT (user_id) DO UPDATE SET track_id = excluded.track_id,
            player = excluded.player, updated_ms = excluded.updated_ms,
            position_ms = excluded.position_ms, state = excluded.state, rate = excluded.rate,
            listened_ms = excluded.listened_ms, timeline = excluded.timeline, ignore_scrobble = excluded.ignore_scrobble
         WHERE excluded.updated_ms >= now_playing.updated_ms",
        params![user, report.track, report.player, report.updated, report.position,
            report.state, report.rate, report.listened, report.timeline, report.ignore_scrobble],
    )?;
    Ok(())
}

pub fn clear(connection: &Connection, user: i64) -> rusqlite::Result<()> {
    connection.execute("DELETE FROM now_playing WHERE user_id = ?1", [user])?;
    Ok(())
}
