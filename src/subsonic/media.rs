//! `getCoverArt` and `getAvatar`, which answer with an image instead of a Subsonic response.

use std::path::Path;
use std::sync::Arc;

use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::response::{IntoResponse, Response};
use rusqlite::Connection;
use tokio::sync::Semaphore;

use crate::AppState;
use crate::db::browse::{self, ArtworkOwner};
use crate::db::online::Kind;
use crate::db::personal::Media;
use crate::db::viewer::Viewer;
use crate::library::covers::{self, Copies, CoverError, Source};

use super::browse::read;
use super::error::ApiError;
use super::items::{ItemId, not_found};
use super::params::Params;

/// Resizing takes much processor time and memory, so only this many run at once.
pub const PARALLEL_RESIZES: usize = 2;

pub fn resize_permits() -> Arc<Semaphore> {
    Arc::new(Semaphore::new(PARALLEL_RESIZES))
}

/// Accepts cover IDs, and the IDs of albums, songs, folders and artists. A picture from the
/// internet replaces an artist's album cover, and an album cover only if there is none.
pub async fn get_cover_art(
    state: &AppState,
    viewer: &Viewer,
    params: &Params,
) -> Result<Response, ApiError> {
    let (owner, number) = match ItemId::parse(params.required("id")?) {
        Some(ItemId::Artwork(number)) => (ArtworkOwner::Artwork, number),
        Some(ItemId::Album(number)) => (ArtworkOwner::Album, number),
        Some(ItemId::Track(number)) => (ArtworkOwner::Track, number),
        Some(ItemId::Directory(number)) => (ArtworkOwner::Directory, number),
        Some(ItemId::Artist(number)) => (ArtworkOwner::Artist, number),
        None => return Err(not_found("Cover art")),
    };
    let size = params
        .number("size")?
        .filter(|&size| size > 0)
        .map(|size| u32::try_from(size).unwrap_or(u32::MAX));
    // Pictures from the internet are found by ID alone.
    let media = match owner {
        ArtworkOwner::Artist => Some(Media::Artist),
        ArtworkOwner::Album => Some(Media::Album),
        _ => None,
    };
    if let Some(media) = media {
        let viewer = viewer.clone();
        let visible = move |connection: &Connection| media.visible(connection, &viewer, number);
        if !read(state, visible).await? {
            return Err(not_found("Cover art"));
        }
    }
    let portrait = match owner {
        ArtworkOwner::Artist => online_picture(state, Kind::Artist, number).await,
        _ => None,
    };
    let (source, copies) = if let Some(found) = portrait {
        found
    } else if let Some(source) = local_cover(state, viewer, owner, number).await? {
        (source, local_copies(state))
    } else if owner == ArtworkOwner::Album
        && let Some(found) = online_picture(state, Kind::Album, number).await
    {
        found
    } else {
        return Err(not_found("Cover art"));
    };
    send(state, source, size, copies).await
}

/// An image from the library, made to fit in a square of this size.
pub async fn artwork(
    state: &AppState,
    viewer: &Viewer,
    number: i64,
    size: u32,
) -> Result<Response, ApiError> {
    let source = local_cover(state, viewer, ArtworkOwner::Artwork, number)
        .await?
        .ok_or_else(|| not_found("Cover art"))?;
    send(state, source, Some(size), local_copies(state)).await
}

fn local_copies(state: &AppState) -> Copies {
    Copies {
        folder: state.config.cache_dir.join("covers"),
        limit: None,
    }
}

async fn send(
    state: &AppState,
    source: Source,
    size: Option<u32>,
    copies: Copies,
) -> Result<Response, ApiError> {
    let _permit = state
        .resizes
        .acquire()
        .await
        .map_err(|_| ApiError::generic("The server is stopping."))?;
    let loaded = tokio::task::spawn_blocking(move || covers::load(&source, size, &copies))
        .await
        .map_err(|error| ApiError::generic(format!("Cover art failed: {error}")))?;
    match loaded {
        Ok(cover) => Ok((
            [
                (CONTENT_TYPE, cover.mime_type),
                (CACHE_CONTROL, "private, max-age=86400"),
            ],
            cover.data,
        )
            .into_response()),
        Err(CoverError::TooLarge) => Err(ApiError::generic("The cover image is too large.")),
        Err(CoverError::Unavailable(problem)) => {
            tracing::warn!("cannot read a cover: {problem}");
            Err(not_found("Cover art"))
        }
    }
}

/// The image from the library.
async fn local_cover(
    state: &AppState,
    viewer: &Viewer,
    owner: ArtworkOwner,
    number: i64,
) -> Result<Option<Source>, ApiError> {
    let viewer = viewer.clone();
    let found = read(state, move |connection| {
        let Some(artwork) = browse::artwork_of(connection, &viewer, owner, number)? else {
            return Ok(None);
        };
        browse::artwork_source(connection, artwork)
    })
    .await?;
    Ok(found.map(|source| Source {
        path: Path::new(&source.folder).join(&source.path),
        embedded: source.embedded,
        hash: source.hash,
    }))
}

/// A picture from the internet that is known already, and where its smaller copies are.
async fn online_picture(state: &AppState, kind: Kind, number: i64) -> Option<(Source, Copies)> {
    let online = state.online.as_ref()?;
    let source = online.picture(kind, number).await?;
    Some((source, online.copies()))
}

/// Avatars come from the identity provider, which does not share them, so there are none.
pub fn get_avatar(params: &Params) -> Result<Response, ApiError> {
    params.required("username")?;
    Err(ApiError::not_found("This server has no avatars."))
}
