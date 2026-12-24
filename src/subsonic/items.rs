//! IDs with a type prefix, and the elements that describe songs, albums, artists and folders.

use crate::db::browse::{AlbumRow, ArtistRow, DirectoryRow, Named, TrackRow};
use crate::db::personal::Annotation;
use crate::library::names::display_sort_name;
use crate::library::tags::ReplayGain;
use crate::time::date_time;

use super::error::ApiError;
use super::response::Element;

pub const ARTIST: &str = "ar-";
pub const ALBUM: &str = "al-";
pub const TRACK: &str = "tr-";
pub const DIRECTORY: &str = "dir-";
pub const ARTWORK: &str = "ca-";
pub const RADIO: &str = "ir-";

pub fn id(prefix: &str, number: i64) -> String {
    format!("{prefix}{number}")
}

/// The number in an ID with this prefix.
pub fn parse(text: &str, prefix: &str) -> Option<i64> {
    let digits = text.strip_prefix(prefix)?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok().filter(|&number: &i64| number > 0)
}

/// The kind of item an ID names.
#[derive(Debug, PartialEq)]
pub enum ItemId {
    Artist(i64),
    Album(i64),
    Track(i64),
    Directory(i64),
    Artwork(i64),
}

impl ItemId {
    pub fn parse(text: &str) -> Option<Self> {
        if let Some(number) = parse(text, ARTIST) {
            Some(Self::Artist(number))
        } else if let Some(number) = parse(text, ALBUM) {
            Some(Self::Album(number))
        } else if let Some(number) = parse(text, TRACK) {
            Some(Self::Track(number))
        } else if let Some(number) = parse(text, DIRECTORY) {
            Some(Self::Directory(number))
        } else {
            parse(text, ARTWORK).map(Self::Artwork)
        }
    }
}

/// Error 70 for an ID that names nothing.
pub fn not_found(what: &str) -> ApiError {
    ApiError::not_found(format!("{what} not found"))
}

/// Whole seconds, rounded.
pub fn seconds(milliseconds: i64) -> i64 {
    (milliseconds + 500) / 1000
}

fn artist_refs(artists: &[Named]) -> Vec<Element> {
    artists
        .iter()
        .map(|(artist, name)| {
            Element::new()
                .attribute("id", id(ARTIST, *artist))
                .attribute("name", name.as_str())
        })
        .collect()
}

fn genre_refs(genres: &[String]) -> Vec<Element> {
    genres
        .iter()
        .map(|genre| Element::new().attribute("name", genre.as_str()))
        .collect()
}

/// Always present, as the spec asks, but only with the values that are known.
fn replay_gain(gain: &ReplayGain) -> Element {
    Element::new()
        .optional("trackGain", gain.track_gain)
        .optional("albumGain", gain.album_gain)
        .optional("trackPeak", gain.track_peak)
        .optional("albumPeak", gain.album_peak)
}

/// A song, as `child`, `song` or `match`.
pub fn song(track: &TrackRow) -> Element {
    annotated(&track.annotation)
        .attribute("id", id(TRACK, track.id))
        .attribute("parent", id(DIRECTORY, track.directory_id))
        .attribute("isDir", false)
        .attribute("title", track.title.as_str())
        .attribute("album", track.album.as_str())
        .attribute("artist", track.artist_name.as_str())
        .optional("track", track.track_number)
        .optional("year", track.year)
        .optional("genre", track.genres.first().map(String::as_str))
        .optional("coverArt", track.artwork_id.map(|art| id(ARTWORK, art)))
        .attribute("size", track.size)
        .attribute("contentType", track.content_type.as_str())
        .attribute("suffix", track.suffix.as_str())
        .attribute("duration", seconds(track.duration_ms))
        .optional("bitRate", track.bitrate)
        .optional("bitDepth", track.bit_depth)
        .optional("samplingRate", track.sample_rate)
        .optional("channelCount", track.channels)
        .attribute("path", track.path.as_str())
        .attribute("isVideo", false)
        .optional("discNumber", track.disc_number)
        .attribute("created", date_time(track.created_at))
        .attribute("albumId", id(ALBUM, track.album_id))
        .optional(
            "artistId",
            track.artists.first().map(|(artist, _)| id(ARTIST, *artist)),
        )
        .attribute("type", "music")
        .attribute("mediaType", "song")
        .attribute("sortName", display_sort_name(&track.title))
        .optional("musicBrainzId", track.musicbrainz_id.as_deref())
        .list("genres", genre_refs(&track.genres))
        .list("artists", artist_refs(&track.artists))
        .attribute("displayArtist", track.artist_name.as_str())
        .list("albumArtists", artist_refs(&track.album_artists))
        .attribute("displayAlbumArtist", track.album_artist_name.as_str())
        .child("replayGain", replay_gain(&track.replay_gain))
}

/// An album with tags, for `getAlbum`, `getArtist`, `getAlbumList2` and `search3`.
pub fn album_id3(album: &AlbumRow) -> Element {
    annotated(&album.annotation)
        .attribute("id", id(ALBUM, album.id))
        .attribute("name", album.name.as_str())
        .attribute("artist", album.artist_name.as_str())
        .optional(
            "artistId",
            album.artists.first().map(|(artist, _)| id(ARTIST, *artist)),
        )
        .optional("coverArt", album.artwork_id.map(|art| id(ARTWORK, art)))
        .attribute("songCount", album.song_count)
        .attribute("duration", seconds(album.duration_ms))
        .attribute("created", date_time(album.created_at))
        .optional("year", album.year)
        .optional("genre", album.genre.as_deref())
        .attribute("sortName", display_sort_name(&album.name))
        .optional("musicBrainzId", album.musicbrainz_id.as_deref())
        .attribute("isCompilation", album.compilation)
        .list("genres", genre_refs(&album.genres))
        .list("artists", artist_refs(&album.artists))
        .attribute("displayArtist", album.artist_name.as_str())
}

/// An album as a folder, for `getAlbumList` and `search2`. `getMusicDirectory` opens it.
pub fn album_child(album: &AlbumRow) -> Element {
    annotated(&album.annotation)
        .attribute("id", id(ALBUM, album.id))
        .optional(
            "parent",
            album.artists.first().map(|(artist, _)| id(ARTIST, *artist)),
        )
        .attribute("isDir", true)
        .attribute("title", album.name.as_str())
        .attribute("album", album.name.as_str())
        .attribute("artist", album.artist_name.as_str())
        .optional("year", album.year)
        .optional("genre", album.genre.as_deref())
        .optional("coverArt", album.artwork_id.map(|art| id(ARTWORK, art)))
        .attribute("duration", seconds(album.duration_ms))
        .attribute("created", date_time(album.created_at))
        .attribute("albumId", id(ALBUM, album.id))
        .attribute("mediaType", "album")
}

/// An artist with tags, for `getArtists`, `getArtist` and `search3`.
pub fn artist_id3(artist: &ArtistRow) -> Element {
    annotated(&artist.annotation)
        .attribute("id", id(ARTIST, artist.id))
        .attribute("name", artist.name.as_str())
        .attribute("coverArt", id(ARTIST, artist.id))
        .attribute("albumCount", artist.album_count)
        .attribute("sortName", display_sort_name(&artist.name))
        .optional("musicBrainzId", artist.musicbrainz_id.as_deref())
}

/// An artist for the folder-based endpoints. `getMusicDirectory` opens it.
pub fn artist(artist: &ArtistRow) -> Element {
    annotated(&artist.annotation)
        .attribute("id", id(ARTIST, artist.id))
        .attribute("name", artist.name.as_str())
}

fn annotated(annotation: &Annotation) -> Element {
    Element::new()
        .optional("starred", annotation.starred_at.map(date_time))
        .optional("userRating", annotation.rating)
        .optional("averageRating", annotation.average_rating)
        .optional("playCount", annotation.play_count)
        .optional("played", annotation.last_played.map(date_time))
}

/// A folder, as a `child` of another folder.
pub fn directory_child(directory: &DirectoryRow) -> Element {
    Element::new()
        .attribute("id", id(DIRECTORY, directory.id))
        .optional(
            "parent",
            directory.parent_id.map(|parent| id(DIRECTORY, parent)),
        )
        .attribute("isDir", true)
        .attribute("title", directory.name.as_str())
        .optional("coverArt", directory.artwork_id.map(|art| id(ARTWORK, art)))
        .optional("created", directory.created_at.map(date_time))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_carry_their_type() {
        assert_eq!(id(ALBUM, 7), "al-7");
        assert_eq!(ItemId::parse("al-7"), Some(ItemId::Album(7)));
        assert_eq!(ItemId::parse("ar-1"), Some(ItemId::Artist(1)));
        assert_eq!(ItemId::parse("tr-12"), Some(ItemId::Track(12)));
        assert_eq!(ItemId::parse("dir-3"), Some(ItemId::Directory(3)));
        assert_eq!(ItemId::parse("ca-4"), Some(ItemId::Artwork(4)));
        for bad in [
            "7", "al-", "al-x", "al--1", "al-0", "xx-1", "al-1 ", "AL-1", "al-+1",
        ] {
            assert_eq!(ItemId::parse(bad), None, "{bad}");
        }
        assert_eq!(parse("tr-5", ALBUM), None);
    }

    #[test]
    fn durations_round_to_seconds() {
        assert_eq!(seconds(0), 0);
        assert_eq!(seconds(499), 0);
        assert_eq!(seconds(500), 1);
        assert_eq!(seconds(61_400), 61);
    }
}
