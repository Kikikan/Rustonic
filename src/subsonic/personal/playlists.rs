use rusqlite::Connection;

use crate::AppState;
use crate::auth::{now, rest::RestUser};
use crate::db::personal::playlists::{self as db, Changes, Playlist};
use crate::db::viewer::Viewer;
use crate::time::date_time;

use super::super::error::ApiError;
use super::super::items::{self, not_found};
use super::super::params::Params;
use super::super::response::{Element, envelope};
use super::{Mutation, snapshot, track_ids, tracks_by_id, validate_tracks, write};

const PLAYLIST: &str = "pl-";

fn playlist_id(text: &str) -> Result<i64, ApiError> {
    items::parse(text, PLAYLIST).ok_or_else(|| not_found("Playlist"))
}

fn summary(row: &Playlist, user: i64) -> Element {
    Element::new()
        .attribute("id", items::id(PLAYLIST, row.id))
        .attribute("name", row.name.as_str())
        .attribute("comment", row.comment.as_str())
        .attribute("owner", row.owner.as_str())
        .attribute("public", row.public)
        .attribute("readonly", row.owner_id != user)
        .attribute("created", date_time(row.created))
        .attribute("changed", date_time(row.changed))
        .attribute("songCount", row.count)
        .attribute("duration", items::seconds(row.duration))
}

fn detail(
    connection: &Connection,
    viewer: &Viewer,
    playlist: i64,
) -> rusqlite::Result<Option<Element>> {
    let Some(row) = db::get(connection, viewer, playlist)? else {
        return Ok(None);
    };
    let entries = db::entries(connection, viewer, playlist)?;
    let songs = tracks_by_id(connection, viewer, entries.iter().map(|&(_, track)| track))?;
    let elements = entries
        .iter()
        .filter_map(|&(_, track)| songs.get(&track))
        .map(items::song)
        .collect();
    Ok(Some(envelope(true).child(
        "playlist",
        summary(&row, viewer.user()).list("entry", elements),
    )))
}

fn writable(connection: &Connection, user: i64, playlist: i64) -> Mutation<()> {
    Ok(match db::owner(connection, user, playlist)? {
        Some(owner) if owner == user => Ok(()),
        Some(_) => Err(ApiError::not_allowed(
            "Only the playlist owner can edit it.",
        )),
        None => Err(not_found("Playlist")),
    })
}

pub async fn get_playlists(
    state: &AppState,
    user: &RestUser,
    params: &Params,
) -> Result<Element, ApiError> {
    let owner = params.get("username").map(str::to_owned);
    if owner.is_some() && !user.is_admin() {
        return Err(ApiError::not_allowed(
            "Only administrators can filter playlists by username.",
        ));
    }
    let viewer = user.viewer().clone();
    let user = user.id();
    let rows = snapshot(state, move |connection| {
        db::list(connection, &viewer, owner.as_deref())
    })
    .await?;
    Ok(envelope(true).child(
        "playlists",
        Element::new().list(
            "playlist",
            rows.iter().map(|row| summary(row, user)).collect(),
        ),
    ))
}

pub async fn get_playlist(
    state: &AppState,
    user: &RestUser,
    params: &Params,
) -> Result<Element, ApiError> {
    let id = playlist_id(params.required("id")?)?;
    let viewer = user.viewer().clone();
    snapshot(state, move |connection| detail(connection, &viewer, id))
        .await?
        .ok_or_else(|| not_found("Playlist"))
}

pub async fn create_playlist(
    state: &AppState,
    user: &RestUser,
    params: &Params,
) -> Result<Element, ApiError> {
    let existing = params.get("playlistId").map(playlist_id).transpose()?;
    let name = match existing {
        Some(_) => params.get("name"),
        None => Some(params.required("name")?),
    }
    .map(str::to_owned);
    let tracks = track_ids(params, "songId")?;
    let viewer = user.viewer().clone();
    let user = user.id();
    write(state, move |connection| {
        if !validate_tracks(connection, &viewer, &tracks)? {
            return Ok(Err(not_found("Song")));
        }
        let playlist = if let Some(id) = existing {
            if let Err(error) = writable(connection, user, id)? {
                return Ok(Err(error));
            }
            db::clear(connection, id)?;
            db::update(
                connection,
                user,
                id,
                &Changes {
                    name,
                    comment: None,
                    public: None,
                },
                now(),
            )?;
            id
        } else {
            db::create(connection, user, name.as_deref().unwrap_or_default(), now())?
        };
        db::append(connection, playlist, &tracks)?;
        Ok(detail(connection, &viewer, playlist)?.ok_or_else(|| not_found("Playlist")))
    })
    .await
}

pub async fn update_playlist(
    state: &AppState,
    user: &RestUser,
    params: &Params,
) -> Result<Element, ApiError> {
    let playlist = playlist_id(params.required("playlistId")?)?;
    let changes = Changes {
        name: params.get("name").map(str::to_owned),
        comment: params.get("comment").map(str::to_owned),
        public: params.boolean("public")?,
    };
    let tracks = track_ids(params, "songIdToAdd")?;
    let indexes = params
        .all("songIndexToRemove")
        .map(|index| {
            index
                .parse::<usize>()
                .map_err(|_| ApiError::generic("Invalid playlist index."))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let viewer = user.viewer().clone();
    let user = user.id();
    write(state, move |connection| {
        if let Err(error) = writable(connection, user, playlist)? {
            return Ok(Err(error));
        }
        if !validate_tracks(connection, &viewer, &tracks)? {
            return Ok(Err(not_found("Song")));
        }
        if !indexes.is_empty() {
            let entries = db::entries(connection, &viewer, playlist)?;
            let positions = indexes
                .iter()
                .map(|&i| entries.get(i).map(|&(position, _)| position))
                .collect::<Option<Vec<_>>>();
            let Some(positions) = positions else {
                return Ok(Err(ApiError::generic("Playlist index is out of range.")));
            };
            db::remove(connection, playlist, &positions)?;
        }
        db::append(connection, playlist, &tracks)?;
        db::update(connection, user, playlist, &changes, now())?;
        Ok(Ok(envelope(true)))
    })
    .await
}

pub async fn delete_playlist(
    state: &AppState,
    user: &RestUser,
    params: &Params,
) -> Result<Element, ApiError> {
    let playlist = playlist_id(params.required("id")?)?;
    let user = user.id();
    write(state, move |connection| {
        if let Err(error) = writable(connection, user, playlist)? {
            return Ok(Err(error));
        }
        db::delete(connection, user, playlist)?;
        Ok(Ok(envelope(true)))
    })
    .await
}
