//! Personal state is always keyed by the authenticated account.

mod annotations;
mod playback;
mod playlists;
mod queue;
mod shares;

pub use annotations::{get_starred, get_top_songs, set_rating, star};
pub use playback::{get_now_playing, report_playback, scrobble};
pub use playlists::{
    create_playlist, delete_playlist, get_playlist, get_playlists, update_playlist,
};
pub use queue::{bookmark, get_bookmarks, get_queue, save_queue};
pub use shares::{create_share, delete_share, get_shares, update_share};

use std::collections::HashMap;

use rusqlite::Connection;

use crate::AppState;
use crate::db::browse::{self, TrackRow, VISIBLE_TRACK};
use crate::db::personal::Media;
use crate::db::viewer::Viewer;

use super::browse::{database_error, read};
use super::error::ApiError;
use super::items::{TRACK, not_found, parse};
use super::params::Params;

type Mutation<T> = rusqlite::Result<Result<T, ApiError>>;

async fn write<T: Send + 'static>(
    state: &AppState,
    operation: impl FnOnce(&Connection) -> Mutation<T> + Send + 'static,
) -> Result<T, ApiError> {
    state
        .db
        .write(move |connection| {
            let transaction = connection.transaction()?;
            let result = operation(&transaction)?;
            if result.is_ok() {
                transaction.commit()?;
            }
            Ok(result)
        })
        .await
        .map_err(database_error)?
}

async fn snapshot<T: Send + 'static>(
    state: &AppState,
    operation: impl FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static,
) -> Result<T, ApiError> {
    read(state, move |connection| {
        let transaction = connection.unchecked_transaction()?;
        let result = operation(&transaction)?;
        transaction.commit()?;
        Ok(result)
    })
    .await
}

fn track_id(value: &str) -> Result<i64, ApiError> {
    parse(value, TRACK).ok_or_else(|| not_found("Song"))
}

fn track_ids(params: &Params, name: &str) -> Result<Vec<i64>, ApiError> {
    params.all(name).map(track_id).collect()
}

fn validate_tracks(
    connection: &Connection,
    viewer: &Viewer,
    tracks: &[i64],
) -> rusqlite::Result<bool> {
    let mut statement = connection
        .prepare_cached(&viewer.query(
            "SELECT EXISTS (SELECT 1 FROM tracks WHERE id = ?1 AND missing_since IS NULL)",
        ))?;
    for track in tracks {
        if !statement.query_row([track], |row| row.get::<_, bool>(0))? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Which of the tracks are still known, even if their files are missing right now. Apps send plays
/// and queues later, when some of their songs may be gone, and the rest should still be saved.
fn known_tracks(
    connection: &Connection,
    viewer: &Viewer,
    tracks: &[i64],
) -> rusqlite::Result<Vec<bool>> {
    let mut statement = connection
        .prepare_cached(&viewer.query("SELECT EXISTS (SELECT 1 FROM tracks WHERE id = ?1)"))?;
    tracks
        .iter()
        .map(|track| statement.query_row([track], |row| row.get(0)))
        .collect()
}

fn required_number(params: &Params, name: &str) -> Result<i64, ApiError> {
    params.number(name)?.ok_or_else(|| ApiError::missing(name))
}

fn tracks_by_id(
    connection: &Connection,
    viewer: &Viewer,
    tracks: impl Iterator<Item = i64>,
) -> rusqlite::Result<HashMap<i64, TrackRow>> {
    let mut tracks: Vec<_> = tracks.collect();
    tracks.sort_unstable();
    tracks.dedup();
    if tracks.is_empty() {
        return Ok(HashMap::new());
    }
    let ids = tracks
        .iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(",");
    Ok(browse::tracks(
        connection,
        viewer,
        &format!("WHERE {VISIBLE_TRACK} AND tracks.id IN ({ids})"),
        &[],
    )?
    .into_iter()
    .map(|track| (track.id, track))
    .collect())
}
