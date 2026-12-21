//! The Subsonic API under `/rest`.

mod error;
mod params;
mod response;
mod system;
mod users;

pub use error::ApiError;
pub use params::Params;

use std::net::SocketAddr;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{ConnectInfo, Path, Request, State};
use axum::http::header::{CONTENT_TYPE, RETRY_AFTER};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;

use crate::AppState;
use crate::auth::rest::{self, FAILURE_WINDOW, Refusal, RestUser};

use response::{Element, Format, render};

/// Form bodies only carry parameters, so they stay small.
const MAX_FORM_SIZE: usize = 64 * 1024;

/// Extensions whose tests pass, with their versions.
const EXTENSIONS: &[(&str, &[i64])] = &[("apiKeyAuthentication", &[1]), ("formPost", &[1])];

/// The identity provider owns the accounts.
const ACCOUNT_METHODS: &[&str] = &["createUser", "updateUser", "deleteUser", "changePassword"];

pub fn router() -> Router<AppState> {
    Router::new().route("/rest/{method}", get(handle).post(handle))
}

async fn handle(
    State(state): State<AppState>,
    Path(method): Path<String>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: Request,
) -> Response {
    let (parts, body) = request.into_parts();
    let form = match form_body(&parts.headers, body).await {
        Ok(form) => form,
        Err(error) => return render(&error.response(), &Format::Xml),
    };
    let params = Params::parse(parts.uri.query(), form.as_deref());
    let format = match format(&params) {
        Ok(format) => format,
        Err(error) => return render(&error.response(), &Format::Json),
    };
    let method = method.strip_suffix(".view").unwrap_or(&method);

    // Clients ask for this before they know how to sign in.
    if method == "getOpenSubsonicExtensions" {
        return render(&system::extensions(EXTENSIONS), &format);
    }
    let client = rest::client_address(peer, &parts.headers, &state.config.trusted_proxies);
    let user = match rest::authenticate(&state, &params, client).await {
        Ok(user) => user,
        Err(Refusal::Api(error)) => return render(&error.response(), &format),
        Err(Refusal::TooMany) => {
            let error = ApiError::generic(
                "Too many failed sign-in attempts from this address. Try again in a minute.",
            );
            let retry = [(RETRY_AFTER, FAILURE_WINDOW.as_secs().to_string())];
            let response = render(&error.response(), &format);
            return (StatusCode::TOO_MANY_REQUESTS, retry, response).into_response();
        }
    };
    let result = call(&state, method, &user, &params).await;
    match result {
        Ok(element) => render(&element, &format),
        Err(error) => render(&error.response(), &format),
    }
}

async fn call(
    state: &AppState,
    method: &str,
    user: &RestUser,
    params: &Params,
) -> Result<Element, ApiError> {
    match method {
        "ping" => Ok(system::ping()),
        "getLicense" => Ok(system::license()),
        "tokenInfo" => Ok(system::token_info(user)),
        "getUser" => users::get_user(state, user, params).await,
        "getUsers" => users::get_users(state, user).await,
        _ if ACCOUNT_METHODS.contains(&method) => Err(ApiError::not_allowed(
            "Accounts are managed by the identity provider.",
        )
        .with_help(format!("{}/account", state.config.public_url))),
        _ => Err(ApiError::generic(format!(
            "This server does not support `{method}`."
        ))),
    }
}

/// The parameters of a form post, if this is one.
async fn form_body(headers: &HeaderMap, body: Body) -> Result<Option<Vec<u8>>, ApiError> {
    let is_form = headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|kind| {
            kind.trim()
                .eq_ignore_ascii_case("application/x-www-form-urlencoded")
        });
    if !is_form {
        return Ok(None);
    }
    let bytes = to_bytes(body, MAX_FORM_SIZE)
        .await
        .map_err(|_| ApiError::generic("The form is too large."))?;
    Ok(Some(bytes.to_vec()))
}

/// Reads `f`. Unknown formats get XML, like in other servers.
fn format(params: &Params) -> Result<Format, ApiError> {
    match params.get("f") {
        Some("json") => Ok(Format::Json),
        Some("jsonp") => params
            .get("callback")
            .filter(|name| response::is_valid_callback(name))
            .map(|name| Format::Jsonp(name.to_owned()))
            .ok_or_else(|| ApiError::missing("callback")),
        _ => Ok(Format::Xml),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn format_of(query: &str) -> Result<Format, i64> {
        format(&Params::parse(Some(query), None)).map_err(|error| error.code)
    }

    #[test]
    fn format_comes_from_f() {
        assert_eq!(format_of(""), Ok(Format::Xml));
        assert_eq!(format_of("f=xml"), Ok(Format::Xml));
        assert_eq!(format_of("f=yaml"), Ok(Format::Xml));
        assert_eq!(format_of("f=json"), Ok(Format::Json));
        assert_eq!(
            format_of("f=jsonp&callback=cb"),
            Ok(Format::Jsonp("cb".to_owned()))
        );
        assert_eq!(format_of("f=jsonp"), Err(10));
        assert_eq!(format_of("f=jsonp&callback=alert(1)"), Err(10));
    }
}
