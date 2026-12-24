//! `getAlbumList`, `getAlbumList2`, `getRandomSongs` and `getSongsByGenre`.

use rusqlite::types::Value as Sql;

use crate::AppState;
use crate::db::browse::{self, VISIBLE_TRACK};
use crate::db::viewer::Viewer;

use super::browse::{TRACK_ORDER, albums_in_folder, folder_value, music_folder, read};
use super::error::ApiError;
use super::items;
use super::params::Params;
use super::response::{Element, envelope};

/// The most items a list returns, as the spec allows.
pub const MAX_LIST: i64 = 500;

/// Which kind of album list.
#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    /// `getAlbumList`: albums as folders.
    Folders,
    /// `getAlbumList2`: albums with tags.
    Tags,
}

pub async fn get_album_list(
    state: &AppState,
    viewer: &Viewer,
    params: &Params,
    kind: Kind,
) -> Result<Element, ApiError> {
    let list_type = params.required("type")?;
    let size = params.limited("size", 10, MAX_LIST)?;
    let offset = params.number("offset")?.unwrap_or(0);
    let folder = folder_value(music_folder(state, viewer, params)?);
    let viewer = viewer.clone();
    let mut values = vec![folder, Sql::Integer(size), Sql::Integer(offset)];
    let mut condition = albums_in_folder();
    let order = match list_type {
        "random" => "random()".to_owned(),
        "newest" => "albums.created_at DESC, albums.id DESC".to_owned(),
        "alphabeticalByName" => "albums.sort_name, albums.id".to_owned(),
        "alphabeticalByArtist" => "(SELECT artists.sort_name FROM album_artists
                 JOIN artists ON artists.id = artist_id
                 WHERE album_id = albums.id ORDER BY position LIMIT 1),
             albums.sort_name, albums.id"
            .to_owned(),
        "byYear" => {
            let from = required_number(params, "fromYear")?;
            let to = required_number(params, "toYear")?;
            values.push(Sql::Integer(from.min(to)));
            values.push(Sql::Integer(from.max(to)));
            condition.push_str(" AND albums.year BETWEEN ?4 AND ?5");
            // From a later year to an earlier one lists the newest first.
            let direction = if from > to { "DESC" } else { "ASC" };
            format!("albums.year {direction}, albums.sort_name, albums.id")
        }
        "byGenre" => {
            values.push(Sql::Text(params.required("genre")?.to_owned()));
            condition.push_str(&format!(
                " AND albums.id IN (SELECT tracks.album_id FROM genres
                     JOIN track_genres ON genre_id = genres.id
                     JOIN tracks ON tracks.id = track_id
                     WHERE genres.name = ?4 AND {VISIBLE_TRACK})"
            ));
            "albums.sort_name, albums.id".to_owned()
        }
        "frequent" => {
            condition.push_str(" AND personal_plays > 0");
            "personal_plays DESC, albums.id".to_owned()
        }
        "recent" => {
            condition.push_str(" AND personal_played IS NOT NULL");
            "personal_played DESC, albums.id".to_owned()
        }
        "highest" => {
            condition.push_str(" AND personal.rating IS NOT NULL");
            "personal.rating DESC, albums.id".to_owned()
        }
        "starred" => {
            condition.push_str(" AND personal.starred_at IS NOT NULL");
            "personal.starred_at DESC, albums.id".to_owned()
        }
        other => {
            return Err(ApiError::generic(format!(
                "Unknown album list type: {other}"
            )));
        }
    };
    let rest = if condition.contains("personal") {
        format!("WHERE {condition} ORDER BY {order} LIMIT ?2 OFFSET ?3")
    } else {
        // The page is chosen first and described afterwards, like in searches. Otherwise SQLite would
        // calculate the totals and play counts of every album.
        format!(
            "WHERE albums.id IN (SELECT albums.id FROM albums
                 WHERE {condition} ORDER BY {order} LIMIT ?2 OFFSET ?3)
             ORDER BY {order}"
        )
    };
    let albums = read(state, move |connection| {
        browse::albums(connection, &viewer, &rest, &values)
    })
    .await?;
    Ok(match kind {
        Kind::Folders => envelope(true).child(
            "albumList",
            Element::new().list("album", albums.iter().map(items::album_child).collect()),
        ),
        Kind::Tags => envelope(true).child(
            "albumList2",
            Element::new().list("album", albums.iter().map(items::album_id3).collect()),
        ),
    })
}

fn required_number(params: &Params, name: &str) -> Result<i64, ApiError> {
    params.number(name)?.ok_or_else(|| ApiError::missing(name))
}

pub async fn get_random_songs(
    state: &AppState,
    viewer: &Viewer,
    params: &Params,
) -> Result<Element, ApiError> {
    let size = params.limited("size", 10, MAX_LIST)?;
    let folder = folder_value(music_folder(state, viewer, params)?);
    let viewer = viewer.clone();
    let genre = params.get("genre").filter(|genre| !genre.is_empty());
    let from = params.number("fromYear")?;
    let to = params.number("toYear")?;
    let values = vec![
        folder,
        Sql::Integer(size),
        genre.map_or(Sql::Null, |genre| Sql::Text(genre.to_owned())),
        from.map_or(Sql::Null, Sql::Integer),
        to.map_or(Sql::Null, Sql::Integer),
    ];
    let songs = read(state, move |connection| {
        browse::tracks(
            connection,
            &viewer,
            &format!(
                "WHERE {VISIBLE_TRACK} AND (?1 IS NULL OR tracks.folder_id = ?1)
                     AND (?3 IS NULL OR EXISTS (SELECT 1 FROM track_genres
                         JOIN genres ON genres.id = genre_id
                         WHERE track_id = tracks.id AND genres.name = ?3))
                     AND (?4 IS NULL OR tracks.year >= ?4)
                     AND (?5 IS NULL OR tracks.year <= ?5)
                 ORDER BY random() LIMIT ?2"
            ),
            &values,
        )
    })
    .await?;
    Ok(envelope(true).child(
        "randomSongs",
        Element::new().list("song", songs.iter().map(items::song).collect()),
    ))
}

pub async fn get_songs_by_genre(
    state: &AppState,
    viewer: &Viewer,
    params: &Params,
) -> Result<Element, ApiError> {
    let genre = params.required("genre")?.to_owned();
    let count = params.limited("count", 10, MAX_LIST)?;
    let offset = params.number("offset")?.unwrap_or(0);
    let folder = folder_value(music_folder(state, viewer, params)?);
    let viewer = viewer.clone();
    let values = vec![
        folder,
        Sql::Integer(count),
        Sql::Integer(offset),
        Sql::Text(genre),
    ];
    let order = TRACK_ORDER.trim_start_matches("ORDER BY ");
    let songs = read(state, move |connection| {
        browse::tracks(
            connection,
            &viewer,
            &format!(
                "WHERE {VISIBLE_TRACK} AND (?1 IS NULL OR tracks.folder_id = ?1)
                     AND EXISTS (SELECT 1 FROM track_genres JOIN genres ON genres.id = genre_id
                         WHERE track_id = tracks.id AND genres.name = ?4)
                 ORDER BY albums.sort_name, albums.id, {order} LIMIT ?2 OFFSET ?3"
            ),
            &values,
        )
    })
    .await?;
    Ok(envelope(true).child(
        "songsByGenre",
        Element::new().list("song", songs.iter().map(items::song).collect()),
    ))
}
