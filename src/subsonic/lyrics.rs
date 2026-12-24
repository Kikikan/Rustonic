//! `getLyrics` and `getLyricsBySongId`.

use crate::AppState;
use crate::db::library::{self, OriginalTrack};
use crate::db::viewer::Viewer;
use crate::library::lyrics::{self, Found, Lyrics};
use crate::library::names::fold;

use super::browse::read;
use super::error::ApiError;
use super::params::Params;
use super::response::{Element, envelope};
use super::streaming::{location, track};

/// Songs whose files `getLyrics` opens at most, if many have the same title.
const MAX_CANDIDATES: usize = 10;

/// The first lyrics of a song with this title and artist, as plain text. Nothing found gives an
/// empty text, not an error.
pub async fn get_lyrics(
    state: &AppState,
    viewer: &Viewer,
    params: &Params,
) -> Result<Element, ApiError> {
    let title = fold(params.get("title").unwrap_or_default().trim());
    let artist = fold(params.get("artist").unwrap_or_default().trim());
    let mut songs = if title.is_empty() {
        // An artist alone does not name a song.
        Vec::new()
    } else {
        let viewer = viewer.clone();
        read(state, move |connection| {
            library::tracks_with_title(connection, &viewer, &title)
        })
        .await?
    };
    songs.retain(|song| {
        artist.is_empty()
            || fold(&song.artist_name) == artist
            || song.artists.iter().any(|name| fold(name) == artist)
    });
    songs.truncate(MAX_CANDIDATES);
    for song in songs {
        let (song, found) = load(song).await?;
        if let Some(lyrics) = found.lyrics.first() {
            let lines: Vec<&str> = lyrics.lines.iter().map(|line| line.text.as_str()).collect();
            let element = Element::new()
                .attribute("artist", song.artist_name)
                .attribute("title", song.title)
                .text(lines.join("\n"));
            return Ok(envelope(true).child("lyrics", element));
        }
    }
    Ok(envelope(true).child("lyrics", Element::new().text("")))
}

/// All lyrics of a song. A song without lyrics has an empty list.
pub async fn get_lyrics_by_song_id(
    state: &AppState,
    viewer: &Viewer,
    params: &Params,
) -> Result<Element, ApiError> {
    let song = track(state, viewer, params.required("id")?).await?;
    let (song, found) = load(song).await?;
    if found.lyrics.is_empty() && found.denied {
        return Err(ApiError::generic(
            "The server has no permission to read the lyrics of this song. Its log tells the \
             administrator what to change.",
        ));
    }
    let list = found
        .lyrics
        .into_iter()
        .map(|lyrics| element(&song, lyrics))
        .collect();
    Ok(envelope(true).child("lyricsList", Element::new().list("structuredLyrics", list)))
}

async fn load(song: OriginalTrack) -> Result<(OriginalTrack, Found), ApiError> {
    let path = location(&song);
    let found = tokio::task::spawn_blocking(move || lyrics::load(&path))
        .await
        .map_err(|error| {
            tracing::error!("reading lyrics failed: {error}");
            ApiError::generic("The server cannot read the lyrics.")
        })?;
    Ok((song, found))
}

fn element(song: &OriginalTrack, lyrics: Lyrics) -> Element {
    let lines = lyrics
        .lines
        .into_iter()
        .map(|line| Element::new().optional("start", line.start).text(line.text))
        .collect();
    Element::new()
        .attribute(
            "displayArtist",
            lyrics.artist.unwrap_or_else(|| song.artist_name.clone()),
        )
        .attribute(
            "displayTitle",
            lyrics.title.unwrap_or_else(|| song.title.clone()),
        )
        .attribute("lang", lyrics.language)
        .attribute("synced", lyrics.synced)
        .list("line", lines)
}
