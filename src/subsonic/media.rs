//! `getCoverArt` and `getAvatar`, which answer with an image instead of a Subsonic response.

use std::path::Path;
use std::sync::Arc;

use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::response::{IntoResponse, Response};
use tokio::sync::Semaphore;

use crate::AppState;
use crate::db::browse::{self, ArtworkOwner};
use crate::library::covers::{self, CoverError, Source};

use super::browse::read;
use super::error::ApiError;
use super::items::{ItemId, not_found};
use super::params::Params;

/// Resizing takes much processor time and memory, so only this many run at once.
pub const PARALLEL_RESIZES: usize = 2;

pub fn resize_permits() -> Arc<Semaphore> {
    Arc::new(Semaphore::new(PARALLEL_RESIZES))
}

/// Accepts cover IDs, and the IDs of albums, songs, folders and artists.
pub async fn get_cover_art(state: &AppState, params: &Params) -> Result<Response, ApiError> {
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
    let source = read(state, move |connection| {
        let Some(artwork) = browse::artwork_of(connection, owner, number)? else {
            return Ok(None);
        };
        browse::artwork_source(connection, artwork)
    })
    .await?
    .ok_or_else(|| not_found("Cover art"))?;
    let source = Source {
        path: Path::new(&source.folder).join(&source.path),
        embedded: source.embedded,
        hash: source.hash,
    };

    let _permit = state
        .resizes
        .acquire()
        .await
        .map_err(|_| ApiError::generic("The server is stopping."))?;
    let cache = state.config.cache_dir.clone();
    let loaded = tokio::task::spawn_blocking(move || covers::load(&source, size, &cache))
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

/// Avatars come from the identity provider, which does not share them, so there are none.
pub fn get_avatar(params: &Params) -> Result<Response, ApiError> {
    params.required("username")?;
    Err(ApiError::not_found("This server has no avatars."))
}
