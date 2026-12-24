//! `getUser` and `getUsers`. Accounts themselves are managed by the identity provider.

use crate::AppState;
use crate::auth::rest::RestUser;
use crate::db::users::{self, User};

use super::error::ApiError;
use super::params::Params;
use super::response::{Element, Value, envelope};

pub async fn get_user(
    state: &AppState,
    user: &RestUser,
    params: &Params,
) -> Result<Element, ApiError> {
    let wanted = params.required("username")?.to_owned();
    // Usernames are unique without regard to ASCII case.
    if !user.is_admin() && !wanted.eq_ignore_ascii_case(user.username()) {
        return Err(ApiError::not_allowed(
            "Only administrators can see other users.",
        ));
    }
    let found = state
        .db
        .read(move |connection| users::find_by_name(connection, &wanted))
        .await
        .map_err(database_error)?
        .ok_or_else(|| ApiError::not_found("User not found"))?;
    Ok(envelope(true).child("user", element(state, &found, &folder_ids(state))))
}

pub async fn get_users(state: &AppState, user: &RestUser) -> Result<Element, ApiError> {
    if !user.is_admin() {
        return Err(ApiError::not_allowed("Only administrators can list users."));
    }
    let all = state.db.read(users::list).await.map_err(database_error)?;
    let folders = folder_ids(state);
    let list = all
        .iter()
        .map(|user| element(state, user, &folders))
        .collect();
    Ok(envelope(true).child("users", Element::new().list("user", list)))
}

fn database_error(error: crate::db::DbError) -> ApiError {
    tracing::error!("cannot read users: {error}");
    ApiError::generic("The server cannot read users right now.")
}

/// Every user can use every music folder.
fn folder_ids(state: &AppState) -> Vec<Value> {
    let folders = state.library.folders();
    folders.iter().map(|folder| folder.id.into()).collect()
}

/// The roles say what this server lets the user do.
fn element(state: &AppState, user: &User, folders: &[Value]) -> Element {
    Element::new()
        .attribute("username", user.username.as_str())
        .attribute("scrobblingEnabled", true)
        .attribute("adminRole", user.is_admin)
        .attribute("settingsRole", false)
        .attribute("downloadRole", true)
        .attribute("uploadRole", false)
        .attribute("playlistRole", true)
        .attribute("coverArtRole", true)
        .attribute("commentRole", false)
        .attribute("podcastRole", false)
        .attribute("streamRole", true)
        .attribute("jukeboxRole", false)
        .attribute(
            "shareRole",
            state.config.shares.allows(user.share_group.as_deref()),
        )
        .attribute("videoConversionRole", false)
        .values("folder", folders.to_vec())
}
