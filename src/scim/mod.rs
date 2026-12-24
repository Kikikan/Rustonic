//! SCIM 2.0 user and group provisioning.

mod resources;

use axum::extract::{Path, RawQuery, Request, State, rejection::JsonRejection};
use axum::http::header::{AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE, LOCATION, WWW_AUTHENTICATE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use rusqlite::Connection;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::AppState;
use crate::auth::now;
use crate::db::{DbError, scim as db, synced_groups};
use resources::{Collection, Page};

const BASE: &str = "/scim/v2";
const SCIM_JSON: &str = "application/scim+json";
const MESSAGE: &str = "urn:ietf:params:scim:api:messages:2.0";

pub fn router(state: &AppState) -> Router<AppState> {
    if state.config.scim.is_none() {
        return Router::new();
    }
    Router::new()
        .route("/scim/v2/ServiceProviderConfig", get(service_config))
        .route("/scim/v2/{collection}", get(list).post(create))
        .route(
            "/scim/v2/{collection}/{id}",
            get(get_resource).put(replace).delete(remove),
        )
        .method_not_allowed_fallback(unsupported_method)
        .layer(from_fn_with_state(state.clone(), authorize))
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    let mut values = headers.get_all(AUTHORIZATION).iter();
    let (scheme, token) = values.next()?.to_str().ok()?.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("Bearer") || values.next().is_some() {
        return None;
    }
    Some(token.trim_start_matches(' '))
}

fn token_matches(expected: &str, supplied: &str) -> bool {
    let expected = Sha256::digest(expected.as_bytes());
    let supplied = Sha256::digest(supplied.as_bytes());
    bool::from(expected.as_slice().ct_eq(supplied.as_slice()))
}

async fn authorize(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let allowed = state.config.scim.as_ref().is_some_and(|scim| {
        bearer(request.headers()).is_some_and(|token| token_matches(scim.token.expose(), token))
    });
    if !allowed {
        let mut response = Error::new(
            StatusCode::UNAUTHORIZED,
            "A valid bearer token is required.",
        )
        .into_response();
        response.headers_mut().insert(
            WWW_AUTHENTICATE,
            HeaderValue::from_static("Bearer realm=\"SCIM\""),
        );
        return response;
    }
    let response = next.run(request).await;
    if response.status().is_success() {
        let issuer = state.config.oidc.issuer.clone();
        if let Err(error) = state
            .db
            .write(move |c| db::record_activity(c, &issuer, now()))
            .await
        {
            tracing::warn!("cannot record SCIM activity: {error}");
        }
    }
    response
}

struct Error {
    status: StatusCode,
    detail: &'static str,
    kind: Option<&'static str>,
}

impl Error {
    fn new(status: StatusCode, detail: &'static str) -> Self {
        Self {
            status,
            detail,
            kind: None,
        }
    }

    fn invalid(kind: &'static str, detail: &'static str) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            detail,
            kind: Some(kind),
        }
    }

    fn conflict(detail: &'static str) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            detail,
            kind: Some("uniqueness"),
        }
    }

    fn missing() -> Self {
        Self::new(StatusCode::NOT_FOUND, "The SCIM resource does not exist.")
    }
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let mut body = json!({
            "schemas": [format!("{MESSAGE}:Error")],
            "status": self.status.as_u16().to_string(),
            "detail": self.detail,
        });
        if let Some(kind) = self.kind {
            body["scimType"] = json!(kind);
        }
        response(self.status, body)
    }
}

impl From<DbError> for Error {
    fn from(error: DbError) -> Self {
        tracing::error!("SCIM database request failed: {error}");
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "The server cannot access SCIM data right now.",
        )
    }
}

fn response(status: StatusCode, value: Value) -> Response {
    (
        status,
        [(CONTENT_TYPE, SCIM_JSON), (CACHE_CONTROL, "no-store")],
        Json(value),
    )
        .into_response()
}

async fn unsupported_method() -> Error {
    Error::new(
        StatusCode::METHOD_NOT_ALLOWED,
        "This SCIM method is not supported.",
    )
}

async fn service_config(State(state): State<AppState>) -> Response {
    response(
        StatusCode::OK,
        json!({
            "schemas": ["urn:ietf:params:scim:schemas:core:2.0:ServiceProviderConfig"],
            "patch": {"supported": false},
            "bulk": {"supported": false, "maxOperations": 0, "maxPayloadSize": 0},
            "filter": {"supported": false, "maxResults": 0},
            "changePassword": {"supported": false},
            "sort": {"supported": false},
            "etag": {"supported": false},
            "authenticationSchemes": [{
                "name": "Bearer token",
                "type": "oauthbearertoken",
                "description": "Use the configured provisioning token as an HTTP bearer token.",
                "specUri": "https://www.rfc-editor.org/rfc/rfc6750",
                "primary": true,
            }],
            "meta": {
                "resourceType": "ServiceProviderConfig",
                "location": format!("{}{BASE}/ServiceProviderConfig", state.config.public_url),
            },
        }),
    )
}

async fn list(
    State(state): State<AppState>,
    Path(collection): Path<String>,
    RawQuery(query): RawQuery,
) -> Result<Response, Error> {
    let collection = Collection::parse(&collection)?;
    let page = Page::parse(query.as_deref())?;
    let issuer = state.config.oidc.issuer.clone();
    let base = format!("{}{BASE}", state.config.public_url);
    let start = page.start;
    let (total, entries) = state
        .db
        .read(move |connection| {
            let snapshot = connection.unchecked_transaction()?;
            let result = collection.list(&snapshot, &issuer, &base, &page)?;
            snapshot.commit()?;
            Ok(result)
        })
        .await?;
    Ok(response(
        StatusCode::OK,
        json!({
            "schemas": [format!("{MESSAGE}:ListResponse")],
            "totalResults": total, "startIndex": start, "itemsPerPage": entries.len(), "Resources": entries,
        }),
    ))
}

async fn get_resource(
    State(state): State<AppState>,
    Path((collection, id)): Path<(String, String)>,
    RawQuery(query): RawQuery,
) -> Result<Response, Error> {
    let collection = Collection::parse(&collection)?;
    let id = collection.id(&id)?;
    let query = Page::parse(query.as_deref())?;
    let issuer = state.config.oidc.issuer.clone();
    let base = format!("{}{BASE}", state.config.public_url);
    let data = state
        .db
        .read(move |connection| {
            let snapshot = connection.unchecked_transaction()?;
            let result = collection.get(&snapshot, &issuer, &base, id)?;
            snapshot.commit()?;
            Ok(result)
        })
        .await?
        .ok_or_else(Error::missing)?;
    Ok(response(StatusCode::OK, query.select(data)))
}

async fn create(
    State(state): State<AppState>,
    Path(collection): Path<String>,
    body: Result<Json<Value>, JsonRejection>,
) -> Result<Response, Error> {
    save(&state, Collection::parse(&collection)?, None, body).await
}

async fn replace(
    State(state): State<AppState>,
    Path((collection, id)): Path<(String, String)>,
    body: Result<Json<Value>, JsonRejection>,
) -> Result<Response, Error> {
    let collection = Collection::parse(&collection)?;
    save(&state, collection, Some(collection.id(&id)?), body).await
}

async fn save(
    state: &AppState,
    collection: Collection,
    id: Option<i64>,
    body: Result<Json<Value>, JsonRejection>,
) -> Result<Response, Error> {
    let Json(body) = body.map_err(|error| {
        if error.status() == StatusCode::PAYLOAD_TOO_LARGE
            || error.status() == StatusCode::UNSUPPORTED_MEDIA_TYPE
        {
            Error::new(
                error.status(),
                "Use a SCIM JSON document within the server's request limit.",
            )
        } else {
            Error::invalid("invalidSyntax", "The SCIM request body is not valid JSON.")
        }
    })?;
    let input = resources::Input::parse(collection, body)?;
    let issuer = state.config.oidc.issuer.clone();
    let base = format!("{}{BASE}", state.config.public_url);
    let named = state.config.named_groups();
    let data = write(state, move |connection| {
        input.save(connection, &issuer, &base, &named, id)
    })
    .await?;
    if id.is_some() {
        return Ok(response(StatusCode::OK, data));
    }
    let location = data["meta"]["location"]
        .as_str()
        .and_then(|url| HeaderValue::from_str(url).ok());
    let mut response = response(StatusCode::CREATED, data);
    if let Some(location) = location {
        response.headers_mut().insert(LOCATION, location);
    }
    Ok(response)
}

async fn remove(
    State(state): State<AppState>,
    Path((collection, id)): Path<(String, String)>,
) -> Result<StatusCode, Error> {
    let collection = Collection::parse(&collection)?;
    let id = collection.id(&id)?;
    let issuer = state.config.oidc.issuer.clone();
    let named = state.config.named_groups();
    write(&state, move |connection| {
        let removed = match collection {
            Collection::Users => db::delete_user(connection, &issuer, id, now())?,
            Collection::Groups => {
                let group = db::group(connection, &issuer, id)?;
                if let Some(group) = &group {
                    db::delete_group(connection, &issuer, id)?;
                    let (name, former) = (&group.display_name, &group.members);
                    synced_groups::apply(connection, &issuer, &named, name, former, now())?;
                }
                group.is_some()
            }
        };
        Ok(removed
            .then_some(StatusCode::NO_CONTENT)
            .ok_or_else(Error::missing))
    })
    .await
}

type Mutation<T> = rusqlite::Result<Result<T, Error>>;

async fn write<T: Send + 'static>(
    state: &AppState,
    operation: impl FnOnce(&Connection) -> Mutation<T> + Send + 'static,
) -> Result<T, Error> {
    state
        .db
        .write(move |connection| {
            let transaction = connection.transaction()?;
            let result = operation(&transaction)?;
            if result.is_ok() {
                transaction.commit()?;
            }
            Ok(result)
        })
        .await?
}
