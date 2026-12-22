use rusqlite::{Connection, OptionalExtension, Row, params};

/// Timelines without news for this long are removed, 7 days in milliseconds.
const FORGET_AFTER_MS: i64 = 7 * 24 * 60 * 60 * 1000;

/// Where a report comes from. Two devices with the same app differ by their API keys.
pub struct Player {
    pub user: i64,
    pub key: i64,
    pub name: String,
}

pub struct Playing {
    pub track: i64,
    pub started: i64,
    pub updated: i64,
    pub position: i64,
    pub state: String,
    pub rate: f64,
    pub listened: i64,
    pub timeline: bool,
    pub ignore_scrobble: bool,
}

/// What one player plays, for the list of all users.
pub struct Entry {
    pub id: i64,
    pub username: String,
    pub player: String,
    pub playing: Playing,
}

const COLUMNS: &str = "track_id, updated_ms, position_ms, state, rate, listened_ms, timeline,
    ignore_scrobble, started_ms";

fn playing_row(row: &Row<'_>) -> rusqlite::Result<Playing> {
    Ok(Playing {
        track: row.get(0)?,
        updated: row.get(1)?,
        position: row.get(2)?,
        state: row.get(3)?,
        rate: row.get(4)?,
        listened: row.get(5)?,
        timeline: row.get(6)?,
        ignore_scrobble: row.get(7)?,
        started: row.get(8)?,
    })
}

pub fn get(connection: &Connection, player: &Player) -> rusqlite::Result<Option<Playing>> {
    connection
        .query_row(
            &format!("SELECT {COLUMNS} FROM now_playing WHERE api_key_id = ?1 AND player = ?2"),
            params![player.key, player.name],
            playing_row,
        )
        .optional()
}

/// Every player of every user who may sign in, the latest first.
pub fn all(connection: &Connection) -> rusqlite::Result<Vec<Entry>> {
    let mut statement = connection.prepare_cached(&format!(
        "SELECT {COLUMNS}, now_playing.id, username, player
         FROM now_playing JOIN users ON users.id = user_id
         WHERE active = 1 AND sign_in_refused = 0 AND deleted_at IS NULL
         ORDER BY updated_ms DESC, now_playing.id"
    ))?;
    statement
        .query_map([], |row| {
            Ok(Entry {
                playing: playing_row(row)?,
                id: row.get(9)?,
                username: row.get(10)?,
                player: row.get(11)?,
            })
        })?
        .collect()
}

pub fn save(
    connection: &Connection,
    player: &Player,
    report: &Playing,
    now: i64,
) -> rusqlite::Result<()> {
    connection.execute(
        "DELETE FROM now_playing WHERE user_id = ?1 AND updated_ms < ?2",
        params![player.user, now - FORGET_AFTER_MS],
    )?;
    connection.execute(
        "INSERT INTO now_playing (user_id, api_key_id, player, track_id, updated_ms,
            position_ms, state, rate, listened_ms, timeline, ignore_scrobble, started_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
         ON CONFLICT (api_key_id, player) DO UPDATE SET track_id = excluded.track_id,
            updated_ms = excluded.updated_ms, position_ms = excluded.position_ms,
            state = excluded.state, rate = excluded.rate, listened_ms = excluded.listened_ms,
            timeline = excluded.timeline, ignore_scrobble = excluded.ignore_scrobble,
            started_ms = excluded.started_ms
         WHERE excluded.updated_ms >= now_playing.updated_ms",
        params![
            player.user,
            player.key,
            player.name,
            report.track,
            report.updated,
            report.position,
            report.state,
            report.rate,
            report.listened,
            report.timeline,
            report.ignore_scrobble,
            report.started
        ],
    )?;
    Ok(())
}

pub fn clear(connection: &Connection, player: &Player) -> rusqlite::Result<()> {
    connection.execute(
        "DELETE FROM now_playing WHERE api_key_id = ?1 AND player = ?2",
        params![player.key, player.name],
    )?;
    Ok(())
}
