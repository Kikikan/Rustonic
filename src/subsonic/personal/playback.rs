use rusqlite::Connection;

use crate::AppState;
use crate::auth::{now_millis, rest::RestUser};
use crate::db::listenbrainz;
use crate::db::personal::{count_play, playback as db, track_duration};
use crate::db::viewer::Viewer;

use super::super::error::ApiError;
use super::super::items::{not_found, song};
use super::super::params::Params;
use super::super::response::{Element, envelope};
use super::{known_tracks, required_number, snapshot, track_id, track_ids, tracks_by_id, write};

const STALE_GRACE_MS: i64 = 30 * 60 * 1000;
/// Apps may send older notices of what plays after they were offline.
const PLAYING_NOW_AGE_MS: i64 = 10 * 60 * 1000;

fn player(user: &RestUser, params: &Params) -> db::Player {
    db::Player {
        user: user.id(),
        key: user.key_id(),
        name: params.get("c").unwrap_or_default().to_owned(),
    }
}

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
    let viewer = user.viewer().clone();
    let player = player(user, params);
    let (user, player_name) = (player.user, player.name.clone());
    let (answer, started) = write(state, move |connection| {
        let known = known_tracks(connection, &viewer, &tracks)?;
        if !known.contains(&true) {
            return Ok(Err(not_found("Song")));
        }
        let now = now_millis();
        // Without a time, the app has reported when the song started, or it starts to count now.
        let started = match tracks.as_slice() {
            [track] if submission && times.is_empty() => {
                notice(connection, &viewer, &player, *track, now)?.unwrap_or(now)
            }
            _ => now,
        };
        let mut latest = None;
        for (index, track) in tracks.into_iter().enumerate() {
            if !known[index] {
                continue;
            }
            let time = times.get(index).copied().unwrap_or(now).min(now);
            if submission {
                count_play(connection, player.user, track, time / 1000)?;
                let listened_at = times.get(index).map_or(started, |_| time) / 1000;
                listenbrainz::queue(connection, player.user, track, listened_at, &player.name)?;
            }
            if latest.is_none_or(|(last, _)| time >= last) {
                latest = Some((time, track));
            }
        }
        if let Some((time, track)) = latest {
            db::save(
                connection,
                &player,
                &db::Playing {
                    track,
                    started: time,
                    updated: time,
                    position: 0,
                    state: "playing".to_owned(),
                    rate: 1.0,
                    listened: 0,
                    timeline: false,
                    ignore_scrobble: !submission,
                },
                now,
            )?;
        }
        let started = latest
            .filter(|&(time, _)| !submission && now - time < PLAYING_NOW_AGE_MS)
            .map(|(_, track)| track);
        Ok(Ok((envelope(true), started)))
    })
    .await?;
    match started {
        Some(track) => state.listenbrainz.started(user, track, player_name),
        None => state.listenbrainz.wake(),
    }
    Ok(answer)
}

/// When this player reported that the song started, in milliseconds, if that can be this play.
fn notice(
    connection: &Connection,
    viewer: &Viewer,
    player: &db::Player,
    track: i64,
    now: i64,
) -> rusqlite::Result<Option<i64>> {
    let Some(duration) = track_duration(connection, viewer, track)? else {
        return Ok(None);
    };
    let started = db::get(connection, player)?.filter(|entry| {
        let is_notice = !entry.timeline && entry.ignore_scrobble;
        is_notice && entry.track == track && !expired(entry, now, duration)
    });
    Ok(started.map(|entry| entry.started))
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
    let viewer = user.viewer().clone();
    let player = player(user, params);
    let (user, player_name) = (player.user, player.name.clone());
    let (answer, is_new) = write(state, move |connection| {
        let Some(duration) = track_duration(connection, &viewer, track)? else {
            return Ok(Err(not_found("Song")));
        };
        let now = now_millis();
        let previous =
            db::get(connection, &player)?.filter(|entry| entry.timeline && entry.track == track);
        if playback_state != "starting"
            && previous
                .as_ref()
                // Only a playing song has a planned end. A pause may last as long as it likes.
                .is_some_and(|entry| entry.state == "playing" && expired(entry, now, duration))
        {
            // Keep the expired timestamp so retries cannot restart the old playback.
            return Ok(Ok((envelope(true), false)));
        }
        let previous = previous.filter(|_| playback_state != "starting");
        let started = previous.as_ref().map_or(now, |entry| entry.started);
        let is_new = previous.is_none()
            && !ignore_scrobble
            && matches!(playback_state.as_str(), "starting" | "playing");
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
                    count_play(connection, player.user, track, now / 1000)?;
                    listenbrainz::queue(
                        connection,
                        player.user,
                        track,
                        started / 1000,
                        &player.name,
                    )?;
                }
                db::clear(connection, &player)?;
            }
        } else {
            db::save(
                connection,
                &player,
                &db::Playing {
                    track,
                    started,
                    updated: now,
                    position: position.min(duration),
                    state: playback_state,
                    rate,
                    listened,
                    timeline: true,
                    ignore_scrobble: ignore,
                },
                now,
            )?;
        }
        Ok(Ok((envelope(true), is_new)))
    })
    .await?;
    if is_new {
        state.listenbrainz.started(user, track, player_name);
    } else {
        state.listenbrainz.wake();
    }
    Ok(answer)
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

/// What every user plays, from the folders that the caller may use. Stars and ratings of the songs
/// are the caller's.
pub async fn get_now_playing(state: &AppState, user: &RestUser) -> Result<Element, ApiError> {
    let viewer = user.viewer().clone();
    let now = now_millis();
    let (entries, tracks) = snapshot(state, move |connection| {
        let entries = db::all(connection)?;
        let tracks = tracks_by_id(
            connection,
            &viewer,
            entries.iter().map(|entry| entry.playing.track),
        )?;
        Ok((entries, tracks))
    })
    .await?;
    let elements = entries
        .into_iter()
        .filter_map(|entry| {
            let playing = entry.playing;
            let track = tracks.get(&playing.track)?;
            if expired(&playing, now, track.duration_ms) {
                return None;
            }
            let position = playing.position.saturating_add(estimated_advance(
                &playing,
                now,
                track.duration_ms,
            ));
            Some(
                song(track)
                    .attribute("username", entry.username)
                    .attribute("playerId", entry.id)
                    .attribute("playerName", entry.player)
                    .attribute(
                        "minutesAgo",
                        now.saturating_sub(playing.updated).max(0) / 60_000,
                    )
                    .optional("state", playing.timeline.then_some(playing.state))
                    .optional("positionMs", playing.timeline.then_some(position))
                    .optional("playbackRate", playing.timeline.then_some(playing.rate)),
            )
        })
        .collect();
    Ok(envelope(true).child("nowPlaying", Element::new().list("entry", elements)))
}
