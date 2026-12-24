//! Browsing by folder and by tags: `getMusicFolders`, `getIndexes`, `getMusicDirectory`,
//! `getGenres`, `getArtists`, `getArtist`, `getAlbum` and `getSong`.

use std::collections::BTreeMap;

use rusqlite::types::Value as Sql;

use crate::AppState;
use crate::auth::rest::RestUser;
use crate::db::DbError;
use crate::db::browse::{
    self, AlbumRow, ArtistRow, VISIBLE_ALBUM, VISIBLE_TRACK, album_in_folder, artist_has_albums,
};
use crate::db::viewer::Viewer;
use crate::library::names::{IGNORED_ARTICLES, sort_name};

use super::error::ApiError;
use super::items::{self, ALBUM, ARTIST, DIRECTORY, ItemId, id, not_found};
use super::params::Params;
use super::response::{Element, envelope};

/// Tracks of an album or folder, in play order.
pub const TRACK_ORDER: &str =
    "ORDER BY coalesce(tracks.disc_number, 0), coalesce(tracks.track_number, 0), tracks.path";

pub fn database_error(error: DbError) -> ApiError {
    tracing::error!("cannot read the library: {error}");
    ApiError::generic("The server cannot read the library right now.")
}

/// Runs a read on the database, with the usual error.
pub async fn read<T: Send + 'static>(
    state: &AppState,
    work: impl FnOnce(&rusqlite::Connection) -> rusqlite::Result<T> + Send + 'static,
) -> Result<T, ApiError> {
    state.db.read(work).await.map_err(database_error)
}

/// The `musicFolderId` parameter: one of the user's folders, or `None` for all of them.
pub fn music_folder(
    state: &AppState,
    viewer: &Viewer,
    params: &Params,
) -> Result<Option<i64>, ApiError> {
    let Some(wanted) = params.number("musicFolderId")? else {
        return Ok(None);
    };
    let known = state
        .library
        .folders()
        .iter()
        .any(|folder| folder.id == wanted && viewer.may_use(wanted));
    if known {
        Ok(Some(wanted))
    } else {
        Err(ApiError::not_found("Music folder not found"))
    }
}

/// The value that stands for "every folder" in the queries.
pub fn folder_value(folder: Option<i64>) -> Sql {
    folder.map_or(Sql::Null, Sql::Integer)
}

/// The letter an artist is listed under: the first letter of the sort name, or `#`.
fn index_letter(name: &str) -> String {
    match sort_name(name).chars().next() {
        Some(first) if first.is_alphabetic() => first.to_uppercase().collect(),
        _ => "#".to_owned(),
    }
}

/// Groups elements under their letters, in order of the letters.
fn index(items: Vec<(String, Element)>, list: &'static str) -> Vec<Element> {
    let mut groups: BTreeMap<String, Vec<Element>> = BTreeMap::new();
    for (name, element) in items {
        groups.entry(index_letter(&name)).or_default().push(element);
    }
    groups
        .into_iter()
        .map(|(letter, elements)| {
            Element::new()
                .attribute("name", letter)
                .list(list, elements)
        })
        .collect()
}

pub fn get_music_folders(state: &AppState, viewer: &Viewer) -> Element {
    let folders = state
        .library
        .folders()
        .iter()
        .filter(|folder| viewer.may_use(folder.id))
        .map(|folder| {
            Element::new()
                .attribute("id", folder.id)
                .attribute("name", folder.name.as_str())
        })
        .collect();
    envelope(true).child("musicFolders", Element::new().list("musicFolder", folders))
}

pub async fn get_indexes(
    state: &AppState,
    user: &RestUser,
    params: &Params,
) -> Result<Element, ApiError> {
    let viewer = user.viewer().clone();
    let folders: Vec<i64> = match music_folder(state, &viewer, params)? {
        Some(folder) => vec![folder],
        None => state
            .library
            .folders()
            .iter()
            .map(|folder| folder.id)
            .filter(|&folder| viewer.may_use(folder))
            .collect(),
    };
    // A user's folders can only change with a sign-in, the user sync or a restart. Apps must then
    // load the lists again.
    let folders_since = state.library.opened_at().max(user.access_since());
    let since = params.number("ifModifiedSince")?;
    let (last_change, top, songs) = read(state, move |connection| {
        let last_change = browse::last_change(connection)?
            .max(folders_since)
            .saturating_mul(1000);
        if since.is_some_and(|since| last_change <= since) {
            return Ok((last_change, Vec::new(), Vec::new()));
        }
        let roots = browse::root_directories(connection, &folders)?;
        let roots_list = roots
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let top = browse::directories(
            connection,
            &viewer,
            &format!("WHERE parent_id IN ({roots_list}) AND missing_since IS NULL"),
            &[],
        )?;
        let songs = browse::tracks(
            connection,
            &viewer,
            &format!(
                "WHERE tracks.directory_id IN ({roots_list}) AND {VISIBLE_TRACK} {TRACK_ORDER}"
            ),
            &[],
        )?;
        Ok((last_change, top, songs))
    })
    .await?;

    let mut top: Vec<_> = top
        .into_iter()
        .map(|directory| (sort_name(&directory.name), directory))
        .collect();
    top.sort_by(|(a, _), (b, _)| a.cmp(b));
    let artists = top
        .into_iter()
        .map(|(_, directory)| {
            let element = Element::new()
                .attribute("id", id(DIRECTORY, directory.id))
                .attribute("name", directory.name.as_str());
            (directory.name, element)
        })
        .collect();
    let indexes = Element::new()
        .attribute("ignoredArticles", IGNORED_ARTICLES.join(" "))
        .attribute("lastModified", last_change)
        .list("index", index(artists, "artist"))
        .list("child", songs.iter().map(items::song).collect());
    Ok(envelope(true).child("indexes", indexes))
}

pub async fn get_music_directory(
    state: &AppState,
    viewer: &Viewer,
    params: &Params,
) -> Result<Element, ApiError> {
    let wanted = params.required("id")?;
    let directory = match ItemId::parse(wanted) {
        Some(ItemId::Directory(number)) => folder_directory(state, viewer, number).await?,
        Some(ItemId::Artist(number)) => artist_directory(state, viewer, number).await?,
        Some(ItemId::Album(number)) => album_directory(state, viewer, number).await?,
        _ => None,
    };
    let directory = directory.ok_or_else(|| not_found("Directory"))?;
    Ok(envelope(true).child("directory", directory))
}

async fn folder_directory(
    state: &AppState,
    viewer: &Viewer,
    number: i64,
) -> Result<Option<Element>, ApiError> {
    let viewer = viewer.clone();
    let found = read(state, move |connection| {
        let Some(directory) = browse::directory(connection, &viewer, number)? else {
            return Ok(None);
        };
        let children = browse::directories(
            connection,
            &viewer,
            "WHERE parent_id = ?1 AND missing_since IS NULL",
            &[Sql::Integer(number)],
        )?;
        let songs = browse::tracks(
            connection,
            &viewer,
            &format!("WHERE tracks.directory_id = ?1 AND {VISIBLE_TRACK} {TRACK_ORDER}"),
            &[Sql::Integer(number)],
        )?;
        Ok(Some((directory, children, songs)))
    })
    .await?;
    let Some((directory, mut children, songs)) = found else {
        return Ok(None);
    };
    children.sort_by_cached_key(|child| sort_name(&child.name));
    let mut list: Vec<Element> = children.iter().map(items::directory_child).collect();
    list.extend(songs.iter().map(items::song));
    Ok(Some(
        Element::new()
            .attribute("id", id(DIRECTORY, directory.id))
            .optional(
                "parent",
                directory.parent_id.map(|parent| id(DIRECTORY, parent)),
            )
            .attribute("name", directory.name.as_str())
            .list("child", list),
    ))
}

async fn artist_directory(
    state: &AppState,
    viewer: &Viewer,
    number: i64,
) -> Result<Option<Element>, ApiError> {
    let Some((artist, albums)) = artist_with_albums(state, viewer, number).await? else {
        return Ok(None);
    };
    Ok(Some(
        Element::new()
            .attribute("id", id(ARTIST, artist.id))
            .attribute("name", artist.name.as_str())
            .list("child", albums.iter().map(items::album_child).collect()),
    ))
}

async fn album_directory(
    state: &AppState,
    viewer: &Viewer,
    number: i64,
) -> Result<Option<Element>, ApiError> {
    let Some((album, songs)) = album_with_songs(state, viewer, number).await? else {
        return Ok(None);
    };
    Ok(Some(
        Element::new()
            .attribute("id", id(ALBUM, album.id))
            .optional(
                "parent",
                album.artists.first().map(|(artist, _)| id(ARTIST, *artist)),
            )
            .attribute("name", album.name.as_str())
            .list("child", songs.iter().map(items::song).collect()),
    ))
}

pub async fn get_genres(state: &AppState, viewer: &Viewer) -> Result<Element, ApiError> {
    let viewer = viewer.clone();
    let genres = read(state, move |connection| browse::genres(connection, &viewer)).await?;
    let list = genres
        .iter()
        .map(|genre| {
            Element::new()
                .attribute("songCount", genre.song_count)
                .attribute("albumCount", genre.album_count)
                .text(genre.name.as_str())
        })
        .collect();
    Ok(envelope(true).child("genres", Element::new().list("genre", list)))
}

pub async fn get_artists(
    state: &AppState,
    viewer: &Viewer,
    params: &Params,
) -> Result<Element, ApiError> {
    let folder = folder_value(music_folder(state, viewer, params)?);
    let viewer = viewer.clone();
    let artists = read(state, move |connection| {
        browse::artists(
            connection,
            &viewer,
            &format!(
                "WHERE {} ORDER BY artists.sort_name, artists.id",
                artist_has_albums(1)
            ),
            &[folder],
        )
    })
    .await?;
    let artists = artists
        .iter()
        .map(|artist| (artist.name.clone(), items::artist_id3(artist)))
        .collect();
    let list = Element::new()
        .attribute("ignoredArticles", IGNORED_ARTICLES.join(" "))
        .list("index", index(artists, "artist"));
    Ok(envelope(true).child("artists", list))
}

/// The artist and the albums on which they are an album artist. An artist who only appears on
/// other artists' albums gets those instead.
async fn artist_with_albums(
    state: &AppState,
    viewer: &Viewer,
    number: i64,
) -> Result<Option<(ArtistRow, Vec<AlbumRow>)>, ApiError> {
    let viewer = viewer.clone();
    read(state, move |connection| {
        let Some(artist) = browse::artists(
            connection,
            &viewer,
            "WHERE artists.id = ?1",
            &[Sql::Integer(number)],
        )?
        .pop() else {
            return Ok(None);
        };
        let order = "ORDER BY coalesce(albums.year, 0), albums.sort_name, albums.id";
        let mut albums = browse::albums(
            connection,
            &viewer,
            &format!(
                "WHERE {VISIBLE_ALBUM} AND albums.id IN
                     (SELECT album_id FROM album_artists WHERE artist_id = ?1) {order}"
            ),
            &[Sql::Integer(number)],
        )?;
        if albums.is_empty() {
            albums = browse::albums(
                connection,
                &viewer,
                &format!(
                    "WHERE {VISIBLE_ALBUM} AND albums.id IN (SELECT tracks.album_id FROM tracks
                         JOIN track_artists ON track_id = tracks.id
                         WHERE artist_id = ?1 AND {VISIBLE_TRACK}) {order}"
                ),
                &[Sql::Integer(number)],
            )?;
            if albums.is_empty() {
                return Ok(None);
            }
        }
        Ok(Some((artist, albums)))
    })
    .await
}

pub async fn get_artist(
    state: &AppState,
    viewer: &Viewer,
    params: &Params,
) -> Result<Element, ApiError> {
    let number = items::parse(params.required("id")?, ARTIST).ok_or_else(|| not_found("Artist"))?;
    let (artist, albums) = artist_with_albums(state, viewer, number)
        .await?
        .ok_or_else(|| not_found("Artist"))?;
    let element =
        items::artist_id3(&artist).list("album", albums.iter().map(items::album_id3).collect());
    Ok(envelope(true).child("artist", element))
}

async fn album_with_songs(
    state: &AppState,
    viewer: &Viewer,
    number: i64,
) -> Result<Option<(AlbumRow, Vec<browse::TrackRow>)>, ApiError> {
    let viewer = viewer.clone();
    read(state, move |connection| {
        let Some(album) = browse::albums(
            connection,
            &viewer,
            &format!("WHERE albums.id = ?1 AND {VISIBLE_ALBUM}"),
            &[Sql::Integer(number)],
        )?
        .pop() else {
            return Ok(None);
        };
        let songs = browse::tracks(
            connection,
            &viewer,
            &format!("WHERE tracks.album_id = ?1 AND {VISIBLE_TRACK} {TRACK_ORDER}"),
            &[Sql::Integer(number)],
        )?;
        Ok(Some((album, songs)))
    })
    .await
}

pub async fn get_album(
    state: &AppState,
    viewer: &Viewer,
    params: &Params,
) -> Result<Element, ApiError> {
    let number = items::parse(params.required("id")?, ALBUM).ok_or_else(|| not_found("Album"))?;
    let (album, songs) = album_with_songs(state, viewer, number)
        .await?
        .ok_or_else(|| not_found("Album"))?;
    let element = items::album_id3(&album).list("song", songs.iter().map(items::song).collect());
    Ok(envelope(true).child("album", element))
}

pub async fn get_song(
    state: &AppState,
    viewer: &Viewer,
    params: &Params,
) -> Result<Element, ApiError> {
    let number =
        items::parse(params.required("id")?, items::TRACK).ok_or_else(|| not_found("Song"))?;
    let viewer = viewer.clone();
    let song = read(state, move |connection| {
        browse::tracks(
            connection,
            &viewer,
            &format!("WHERE tracks.id = ?1 AND {VISIBLE_TRACK}"),
            &[Sql::Integer(number)],
        )
    })
    .await?
    .pop()
    .ok_or_else(|| not_found("Song"))?;
    Ok(envelope(true).child("song", items::song(&song)))
}

/// Albums in the music folder `?1`, for lists that filter by folder.
pub fn albums_in_folder() -> String {
    format!("{VISIBLE_ALBUM} AND {}", album_in_folder(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn artists_are_listed_under_their_first_letter() {
        assert_eq!(index_letter("The Beatles"), "B");
        assert_eq!(index_letter("Ákos"), "A");
        assert_eq!(index_letter("ábel"), "A");
        assert_eq!(index_letter("Кино"), "К");
        assert_eq!(index_letter("2Pac"), "#");
        assert_eq!(index_letter("!!!"), "#");
        assert_eq!(index_letter(""), "#");
    }
}
