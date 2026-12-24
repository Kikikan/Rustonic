//! Stars, ratings and an artist's most played tracks.

use rusqlite::types::Value as Sql;

use crate::AppState;
use crate::auth::{now, rest::RestUser};
use crate::db::browse::{self, VISIBLE_TRACK};
use crate::db::personal::{self, Edit, Media};
use crate::db::viewer::Viewer;
use crate::library::names::fold;

use super::super::browse::{albums_in_folder, folder_value, music_folder, read};
use super::super::error::ApiError;
use super::super::items::{self, ARTIST, ItemId, not_found};
use super::super::lists::MAX_LIST;
use super::super::params::Params;
use super::super::response::{Element, envelope};
use super::super::search::ARTIST_VISIBLE;
use super::{required_number, write};

fn target(text: &str) -> Result<(Media, i64), ApiError> {
    match ItemId::parse(text) {
        Some(ItemId::Track(id)) => Ok((Media::Track, id)),
        Some(ItemId::Album(id)) => Ok((Media::Album, id)),
        Some(ItemId::Artist(id)) => Ok((Media::Artist, id)),
        _ => Err(not_found("Media")),
    }
}

pub async fn star(
    state: &AppState,
    user: &RestUser,
    params: &Params,
    add: bool,
) -> Result<Element, ApiError> {
    let mut targets = params
        .all("id")
        .map(target)
        .collect::<Result<Vec<_>, _>>()?;
    for (name, prefix, media) in [
        ("albumId", items::ALBUM, Media::Album),
        ("artistId", ARTIST, Media::Artist),
    ] {
        for value in params.all(name) {
            targets.push((
                media,
                items::parse(value, prefix).ok_or_else(|| not_found("Media"))?,
            ));
        }
    }
    if targets.is_empty() {
        return Err(ApiError::missing("id, albumId or artistId"));
    }
    edit(state, user.viewer(), targets, Edit::Star(add.then(now))).await
}

pub async fn set_rating(
    state: &AppState,
    user: &RestUser,
    params: &Params,
) -> Result<Element, ApiError> {
    let target = target(params.required("id")?)?;
    let rating = required_number(params, "rating")?;
    if rating > 5 {
        return Err(ApiError::generic("Rating must be between 0 and 5."));
    }
    edit(
        state,
        user.viewer(),
        vec![target],
        Edit::Rate((rating > 0).then_some(rating)),
    )
    .await
}

async fn edit(
    state: &AppState,
    viewer: &Viewer,
    targets: Vec<(Media, i64)>,
    edit: Edit,
) -> Result<Element, ApiError> {
    let viewer = viewer.clone();
    write(state, move |connection| {
        for (media, id) in targets {
            if !media.visible(connection, &viewer, id)? {
                return Ok(Err(not_found("Media")));
            }
            personal::annotate(connection, viewer.user(), media, id, &edit)?;
        }
        Ok(Ok(envelope(true)))
    })
    .await
}

pub async fn get_starred(
    state: &AppState,
    user: &RestUser,
    params: &Params,
    tags: bool,
) -> Result<Element, ApiError> {
    let folder = [folder_value(music_folder(state, user.viewer(), params)?)];
    let viewer = user.viewer().clone();
    let (artists, albums, songs) = super::snapshot(state, move |connection| {
        let order = "AND personal.starred_at IS NOT NULL ORDER BY personal.starred_at DESC";
        let artists = browse::artists(
            connection,
            &viewer,
            &format!("WHERE {ARTIST_VISIBLE} {order}, artists.id"),
            &folder,
        )?;
        let albums = browse::albums(
            connection,
            &viewer,
            &format!("WHERE {} {order}, albums.id", albums_in_folder()),
            &folder,
        )?;
        let songs = browse::tracks(
            connection,
            &viewer,
            &format!(
                "WHERE {VISIBLE_TRACK} AND (?1 IS NULL OR tracks.folder_id = ?1) {order}, tracks.id"
            ),
            &folder,
        )?;
        Ok((artists, albums, songs))
    })
    .await?;
    let artist_element = if tags {
        items::artist_id3
    } else {
        items::artist
    };
    let album_element = if tags {
        items::album_id3
    } else {
        items::album_child
    };
    Ok(envelope(true).child(
        if tags { "starred2" } else { "starred" },
        Element::new()
            .list("artist", artists.iter().map(artist_element).collect())
            .list("album", albums.iter().map(album_element).collect())
            .list("song", songs.iter().map(items::song).collect()),
    ))
}

pub async fn get_top_songs(
    state: &AppState,
    user: &RestUser,
    params: &Params,
) -> Result<Element, ApiError> {
    let (column, artist) = match params.get("id") {
        Some(text) => (
            "artists.id",
            Sql::Integer(items::parse(text, ARTIST).ok_or_else(|| not_found("Artist"))?),
        ),
        None => (
            "artists.search_text",
            Sql::Text(fold(params.required("artist")?)),
        ),
    };
    let count = params.limited("count", 50, MAX_LIST)?;
    let viewer = user.viewer().clone();
    let songs = read(state, move |connection| {
        browse::tracks(
            connection,
            &viewer,
            &format!(
                "WHERE {VISIBLE_TRACK} AND personal.play_count > 0 AND EXISTS (
           SELECT 1 FROM track_artists JOIN artists ON artists.id = track_artists.artist_id
           WHERE track_artists.track_id = tracks.id AND {column} = ?1)
         ORDER BY personal.play_count DESC, tracks.sort_title, tracks.id LIMIT ?2"
            ),
            &[artist, Sql::Integer(count)],
        )
    })
    .await?;
    Ok(envelope(true).child(
        "topSongs",
        Element::new().list("song", songs.iter().map(items::song).collect()),
    ))
}
