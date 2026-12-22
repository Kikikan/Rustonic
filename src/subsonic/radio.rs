//! Internet radio stations: a list for everyone, which only administrators can change.

use crate::AppState;
use crate::auth::rest::RestUser;
use crate::db::radio;
use crate::radio::Station;

use super::browse::{database_error, read};
use super::error::ApiError;
use super::items::{RADIO, id, not_found, parse};
use super::params::Params;
use super::response::{Element, envelope};

pub async fn get_stations(state: &AppState) -> Result<Element, ApiError> {
    let stations = read(state, radio::list).await?;
    let list = stations
        .into_iter()
        .map(|(number, station)| {
            Element::new()
                .attribute("id", id(RADIO, number))
                .attribute("name", station.name)
                .attribute("streamUrl", station.stream_url)
                .optional("homePageUrl", station.homepage_url)
        })
        .collect();
    Ok(envelope(true).child(
        "internetRadioStations",
        Element::new().list("internetRadioStation", list),
    ))
}

pub async fn create_station(
    state: &AppState,
    user: &RestUser,
    params: &Params,
) -> Result<Element, ApiError> {
    require_admin(user)?;
    let station = station(params)?;
    state
        .db
        .write(move |connection| radio::create(connection, &station))
        .await
        .map_err(database_error)?;
    Ok(envelope(true))
}

/// Without `homepageUrl` the homepage stays as it is, and an empty one removes it.
pub async fn update_station(
    state: &AppState,
    user: &RestUser,
    params: &Params,
) -> Result<Element, ApiError> {
    require_admin(user)?;
    let id = params.required("id")?;
    let station = station(params)?;
    let id = station_id(id)?;
    let keep_homepage = !params.has("homepageUrl");
    let found = state
        .db
        .write(move |connection| radio::update(connection, id, &station, keep_homepage))
        .await
        .map_err(database_error)?;
    done(found)
}

pub async fn delete_station(
    state: &AppState,
    user: &RestUser,
    params: &Params,
) -> Result<Element, ApiError> {
    require_admin(user)?;
    let id = station_id(params.required("id")?)?;
    let found = state
        .db
        .write(move |connection| radio::delete(connection, id))
        .await
        .map_err(database_error)?;
    done(found)
}

fn require_admin(user: &RestUser) -> Result<(), ApiError> {
    if user.is_admin() {
        Ok(())
    } else {
        Err(ApiError::not_allowed(
            "Only administrators can change radio stations.",
        ))
    }
}

fn station(params: &Params) -> Result<Station, ApiError> {
    Station::new(
        params.required("name")?,
        params.required("streamUrl")?,
        params.get("homepageUrl").unwrap_or_default(),
    )
    .map_err(ApiError::generic)
}

fn station_id(text: &str) -> Result<i64, ApiError> {
    parse(text, RADIO).ok_or_else(|| not_found("Radio station"))
}

fn done(found: bool) -> Result<Element, ApiError> {
    if found {
        Ok(envelope(true))
    } else {
        Err(not_found("Radio station"))
    }
}
