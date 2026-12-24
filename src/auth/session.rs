//! Web sessions, their cookies and the origin check.

use std::convert::Infallible;
use std::sync::Arc;

use axum::extract::{FromRequestParts, OptionalFromRequestParts, Request, State};
use axum::http::header::{COOKIE, ORIGIN};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Redirect, Response};

use crate::AppState;
use crate::config::Config;
use crate::db::DbError;
use crate::db::sessions;
use crate::db::users::User;
use crate::web;

use super::{hash, now};

// Browsers accept the prefix only for secure cookies of exactly this host.
pub const SESSION_COOKIE: &str = "__Host-rustonic_session";
pub const LOGIN_COOKIE: &str = "__Host-rustonic_login";
/// The share to go to after signing in.
pub const SHARE_COOKIE: &str = "__Host-rustonic_share";

/// 7 days, in seconds.
pub const SESSION_LIFETIME: i64 = 7 * 24 * 60 * 60;

/// The value of a `Set-Cookie` header. A lifetime of 0 removes the cookie.
pub fn set_cookie(name: &str, value: &str, lifetime: i64) -> String {
    format!("{name}={value}; Path=/; Max-Age={lifetime}; HttpOnly; Secure; SameSite=Lax")
}

pub fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|header| header.to_str().ok())
        .flat_map(|header| header.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find_map(|(key, value)| (key == name).then_some(value))
}

async fn find_user(headers: &HeaderMap, state: &AppState) -> Result<Option<User>, DbError> {
    let Some(token) = cookie(headers, SESSION_COOKIE).map(hash) else {
        return Ok(None);
    };
    state
        .db
        .read(move |connection| sessions::find_user(connection, &token, now()))
        .await
}

/// The signed-in user of a web page. Without one, the browser is sent to the sign-in page.
pub struct CurrentUser(pub User);

impl FromRequestParts<AppState> for CurrentUser {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Response> {
        match find_user(&parts.headers, state).await {
            Ok(Some(user)) => Ok(Self(user)),
            Ok(None) => Err(Redirect::to("/").into_response()),
            Err(error) => Err(web::internal_error(&error)),
        }
    }
}

impl OptionalFromRequestParts<AppState> for CurrentUser {
    type Rejection = Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Option<Self>, Infallible> {
        let user = find_user(&parts.headers, state).await;
        let user = user.unwrap_or_else(|error| {
            tracing::error!("cannot look up the session: {error}");
            None
        });
        Ok(user.map(Self))
    }
}

/// Refuses requests that change something unless they come from our own pages.
pub async fn require_same_origin(
    State(config): State<Arc<Config>>,
    request: Request,
    next: Next,
) -> Response {
    let origin = request.headers().get(ORIGIN);
    let same_origin = origin.is_some_and(|origin| origin == config.public_url.as_str());
    if request.method().is_safe() || same_origin {
        return next.run(request).await;
    }
    tracing::warn!(
        "refused a request from another origin: expected {}, got {origin:?}",
        config.public_url
    );
    web::error_page(
        StatusCode::FORBIDDEN,
        "Request refused",
        "The request did not come from this site. If you opened it under another address, \
         use the one from the server's configuration.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookies_are_found_by_their_exact_name() {
        let mut headers = HeaderMap::new();
        headers.append(COOKIE, "xa=1; a=2;b=3=4".parse().unwrap());
        headers.append(COOKIE, "c=5".parse().unwrap());
        assert_eq!(cookie(&headers, "a"), Some("2"));
        assert_eq!(cookie(&headers, "b"), Some("3=4"));
        assert_eq!(cookie(&headers, "c"), Some("5"));
        assert_eq!(cookie(&headers, "d"), None);
    }
}
