//! `getArtistInfo`, `getAlbumInfo` and their ID3 forms, from what the library has. There are no
//! biographies, notes or similar artists.

use crate::AppState;
use crate::db::info::{self, Info, Item};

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
    params: &Params,
    wrapper: &'static str,
) -> Result<Element, ApiError> {
    let item = item(params)?;
    let found = read(state, move |connection| info::artist(connection, item))
        .await?
        .ok_or_else(|| not_found("Artist"))?;
    Ok(envelope(true).child(wrapper, element(state, params, ARTIST, &found)))
}

/// Both album methods answer with `albumInfo`.
pub async fn album(state: &AppState, params: &Params) -> Result<Element, ApiError> {
    let item = item(params)?;
    let found = read(state, move |connection| info::album(connection, item))
        .await?
        .ok_or_else(|| not_found("Album"))?;
    Ok(envelope(true).child("albumInfo", element(state, params, ALBUM, &found)))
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

/// What has no value is left out.
fn element(state: &AppState, params: &Params, prefix: &str, info: &Info) -> Element {
    let mut element = Element::new();
    if let Some(musicbrainz_id) = &info.musicbrainz_id {
        element = element.field("musicBrainzId", musicbrainz_id.as_str());
    }
    if info.has_image {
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
