//! Personal catalogue annotations and ordered track references.

use std::collections::HashMap;

use rusqlite::{Connection, OptionalExtension, Row, params};

use super::viewer::Viewer;

pub mod playback;
pub mod playlists;
pub mod queue;

#[derive(Clone, Copy)]
pub enum Media {
    Track,
    Album,
    Artist,
}

impl Media {
    pub fn column(self) -> &'static str {
        match self {
            Self::Track => "track_id",
            Self::Album => "album_id",
            Self::Artist => "artist_id",
        }
    }

    pub fn visible(
        self,
        connection: &Connection,
        viewer: &Viewer,
        id: i64,
    ) -> rusqlite::Result<bool> {
        let query = match self {
            Self::Track => "SELECT 1 FROM tracks WHERE id = ?1 AND missing_since IS NULL",
            Self::Album => "SELECT 1 FROM albums WHERE id = ?1 AND song_count > 0",
            Self::Artist => "SELECT 1 FROM artists WHERE id = ?1 AND (
                EXISTS (SELECT 1 FROM track_artists JOIN tracks ON tracks.id = track_id
                        WHERE artist_id = ?1 AND tracks.missing_since IS NULL)
                OR EXISTS (SELECT 1 FROM album_artists JOIN tracks ON tracks.album_id = album_artists.album_id
                           WHERE artist_id = ?1 AND tracks.missing_since IS NULL))",
        };
        let query = viewer.query(&format!("SELECT EXISTS ({query})"));
        connection.query_row(&query, [id], |row| row.get(0))
    }
}

#[derive(Default)]
pub struct Annotation {
    pub starred_at: Option<i64>,
    pub rating: Option<i64>,
    /// From everyone's ratings. `average_ratings` reads it, after the rows are chosen.
    pub average_rating: Option<f64>,
    pub play_count: Option<i64>,
    pub last_played: Option<i64>,
}

impl Annotation {
    pub fn read(row: &Row<'_>, first: usize) -> rusqlite::Result<Self> {
        Ok(Self {
            starred_at: row.get(first)?,
            rating: row.get(first + 1)?,
            average_rating: None,
            play_count: row.get(first + 2)?,
            last_played: row.get(first + 3)?,
        })
    }
}

/// The average rating of each of these items, from every user who may sign in, with two decimals.
/// `ids` is a list for SQL. Items without a rating are left out.
pub fn average_ratings(
    connection: &Connection,
    media: Media,
    ids: &str,
) -> rusqlite::Result<HashMap<i64, f64>> {
    let subject = media.column();
    let mut statement = connection.prepare(&format!(
        "SELECT {subject}, round(avg(rating), 2)
         FROM annotations JOIN users ON users.id = user_id
         WHERE {subject} IN ({ids}) AND rating IS NOT NULL
             AND active = 1 AND sign_in_refused = 0 AND deleted_at IS NULL
         GROUP BY {subject}"
    ))?;
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect()
}

pub enum Edit {
    Star(Option<i64>),
    Rate(Option<i64>),
}

pub fn annotate(
    connection: &Connection,
    user: i64,
    media: Media,
    id: i64,
    edit: &Edit,
) -> rusqlite::Result<()> {
    let subject = media.column();
    let (column, value) = match edit {
        Edit::Star(value) => ("starred_at", value),
        Edit::Rate(value) => ("rating", value),
    };
    let assignment = match edit {
        // Repeated star requests keep the original timestamp.
        Edit::Star(Some(_)) => "coalesce(annotations.starred_at, excluded.starred_at)".to_owned(),
        _ => format!("excluded.{column}"),
    };
    connection.execute(
        &format!(
            "INSERT INTO annotations (user_id, {subject}, {column}) VALUES (?1, ?2, ?3)
         ON CONFLICT ({subject}, user_id) DO UPDATE SET {column} = {assignment}"
        ),
        params![user, id, value],
    )?;
    connection.execute(
        &format!(
            "DELETE FROM annotations WHERE user_id = ?1 AND {subject} = ?2
         AND starred_at IS NULL AND rating IS NULL AND play_count = 0"
        ),
        params![user, id],
    )?;
    Ok(())
}

pub fn count_play(connection: &Connection, user: i64, track: i64, at: i64) -> rusqlite::Result<()> {
    connection.execute(
        "INSERT INTO annotations (user_id, track_id, play_count, last_played)
         VALUES (?1, ?2, 1, ?3)
         ON CONFLICT (track_id, user_id) DO UPDATE SET
           play_count = annotations.play_count + 1,
           last_played = max(coalesce(annotations.last_played, ?3), ?3)",
        params![user, track, at],
    )?;
    Ok(())
}

pub fn track_duration(
    connection: &Connection,
    viewer: &Viewer,
    track: i64,
) -> rusqlite::Result<Option<i64>> {
    connection
        .query_row(
            &viewer.query("SELECT duration_ms FROM tracks WHERE id = ?1 AND missing_since IS NULL"),
            [track],
            |row| row.get(0),
        )
        .optional()
}
