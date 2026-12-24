//! The server-rendered pages.

mod admin;
mod keys;
mod listenbrainz;
mod shares;

use std::fmt::Display;
use std::sync::Arc;

use askama::Template;
use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::http::header::{
    CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, HeaderName, HeaderValue, REFERRER_POLICY,
    X_CONTENT_TYPE_OPTIONS,
};
use axum::middleware::{from_fn_with_state, map_response};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};

use crate::AppState;
use crate::auth::{self, CurrentUser};

// No `form-action`: it would block the redirect from the sign-in button to the provider.
const PAGE_POLICY: &str =
    "default-src 'none'; style-src 'self'; base-uri 'none'; frame-ancestors 'none'";
/// Shared songs have a cover and a player.
const SHARE_POLICY: &str = "default-src 'none'; style-src 'self'; img-src 'self'; \
     media-src 'self'; base-uri 'none'; frame-ancestors 'none'";

const SECURITY_HEADERS: [(HeaderName, &str); 4] = [
    // Not `no-referrer`: browsers would then send no origin with our own forms.
    (REFERRER_POLICY, "same-origin"),
    (X_CONTENT_TYPE_OPTIONS, "nosniff"),
    (CACHE_CONTROL, "no-store"),
    // Shared links may be posted where search engines find them.
    (HeaderName::from_static("x-robots-tag"), "noindex"),
];

fn secured(router: Router<AppState>, policy: &'static str) -> Router<AppState> {
    router.layer(map_response(move |mut response: Response| {
        let headers = response.headers_mut();
        for (name, value) in SECURITY_HEADERS {
            headers.insert(name, HeaderValue::from_static(value));
        }
        headers.insert(CONTENT_SECURITY_POLICY, HeaderValue::from_static(policy));
        std::future::ready(response)
    }))
}

/// Every page and form for browsers, with the checks they all need.
pub fn router(state: &AppState) -> Router<AppState> {
    let pages = Router::new()
        .route("/", get(sign_in))
        .route("/account", get(keys::account))
        .route("/account/keys", post(keys::create))
        .route("/account/keys/{id}/revoke", post(keys::revoke))
        .route("/account/listenbrainz", post(listenbrainz::connect))
        .route(
            "/account/listenbrainz/disconnect",
            post(listenbrainz::disconnect),
        )
        .route("/account/shares/{id}/delete", post(shares::delete))
        .merge(admin::router())
        .route("/style.css", get(style))
        .merge(auth::router())
        .layer(from_fn_with_state(
            Arc::clone(&state.config),
            auth::require_same_origin,
        ));
    secured(pages, PAGE_POLICY).merge(secured(shares::router(), SHARE_POLICY))
}

#[derive(Template)]
#[template(path = "sign_in.html")]
struct SignInPage<'a> {
    provider_name: &'a str,
    /// The token of the share to open afterwards.
    share: Option<&'a str>,
}

#[derive(Template)]
#[template(path = "error.html")]
struct ErrorPage<'a> {
    title: &'a str,
    message: &'a str,
}

async fn sign_in(State(state): State<AppState>, user: Option<CurrentUser>) -> Response {
    if user.is_some() {
        return Redirect::to("/account").into_response();
    }
    let provider_name = &state.config.oidc.provider_name;
    page(
        StatusCode::OK,
        &SignInPage {
            provider_name,
            share: None,
        },
    )
}

async fn style() -> impl IntoResponse {
    let content_type = [(CONTENT_TYPE, "text/css; charset=utf-8")];
    (content_type, include_str!("style.css"))
}

fn page(status: StatusCode, template: &impl Template) -> Response {
    match template.render() {
        Ok(html) => (status, Html(html)).into_response(),
        Err(error) => {
            tracing::error!("cannot render a page: {error}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

pub fn error_page(status: StatusCode, title: &str, message: &str) -> Response {
    page(status, &ErrorPage { title, message })
}

/// Logs the problem and tells the user only that there is one.
pub fn internal_error(problem: &impl Display) -> Response {
    tracing::error!("request failed: {problem}");
    error_page(
        StatusCode::INTERNAL_SERVER_ERROR,
        "Something went wrong",
        "The server's log has the details.",
    )
}
