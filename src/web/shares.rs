//! What people see who open a shared link, and deleting shares on the account and administrator
//! pages. Links give access to the songs of their share and nothing else.

use std::sync::Arc;

use askama::Template;
use axum::Router;
use axum::extract::{Path, Request, State};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use rusqlite::Connection;

use crate::AppState;
use crate::auth::api_keys::paused_at;
use crate::auth::{CurrentUser, now};
use crate::config::ShareAccess;
use crate::db::library;
use crate::db::shares::{self, Share, Song};
use crate::db::viewer::Viewer;
use crate::subsonic::{ApiError, media, streaming};
use crate::time::date_time;

use super::{SignInPage, error_page, internal_error, page};

/// The width and height of the cover, in pixels.
const COVER_SIZE: u32 = 500;
const UNTITLED: &str = "Shared music";

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/share/{token}", get(show))
        .route("/share/{token}/cover", get(cover))
        .route("/share/{token}/{position}", get(audio))
}

/// Finds the share of a link, checks that this visitor may open it, and reads from it. `work` sees
/// what the owner of the share may see, whoever the visitor is.
async fn open<T: Send + 'static>(
    state: &AppState,
    token: &str,
    user: Option<CurrentUser>,
    work: impl FnOnce(&Connection, &Viewer, &Share) -> rusqlite::Result<T> + Send + 'static,
) -> Result<(Share, T), Response> {
    let links = state.links.as_ref().ok_or_else(gone)?;
    let selector = links.verify(token).ok_or_else(gone)?;
    let now = now();
    let library = Arc::clone(&state.library);
    let found = state
        .db
        .read(move |connection| {
            let Some(opened) = shares::open(connection, &selector, now)? else {
                return Ok(None);
            };
            let owner = library.viewer(
                opened.owner,
                opened.owner_is_admin,
                &opened.owner_folder_groups,
            );
            let value = work(connection, &owner, &opened.share)?;
            Ok(Some((opened, value)))
        })
        .await
        .map_err(|error| internal_error(&error))?;
    let (opened, value) = found.ok_or_else(gone)?;
    // The owner's shares stop with the owner's keys.
    let settings = &state.config.shares;
    let paused = paused_at(opened.owner_last_login, state.config.oidc.max_login_age);
    if !settings.allows(opened.owner_group.as_deref()) || paused.is_some_and(|at| now >= at) {
        return Err(gone());
    }
    // A share that was made for signed-in people stays that way if the setting changes later.
    let public = settings.access == ShareAccess::Public && opened.share.public;
    if !public && user.is_none() {
        let sign_in = SignInPage {
            provider_name: &state.config.oidc.provider_name,
            share: Some(token),
        };
        return Err(page(StatusCode::FORBIDDEN, &sign_in));
    }
    Ok((opened.share, value))
}

/// The same answer for every reason, so that it tells nothing about the share or its owner.
fn gone() -> Response {
    error_page(
        StatusCode::NOT_FOUND,
        "Nothing here",
        "This link does not work. It may have expired.",
    )
}

fn failed(error: &ApiError) -> Response {
    match streaming::http_status(error) {
        StatusCode::NOT_FOUND => gone(),
        // The reason is in the log already.
        _ => error_page(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Something went wrong",
            "This cannot be played right now.",
        ),
    }
}

#[derive(Template)]
#[template(path = "share.html")]
struct SharePage<'a> {
    title: &'a str,
    token: &'a str,
    expires: String,
    has_cover: bool,
    songs: &'a [Song],
}

async fn show(
    State(state): State<AppState>,
    Path(token): Path<String>,
    user: Option<CurrentUser>,
    method: Method,
) -> Response {
    let songs = |connection: &Connection, owner: &Viewer, share: &Share| {
        shares::songs(connection, owner, share.id)
    };
    let (share, songs) = match open(&state, &token, user, songs).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    if method == Method::GET {
        let id = share.id;
        let counted = state
            .db
            .write(move |connection| shares::count_visit(connection, id, now()))
            .await;
        if let Err(error) = counted {
            tracing::warn!("cannot count a visit of a share: {error}");
        }
    }
    page(
        StatusCode::OK,
        &SharePage {
            title: title(&share),
            token: &token,
            expires: date_time(share.expires_at),
            has_cover: songs.iter().any(|song| song.artwork_id.is_some()),
            songs: &songs,
        },
    )
}

async fn cover(
    State(state): State<AppState>,
    Path(token): Path<String>,
    user: Option<CurrentUser>,
) -> Response {
    let artwork = |connection: &Connection, owner: &Viewer, share: &Share| {
        let songs = shares::songs(connection, owner, share.id)?;
        let artwork = songs.iter().find_map(|song| song.artwork_id);
        Ok(artwork.map(|artwork| (owner.clone(), artwork)))
    };
    let (owner, artwork) = match open(&state, &token, user, artwork).await {
        Ok((_, Some(found))) => found,
        Ok((_, None)) => return gone(),
        Err(response) => return response,
    };
    media::artwork(&state, &owner, artwork, COVER_SIZE)
        .await
        .unwrap_or_else(|error| failed(&error))
}

/// Always the original file: visitors must not be able to keep ffmpeg busy.
async fn audio(
    State(state): State<AppState>,
    Path((token, position)): Path<(String, i64)>,
    user: Option<CurrentUser>,
    request: Request,
) -> Response {
    let track =
        move |connection: &Connection, owner: &Viewer, share: &Share| match shares::track_at(
            connection, share.id, position,
        )? {
            Some(track) => library::original_track(connection, owner, track),
            None => Ok(None),
        };
    let track = match open(&state, &token, user, track).await {
        Ok((_, Some(track))) => track,
        Ok((_, None)) => return gone(),
        Err(response) => return response,
    };
    let (parts, _) = request.into_parts();
    streaming::original(&track, parts)
        .await
        .unwrap_or_else(|error| failed(&error))
}

fn title(share: &Share) -> &str {
    if share.description.is_empty() {
        UNTITLED
    } else {
        &share.description
    }
}

/// A share in the lists of the account and administrator pages.
pub struct ShareRow {
    pub id: i64,
    pub title: String,
    /// Only for the owner.
    pub url: Option<String>,
    pub owner: String,
    pub expires: String,
    pub expired: bool,
    pub visits: i64,
    pub public: bool,
}

impl ShareRow {
    /// `public` says whether the server allows public shares at all.
    pub fn new(share: &Share, owner: String, url: Option<String>, public: bool) -> Self {
        Self {
            id: share.id,
            title: title(share).to_owned(),
            url,
            owner,
            expires: date_time(share.expires_at),
            expired: share.expires_at <= now(),
            visits: share.visit_count,
            public: public && share.public,
        }
    }
}

/// Deletes one of the user's own shares.
pub async fn delete(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Path(id): Path<i64>,
) -> Response {
    let deleted = state
        .db
        .write(move |connection| shares::delete(connection, user.id, id))
        .await;
    match deleted {
        Ok(_) => Redirect::to("/account").into_response(),
        Err(error) => internal_error(&error),
    }
}
