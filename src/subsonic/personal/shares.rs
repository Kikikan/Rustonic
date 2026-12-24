//! Managing shares. `web::shares` serves the links.

use std::sync::Arc;
use std::time::Duration;

use rusqlite::Connection;
use rusqlite::types::Value;

use crate::AppState;
use crate::auth::{now, rest::RestUser};
use crate::config::ShareAccess;
use crate::db::browse::{self, VISIBLE_TRACK};
use crate::db::shares::{self as db, NewShare};
use crate::db::users;
use crate::db::viewer::Viewer;
use crate::shares::{Links, MAX_DESCRIPTION_LENGTH, MAX_SONGS, new_selector};
use crate::time::date_time;

use super::super::browse::TRACK_ORDER;
use super::super::error::ApiError;
use super::super::items::{self, ItemId, not_found};
use super::super::params::Params;
use super::super::response::{Element, envelope};
use super::{Mutation, snapshot, tracks_by_id, validate_tracks, write};

const SHARE: &str = "sh-";

/// Every method starts with this, so none does anything while sharing is off.
fn links(state: &AppState) -> Result<Arc<Links>, ApiError> {
    state
        .links
        .clone()
        .ok_or_else(|| ApiError::generic("Sharing is turned off on this server."))
}

fn share_id(params: &Params) -> Result<i64, ApiError> {
    items::parse(params.required("id")?, SHARE).ok_or_else(|| not_found("Share"))
}

fn description(params: &Params) -> Result<Option<String>, ApiError> {
    let text = params.get("description").map(str::trim);
    if text.is_some_and(|text| text.chars().count() > MAX_DESCRIPTION_LENGTH) {
        return Err(ApiError::generic(format!(
            "The description is longer than {MAX_DESCRIPTION_LENGTH} characters."
        )));
    }
    Ok(text.map(str::to_owned))
}

/// Unix seconds, that long from now.
fn after(now: i64, time: Duration) -> i64 {
    now.saturating_add(i64::try_from(time.as_secs()).unwrap_or(i64::MAX))
}

/// Shares of the caller, with their songs.
fn answer(
    connection: &Connection,
    links: &Links,
    (viewer, username): (&Viewer, &str),
    only: Option<i64>,
) -> rusqlite::Result<Element> {
    let mut list = Vec::new();
    for share in db::list(connection, viewer.user(), only)? {
        let tracks = db::tracks(connection, viewer, share.id)?;
        let songs = tracks_by_id(connection, viewer, tracks.iter().copied())?;
        let entries = tracks
            .iter()
            .filter_map(|track| songs.get(track))
            .map(items::song)
            .collect();
        list.push(
            Element::new()
                .attribute("id", items::id(SHARE, share.id))
                .attribute("url", links.url(&share.selector))
                .attribute("description", share.description)
                .attribute("username", username)
                .attribute("created", date_time(share.created_at))
                .attribute("expires", date_time(share.expires_at))
                .optional("lastVisited", share.last_visited.map(date_time))
                .attribute("visitCount", share.visit_count)
                .list("entry", entries),
        );
    }
    Ok(envelope(true).child("shares", Element::new().list("share", list)))
}

pub async fn get_shares(state: &AppState, user: &RestUser) -> Result<Element, ApiError> {
    let links = links(state)?;
    let (viewer, username) = (user.viewer().clone(), user.username().to_owned());
    snapshot(state, move |connection| {
        answer(connection, &links, (&viewer, &username), None)
    })
    .await
}

enum Item {
    Track(i64),
    Album(i64),
}

/// The songs to share, or `None` if one of the items does not exist.
fn songs_of(
    connection: &Connection,
    viewer: &Viewer,
    items: &[Item],
) -> rusqlite::Result<Option<Vec<i64>>> {
    let mut tracks = Vec::new();
    for item in items {
        match *item {
            Item::Track(id) => {
                if !validate_tracks(connection, viewer, &[id])? {
                    return Ok(None);
                }
                tracks.push(id);
            }
            Item::Album(id) => {
                let rest = format!("WHERE {VISIBLE_TRACK} AND tracks.album_id = ?1 {TRACK_ORDER}");
                let found = browse::tracks(connection, viewer, &rest, &[Value::Integer(id)])?;
                if found.is_empty() {
                    return Ok(None);
                }
                tracks.extend(found.iter().map(|track| track.id));
            }
        }
        if tracks.len() > MAX_SONGS {
            break;
        }
    }
    Ok(Some(tracks))
}

/// Whether the user may share, as an answer to the app.
fn may_share(state: &AppState, user: i64) -> impl FnOnce(&Connection) -> Mutation<()> + use<> {
    let config = Arc::clone(&state.config);
    move |connection| {
        let group = users::share_group(connection, user)?;
        Ok(if config.shares.allows(group.as_deref()) {
            Ok(())
        } else {
            Err(ApiError::not_allowed(
                "You are not in the group that may share music.",
            ))
        })
    }
}

pub async fn create_share(
    state: &AppState,
    user: &RestUser,
    params: &Params,
) -> Result<Element, ApiError> {
    let links = links(state)?;
    params.required("id")?;
    let items = params
        .all("id")
        .map(|id| match ItemId::parse(id) {
            Some(ItemId::Track(number)) => Ok(Item::Track(number)),
            Some(ItemId::Album(number)) => Ok(Item::Album(number)),
            _ => Err(not_found("Song or album")),
        })
        .collect::<Result<Vec<_>, _>>()?;
    let now = now();
    let settings = &state.config.shares;
    let expires_at = match params.number("expires")? {
        // Apps send 0 for "never", which this server does not offer.
        None | Some(0) => after(now, settings.default_expiry),
        Some(at) if at / 1000 <= now => {
            return Err(ApiError::generic("The expiration is in the past."));
        }
        Some(at) => (at / 1000).min(after(now, settings.max_expiry)),
    };
    let share = NewShare {
        selector: new_selector().map_err(|error| {
            tracing::error!("cannot create a link: {error}");
            ApiError::generic("The server cannot create a link right now.")
        })?,
        public: settings.access == ShareAccess::Public,
        description: description(params)?.unwrap_or_default(),
        expires_at,
    };
    let (viewer, username) = (user.viewer().clone(), user.username().to_owned());
    let may_share = may_share(state, viewer.user());
    write(state, move |connection| {
        if let Err(error) = may_share(connection)? {
            return Ok(Err(error));
        }
        let Some(tracks) = songs_of(connection, &viewer, &items)? else {
            return Ok(Err(not_found("Song or album")));
        };
        if tracks.len() > MAX_SONGS {
            return Ok(Err(ApiError::generic(format!(
                "A share can have at most {MAX_SONGS} songs."
            ))));
        }
        let id = db::create(connection, viewer.user(), &share, &tracks, now)?;
        answer(connection, &links, (&viewer, &username), Some(id)).map(Ok)
    })
    .await
}

/// A time in the past ends the share.
pub async fn update_share(
    state: &AppState,
    user: &RestUser,
    params: &Params,
) -> Result<Element, ApiError> {
    links(state)?;
    let id = share_id(params)?;
    let description = description(params)?;
    let latest = after(now(), state.config.shares.max_expiry);
    let expires_at = params.number("expires")?.map(|at| match at {
        // The spec's "no expiration" becomes the longest one.
        0 => latest,
        at => (at / 1000).min(latest),
    });
    let user = user.id();
    let may_share = may_share(state, user);
    write(state, move |connection| {
        if let Err(error) = may_share(connection)? {
            return Ok(Err(error));
        }
        let found = db::update(connection, user, id, description.as_deref(), expires_at)?;
        Ok(done(found))
    })
    .await
}

/// Allowed for everyone, also for those who may no longer share.
pub async fn delete_share(
    state: &AppState,
    user: &RestUser,
    params: &Params,
) -> Result<Element, ApiError> {
    links(state)?;
    let id = share_id(params)?;
    let user = user.id();
    write(state, move |connection| {
        Ok(done(db::delete(connection, user, id)?))
    })
    .await
}

/// Shares of others count as not found, so that nobody learns about them.
fn done(found: bool) -> Result<Element, ApiError> {
    if found {
        Ok(envelope(true))
    } else {
        Err(not_found("Share"))
    }
}
