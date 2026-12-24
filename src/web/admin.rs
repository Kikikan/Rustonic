use askama::Template;
use axum::Form;
use axum::Router;
use axum::extract::{FromRequestParts, Path, State};
use axum::http::{StatusCode, request::Parts};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use serde::Deserialize;

use crate::AppState;
use crate::auth::CurrentUser;
use crate::config::ShareAccess;
use crate::db::{DbError, radio, scim, shares, synced_groups, users};
use crate::radio::{MAX_NAME_LENGTH, MAX_URL_LENGTH, Station};
use crate::time::date_time;

use super::shares::ShareRow;
use super::{error_page, internal_error, page};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/admin", get(show))
        .route("/admin/scan", post(scan))
        .route("/admin/users/{id}/disable", post(disable))
        .route("/admin/users/{id}/enable", post(enable))
        .route("/admin/shares/{id}/delete", post(delete_share))
        .route("/admin/radio", post(add_station))
        .route("/admin/radio/{id}", post(change_station))
        .route("/admin/radio/{id}/delete", post(delete_station))
}

struct Admin(i64);

impl FromRequestParts<AppState> for Admin {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Response> {
        let CurrentUser(user) = CurrentUser::from_request_parts(parts, state).await?;
        if !user.is_admin {
            return Err(forbidden());
        }
        Ok(Self(user.id))
    }
}

#[derive(Template)]
#[template(path = "admin.html")]
struct AdminPage {
    folders: Vec<FolderRow>,
    users: Vec<Account>,
    scanning: bool,
    count: u64,
    denied: Option<String>,
    scim_enabled: bool,
    last_request: Option<String>,
    /// Groups from the configuration that the sync does not have.
    missing_groups: Vec<String>,
    stations: Vec<(i64, Station)>,
    max_name_length: usize,
    max_url_length: usize,
    /// `None` if sharing is off.
    shares: Option<Vec<ShareRow>>,
}

struct FolderRow {
    name: String,
    /// `None` if every user may use the folder.
    groups: Option<String>,
}

struct Account {
    id: i64,
    username: String,
    display_name: String,
    is_admin: bool,
    status: &'static str,
    folders: String,
    last_login: Option<String>,
    can_disable: bool,
    can_enable: bool,
}

async fn show(State(state): State<AppState>, Admin(admin): Admin) -> Response {
    let scim_enabled = state.config.scim.is_some();
    let issuer = state.config.oidc.issuer.clone();
    let named = state.config.named_groups();
    let stored = state
        .db
        .read(move |connection| {
            let users = users::list_for_admin(connection, !scim_enabled)?;
            let last = if scim_enabled {
                scim::last_activity(connection, &issuer)?
            } else {
                None
            };
            // Before the first sync, all of them would be missing.
            let missing = if last.is_some() {
                synced_groups::missing(connection, &issuer, &named)?
            } else {
                Vec::new()
            };
            let shares = shares::list_for_admin(connection)?;
            Ok((users, last, missing, radio::list(connection)?, shares))
        })
        .await;
    let (accounts, last, missing_groups, stations, shares) = match stored {
        Ok(value) => value,
        Err(error) => return internal_error(&error),
    };
    let users = accounts
        .into_iter()
        .map(|account| {
            let user = account.user;
            let status = if account.deleted {
                "Deleted by the provider"
            } else if account.manually_disabled {
                "Disabled by an administrator"
            } else if !account.active {
                "Disabled"
            } else if account.sign_in_refused {
                "Sign-in refused by group policy"
            } else {
                "Active"
            };
            // With SCIM on, only the provider can undo what it did.
            let can_enable = user.id != admin
                && (account.manually_disabled || (!scim_enabled && !account.active));
            let folders: Vec<&str> = state
                .library
                .folders_for(user.is_admin, &user.folder_groups)
                .map(|folder| folder.name.as_str())
                .collect();
            Account {
                folders: folders.join(", "),
                id: user.id,
                username: user.username,
                display_name: user.display_name,
                is_admin: user.is_admin,
                status,
                last_login: user.last_login_at.map(date_time),
                can_disable: user.id != admin && !account.manually_disabled && !can_enable,
                can_enable,
            }
        })
        .collect();
    let access = state.config.shares.access;
    let shares = (access != ShareAccess::Off).then(|| {
        // Without the links: administrators only need to know that a share exists.
        shares
            .into_iter()
            .map(|(share, owner)| ShareRow::new(&share, owner, None, access == ShareAccess::Public))
            .collect()
    });
    let folders = state
        .library
        .folders()
        .iter()
        .map(|folder| FolderRow {
            name: folder.name.clone(),
            groups: folder.groups.as_ref().map(|groups| groups.join(", ")),
        })
        .collect();
    let (scanning, count) = state.library.status();
    page(
        StatusCode::OK,
        &AdminPage {
            folders,
            users,
            scanning,
            count,
            denied: state.library.denied(),
            scim_enabled,
            last_request: last.map(date_time),
            missing_groups,
            stations,
            max_name_length: MAX_NAME_LENGTH,
            max_url_length: MAX_URL_LENGTH,
            shares,
        },
    )
}

async fn scan(State(state): State<AppState>, _admin: Admin) -> Response {
    state.library.request_scan();
    Redirect::to("/admin").into_response()
}

async fn disable(State(state): State<AppState>, admin: Admin, Path(id): Path<i64>) -> Response {
    change_access(&state, admin.0, id, true).await
}

async fn enable(State(state): State<AppState>, admin: Admin, Path(id): Path<i64>) -> Response {
    change_access(&state, admin.0, id, false).await
}

async fn change_access(state: &AppState, actor: i64, id: i64, disable: bool) -> Response {
    if actor == id {
        return error_page(
            StatusCode::FORBIDDEN,
            "Request refused",
            "You cannot change access to your own account.",
        );
    }
    let scim = state.config.scim.is_some();
    let result = state
        .db
        .write(move |connection| {
            let transaction = connection.transaction()?;
            let outcome = users::set_admin_disabled(&transaction, actor, id, disable, scim)?;
            transaction.commit()?;
            Ok(outcome)
        })
        .await;
    match result {
        Ok(users::AccessChange::Applied) => Redirect::to("/admin").into_response(),
        Ok(users::AccessChange::Forbidden) => forbidden(),
        Ok(users::AccessChange::Missing) => error_page(
            StatusCode::NOT_FOUND,
            "User not found",
            "This user is no longer available.",
        ),
        Err(error) => internal_error(&error),
    }
}

async fn delete_share(
    State(state): State<AppState>,
    _admin: Admin,
    Path(id): Path<i64>,
) -> Response {
    let deleted = state
        .db
        .write(move |connection| shares::delete_any(connection, id))
        .await;
    match deleted {
        Ok(_) => Redirect::to("/admin").into_response(),
        Err(error) => internal_error(&error),
    }
}

#[derive(Deserialize)]
struct StationForm {
    name: String,
    stream_url: String,
    homepage_url: String,
}

impl StationForm {
    fn check(&self) -> Result<Station, Response> {
        Station::new(&self.name, &self.stream_url, &self.homepage_url)
            .map_err(|problem| error_page(StatusCode::BAD_REQUEST, "Station not saved", &problem))
    }
}

async fn add_station(
    State(state): State<AppState>,
    _admin: Admin,
    Form(form): Form<StationForm>,
) -> Response {
    let station = match form.check() {
        Ok(station) => station,
        Err(response) => return response,
    };
    let created = state
        .db
        .write(move |connection| radio::create(connection, &station))
        .await;
    station_saved(created.map(|()| true))
}

async fn change_station(
    State(state): State<AppState>,
    _admin: Admin,
    Path(id): Path<i64>,
    Form(form): Form<StationForm>,
) -> Response {
    let station = match form.check() {
        Ok(station) => station,
        Err(response) => return response,
    };
    let changed = state
        .db
        .write(move |connection| radio::update(connection, id, &station, false))
        .await;
    station_saved(changed)
}

async fn delete_station(
    State(state): State<AppState>,
    _admin: Admin,
    Path(id): Path<i64>,
) -> Response {
    let deleted = state
        .db
        .write(move |connection| radio::delete(connection, id))
        .await;
    station_saved(deleted)
}

/// `found` says whether the station exists.
fn station_saved(found: Result<bool, DbError>) -> Response {
    match found {
        Ok(true) => Redirect::to("/admin").into_response(),
        Ok(false) => error_page(
            StatusCode::NOT_FOUND,
            "Station not found",
            "This station is no longer available.",
        ),
        Err(error) => internal_error(&error),
    }
}

fn forbidden() -> Response {
    error_page(
        StatusCode::FORBIDDEN,
        "Access denied",
        "This page requires an administrator account.",
    )
}
