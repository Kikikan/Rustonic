//! Internet radio stations.

use rusqlite::{Connection, params};

use crate::radio::Station;

pub fn list(connection: &Connection) -> rusqlite::Result<Vec<(i64, Station)>> {
    let mut statement = connection.prepare(
        "SELECT id, name, stream_url, homepage_url FROM radio_stations
         ORDER BY name COLLATE NOCASE, id",
    )?;
    let rows = statement.query_map([], |row| {
        let station = Station {
            name: row.get(1)?,
            stream_url: row.get(2)?,
            homepage_url: row.get(3)?,
        };
        Ok((row.get(0)?, station))
    })?;
    rows.collect()
}

pub fn create(connection: &Connection, station: &Station) -> rusqlite::Result<()> {
    connection.execute(
        "INSERT INTO radio_stations (name, stream_url, homepage_url) VALUES (?1, ?2, ?3)",
        params![station.name, station.stream_url, station.homepage_url],
    )?;
    Ok(())
}

/// Returns whether the station exists. With `keep_homepage`, its homepage stays as it is.
pub fn update(
    connection: &Connection,
    id: i64,
    station: &Station,
    keep_homepage: bool,
) -> rusqlite::Result<bool> {
    let changed = connection.execute(
        "UPDATE radio_stations SET name = ?2, stream_url = ?3,
             homepage_url = iif(?5, homepage_url, ?4)
         WHERE id = ?1",
        params![
            id,
            station.name,
            station.stream_url,
            station.homepage_url,
            keep_homepage
        ],
    )?;
    Ok(changed > 0)
}

/// Returns whether the station existed.
pub fn delete(connection: &Connection, id: i64) -> rusqlite::Result<bool> {
    Ok(connection.execute("DELETE FROM radio_stations WHERE id = ?1", [id])? > 0)
}
