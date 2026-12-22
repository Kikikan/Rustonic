//! Connects the user's ListenBrainz account, with a token that they enter on the account page.

use axum::Form;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use serde::Deserialize;

use crate::AppState;
use crate::auth::CurrentUser;
use crate::db::listenbrainz as stored;

use super::{error_page, internal_error};

const TITLE: &str = "ListenBrainz not connected";

#[derive(Deserialize)]
pub struct NewToken {
    token: String,
}

pub async fn connect(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Form(form): Form<NewToken>,
) -> Response {
    let token = form.token.trim().to_owned();
    let name = match state.listenbrainz.account_name(&token).await {
        Ok(Some(name)) => name,
        Ok(None) => {
            let message = "ListenBrainz does not know this token. Copy the user token from your \
                           ListenBrainz settings and try again.";
            return error_page(StatusCode::BAD_REQUEST, TITLE, message);
        }
        Err(problem) => {
            tracing::warn!("cannot check a ListenBrainz token: {problem}");
            let message = "ListenBrainz cannot be reached right now. Try again later.";
            return error_page(StatusCode::BAD_GATEWAY, TITLE, message);
        }
    };
    let connected = state
        .db
        .write(move |connection| stored::connect(connection, user.id, &token, &name))
        .await;
    match connected {
        Ok(()) => {
            // Plays may have waited for this token.
            state.listenbrainz.wake();
            Redirect::to("/account").into_response()
        }
        Err(error) => internal_error(&error),
    }
}

pub async fn disconnect(State(state): State<AppState>, CurrentUser(user): CurrentUser) -> Response {
    let disconnected = state
        .db
        .write(move |connection| stored::disconnect(connection, user.id))
        .await;
    match disconnected {
        Ok(()) => Redirect::to("/account").into_response(),
        Err(error) => internal_error(&error),
    }
}
