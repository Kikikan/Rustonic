//! `getArtistInfo`, `getAlbumInfo` and their ID3 forms, from what the library has. If the owner turned
//! it on, texts and pictures from the internet complete it. There are no similar artists.

use crate::AppState;
use crate::db::info::{self, Info, Item};
use crate::db::online::{Entry, Kind};
use crate::db::viewer::Viewer;

use super::browse::read;
use super::error::ApiError;
use super::items::{ALBUM, ARTIST, ItemId, id, not_found};
use super::params::Params;
use super::response::{Element, envelope};

/// Sizes of the small, medium and large pictures in pixels.
const IMAGE_SIZES: [(&str, u32); 3] = [
    ("smallImageUrl", 250),
    ("mediumImageUrl", 500),
    ("largeImageUrl", 1200),
];

/// `wrapper` is `artistInfo` or `artistInfo2`.
pub async fn artist(
    state: &AppState,
    viewer: &Viewer,
    params: &Params,
    wrapper: &'static str,
) -> Result<Element, ApiError> {
    let item = item(params)?;
    let viewer = viewer.clone();
    let found = read(state, move |connection| {
        info::artist(connection, &viewer, item)
    })
    .await?
    .ok_or_else(|| not_found("Artist"))?;
    let online = online(state, Kind::Artist, &found).await;
    let element = element(state, params, ARTIST, &found, online.as_ref());
    Ok(envelope(true).child(wrapper, element))
}

/// Both album methods answer with `albumInfo`.
pub async fn album(
    state: &AppState,
    viewer: &Viewer,
    params: &Params,
) -> Result<Element, ApiError> {
    let item = item(params)?;
    let viewer = viewer.clone();
    let found = read(state, move |connection| {
        info::album(connection, &viewer, item)
    })
    .await?
    .ok_or_else(|| not_found("Album"))?;
    let online = online(state, Kind::Album, &found).await;
    let element = element(state, params, ALBUM, &found, online.as_ref());
    Ok(envelope(true).child("albumInfo", element))
}

fn item(params: &Params) -> Result<Item, ApiError> {
    match ItemId::parse(params.required("id")?) {
        Some(ItemId::Artist(number)) => Ok(Item::Artist(number)),
        Some(ItemId::Album(number)) => Ok(Item::Album(number)),
        Some(ItemId::Track(number)) => Ok(Item::Track(number)),
        Some(ItemId::Directory(number)) => Ok(Item::Directory(number)),
        Some(ItemId::Artwork(_)) | None => Err(not_found("Item")),
    }
}

/// What the internet services know, if they may be asked.
async fn online(state: &AppState, kind: Kind, info: &Info) -> Option<Entry> {
    let online = state.online.as_ref()?;
    // The library's own covers always win. It has no pictures of artists.
    let wants_picture = kind == Kind::Artist || !info.has_image;
    online
        .describe(kind, info.musicbrainz_id.as_deref()?, wants_picture)
        .await
}

/// The text with its sources, as plain text. The licences ask for them.
fn description(entry: &Entry, shows_picture: bool) -> Option<String> {
    let mut parts = Vec::new();
    let mut sources = Vec::new();
    if let Some(text) = &entry.text {
        parts.push(text.text.clone());
        sources.push(format!("Text: Wikipedia, {} (CC BY-SA 4.0)", text.page));
    }
    if let Some(picture) = entry.picture.as_ref().filter(|_| shows_picture)
        && let Some(page) = &picture.page
    {
        let licence = picture.licence.as_ref();
        let licence = licence.map_or_else(String::new, |licence| format!(" ({licence})"));
        sources.push(format!("Picture: Wikimedia Commons, {page}{licence}"));
    }
    if sources.is_empty() {
        return None;
    }
    parts.push(sources.join("\n"));
    Some(parts.join("\n\n"))
}

/// What has no value is left out.
fn element(
    state: &AppState,
    params: &Params,
    prefix: &str,
    info: &Info,
    online: Option<&Entry>,
) -> Element {
    let mut element = Element::new();
    let is_artist = prefix == ARTIST;
    let shows_picture = is_artist || !info.has_image;
    if let Some(text) = online.and_then(|entry| description(entry, shows_picture)) {
        element = element.field(if is_artist { "biography" } else { "notes" }, text);
    }
    if let Some(musicbrainz_id) = &info.musicbrainz_id {
        element = element.field("musicBrainzId", musicbrainz_id.as_str());
    }
    if info.has_image || online.is_some_and(|entry| entry.picture.is_some()) {
        for (name, size) in IMAGE_SIZES {
            // Apps load these addresses as they are, so each carries the key of this request.
            let query = form_urlencoded::Serializer::new(String::new())
                .append_pair("id", &id(prefix, info.id))
                .append_pair("size", &size.to_string())
                .append_pair("apiKey", params.get("apiKey").unwrap_or_default())
                .finish();
            let url = format!("{}/rest/getCoverArt?{query}", state.config.public_url);
            element = element.field(name, url);
        }
    }
    element
}
