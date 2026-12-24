//! The Subsonic API under `/rest`.

mod browse;
mod error;
mod info;
mod items;
mod lists;
mod lyrics;
pub mod media;
mod params;
mod personal;
mod radio;
mod response;
mod scanning;
mod search;
pub mod streaming;
mod system;
mod transcoding;
mod users;

pub use error::ApiError;
pub use params::Params;

use std::net::SocketAddr;

use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::extract::{ConnectInfo, Path, Request, State};
use axum::http::header::{CONTENT_TYPE, RETRY_AFTER};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;

use crate::AppState;
use crate::auth::rest::{self, FAILURE_WINDOW, Refusal, RestUser};

use response::{Element, Format, render};

/// Bound the request while allowing large playlists and queues of repeated IDs.
const MAX_FORM_SIZE: usize = 1024 * 1024;

/// Extensions whose tests pass, with their versions.
const EXTENSIONS: &[(&str, &[i64])] = &[
    ("apiKeyAuthentication", &[1]),
    ("formPost", &[1]),
    ("indexBasedQueue", &[1]),
    ("playbackReport", &[1]),
    ("songLyrics", &[1]),
    ("topSongsByArtistId", &[1]),
    ("transcodeOffset", &[1]),
    ("transcoding", &[1]),
];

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
    let method = method.strip_suffix(".view").unwrap_or(&method);
    let (form, capabilities) = if method == "getTranscodeDecision" {
        // The only method with a JSON body. Its parameters are in the query.
        let bytes = to_bytes(body, MAX_FORM_SIZE).await.map_err(|_| too_large());
        (Ok(None), bytes)
    } else {
        (form_body(&parts.headers, body).await, Ok(Bytes::new()))
    };
    let (form, capabilities) = match (form, capabilities) {
        (Ok(form), Ok(capabilities)) => (form, capabilities),
        (Err(error), _) | (_, Err(error)) => return render(&error.response(), &Format::Xml),
    };
    let params = Params::parse(parts.uri.query(), form.as_deref());
    let media = matches!(method, "stream" | "download");
    let transcoded = method == "getTranscodeStream";
    // The binary media endpoints specify XML for errors, independent of f.
    let format = if media || transcoded {
        Format::Xml
    } else {
        match format(&params) {
            Ok(format) => format,
            Err(error) => return render(&error.response(), &Format::Json),
        }
    };
    // Clients ask for this before they know how to sign in.
    if method == "getOpenSubsonicExtensions" {
        return render(&system::extensions(EXTENSIONS), &format);
    }
    let client = rest::client_address(peer, &parts.headers, &state.config.trusted_proxies);
    let user = match rest::authenticate(&state, &params, client).await {
        Ok(user) => user,
        Err(Refusal::Api(error)) if transcoded => {
            let status = match streaming::http_status(&error) {
                // The key is what is missing.
                StatusCode::BAD_REQUEST => StatusCode::UNAUTHORIZED,
                status => status,
            };
            return (status, error.message).into_response();
        }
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
    if transcoded {
        return streaming::transcode_stream(&state, user.viewer(), &params, parts).await;
    }
    if media {
        let result = if method == "download" {
            streaming::download(&state, user.viewer(), &params, parts).await
        } else {
            streaming::stream(&state, user.viewer(), &params, parts).await
        };
        return result.unwrap_or_else(|error| render(&error.response(), &format));
    }
    if matches!(method, "getCoverArt" | "getAvatar") {
        let result = match method {
            "getCoverArt" => media::get_cover_art(&state, user.viewer(), &params).await,
            _ => media::get_avatar(&params),
        };
        return result.unwrap_or_else(|error| render(&error.response(), &format));
    }
    let result = if method == "getTranscodeDecision" {
        transcoding::get_transcode_decision(&state, user.viewer(), &params, &capabilities).await
    } else {
        call(&state, method, &user, &params).await
    };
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
        "startScan" => scanning::start_scan(state, user),
        "getScanStatus" => Ok(scanning::get_scan_status(state)),
        "getMusicFolders" => Ok(browse::get_music_folders(state, user.viewer())),
        "getIndexes" => browse::get_indexes(state, user, params).await,
        "getMusicDirectory" => browse::get_music_directory(state, user.viewer(), params).await,
        "getGenres" => browse::get_genres(state, user.viewer()).await,
        "getArtists" => browse::get_artists(state, user.viewer(), params).await,
        "getArtist" => browse::get_artist(state, user.viewer(), params).await,
        "getAlbum" => browse::get_album(state, user.viewer(), params).await,
        "getSong" => browse::get_song(state, user.viewer(), params).await,
        "getAlbumList" => {
            lists::get_album_list(state, user.viewer(), params, lists::Kind::Folders).await
        }
        "getAlbumList2" => {
            lists::get_album_list(state, user.viewer(), params, lists::Kind::Tags).await
        }
        "getRandomSongs" => lists::get_random_songs(state, user.viewer(), params).await,
        "getSongsByGenre" => lists::get_songs_by_genre(state, user.viewer(), params).await,
        "search" => search::search_old(state, user.viewer(), params).await,
        "search2" => search::search(state, user.viewer(), params, search::Version::Two).await,
        "search3" => search::search(state, user.viewer(), params, search::Version::Three).await,
        "star" | "unstar" => personal::star(state, user, params, method == "star").await,
        "setRating" => personal::set_rating(state, user, params).await,
        "getStarred" | "getStarred2" => {
            personal::get_starred(state, user, params, method == "getStarred2").await
        }
        "scrobble" => personal::scrobble(state, user, params).await,
        "reportPlayback" => personal::report_playback(state, user, params).await,
        "getNowPlaying" => personal::get_now_playing(state, user).await,
        "getTopSongs" => personal::get_top_songs(state, user, params).await,
        "getPlaylists" => personal::get_playlists(state, user, params).await,
        "getPlaylist" => personal::get_playlist(state, user, params).await,
        "createPlaylist" => personal::create_playlist(state, user, params).await,
        "updatePlaylist" => personal::update_playlist(state, user, params).await,
        "deletePlaylist" => personal::delete_playlist(state, user, params).await,
        "getPlayQueue" | "getPlayQueueByIndex" => {
            personal::get_queue(state, user, method == "getPlayQueueByIndex").await
        }
        "savePlayQueue" | "savePlayQueueByIndex" => {
            personal::save_queue(state, user, params, method == "savePlayQueueByIndex").await
        }
        "getBookmarks" => personal::get_bookmarks(state, user).await,
        "createBookmark" | "deleteBookmark" => {
            personal::bookmark(state, user, params, method == "createBookmark").await
        }
        "getShares" => personal::get_shares(state, user).await,
        "createShare" => personal::create_share(state, user, params).await,
        "updateShare" => personal::update_share(state, user, params).await,
        "deleteShare" => personal::delete_share(state, user, params).await,
        "getArtistInfo" => info::artist(state, user.viewer(), params, "artistInfo").await,
        "getArtistInfo2" => info::artist(state, user.viewer(), params, "artistInfo2").await,
        "getAlbumInfo" | "getAlbumInfo2" => info::album(state, user.viewer(), params).await,
        "getLyrics" => lyrics::get_lyrics(state, user.viewer(), params).await,
        "getLyricsBySongId" => lyrics::get_lyrics_by_song_id(state, user.viewer(), params).await,
        "getInternetRadioStations" => radio::get_stations(state).await,
        "createInternetRadioStation" => radio::create_station(state, user, params).await,
        "updateInternetRadioStation" => radio::update_station(state, user, params).await,
        "deleteInternetRadioStation" => radio::delete_station(state, user, params).await,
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
        .map_err(|_| too_large())?;
    Ok(Some(bytes.to_vec()))
}

fn too_large() -> ApiError {
    ApiError::generic("The request is too large.")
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
