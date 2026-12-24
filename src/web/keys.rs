//! The account page and the API keys of music apps, which users manage there.

use askama::Template;
use axum::Form;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use serde::Deserialize;

use crate::AppState;
use crate::auth::api_keys;
use crate::auth::{CurrentUser, now};
use crate::config::ShareAccess;
use crate::db::api_keys as stored_keys;
use crate::db::listenbrainz::{self, Account};
use crate::db::shares;
use crate::db::users::User;
use crate::listenbrainz::MAX_TOKEN_LENGTH;
use crate::time::date;

use super::shares::ShareRow;
use super::{error_page, internal_error, page};

/// A key as the page shows it.
struct KeyRow {
    id: i64,
    name: String,
    created: String,
    last_used: String,
}

#[derive(Template)]
#[template(path = "account.html")]
struct AccountPage {
    user: User,
    keys: Vec<KeyRow>,
    /// When the keys pause without a new sign-in, and whether that has happened.
    pause: Option<(String, bool)>,
    max_name_length: usize,
    listenbrainz: Option<Account>,
    /// There is no ListenBrainz token, or it does not work any more.
    wants_token: bool,
    max_token_length: usize,
    /// `None` if sharing is off.
    shares: Option<Vec<ShareRow>>,
}

#[derive(Template)]
#[template(path = "new_key.html")]
struct NewKeyPage<'a> {
    name: &'a str,
    key: &'a str,
    server: &'a str,
}

pub async fn account(State(state): State<AppState>, CurrentUser(user): CurrentUser) -> Response {
    let user_id = user.id;
    let (keys, listenbrainz, shares) = match state
        .db
        .read(move |connection| {
            Ok((
                stored_keys::list(connection, user_id)?,
                listenbrainz::account(connection, user_id)?,
                shares::list(connection, user_id, None)?,
            ))
        })
        .await
    {
        Ok(found) => found,
        Err(error) => return internal_error(&error),
    };
    let keys = keys
        .into_iter()
        .map(|key| KeyRow {
            id: key.id,
            name: key.name,
            created: date(key.created_at),
            last_used: key.last_used_at.map_or_else(|| "never".to_owned(), date),
        })
        .collect();
    let public = state.config.shares.access == ShareAccess::Public;
    let shares = state.links.as_ref().map(|links| {
        shares
            .iter()
            .map(|share| {
                let url = links.url(&share.selector);
                ShareRow::new(share, user.username.clone(), Some(url), public)
            })
            .collect()
    });
    let paused_at = api_keys::paused_at(user.last_login_at, state.config.oidc.max_login_age);
    let pause = paused_at.map(|at| (date(at), now() >= at));
    page(
        StatusCode::OK,
        &AccountPage {
            user,
            keys,
            pause,
            max_name_length: api_keys::MAX_NAME_LENGTH,
            wants_token: listenbrainz.as_ref().is_none_or(|account| account.refused),
            listenbrainz,
            max_token_length: MAX_TOKEN_LENGTH,
            shares,
        },
    )
}

#[derive(Deserialize)]
pub struct NewKey {
    name: String,
}

pub async fn create(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Form(form): Form<NewKey>,
) -> Response {
    let Some(name) = api_keys::clean_name(&form.name).map(str::to_owned) else {
        let message = format!(
            "Give the key a name of 1 to {} characters, such as the name of the app.",
            api_keys::MAX_NAME_LENGTH
        );
        return error_page(StatusCode::BAD_REQUEST, "No key created", &message);
    };
    let stored_name = name.clone();
    let created = state
        .db
        .write(move |connection| Ok(api_keys::create(connection, user.id, &stored_name, now())))
        .await;
    let key = match created {
        Ok(Ok(key)) => key,
        Ok(Err(error)) => return internal_error(&error),
        Err(error) => return internal_error(&error),
    };
    let server = &state.config.public_url;
    page(
        StatusCode::OK,
        &NewKeyPage {
            name: &name,
            key: &key,
            server,
        },
    )
}

pub async fn revoke(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Path(id): Path<i64>,
) -> Response {
    let revoked = state
        .db
        .write(move |connection| stored_keys::revoke(connection, user.id, id, now()))
        .await;
    match revoked {
        Ok(_) => Redirect::to("/account").into_response(),
        Err(error) => internal_error(&error),
    }
}
