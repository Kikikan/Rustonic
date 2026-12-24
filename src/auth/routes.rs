//! The requests that start, finish and end a web session.

use axum::Router;
use axum::extract::{Query, State};
use axum::http::header::SET_COOKIE;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{AppendHeaders, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use serde::Deserialize;

use crate::AppState;
use crate::db::DbError;
use crate::db::sessions;
use crate::db::synced_groups;
use crate::db::users::{self, Profile};
use crate::shares;
use crate::web;

use super::oidc::{OidcError, Refusal};
use super::session::{
    LOGIN_COOKIE, SESSION_COOKIE, SESSION_LIFETIME, SHARE_COOKIE, cookie, set_cookie,
};
use super::{hash, now, random_token};

/// How long a user may take at the provider, in seconds.
const LOGIN_LIFETIME: i64 = 10 * 60;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/auth/login", post(login))
        .route("/auth/callback", get(callback))
        .route("/auth/logout", post(logout))
}

/// Why a sign-in did not succeed.
enum Failure {
    /// Unknown, used or expired state, or a different browser.
    Expired,
    /// The provider sent the user back without a code.
    Declined,
    Oidc(OidcError),
    Refused(Refusal),
    Disabled,
    Internal(String),
}

impl From<OidcError> for Failure {
    fn from(error: OidcError) -> Self {
        Self::Oidc(error)
    }
}

impl From<DbError> for Failure {
    fn from(error: DbError) -> Self {
        Self::Internal(error.to_string())
    }
}

impl From<getrandom::Error> for Failure {
    fn from(error: getrandom::Error) -> Self {
        Self::Internal(error.to_string())
    }
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            Self::Expired => (
                StatusCode::BAD_REQUEST,
                "This sign-in has expired or was already used. Please try again.",
            ),
            Self::Declined => (
                StatusCode::FORBIDDEN,
                "The sign-in was cancelled or refused by the provider.",
            ),
            Self::Oidc(OidcError::Provider(problem)) => {
                tracing::error!("sign-in failed: {problem}");
                (
                    StatusCode::BAD_GATEWAY,
                    "The sign-in provider cannot be used right now. Please try again later.",
                )
            }
            Self::Oidc(OidcError::Untrusted(problem)) => {
                tracing::error!("sign-in failed: {problem}");
                (
                    StatusCode::BAD_GATEWAY,
                    "The answer of the sign-in provider could not be verified. \
                     The server's log says which check failed.",
                )
            }
            Self::Refused(Refusal::GroupsMissing) => {
                tracing::warn!("sign-in refused: the provider did not send the groups claim");
                (
                    StatusCode::FORBIDDEN,
                    "The groups claim is missing from the provider's answer, so the server cannot \
                     tell whether you may sign in. Please tell the administrator.",
                )
            }
            Self::Refused(Refusal::NotInGroup) => (
                StatusCode::FORBIDDEN,
                "Your account is not in the group that may use this server.",
            ),
            Self::Disabled => (
                StatusCode::FORBIDDEN,
                "Your account on this server is disabled.",
            ),
            Self::Internal(problem) => return web::internal_error(&problem),
        };
        web::error_page(status, "Sign-in failed", message)
    }
}

#[derive(Deserialize)]
struct Login {
    /// The token of the share that the person wants to open.
    share: Option<String>,
}

async fn login(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(login): Query<Login>,
) -> Result<Response, Failure> {
    let start = state.oidc.start().await?;
    let state_hash = hash(&start.state);
    state
        .db
        .write(move |connection| {
            let now = now();
            sessions::add_pending(
                connection,
                &state_hash,
                &start.login,
                now,
                now + LOGIN_LIFETIME,
            )
        })
        .await?;
    // Ties the sign-in to this browser. Otherwise an attacker could have someone else finish a
    // sign-in that the attacker started, and so use the attacker's account without noticing.
    let mut cookies = vec![(
        SET_COOKIE,
        set_cookie(LOGIN_COOKIE, &start.state, LOGIN_LIFETIME),
    )];
    if let Some(token) = login.share.filter(|token| shares::is_token(token)) {
        let cookie = set_cookie(SHARE_COOKIE, &token, LOGIN_LIFETIME);
        cookies.push((SET_COOKIE, cookie));
    } else if cookie(&headers, SHARE_COOKIE).is_some() {
        // Left over from a sign-in that was not finished.
        cookies.push((SET_COOKIE, set_cookie(SHARE_COOKIE, "", 0)));
    }
    Ok((AppendHeaders(cookies), Redirect::to(&start.url)).into_response())
}

#[derive(Deserialize)]
struct Callback {
    state: Option<String>,
    code: Option<String>,
}

async fn callback(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(answer): Query<Callback>,
) -> Result<Response, Failure> {
    let state_hash = answer
        .state
        .as_deref()
        .filter(|state| cookie(&headers, LOGIN_COOKIE) == Some(state))
        .map(hash)
        .ok_or(Failure::Expired)?;
    let login = state
        .db
        .write(move |connection| sessions::take_pending(connection, &state_hash, now()))
        .await?
        .ok_or(Failure::Expired)?;
    let code = answer.code.ok_or(Failure::Declined)?;
    let identity = state.oidc.finish(code, login).await?;

    let settings = &state.config.oidc;
    let issuer = settings.issuer.clone();
    let named = state.config.named_groups();
    let scim = state.config.scim.is_some();
    let is_admin = match identity.authorize(settings) {
        Ok(is_admin) => is_admin,
        Err(refusal) => {
            state
                .db
                .write(move |connection| {
                    let transaction = connection.transaction()?;
                    let (subject, groups) = (&identity.subject, identity.groups.as_deref());
                    if scim {
                        synced_groups::signed_in(
                            &transaction,
                            &issuer,
                            &named,
                            subject,
                            groups,
                            now(),
                        )?;
                    }
                    // Afterwards, because without a groups claim the sync may say otherwise.
                    users::refuse(&transaction, &issuer, subject)?;
                    transaction.commit()
                })
                .await?;
            return Err(Failure::Refused(refusal));
        }
    };

    let share_group = named.share.clone();
    let share_group = share_group.filter(|group| identity.is_in(group));
    let folder_groups = named.folders.iter();
    let folder_groups = folder_groups.filter(|group| identity.is_in(group));
    let folder_groups = folder_groups.cloned().collect();
    let groups = identity.groups;
    let token = random_token()?;
    let token_hash = hash(&token);
    let profile = Profile {
        issuer,
        subject: identity.subject,
        username: identity.username,
        is_admin,
        share_group,
        folder_groups,
        scim,
    };
    let signed_in = state
        .db
        .write(move |connection| {
            let now = now();
            let transaction = connection.transaction()?;
            let user = users::sign_in(&transaction, &profile, now)?;
            if let Some(id) = user {
                if scim {
                    let (issuer, subject) = (&profile.issuer, &profile.subject);
                    let groups = groups.as_deref();
                    synced_groups::signed_in(&transaction, issuer, &named, subject, groups, now)?;
                }
                sessions::create(&transaction, &token_hash, id, now, now + SESSION_LIFETIME)?;
            }
            transaction.commit()?;
            Ok(user.is_some())
        })
        .await?;
    if !signed_in {
        return Err(Failure::Disabled);
    }
    let mut cookies = vec![
        (
            SET_COOKIE,
            set_cookie(SESSION_COOKIE, &token, SESSION_LIFETIME),
        ),
        (SET_COOKIE, set_cookie(LOGIN_COOKIE, "", 0)),
    ];
    let mut target = "/account".to_owned();
    if let Some(token) = cookie(&headers, SHARE_COOKIE) {
        cookies.push((SET_COOKIE, set_cookie(SHARE_COOKIE, "", 0)));
        // Only a token can follow, so this cannot lead to another site.
        if shares::is_token(token) {
            target = shares::path(token);
        }
    }
    Ok((AppendHeaders(cookies), Redirect::to(&target)).into_response())
}

async fn logout(State(state): State<AppState>, headers: HeaderMap) -> Result<Response, Failure> {
    if let Some(token) = cookie(&headers, SESSION_COOKIE).map(hash) {
        state
            .db
            .write(move |connection| sessions::delete(connection, &token))
            .await?;
    }
    let cookie = set_cookie(SESSION_COOKIE, "", 0);
    Ok(([(SET_COOKIE, cookie)], Redirect::to("/")).into_response())
}
