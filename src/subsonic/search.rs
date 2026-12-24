//! `search`, `search2` and `search3`. Every word must appear, without regard to accents and
//! case. An empty query matches everything, so apps can page through the whole library.

use rusqlite::types::Value as Sql;

use crate::AppState;
use crate::db::browse::{self, VISIBLE_TRACK, album_in_folder};
use crate::db::viewer::Viewer;
use crate::library::names::fold;

use super::browse::{folder_value, music_folder, read};
use super::error::ApiError;
use super::items;
use super::lists::MAX_LIST;
use super::params::Params;
use super::response::{Element, envelope};

/// The words of a query, folded and escaped for `LIKE`. Quotes around the query, which some
/// apps send, are ignored.
pub fn words(query: &str) -> Vec<String> {
    let query = query.trim();
    let query = query
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or(query);
    query
        .split_whitespace()
        .map(|word| {
            let mut pattern = String::from("%");
            for c in fold(word).chars() {
                if matches!(c, '%' | '_' | '\\') {
                    pattern.push('\\');
                }
                pattern.push(c);
            }
            pattern.push('%');
            pattern
        })
        .collect()
}

/// A condition that each word appears in `column`, with the words as values from `?{first}`.
fn matches(column: &str, words: &[String], first: usize) -> String {
    let mut condition = String::from("1");
    for n in 0..words.len() {
        condition.push_str(&format!(" AND {column} LIKE ?{} ESCAPE '\\'", first + n));
    }
    condition
}

/// Artists with a shown track or album, in the music folder `?1` or in any.
pub const ARTIST_VISIBLE: &str = "(EXISTS (SELECT 1 FROM track_artists
        JOIN tracks ON tracks.id = track_artists.track_id
        WHERE track_artists.artist_id = artists.id AND tracks.missing_since IS NULL
            AND (?1 IS NULL OR tracks.folder_id = ?1))
    OR EXISTS (SELECT 1 FROM album_artists
        JOIN tracks ON tracks.album_id = album_artists.album_id
        WHERE album_artists.artist_id = artists.id AND tracks.missing_since IS NULL
            AND (?1 IS NULL OR tracks.folder_id = ?1)))";

/// How many of each kind, and from where.
struct Pages {
    artists: (i64, i64),
    albums: (i64, i64),
    songs: (i64, i64),
}

impl Pages {
    fn read(params: &Params) -> Result<Self, ApiError> {
        let page = |count: &str, offset: &str| -> Result<(i64, i64), ApiError> {
            Ok((
                params.limited(count, 20, MAX_LIST)?,
                params.number(offset)?.unwrap_or(0),
            ))
        };
        Ok(Self {
            artists: page("artistCount", "artistOffset")?,
            albums: page("albumCount", "albumOffset")?,
            songs: page("songCount", "songOffset")?,
        })
    }
}

/// Values for a query: the folder, the page, then the words from `?4`.
fn values(folder: &Sql, (count, offset): (i64, i64), words: &[String]) -> Vec<Sql> {
    let mut values = vec![folder.clone(), Sql::Integer(count), Sql::Integer(offset)];
    values.extend(words.iter().cloned().map(Sql::Text));
    values
}

/// `search2` and `search3` differ only in how they show what they find.
#[derive(Clone, Copy, PartialEq)]
pub enum Version {
    Two,
    Three,
}

pub async fn search(
    state: &AppState,
    viewer: &Viewer,
    params: &Params,
    version: Version,
) -> Result<Element, ApiError> {
    let words = words(params.get("query").unwrap_or_default());
    let pages = Pages::read(params)?;
    let folder = folder_value(music_folder(state, viewer, params)?);
    let viewer = viewer.clone();
    // Albums and songs are chosen first and described afterwards. Otherwise SQLite would collect
    // the details and play counts of everything that matches, only to show one page of it.
    let (artists, albums, songs) = read(state, move |connection| {
        let artists = browse::artists(
            connection,
            &viewer,
            &format!(
                "WHERE {ARTIST_VISIBLE} AND {} ORDER BY artists.sort_name, artists.id
                 LIMIT ?2 OFFSET ?3",
                matches("artists.search_text", &words, 4)
            ),
            &values(&folder, pages.artists, &words),
        )?;
        let albums = browse::albums(
            connection,
            &viewer,
            &format!(
                "WHERE albums.id IN (SELECT albums.id FROM albums
                     WHERE albums.song_count > 0 AND {} AND {}
                     ORDER BY albums.sort_name, albums.id LIMIT ?2 OFFSET ?3)
                 ORDER BY albums.sort_name, albums.id",
                album_in_folder(1),
                matches("albums.search_text", &words, 4)
            ),
            &values(&folder, pages.albums, &words),
        )?;
        let songs = browse::tracks(
            connection,
            &viewer,
            &format!(
                "WHERE tracks.id IN (SELECT tracks.id FROM tracks
                     WHERE {VISIBLE_TRACK} AND (?1 IS NULL OR tracks.folder_id = ?1) AND {}
                     ORDER BY tracks.sort_title, tracks.id LIMIT ?2 OFFSET ?3)
                 ORDER BY tracks.sort_title, tracks.id",
                matches("tracks.search_text", &words, 4)
            ),
            &values(&folder, pages.songs, &words),
        )?;
        Ok((artists, albums, songs))
    })
    .await?;
    let songs = songs.iter().map(items::song).collect();
    Ok(match version {
        Version::Two => envelope(true).child(
            "searchResult2",
            Element::new()
                .list("artist", artists.iter().map(items::artist).collect())
                .list("album", albums.iter().map(items::album_child).collect())
                .list("song", songs),
        ),
        Version::Three => envelope(true).child(
            "searchResult3",
            Element::new()
                .list("artist", artists.iter().map(items::artist_id3).collect())
                .list("album", albums.iter().map(items::album_id3).collect())
                .list("song", songs),
        ),
    })
}

/// The first `search`: songs only, with every given field as more words to match.
pub async fn search_old(
    state: &AppState,
    viewer: &Viewer,
    params: &Params,
) -> Result<Element, ApiError> {
    let text: Vec<&str> = ["any", "artist", "album", "title"]
        .iter()
        .filter_map(|name| params.get(name))
        .collect();
    let words = words(&text.join(" "));
    let count = params.limited("count", 20, MAX_LIST)?;
    let offset = params.number("offset")?.unwrap_or(0);
    // In milliseconds, like the spec says.
    let newer_than = params.number("newerThan")?.unwrap_or(0) / 1000;
    let condition = format!(
        "WHERE {VISIBLE_TRACK} AND tracks.created_at > ?1 AND {}",
        matches("tracks.search_text", &words, 4)
    );
    let values = values(&Sql::Integer(newer_than), (count, offset), &words);
    let viewer = viewer.clone();
    let (total, songs) = read(state, move |connection| {
        let total: i64 = connection.query_row(
            &viewer.query(&format!(
                "SELECT count(*) FROM tracks {condition} AND ?2 IS NOT NULL AND ?3 IS NOT NULL"
            )),
            rusqlite::params_from_iter(&values),
            |row| row.get(0),
        )?;
        let songs = browse::tracks(
            connection,
            &viewer,
            &format!("{condition} ORDER BY tracks.sort_title, tracks.id LIMIT ?2 OFFSET ?3"),
            &values,
        )?;
        Ok((total, songs))
    })
    .await?;
    Ok(envelope(true).child(
        "searchResult",
        Element::new()
            .attribute("offset", offset)
            .attribute("totalHits", total)
            .list("match", songs.iter().map(items::song).collect()),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queries_become_folded_patterns() {
        assert_eq!(words("Ákos  Andante"), ["%akos%", "%andante%"]);
        assert_eq!(words(r#""""#), Vec::<String>::new());
        assert_eq!(words(r#""blue""#), ["%blue%"]);
        assert_eq!(words("   "), Vec::<String>::new());
        assert_eq!(words(r"100% a_b c\d"), [r"%100\%%", r"%a\_b%", r"%c\\d%"]);
    }

    #[test]
    fn every_word_must_match() {
        let words = vec!["%a%".to_owned(), "%b%".to_owned()];
        assert_eq!(
            matches("x", &words, 4),
            "1 AND x LIKE ?4 ESCAPE '\\' AND x LIKE ?5 ESCAPE '\\'"
        );
        assert_eq!(matches("x", &[], 4), "1");
    }
}
