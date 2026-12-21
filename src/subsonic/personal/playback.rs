use crate::AppState;
use crate::auth::{now_millis, rest::RestUser};
use crate::db::browse::{self, VISIBLE_TRACK};
use crate::db::personal::{count_play, playback as db, track_duration};
use rusqlite::types::Value as Sql;

use super::super::error::ApiError;
use super::super::items::{not_found, song};
use super::super::params::Params;
use super::super::response::{Element, envelope};
use super::{required_number, snapshot, track_id, track_ids, validate_tracks, write};

const STALE_GRACE_MS: i64 = 30 * 60 * 1000;

pub async fn scrobble(
    state: &AppState,
    user: &RestUser,
    params: &Params,
) -> Result<Element, ApiError> {
    let tracks = track_ids(params, "id")?;
    if tracks.is_empty() {
        return Err(ApiError::missing("id"));
    }
    let times = params
        .all("time")
        .map(|time| {
            time.parse::<i64>()
                .ok()
                .filter(|&value| value >= 0)
                .ok_or_else(|| ApiError::generic("Invalid scrobble time."))
        })
        .collect::<Result<Vec<_>, _>>()?;
    if !times.is_empty() && times.len() != tracks.len() {
        return Err(ApiError::new(
            10,
            "Provide one time for each scrobbled song.",
        ));
    }
    let submission = params.boolean("submission")?.unwrap_or(true);
    let player = params.get("c").unwrap_or_default().to_owned();
    let user = user.id();
    write(state, move |connection| {
        if !validate_tracks(connection, &tracks)? {
            return Ok(Err(not_found("Song")));
        }
        let now = now_millis();
        let mut latest = None;
        for (index, track) in tracks.into_iter().enumerate() {
            let time = times.get(index).copied().unwrap_or(now).min(now);
            if submission {
                count_play(connection, user, track, time / 1000)?;
            }
            if latest.is_none_or(|(last, _)| time >= last) {
                latest = Some((time, track));
            }
        }
        if let Some((time, track)) = latest {
            db::save(
                connection,
                user,
                &db::Playing {
                    track,
                    player,
                    updated: time,
                    position: 0,
                    state: "playing".to_owned(),
                    rate: 1.0,
                    listened: 0,
                    timeline: false,
                    ignore_scrobble: !submission,
                },
            )?;
        }
        Ok(Ok(envelope(true)))
    })
    .await
}

pub async fn report_playback(
    state: &AppState,
    user: &RestUser,
    params: &Params,
) -> Result<Element, ApiError> {
    if params.required("mediaType")? != "song" {
        return Err(not_found("Song"));
    }
    let track = track_id(params.required("mediaId")?)?;
    let position = required_number(params, "positionMs")?;
    let playback_state = params.required("state")?.to_owned();
    if !matches!(
        playback_state.as_str(),
        "starting" | "playing" | "paused" | "stopped"
    ) {
        return Err(ApiError::generic("Invalid playback state."));
    }
    let rate = params
        .get("playbackRate")
        .unwrap_or("1")
        .parse::<f64>()
        .ok()
        .filter(|&rate| rate.is_finite() && rate > 0.0)
        .ok_or_else(|| ApiError::generic("Invalid playback rate."))?;
    let ignore_scrobble = params.boolean("ignoreScrobble")?.unwrap_or(false);
    let player = params.get("c").unwrap_or_default().to_owned();
    let user = user.id();
    write(state, move |connection| {
        let Some(duration) = track_duration(connection, track)? else {
            return Ok(Err(not_found("Song")));
        };
        let now = now_millis();
        let previous = db::get(connection, user)?
            .filter(|entry| entry.timeline && entry.track == track && entry.player == player);
        if playback_state != "starting"
            && previous
                .as_ref()
                .is_some_and(|entry| expired(entry, now, duration))
        {
            // Keep the expired timestamp so retries cannot restart the old playback.
            return Ok(Ok(envelope(true)));
        }
        let previous = previous.filter(|_| playback_state != "starting");
        let (listened, ignore) = previous.as_ref().map_or((0, ignore_scrobble), |entry| {
            (
                entry
                    .listened
                    .saturating_add(estimated_advance(entry, now, duration)),
                entry.ignore_scrobble || ignore_scrobble,
            )
        });
        if playback_state == "stopped" {
            if previous.is_some() {
                let threshold = (duration / 2).clamp(1, 240_000);
                if !ignore && listened >= threshold {
                    count_play(connection, user, track, now / 1000)?;
                }
                db::clear(connection, user)?;
            }
        } else {
            db::save(
                connection,
                user,
                &db::Playing {
                    track,
                    player,
                    updated: now,
                    position: position.min(duration),
                    state: playback_state,
                    rate,
                    listened,
                    timeline: true,
                    ignore_scrobble: ignore,
                },
            )?;
        }
        Ok(Ok(envelope(true)))
    })
    .await
}

fn estimated_advance(playing: &db::Playing, now: i64, duration: i64) -> i64 {
    if playing.state != "playing" {
        return 0;
    }
    let elapsed = now.saturating_sub(playing.updated).max(0);
    ((elapsed as f64 * playing.rate) as i64).min(duration.saturating_sub(playing.position).max(0))
}

fn expired(playing: &db::Playing, now: i64, duration: i64) -> bool {
    let remaining = duration.saturating_sub(playing.position).max(0);
    let until_end = if playing.state == "playing" {
        (remaining as f64 / playing.rate) as i64
    } else {
        0
    };
    now.saturating_sub(playing.updated) > until_end.saturating_add(STALE_GRACE_MS)
}

pub async fn get_now_playing(state: &AppState, user: &RestUser) -> Result<Element, ApiError> {
    let owner = user.id();
    let now = now_millis();
    let playing = snapshot(state, move |connection| {
        let Some(playing) = db::get(connection, owner)? else {
            return Ok(None);
        };
        let track = browse::tracks(
            connection,
            owner,
            &format!("WHERE {VISIBLE_TRACK} AND tracks.id = ?1"),
            &[Sql::Integer(playing.track)],
        )?
        .pop();
        Ok(track
            .filter(|track| !expired(&playing, now, track.duration_ms))
            .map(|track| (playing, track)))
    })
    .await?;
    let entries = playing
        .into_iter()
        .map(|(entry, track)| {
            let position =
                entry
                    .position
                    .saturating_add(estimated_advance(&entry, now, track.duration_ms));
            song(&track)
                .attribute("username", user.username())
                .attribute("playerId", 1)
                .attribute("playerName", entry.player)
                .attribute(
                    "minutesAgo",
                    now.saturating_sub(entry.updated).max(0) / 60_000,
                )
                .optional("state", entry.timeline.then_some(entry.state))
                .optional("positionMs", entry.timeline.then_some(position))
                .optional("playbackRate", entry.timeline.then_some(entry.rate))
        })
        .collect();
    Ok(envelope(true).child("nowPlaying", Element::new().list("entry", entries)))
}
