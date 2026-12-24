//! Reading tags and audio properties with lofty.

use std::io::Seek;
use std::path::Path;

use lofty::config::ParseOptions;
use lofty::file::{AudioFile, FileType, TaggedFile, TaggedFileExt};
use lofty::id3::v2::Id3v2Tag;
use lofty::mp4::{Mp4Codec, Mp4File};
use lofty::mpeg::MpegFile;
use lofty::picture::PictureType;
use lofty::probe::Probe;
use lofty::tag::{Accessor, ItemKey, Tag};
use sha2::{Digest, Sha256};

/// The file extensions the scanner reads, with their content types.
const AUDIO_TYPES: &[(&str, &str)] = &[
    ("mp3", "audio/mpeg"),
    ("flac", "audio/flac"),
    ("ogg", "audio/ogg"),
    ("oga", "audio/ogg"),
    ("opus", "audio/ogg"),
    ("m4a", "audio/mp4"),
    ("m4b", "audio/mp4"),
    ("aac", "audio/aac"),
    ("wav", "audio/wav"),
    ("aif", "audio/aiff"),
    ("aiff", "audio/aiff"),
    ("wv", "audio/x-wavpack"),
    ("ape", "audio/x-ape"),
    ("mpc", "audio/x-musepack"),
];

/// The content type of an audio file, if the scanner reads files with this extension.
pub fn audio_type(extension: &str) -> Option<&'static str> {
    AUDIO_TYPES
        .iter()
        .find(|(known, _)| extension.eq_ignore_ascii_case(known))
        .map(|(_, content_type)| *content_type)
}

/// What one audio file says about itself. Missing tags are `None` or empty.
#[derive(Debug, Default)]
pub struct Tags {
    pub title: Option<String>,
    pub artists: Vec<String>,
    /// The artist tag as written, such as "A feat. B", for display.
    pub artist_display: Option<String>,
    pub album: Option<String>,
    pub album_artists: Vec<String>,
    pub album_artist_display: Option<String>,
    /// MusicBrainz IDs of the artists and album artists, in their order.
    pub artist_ids: Vec<String>,
    pub album_artist_ids: Vec<String>,
    pub track: Option<u32>,
    pub disc: Option<u32>,
    pub year: Option<u16>,
    pub genres: Vec<String>,
    pub compilation: bool,
    pub release_id: Option<String>,
    pub recording_id: Option<String>,
    pub duration_ms: u64,
    /// In kbit/s.
    pub bitrate: Option<u32>,
    pub sample_rate: Option<u32>,
    pub bit_depth: Option<u8>,
    pub channels: Option<u8>,
    pub replay_gain: ReplayGain,
    pub picture: Option<Image>,
}

/// How much louder or quieter to play a song, alone or as a part of its album, in dB. The peaks
/// are the highest samples, where 1 is full scale.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct ReplayGain {
    pub track_gain: Option<f64>,
    pub album_gain: Option<f64>,
    pub track_peak: Option<f64>,
    pub album_peak: Option<f64>,
}

impl ReplayGain {
    /// Each value comes from the first tag that has it. An MP3 file can have its other tags in
    /// ID3 and these in APE, where `mp3gain` writes them.
    fn from_tags(tags: &[&Tag]) -> Self {
        let find = |key, parse: fn(&str) -> Option<f64>| {
            tags.iter()
                .find_map(|tag| tag.get_strings(key).find_map(parse))
        };
        // Opus has its own tags, and its standard forbids the usual ones.
        Self {
            track_gain: find(ItemKey::R128TrackGain, r128_gain)
                .or_else(|| find(ItemKey::ReplayGainTrackGain, gain)),
            album_gain: find(ItemKey::R128AlbumGain, r128_gain)
                .or_else(|| find(ItemKey::ReplayGainAlbumGain, gain)),
            track_peak: find(ItemKey::ReplayGainTrackPeak, peak),
            album_peak: find(ItemKey::ReplayGainAlbumPeak, peak),
        }
    }
}

/// No real song needs a larger change, and a wrong one could be painfully loud.
const MAX_GAIN: f64 = 64.0;
/// ReplayGain 2 aims at -18 LUFS, and the Opus tags at -23.
const R128_OFFSET: f64 = 5.0;

/// A gain such as `-7.03 dB`. The unit may be missing.
fn gain(text: &str) -> Option<f64> {
    let text = text.trim_matches(|c: char| c.is_whitespace() || c == '\0');
    let number = text
        .trim_end_matches(['d', 'D', 'b', 'B'])
        .trim_end()
        .parse()
        .ok()?;
    // Also refuses what is not a number, which JSON cannot hold.
    (-MAX_GAIN..=MAX_GAIN).contains(&number).then_some(number)
}

/// A gain of the Opus tags, in steps of 1/256 dB, as the ReplayGain that sounds the same.
fn r128_gain(text: &str) -> Option<f64> {
    let steps: i16 = clean(text)?.parse().ok()?;
    let number = f64::from(steps) / 256.0 + R128_OFFSET;
    (-MAX_GAIN..=MAX_GAIN).contains(&number).then_some(number)
}

/// Lossy formats can have peaks above 1. Zero says nothing, and apps might divide by it.
fn peak(text: &str) -> Option<f64> {
    let number: f64 = clean(text)?.parse().ok()?;
    (number.is_finite() && number > 0.0).then_some(number)
}

/// An image, identified by the hash of its content.
#[derive(Debug, Clone, PartialEq)]
pub struct Image {
    pub hash: [u8; 32],
    pub mime_type: &'static str,
}

impl Image {
    /// JPEG, PNG and WebP only, recognized by their content.
    pub fn from_bytes(data: &[u8]) -> Option<Self> {
        let mime_type = image_type(data)?;
        Some(Self {
            hash: Sha256::digest(data).into(),
            mime_type,
        })
    }
}

pub fn image_type(data: &[u8]) -> Option<&'static str> {
    if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if data.len() >= 12 && data.starts_with(b"RIFF") && &data[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

/// How a song is stored, in the names that OpenSubsonic uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Format {
    pub container: &'static str,
    pub codec: &'static str,
}

/// Looks into the file, because an extension such as `m4a` stands for several codecs.
pub fn format(path: &Path) -> Result<Format, lofty::error::FileParseError> {
    let probe = Probe::open(path)?.guess_file_type()?;
    let (container, codec) = match probe.file_type() {
        Some(FileType::Mpeg) => ("mp3", "mp3"),
        Some(FileType::Flac) => ("flac", "flac"),
        Some(FileType::Vorbis) => ("ogg", "vorbis"),
        Some(FileType::Opus) => ("ogg", "opus"),
        Some(FileType::Speex) => ("ogg", "speex"),
        Some(FileType::Aac) => ("aac", "aac"),
        Some(FileType::Wav) => ("wav", "pcm"),
        Some(FileType::Aiff) => ("aiff", "pcm"),
        Some(FileType::WavPack) => ("wv", "wv"),
        Some(FileType::Ape) => ("ape", "ape"),
        Some(FileType::Mpc) => ("mpc", "mpc"),
        Some(FileType::Mp4) => {
            let mut reader = probe.into_inner();
            reader.rewind()?;
            let file = Mp4File::read_from(&mut reader, ParseOptions::new())?;
            let codec = match file.properties().codec() {
                Some(Mp4Codec::AAC) => "aac",
                Some(Mp4Codec::ALAC) => "alac",
                Some(Mp4Codec::FLAC) => "flac",
                Some(Mp4Codec::MP3) => "mp3",
                _ => "unknown",
            };
            ("mp4", codec)
        }
        _ => ("unknown", "unknown"),
    };
    Ok(Format { container, codec })
}

/// Reads tags, properties and the embedded cover. The format comes from the content.
pub fn read(path: &Path) -> Result<Tags, lofty::error::FileParseError> {
    let probe = Probe::open(path)?.guess_file_type()?;
    let mut ids = MusicBrainzIds::default();
    let file: TaggedFile = if probe.file_type() == Some(FileType::Mpeg) {
        let mut reader = probe.into_inner();
        reader.rewind()?;
        let mpeg = MpegFile::read_from(&mut reader, ParseOptions::new())?;
        if let Some(tag) = mpeg.id3v2() {
            ids = MusicBrainzIds::from_vorbis_names(tag);
        }
        mpeg.into()
    } else {
        probe.read()?
    };
    let properties = file.properties();
    let mut tags = Tags {
        duration_ms: u64::try_from(properties.duration().as_millis()).unwrap_or(u64::MAX),
        bitrate: properties.audio_bitrate().or(properties.overall_bitrate()),
        sample_rate: properties.sample_rate(),
        bit_depth: properties.bit_depth(),
        channels: properties.channels(),
        ..Tags::default()
    };
    if let Some(tag) = file.primary_tag().or_else(|| file.first_tag()) {
        read_tag(tag, &mut tags);
    }
    let primary = file.primary_tag();
    let all: Vec<&Tag> = primary.into_iter().chain(file.tags()).collect();
    tags.replay_gain = ReplayGain::from_tags(&all);
    tags.release_id = tags.release_id.or(ids.release);
    tags.recording_id = tags.recording_id.or(ids.recording);
    if tags.artist_ids.is_empty() {
        tags.artist_ids = ids.artists;
    }
    if tags.album_artist_ids.is_empty() {
        tags.album_artist_ids = ids.album_artists;
    }
    Ok(tags)
}

/// MusicBrainz IDs in ID3 frames named the Vorbis way, as ffmpeg writes them when it converts
/// a FLAC file. lofty only knows the names MusicBrainz Picard uses in ID3, such as
/// `MusicBrainz Album Id`.
#[derive(Default)]
struct MusicBrainzIds {
    release: Option<String>,
    recording: Option<String>,
    artists: Vec<String>,
    album_artists: Vec<String>,
}

impl MusicBrainzIds {
    fn from_vorbis_names(tag: &Id3v2Tag) -> Self {
        let text = |name| tag.get_user_text(name).and_then(clean);
        Self {
            release: text("MUSICBRAINZ_ALBUMID"),
            recording: text("MUSICBRAINZ_TRACKID"),
            artists: musicbrainz_ids(tag.get_user_text("MUSICBRAINZ_ARTISTID")),
            album_artists: musicbrainz_ids(tag.get_user_text("MUSICBRAINZ_ALBUMARTISTID")),
        }
    }
}

fn read_tag(tag: &Tag, tags: &mut Tags) {
    let text = |key| tag.get_string(key).and_then(clean);
    let list = |key| -> Vec<String> { tag.get_strings(key).filter_map(clean).collect() };

    tags.title = tag.title().as_deref().and_then(clean);
    tags.artist_display = text(ItemKey::TrackArtist);
    tags.artists = first_list(list(ItemKey::TrackArtists), list(ItemKey::TrackArtist));
    tags.album = tag.album().as_deref().and_then(clean);
    tags.album_artist_display = text(ItemKey::AlbumArtist);
    tags.album_artists = first_list(list(ItemKey::AlbumArtists), list(ItemKey::AlbumArtist));
    tags.track = tag.track().filter(|&n| n > 0);
    tags.disc = tag.disk().filter(|&n| n > 0);
    tags.year = tag
        .date()
        .map(|date| date.year)
        .or_else(|| {
            [ItemKey::Year, ItemKey::ReleaseDate]
                .into_iter()
                .find_map(|key| year(tag.get_string(key)?))
        })
        .filter(|&year| year > 0);
    tags.genres = list(ItemKey::Genre);
    tags.compilation = text(ItemKey::FlagCompilation)
        .is_some_and(|flag| matches!(flag.to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
    tags.release_id = text(ItemKey::MusicBrainzReleaseId);
    tags.recording_id = text(ItemKey::MusicBrainzRecordingId);
    tags.artist_ids = musicbrainz_ids(tag.get_strings(ItemKey::MusicBrainzArtistId));
    tags.album_artist_ids = musicbrainz_ids(tag.get_strings(ItemKey::MusicBrainzReleaseArtistId));

    let pictures = tag.pictures();
    let cover = pictures
        .iter()
        .find(|picture| picture.pic_type() == PictureType::CoverFront)
        .into_iter()
        .chain(pictures);
    tags.picture = cover
        .filter_map(|picture| Image::from_bytes(picture.data()))
        .next();
}

/// The IDs in one or several values, in lower case. Some formats join several into one value.
/// If one is not an ID, their order cannot be trusted, so there are none.
fn musicbrainz_ids<'a>(values: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let ids: Vec<String> = values
        .into_iter()
        .flat_map(|value| value.split(['/', ';', '\0']))
        .filter_map(clean)
        .map(|id| id.to_ascii_lowercase())
        .collect();
    if ids.iter().all(|id| is_musicbrainz_id(id)) {
        ids
    } else {
        Vec::new()
    }
}

pub fn is_musicbrainz_id(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(n, byte)| match n {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

/// Trimmed, and `None` if nothing is left.
fn clean(text: &str) -> Option<String> {
    let text = text.trim_matches(|c: char| c.is_whitespace() || c == '\0');
    (!text.is_empty()).then(|| text.to_owned())
}

/// The multi-value tag if it is there, otherwise the single one. Repeated names count once.
fn first_list(preferred: Vec<String>, fallback: Vec<String>) -> Vec<String> {
    let mut names = if preferred.is_empty() {
        fallback
    } else {
        preferred
    };
    let mut seen = Vec::new();
    names.retain(|name| {
        let new = !seen.contains(name);
        seen.push(name.clone());
        new
    });
    names
}

/// The year at the start of a date such as `2024` or `2024-05-01`.
fn year(text: &str) -> Option<u16> {
    let digits: String = text.trim().chars().take(4).collect();
    if digits.len() == 4 && digits.chars().all(|c| c.is_ascii_digit()) {
        digits.parse().ok()
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_types_are_known_by_extension() {
        assert_eq!(audio_type("MP3"), Some("audio/mpeg"));
        assert_eq!(audio_type("opus"), Some("audio/ogg"));
        assert_eq!(audio_type("txt"), None);
        assert_eq!(audio_type(""), None);
    }

    #[test]
    fn images_are_recognized_by_content() {
        assert_eq!(image_type(b"\xFF\xD8\xFF\xE0rest"), Some("image/jpeg"));
        assert_eq!(image_type(b"\x89PNG\r\n\x1a\nrest"), Some("image/png"));
        assert_eq!(image_type(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(image_type(b"RIFF\0\0\0\0WAVE"), None);
        assert_eq!(image_type(b"GIF89a"), None);
        assert_eq!(image_type(b""), None);
        let image = Image::from_bytes(b"\x89PNG\r\n\x1a\n").unwrap();
        assert_eq!(image.mime_type, "image/png");
        assert_ne!(image.hash, [0; 32]);
    }

    #[test]
    fn years_come_from_the_start_of_dates() {
        assert_eq!(year("2024"), Some(2024));
        assert_eq!(year(" 1999-05-01"), Some(1999));
        assert_eq!(year("99"), None);
        assert_eq!(year("abcd"), None);
        assert_eq!(year("２０２４"), None);
    }

    #[test]
    fn gains_and_peaks_are_checked() {
        assert_eq!(gain("-7.03 dB"), Some(-7.03));
        assert_eq!(gain(" +2.5DB\0"), Some(2.5));
        assert_eq!(gain("0"), Some(0.0));
        for bad in [
            "", "dB", "loud", "NaN", "inf", "-inf dB", "900 dB", "1,5 dB",
        ] {
            assert_eq!(gain(bad), None, "{bad}");
        }
        assert_eq!(r128_gain("0"), Some(5.0));
        assert_eq!(r128_gain("-1408"), Some(-0.5));
        for bad in ["", "-1.5", "40000", "32767", "-3 dB"] {
            assert_eq!(r128_gain(bad), None, "{bad}");
        }
        assert_eq!(peak("0.988553"), Some(0.988553));
        assert_eq!(peak(" 1.2 "), Some(1.2));
        for bad in ["", "0", "-1", "NaN", "inf"] {
            assert_eq!(peak(bad), None, "{bad}");
        }
    }

    #[test]
    fn musicbrainz_ids_are_split_and_checked() {
        let a = "0a1b2c3d-0000-1111-2222-333344445555";
        let b = "ffffffff-ffff-ffff-ffff-ffffffffffff";
        assert_eq!(musicbrainz_ids([a, b]), [a, b]);
        let joined = format!("{}/ {b}\0", a.to_uppercase());
        assert_eq!(musicbrainz_ids([joined.as_str()]), [a, b]);
        for bad in ["x", "0a1b2c3d000011112222333344445555", &a[1..]] {
            assert!(musicbrainz_ids([a, bad]).is_empty(), "{bad}");
        }
    }

    #[test]
    fn lists_keep_order_without_repeats() {
        let names = |list: &[&str]| list.iter().map(|&s| s.to_owned()).collect::<Vec<_>>();
        assert_eq!(
            first_list(names(&["a", "b", "a"]), names(&["c"])),
            ["a", "b"]
        );
        assert_eq!(first_list(Vec::new(), names(&["c"])), ["c"]);
        assert_eq!(clean("  x \0"), Some("x".to_owned()));
        assert_eq!(clean(" \0 "), None);
    }
}
