//! Original audio for `stream` and `download`.

use std::io;
use std::path::Path;

use axum::body::Body;
use axum::extract::Request;
use axum::http::header::{CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE, IF_RANGE, RANGE};
use axum::http::request::Parts;
use axum::http::{HeaderValue, Method, StatusCode};
use axum::response::Response;
use tower_http::services::ServeFile;

use crate::AppState;
use crate::access::{Access, explain};
use crate::auth::rest::RestUser;
use crate::db::library;

use super::browse::read;
use super::error::ApiError;
use super::items::{TRACK, not_found, parse};
use super::params::Params;

pub async fn original(
    state: &AppState,
    _user: &RestUser,
    params: &Params,
    mut parts: Parts,
    download: bool,
) -> Result<Response, ApiError> {
    let id = parse(params.required("id")?, TRACK).ok_or_else(|| not_found("Song"))?;
    let track = read(state, move |connection| {
        library::original_track(connection, id)
    })
    .await?
    .ok_or_else(|| not_found("Song"))?;
    let path = Path::new(&track.folder).join(track.path);
    // Opened here to learn why it fails: ServeFile answers a missing permission with 404.
    let file = tokio::fs::File::open(&path)
        .await
        .map_err(|error| file_error(&error, &path))?;
    let metadata = file.metadata().await;
    drop(file);
    if !metadata
        .map_err(|error| file_error(&error, &path))?
        .is_file()
    {
        return Err(not_found("Song"));
    }

    // ServeFile does not evaluate If-Range, so send the full file for conditional resumes.
    if parts.method != Method::GET || parts.headers.contains_key(IF_RANGE) {
        parts.headers.remove(RANGE);
    } else if let Some((unit, ranges)) = parts
        .headers
        .get(RANGE)
        .and_then(|range| range.to_str().ok()?.split_once('='))
    {
        if !unit.eq_ignore_ascii_case("bytes") {
            parts.headers.remove(RANGE);
        } else if unit != "bytes"
            && let Ok(range) = HeaderValue::from_str(&format!("bytes={ranges}"))
        {
            parts.headers.insert(RANGE, range);
        }
    }
    // ServeFile only handles GET and HEAD. The router already consumed any form body.
    let mut request = Request::new(Body::empty());
    if parts.method == Method::HEAD {
        *request.method_mut() = Method::HEAD;
    }
    *request.headers_mut() = parts.headers;
    let mut response = ServeFile::new(&path)
        .ignore_multi_range_requests(true)
        .try_call(request)
        .await
        .map_err(|error| file_error(&error, &path))?
        .map(Body::new);
    if response.status() == StatusCode::NOT_FOUND {
        return Err(not_found("Song"));
    }
    if matches!(
        response.status(),
        StatusCode::OK | StatusCode::PARTIAL_CONTENT
    ) {
        let content_type = HeaderValue::from_str(&track.content_type)
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"));
        response.headers_mut().insert(CONTENT_TYPE, content_type);
        if download {
            response
                .headers_mut()
                .insert(CONTENT_DISPOSITION, HeaderValue::from_static("attachment"));
        }
    }
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    Ok(response)
}

fn file_error(error: &io::Error, path: &Path) -> ApiError {
    match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => not_found("Song"),
        io::ErrorKind::PermissionDenied => {
            tracing::error!(
                "cannot play {}: {}",
                path.display(),
                explain(error, path, Access::Read)
            );
            ApiError::generic(
                "The server has no permission to read this song. Its log tells the administrator \
                 what to change.",
            )
        }
        _ => {
            tracing::warn!("cannot open {}: {error}", path.display());
            ApiError::generic("The server cannot open the song right now.")
        }
    }
}
