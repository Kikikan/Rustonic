//! The account page, where users manage the API keys of their music apps.

use askama::Template;
use axum::Form;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use serde::Deserialize;

use crate::AppState;
use crate::auth::api_keys;
use crate::auth::{CurrentUser, now};
use crate::db::api_keys as stored_keys;
use crate::db::users::User;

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
    let keys = match state
        .db
        .read(move |connection| stored_keys::list(connection, user_id))
        .await
    {
        Ok(keys) => keys,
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
    let paused_at = api_keys::paused_at(user.last_login_at, state.config.oidc.max_login_age);
    let pause = paused_at.map(|at| (date(at), now() >= at));
    page(
        StatusCode::OK,
        &AccountPage {
            user,
            keys,
            pause,
            max_name_length: api_keys::MAX_NAME_LENGTH,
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

/// The UTC date of a Unix time, such as 2026-12-20.
fn date(unix: i64) -> String {
    // From Howard Hinnant's `civil_from_days`.
    let days = unix.div_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_are_utc_calendar_days() {
        assert_eq!(date(0), "1970-01-01");
        assert_eq!(date(86_399), "1970-01-01");
        assert_eq!(date(86_400), "1970-01-02");
        assert_eq!(date(951_782_400), "2000-02-29");
        assert_eq!(date(951_868_800), "2000-03-01");
        assert_eq!(date(1_798_675_200), "2026-12-31");
        assert_eq!(date(1_798_761_600), "2027-01-01");
        assert_eq!(date(4_107_542_400), "2100-03-01");
        assert_eq!(date(-1), "1969-12-31");
    }
}
