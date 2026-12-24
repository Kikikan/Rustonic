use crate::AppState;
use crate::auth::{now, rest::RestUser};
use crate::db::personal::queue::{self as db, SavedQueue};
use crate::time::date_time;

use super::super::error::ApiError;
use super::super::items::{self, TRACK, not_found};
use super::super::params::Params;
use super::super::response::{Element, envelope};
use super::{known_tracks, required_number, snapshot, track_id, track_ids, tracks_by_id, write};

pub async fn save_queue(
    state: &AppState,
    user: &RestUser,
    params: &Params,
    by_index: bool,
) -> Result<Element, ApiError> {
    let tracks = track_ids(params, "id")?;
    let parameter = if by_index { "currentIndex" } else { "current" };
    let current = if tracks.is_empty() {
        if params.has(parameter) {
            return Err(ApiError::new(
                10,
                "An empty queue cannot have a current song.",
            ));
        }
        None
    } else {
        let current = params.required(parameter)?;
        let index = if by_index {
            current
                .parse::<usize>()
                .ok()
                .filter(|&index| index < tracks.len())
        } else {
            items::parse(current, TRACK).and_then(|id| tracks.iter().position(|&track| track == id))
        };
        Some(
            index
                .and_then(|index| i64::try_from(index).ok())
                .ok_or_else(|| ApiError::new(10, format!("Invalid value for {parameter}.")))?,
        )
    };
    let position = params.number("position")?.unwrap_or(0);
    let mut queue = SavedQueue {
        current,
        position: if current.is_some() { position } else { 0 },
        changed_at: now(),
        client: params.get("c").unwrap_or_default().to_owned(),
    };
    let viewer = user.viewer().clone();
    let user = user.id();
    write(state, move |connection| {
        let known = known_tracks(connection, &viewer, &tracks)?;
        if !tracks.is_empty() && !known.contains(&true) {
            return Ok(Err(not_found("Song")));
        }
        let mut kept = Vec::with_capacity(tracks.len());
        let mut current = None;
        for (index, (track, known)) in (0_i64..).zip(tracks.into_iter().zip(known)) {
            if known {
                if queue.current == Some(index) {
                    current = i64::try_from(kept.len()).ok();
                }
                kept.push(track);
            }
        }
        // Without its current song, the queue starts from the top.
        if current.is_none() {
            queue.position = 0;
        }
        queue.current = current;
        db::save(connection, user, &queue, &kept)?;
        Ok(Ok(envelope(true)))
    })
    .await
}

pub async fn get_queue(
    state: &AppState,
    user: &RestUser,
    by_index: bool,
) -> Result<Element, ApiError> {
    let viewer = user.viewer().clone();
    let (queue, entries, tracks) = snapshot(state, move |connection| {
        let queue = db::get(connection, viewer.user())?;
        let entries = db::entries(connection, &viewer)?;
        let tracks = tracks_by_id(connection, &viewer, entries.iter().map(|&(_, track)| track))?;
        Ok((queue, entries, tracks))
    })
    .await?;
    let current = entries
        .iter()
        .position(|&(position, _)| Some(position) == queue.current);
    let position = current.map_or(0, |_| queue.position);
    let current = current.or_else(|| (!entries.is_empty()).then_some(0));
    let entry = Element::new()
        .attribute("username", user.username())
        .attribute("changed", date_time(queue.changed_at))
        .attribute("changedBy", queue.client)
        .attribute("position", position)
        .list(
            "entry",
            entries
                .iter()
                .filter_map(|&(_, id)| tracks.get(&id))
                .map(items::song)
                .collect(),
        );
    Ok(if by_index {
        envelope(true).child(
            "playQueueByIndex",
            entry.optional("currentIndex", current.and_then(|i| i64::try_from(i).ok())),
        )
    } else {
        envelope(true).child(
            "playQueue",
            entry.optional("current", current.map(|i| items::id(TRACK, entries[i].1))),
        )
    })
}

pub async fn bookmark(
    state: &AppState,
    user: &RestUser,
    params: &Params,
    create: bool,
) -> Result<Element, ApiError> {
    let track = track_id(params.required("id")?)?;
    let bookmark = if create {
        let now = now();
        Some(db::Bookmark {
            track,
            position: required_number(params, "position")?,
            comment: params.get("comment").unwrap_or_default().to_owned(),
            created: now,
            changed: now,
        })
    } else {
        None
    };
    let viewer = user.viewer().clone();
    let user = user.id();
    write(state, move |connection| {
        if let Some(bookmark) = bookmark {
            if !super::Media::Track.visible(connection, &viewer, track)? {
                return Ok(Err(not_found("Song")));
            }
            db::save_bookmark(connection, user, &bookmark)?;
        } else {
            db::delete_bookmark(connection, user, track)?;
        }
        Ok(Ok(envelope(true)))
    })
    .await
}

pub async fn get_bookmarks(state: &AppState, user: &RestUser) -> Result<Element, ApiError> {
    let viewer = user.viewer().clone();
    let (bookmarks, tracks) = snapshot(state, move |connection| {
        let bookmarks = db::bookmarks(connection, &viewer)?;
        let tracks = tracks_by_id(
            connection,
            &viewer,
            bookmarks.iter().map(|bookmark| bookmark.track),
        )?;
        Ok((bookmarks, tracks))
    })
    .await?;
    let elements = bookmarks
        .into_iter()
        .filter_map(|bookmark| {
            Some(
                Element::new()
                    .attribute("username", user.username())
                    .attribute("position", bookmark.position)
                    .attribute("comment", bookmark.comment)
                    .attribute("created", date_time(bookmark.created))
                    .attribute("changed", date_time(bookmark.changed))
                    .child("entry", items::song(tracks.get(&bookmark.track)?)),
            )
        })
        .collect();
    Ok(envelope(true).child("bookmarks", Element::new().list("bookmark", elements)))
}
