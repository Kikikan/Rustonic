//! Audio for `stream`, `download` and `getTranscodeStream`.

use std::io;
use std::path::{Path, PathBuf};

use axum::body::Body;
use axum::extract::Request;
use axum::http::header::{
    ACCEPT_RANGES, CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_TYPE, IF_RANGE,
    RANGE,
};
use axum::http::request::Parts;
use axum::http::{HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use tower_http::services::ServeFile;

use crate::AppState;
use crate::access::{Access, explain};
use crate::db::library::{self, OriginalTrack};
use crate::db::viewer::Viewer;
use crate::library::tags::audio_type;
use crate::transcode::{self, Codec, Output, Properties, Target};

use super::browse::read;
use super::error::ApiError;
use super::items::{TRACK, not_found, parse};
use super::params::Params;

/// `download`: always the original.
pub async fn download(
    state: &AppState,
    viewer: &Viewer,
    params: &Params,
    parts: Parts,
) -> Result<Response, ApiError> {
    let track = track(state, viewer, params.required("id")?).await?;
    let mut response = original(&track, parts).await?;
    if response.status().is_success() {
        response
            .headers_mut()
            .insert(CONTENT_DISPOSITION, HeaderValue::from_static("attachment"));
    }
    Ok(response)
}

/// `stream`: the original, or a conversion if the app asks for another format, a lower bitrate
/// or a later start.
pub async fn stream(
    state: &AppState,
    viewer: &Viewer,
    params: &Params,
    parts: Parts,
) -> Result<Response, ApiError> {
    let track = track(state, viewer, params.required("id")?).await?;
    let conversion = if params.get("format") == Some("raw") {
        None
    } else {
        let limit = params.number("maxBitRate")?.filter(|&limit| limit > 0);
        let offset = params.number("timeOffset")?.unwrap_or(0);
        convert_to(&track, params.get("format"), limit, offset).map(|target| (target, offset))
    };
    match conversion {
        None => original(&track, parts).await,
        Some((target, offset)) => {
            let estimate = params.boolean("estimateContentLength")? == Some(true);
            convert(state, &track, target, offset, estimate, parts).await
        }
    }
}

/// The song's file as it is.
pub async fn original(track: &OriginalTrack, parts: Parts) -> Result<Response, ApiError> {
    let path = location(track);
    check_readable(&path).await?;
    serve(&path, &track.content_type, parts).await
}

/// `getTranscodeStream`. Unlike other methods, it reports errors with HTTP status codes.
pub async fn transcode_stream(
    state: &AppState,
    viewer: &Viewer,
    params: &Params,
    parts: Parts,
) -> Response {
    let result = async {
        let bad = |error| (StatusCode::BAD_REQUEST, error);
        let text = params.required("transcodeParams").map_err(bad)?;
        let target = Target::parse(text)
            .ok_or_else(|| bad(ApiError::generic("Invalid value for transcodeParams.")))?;
        let offset = params.number("offset").map_err(bad)?.unwrap_or(0);
        let track = media(state, viewer, params)
            .await
            .map_err(|error| (http_status(&error), error))?;
        if is_past_the_end(&track, offset) {
            return Err(bad(past_the_end()));
        }
        convert(state, &track, target, offset, false, parts)
            .await
            .map_err(|error| (http_status(&error), error))
    }
    .await;
    result.unwrap_or_else(|(status, error)| (status, error.message).into_response())
}

/// The status that `getTranscodeStream` uses for an error.
pub fn http_status(error: &ApiError) -> StatusCode {
    match error.code {
        10 => StatusCode::BAD_REQUEST,
        40..=44 => StatusCode::UNAUTHORIZED,
        50 => StatusCode::FORBIDDEN,
        70 => StatusCode::NOT_FOUND,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

/// The song that `mediaId` and `mediaType` name.
pub async fn media(
    state: &AppState,
    viewer: &Viewer,
    params: &Params,
) -> Result<OriginalTrack, ApiError> {
    let id = params.required("mediaId")?;
    match params.required("mediaType")? {
        "song" => track(state, viewer, id).await,
        "podcast" => Err(not_found("Podcast")),
        _ => Err(ApiError::new(10, "mediaType must be song or podcast.")),
    }
}

pub async fn track(state: &AppState, viewer: &Viewer, id: &str) -> Result<OriginalTrack, ApiError> {
    let id = parse(id, TRACK).ok_or_else(|| not_found("Song"))?;
    let viewer = viewer.clone();
    read(state, move |connection| {
        library::original_track(connection, &viewer, id)
    })
    .await?
    .ok_or_else(|| not_found("Song"))
}

pub fn location(track: &OriginalTrack) -> PathBuf {
    Path::new(&track.folder).join(&track.path)
}

pub fn properties(track: &OriginalTrack) -> Properties {
    Properties {
        bitrate: track.bitrate,
        sample_rate: track.sample_rate,
        bit_depth: track.bit_depth,
        channels: track.channels,
    }
}

/// What `stream` converts the song to, or `None` if the original fits.
fn convert_to(
    track: &OriginalTrack,
    format: Option<&str>,
    limit: Option<i64>,
    offset: i64,
) -> Option<Target> {
    let format = format.unwrap_or_default().to_lowercase();
    let wanted = match format.as_str() {
        "mp3" => Some(Codec::Mp3),
        "opus" | "ogg" | "oga" => Some(Codec::Opus),
        // The format is only a preference, so an unknown one does not matter.
        _ => None,
    };
    let same = match format.as_str() {
        "opus" => track.suffix.eq_ignore_ascii_case("opus"),
        _ => audio_type(&format) == Some(track.content_type.as_str()),
    };
    let small = limit.is_none_or(|limit| track.bitrate.is_some_and(|bitrate| bitrate <= limit));
    if (wanted.is_none() || same) && small && offset == 0 {
        return None;
    }
    let codec = wanted.unwrap_or(if track.suffix.eq_ignore_ascii_case("opus") {
        Codec::Opus
    } else {
        // Every app can play it.
        Codec::Mp3
    });
    Target::choose(codec, properties(track), limit, |_| true)
}

fn is_past_the_end(track: &OriginalTrack, offset: i64) -> bool {
    offset > 0 && track.duration_ms > 0 && offset.saturating_mul(1000) >= track.duration_ms
}

fn past_the_end() -> ApiError {
    ApiError::generic("The offset is after the end of the song.")
}

async fn convert(
    state: &AppState,
    track: &OriginalTrack,
    target: Target,
    offset: i64,
    estimate: bool,
    parts: Parts,
) -> Result<Response, ApiError> {
    if is_past_the_end(track, offset) {
        return Err(past_the_end());
    }
    let path = location(track);
    check_readable(&path).await?;
    let mut version = track.fingerprint.clone();
    version.extend(track.mtime.to_le_bytes());
    let content_type = HeaderValue::from_static(target.codec.content_type());
    // A HEAD request must not start a conversion.
    let body = if parts.method == Method::HEAD {
        None
    } else {
        let failed =
            |_| ApiError::generic("The server could not convert the song. Its log says why.");
        let request = transcode::Request {
            path,
            version,
            target,
            offset,
        };
        match state.transcoder.start(request).await.map_err(failed)? {
            Output::Cached(result) => {
                return serve(&result, target.codec.content_type(), parts).await;
            }
            Output::Growing(mut output) => {
                output.ready().await.map_err(failed)?;
                Some(output)
            }
        }
    };
    let remaining = track.duration_ms - offset * 1000;
    let length = (estimate && remaining > 0).then(|| target.estimated_size(remaining));
    let mut response = Response::new(match body {
        Some(output) => output.into_body(length),
        None => Body::empty(),
    });
    let headers = response.headers_mut();
    if let Some(length) = length {
        headers.insert(CONTENT_LENGTH, HeaderValue::from(length));
    }
    headers.insert(CONTENT_TYPE, content_type);
    // The size is not known yet, so parts of it cannot be asked for.
    headers.insert(ACCEPT_RANGES, HeaderValue::from_static("none"));
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    Ok(response)
}

/// Opens the song to learn why that fails: `ServeFile` answers a missing permission with 404,
/// and ffmpeg only with a message.
pub async fn check_readable(path: &Path) -> Result<(), ApiError> {
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|error| file_error(&error, path))?;
    let metadata = file.metadata().await;
    if metadata
        .map_err(|error| file_error(&error, path))?
        .is_file()
    {
        Ok(())
    } else {
        Err(not_found("Song"))
    }
}

/// Sends a complete file, or the part of it that the request asks for.
async fn serve(path: &Path, content_type: &str, mut parts: Parts) -> Result<Response, ApiError> {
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
    let mut response = ServeFile::new(path)
        .ignore_multi_range_requests(true)
        .try_call(request)
        .await
        .map_err(|error| file_error(&error, path))?
        .map(Body::new);
    if response.status() == StatusCode::NOT_FOUND {
        return Err(not_found("Song"));
    }
    if matches!(
        response.status(),
        StatusCode::OK | StatusCode::PARTIAL_CONTENT
    ) {
        let content_type = HeaderValue::from_str(content_type)
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"));
        response.headers_mut().insert(CONTENT_TYPE, content_type);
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
