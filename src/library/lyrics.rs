//! Lyrics from `.lrc` files and from tags, synced or plain. They are read when an app asks for
//! them, so a changed file counts at once and the database stays small.

use std::fs::{self, File};
use std::io::{self, BufReader, Read};
use std::path::Path;

use lofty::config::{ParseOptions, ParsingMode};
use lofty::file::TaggedFileExt;
use lofty::id3::v2::{
    Frame, FrameFlags, Id3v2Tag, SyncTextContentType, SynchronizedTextFrame, TimestampFormat,
};
use lofty::ogg::tag::VorbisComments;
use lofty::probe::Probe;
use lofty::tag::{ItemKey, Tag, TagType};

use crate::access::{Access, explain, is_denied};

/// The code for a language that is not known.
const UNKNOWN_LANGUAGE: &str = "und";
/// Far more than any lyrics need.
const MAX_SIZE: u64 = 1024 * 1024;
/// Tags at the start of LRC files that are not part of the lyrics.
const HEADERS: &[&str] = &[
    "ar", "ti", "al", "au", "lr", "by", "re", "tool", "ve", "la", "length", "offset", "#",
];

#[derive(Debug, PartialEq)]
pub struct Lyrics {
    pub language: String,
    /// Whether every line has a start.
    pub synced: bool,
    /// The names that the lyrics themselves give, if any.
    pub artist: Option<String>,
    pub title: Option<String>,
    pub lines: Vec<Line>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    /// In milliseconds from the start of the song.
    pub start: Option<i64>,
    pub text: String,
}

#[derive(Debug, Default)]
pub struct Found {
    /// Synced ones first, because many apps only show the first.
    pub lyrics: Vec<Lyrics>,
    /// Something could not be read because of missing permissions.
    pub denied: bool,
}

/// Every lyrics of a song: from the `.lrc` file with its name, then from its tags. Blocks.
pub fn load(song: &Path) -> Found {
    let mut found = Found::default();
    let mut all = Vec::new();
    for extension in ["lrc", "LRC"] {
        let path = song.with_extension(extension);
        match read_text(&path) {
            Ok(text) => {
                all.extend(parse(&text, UNKNOWN_LANGUAGE));
                break;
            }
            Err(error) => found.note(&error, &path),
        }
    }
    match File::open(song) {
        Ok(file) => match embedded(file) {
            Ok(lyrics) => all.extend(lyrics),
            Err(error) => {
                tracing::warn!("cannot read the lyrics in {}: {error}", song.display());
            }
        },
        Err(error) => found.note(&error, song),
    }
    for lyrics in all {
        // Taggers often write the same text to several places.
        let known = |other: &Lyrics| {
            other.lines == lyrics.lines
                && (other.language == lyrics.language || lyrics.language == UNKNOWN_LANGUAGE)
        };
        if !found.lyrics.iter().any(known) {
            found.lyrics.push(lyrics);
        }
    }
    found.lyrics.sort_by_key(|lyrics| !lyrics.synced);
    found
}

impl Found {
    fn note(&mut self, error: &io::Error, path: &Path) {
        if is_denied(error) {
            self.denied = true;
            tracing::error!(
                "cannot read the lyrics in {}: {}",
                path.display(),
                explain(error, path, Access::Read)
            );
        } else if error.kind() != io::ErrorKind::NotFound {
            tracing::warn!("cannot read the lyrics in {}: {error}", path.display());
        }
    }
}

fn read_text(path: &Path) -> io::Result<String> {
    // Before opening, because opening a pipe would wait for its other end.
    let metadata = fs::metadata(path)?;
    if !metadata.is_file() || metadata.len() > MAX_SIZE {
        return Err(io::Error::other("this is not a file of up to 1 MiB"));
    }
    let mut data = Vec::new();
    File::open(path)?.take(MAX_SIZE).read_to_end(&mut data)?;
    Ok(decode(&data))
}

/// UTF-8, or UTF-16 with a byte order mark. Anything else is an old file and read as Latin-1.
fn decode(data: &[u8]) -> String {
    let utf16 = |data: &[u8], unit: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| unit(pair))
            .collect();
        String::from_utf16_lossy(&units)
    };
    match data {
        [0xFF, 0xFE, rest @ ..] => utf16(rest, u16::from_le_bytes),
        [0xFE, 0xFF, rest @ ..] => utf16(rest, u16::from_be_bytes),
        [0xEF, 0xBB, 0xBF, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        _ => match std::str::from_utf8(data) {
            Ok(text) => text.to_owned(),
            Err(_) => data.iter().map(|&byte| char::from(byte)).collect(),
        },
    }
}

fn embedded(file: File) -> Result<Vec<Lyrics>, lofty::error::FileParseError> {
    let options = ParseOptions::new()
        .read_properties(false)
        .read_cover_art(false);
    let mut file = Probe::new(BufReader::new(file))
        .guess_file_type()?
        .options(options)
        .read()?;
    let types: Vec<TagType> = file.tags().iter().map(Tag::tag_type).collect();
    let mut lyrics = Vec::new();
    for tag in types.into_iter().filter_map(|kind| file.remove(kind)) {
        match tag.tag_type() {
            TagType::Id3v2 => lyrics.extend(from_id3(&Id3v2Tag::from(tag))),
            // The general tag does not know `SYNCEDLYRICS`.
            TagType::VorbisComments => {
                let comments = VorbisComments::from(tag);
                for key in ["SYNCEDLYRICS", "LYRICS", "UNSYNCEDLYRICS"] {
                    let texts = comments.get_all(key);
                    lyrics.extend(texts.filter_map(|text| parse(text, UNKNOWN_LANGUAGE)));
                }
            }
            _ => {
                for key in [ItemKey::Lyrics, ItemKey::UnsyncLyrics] {
                    let texts = tag.get_strings(key);
                    lyrics.extend(texts.filter_map(|text| parse(text, UNKNOWN_LANGUAGE)));
                }
            }
        }
    }
    Ok(lyrics)
}

fn from_id3(tag: &Id3v2Tag) -> Vec<Lyrics> {
    let synced = tag.into_iter().filter_map(|frame| match frame {
        Frame::Binary(frame) if frame.id().as_str() == "SYLT" => {
            let mode = ParsingMode::Relaxed;
            SynchronizedTextFrame::parse(&frame.data, mode, FrameFlags::default())
                .ok()
                .and_then(from_synced_frame)
        }
        _ => None,
    });
    // This frame often contains the text of an LRC file.
    let plain = tag
        .unsync_text()
        .filter_map(|frame| parse(&frame.content, &language(&frame.language)));
    synced.chain(plain).collect()
}

/// The frame holds lines, or syllables with a line break where a new line begins.
fn from_synced_frame(frame: SynchronizedTextFrame<'_>) -> Option<Lyrics> {
    let is_text = matches!(
        frame.content_type,
        SyncTextContentType::Lyrics | SyncTextContentType::TextTranscription
    );
    // Positions counted in MPEG frames are rare, and would need the whole file to convert.
    if !is_text || frame.timestamp_format != TimestampFormat::MS {
        return None;
    }
    let syllables = frame.content.iter().any(|(_, text)| text.contains('\n'));
    let mut lines: Vec<Line> = Vec::new();
    let mut begins = true;
    for (start, text) in &frame.content {
        let start = Some(i64::from(*start));
        for (n, part) in text.replace('\r', "").split('\n').enumerate() {
            if n > 0 {
                begins = true;
            }
            if part.is_empty() {
                continue;
            }
            match lines.last_mut() {
                Some(line) if !begins && syllables => line.text.push_str(part),
                _ => lines.push(Line {
                    start,
                    text: part.to_owned(),
                }),
            }
            begins = false;
        }
    }
    for line in &mut lines {
        line.text = line.text.trim().to_owned();
    }
    lines.sort_by_key(|line| line.start);
    has_text(&lines).then(|| Lyrics {
        language: language(&frame.language),
        synced: true,
        artist: None,
        title: None,
        lines,
    })
}

fn has_text(lines: &[Line]) -> bool {
    lines.iter().any(|line| !line.text.is_empty())
}

/// Three letters, or unknown. Taggers write `XXX` if they do not know the language.
fn language(code: &[u8]) -> String {
    match std::str::from_utf8(code) {
        Ok(code)
            if code.len() == 3
                && code.bytes().all(|byte| byte.is_ascii_alphabetic())
                && !code.eq_ignore_ascii_case("xxx") =>
        {
            code.to_ascii_lowercase()
        }
        _ => UNKNOWN_LANGUAGE.to_owned(),
    }
}

/// Reads LRC or plain text. `None` if there is no text in it.
fn parse(text: &str, language: &str) -> Option<Lyrics> {
    let mut lyrics = Lyrics {
        language: language.to_owned(),
        synced: false,
        artist: None,
        title: None,
        lines: Vec::new(),
    };
    let mut offset = 0;
    // The starts of each line. A repeated line has several.
    let mut rows: Vec<(Vec<i64>, String)> = Vec::new();
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    for line in text.split('\n') {
        let mut rest = line.trim_matches(|c: char| c.is_whitespace() || c == '\0');
        let mut starts = Vec::new();
        while let Some((start, after)) = leading_timestamp(rest) {
            starts.push(start);
            rest = after.trim_start();
        }
        if starts.is_empty()
            && let Some((name, value)) = header(rest)
        {
            match name.as_str() {
                "ar" => lyrics.artist = non_empty(value),
                "ti" => lyrics.title = non_empty(value),
                "la" => lyrics.language = non_empty(value).unwrap_or(lyrics.language),
                "offset" => offset = value.parse::<i32>().unwrap_or(0).into(),
                _ => {}
            }
            continue;
        }
        rows.push((starts, without_word_times(rest)));
    }

    lyrics.synced = rows.iter().any(|(starts, _)| !starts.is_empty());
    if lyrics.synced {
        let mut timed: Vec<(Vec<i64>, String)> = Vec::new();
        for (starts, text) in rows {
            if !starts.is_empty() {
                timed.push((starts, text));
            } else if !text.is_empty()
                && let Some((_, previous)) = timed.last_mut()
            {
                // The line before continues here.
                previous.push('\n');
                previous.push_str(&text);
            }
        }
        for (starts, text) in timed {
            lyrics.lines.extend(starts.into_iter().map(|start| Line {
                // A positive offset shows the lyrics sooner. It is applied here, because not
                // every app does it.
                start: Some((start - offset).max(0)),
                text: text.clone(),
            }));
        }
        lyrics.lines.sort_by_key(|line| line.start);
    } else {
        let lines = rows.into_iter().map(|(_, text)| Line { start: None, text });
        lyrics.lines = lines.skip_while(|line| line.text.is_empty()).collect();
        while lyrics.lines.last().is_some_and(|line| line.text.is_empty()) {
            lyrics.lines.pop();
        }
    }
    has_text(&lyrics.lines).then_some(lyrics)
}

fn non_empty(text: &str) -> Option<String> {
    (!text.is_empty()).then(|| text.to_owned())
}

/// `[01:02.03]` at the start of a line, and what follows.
fn leading_timestamp(line: &str) -> Option<(i64, &str)> {
    let (inner, after) = line.strip_prefix('[')?.split_once(']')?;
    Some((timestamp(inner)?, after))
}

/// A line that is only `[ar:Somebody]`. Others, such as `[Verse 1: Somebody]`, are text.
fn header(line: &str) -> Option<(String, &str)> {
    let inner = line.strip_prefix('[')?.strip_suffix(']')?;
    let (name, value) = inner.split_once(':')?;
    let name = name.trim().to_ascii_lowercase();
    HEADERS
        .contains(&name.as_str())
        .then(|| (name, value.trim()))
}

/// Milliseconds in `mm:ss`, `mm:ss.f`, `mm:ss:ff` or `hh:mm:ss.fff`.
fn timestamp(text: &str) -> Option<i64> {
    let number = |digits: &str| -> Option<i64> {
        let valid = (1..=4).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit());
        valid.then(|| digits.parse().ok()).flatten()
    };
    let text = text.trim();
    let (clock, fraction) = match text.split_once(['.', ',']) {
        Some((clock, fraction)) => (clock, fraction),
        None if text.matches(':').count() == 2 => text.rsplit_once(':')?,
        None => (text, "0"),
    };
    let fraction = match fraction.len() {
        1 => number(fraction)? * 100,
        2 => number(fraction)? * 10,
        3 => number(fraction)?,
        _ => return None,
    };
    let parts: Vec<i64> = clock.split(':').map(number).collect::<Option<_>>()?;
    let seconds = match parts[..] {
        [minutes, seconds] => minutes * 60 + seconds,
        [hours, minutes, seconds] => (hours * 60 + minutes) * 60 + seconds,
        _ => return None,
    };
    Some(seconds * 1000 + fraction)
}

/// Removes the times of single words, such as `<00:12.34>`.
fn without_word_times(line: &str) -> String {
    let mut text = String::new();
    let mut rest = line;
    while let Some((before, after)) = rest.split_once('<') {
        text.push_str(before);
        match after.split_once('>') {
            Some((inner, after)) if timestamp(inner).is_some() => rest = after,
            _ => {
                text.push('<');
                rest = after;
            }
        }
    }
    text.push_str(rest);
    text.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use lofty::TextEncoding;
    use lofty::config::WriteOptions;
    use lofty::id3::v2::{BinaryFrame, FrameId, UnsynchronizedTextFrame};
    use lofty::tag::{Accessor, TagExt};

    use super::*;
    use crate::library::tests::{FORMATS, basic, push, write_track};

    fn synced(lines: &[(i64, &str)]) -> Vec<Line> {
        lines
            .iter()
            .map(|&(start, text)| Line {
                start: Some(start),
                text: text.to_owned(),
            })
            .collect()
    }

    fn plain(lines: &[&str]) -> Vec<Line> {
        lines
            .iter()
            .map(|&text| Line {
                start: None,
                text: text.to_owned(),
            })
            .collect()
    }

    #[test]
    fn lrc_text_becomes_ordered_lines() {
        let lyrics = parse(
            "[ar: Ann]\r\n[ti:Song]\r\n[al:Album]\r\n[la:hu]\r\n\r\n\
             [00:10.50]Second\r\n[00:01.2][01:02:03] Chorus\r\n\
             [00:12.345]<00:12.40>Word <00:12.80>by word < 3\r\nand more\r\n[00:20]\r\n",
            UNKNOWN_LANGUAGE,
        )
        .unwrap();
        assert!(lyrics.synced);
        assert_eq!(lyrics.language, "hu");
        assert_eq!(lyrics.artist.as_deref(), Some("Ann"));
        assert_eq!(lyrics.title.as_deref(), Some("Song"));
        assert_eq!(
            lyrics.lines,
            synced(&[
                (1_200, "Chorus"),
                (10_500, "Second"),
                (12_345, "Word by word < 3\nand more"),
                (20_000, ""),
                (62_030, "Chorus"),
            ])
        );
    }

    #[test]
    fn a_positive_offset_shows_lines_sooner() {
        let lines = |offset: &str| {
            let text = format!("[00:01.00]a\n[00:05.00]b\n[offset:{offset}]");
            parse(&text, "und").unwrap().lines
        };
        assert_eq!(lines("+1500"), synced(&[(0, "a"), (3_500, "b")]));
        assert_eq!(lines("-1500"), synced(&[(2_500, "a"), (6_500, "b")]));
        assert_eq!(lines("soon"), synced(&[(1_000, "a"), (5_000, "b")]));
    }

    #[test]
    fn other_text_is_plain() {
        let lyrics = parse(
            "\n[by:someone]\n[Verse 1: Ann]\nHello\n\n[Chorus]\nLa la\n\n",
            "eng",
        );
        let lyrics = lyrics.unwrap();
        assert!(!lyrics.synced);
        assert_eq!(lyrics.language, "eng");
        assert_eq!(
            lyrics.lines,
            plain(&["[Verse 1: Ann]", "Hello", "", "[Chorus]", "La la"])
        );
        for nothing in [
            "",
            " \n\r\n",
            "[ar:Ann]\n[ti:Song]",
            "[00:01.00]\n[00:02.00] ",
        ] {
            assert_eq!(parse(nothing, "und"), None, "{nothing}");
        }
    }

    #[test]
    fn timestamps() {
        assert_eq!(timestamp("00:00"), Some(0));
        assert_eq!(timestamp("90:01.5"), Some(5_401_500));
        assert_eq!(timestamp("01:00:00.250"), Some(3_600_250));
        for bad in [
            "",
            ":",
            "1",
            "00:",
            "a:b",
            "00:01.",
            "00:01.1234",
            "-1:00",
            "1:2:3:4",
            "99999:00",
            "ar:Ann",
            "00:０1",
        ] {
            assert_eq!(timestamp(bad), None, "{bad}");
        }
    }

    #[test]
    fn text_encodings_are_recognized() {
        let utf16 = |unit: fn(u16) -> [u8; 2]| -> Vec<u8> {
            "\u{feff}Árvíztűrő".encode_utf16().flat_map(unit).collect()
        };
        assert_eq!(decode("Árvíztűrő".as_bytes()), "Árvíztűrő");
        assert_eq!(decode("\u{feff}Árvíztűrő".as_bytes()), "Árvíztűrő");
        assert_eq!(decode(&utf16(u16::to_le_bytes)), "Árvíztűrő");
        assert_eq!(decode(&utf16(u16::to_be_bytes)), "Árvíztűrő");
        assert_eq!(decode(b"caf\xE9"), "café");
    }

    #[test]
    fn every_format_has_embedded_lyrics() {
        let dir = tempfile::tempdir().unwrap();
        for format in FORMATS {
            let path = dir.path().join(format!("song.{format}"));
            write_track(&path, format, |tag| {
                tag.set_title("Song".to_owned());
                push(tag, ItemKey::UnsyncLyrics, "One\nTwo");
            });
            let found = load(&path);
            assert_eq!(found.lyrics.len(), 1, "{format}: {found:?}");
            assert_eq!(found.lyrics[0].lines, plain(&["One", "Two"]), "{format}");
            assert_eq!(found.lyrics[0].language, "und", "{format}");
        }
    }

    #[test]
    fn vorbis_comments_have_a_field_for_synced_lyrics() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("song.flac");
        write_track(&path, "flac", basic("Song", "Ann", "Album"));
        let mut comments = VorbisComments::new();
        comments.push("UNSYNCEDLYRICS".to_owned(), "One".to_owned());
        comments.push("SYNCEDLYRICS".to_owned(), "[00:01.00]One".to_owned());
        comments
            .save_to_path(&path, WriteOptions::default())
            .unwrap();
        let found = load(&path);
        assert_eq!(found.lyrics.len(), 2, "{found:?}");
        assert_eq!(found.lyrics[0].lines, synced(&[(1_000, "One")]));
        assert_eq!(found.lyrics[1].lines, plain(&["One"]));
    }

    #[test]
    fn id3_frames_keep_languages_and_times() {
        let frame = |language: &[u8; 3], content: &[(u32, &str)]| {
            let content = content.iter().map(|&(at, text)| (at, text.to_owned()));
            let data = SynchronizedTextFrame::new(
                TextEncoding::UTF8,
                *language,
                TimestampFormat::MS,
                SyncTextContentType::Lyrics,
                None,
                content.collect(),
            )
            .as_bytes(WriteOptions::default())
            .unwrap();
            Frame::Binary(BinaryFrame::new(
                FrameId::Valid(Cow::Borrowed("SYLT")),
                data,
            ))
        };
        let mut tag = Id3v2Tag::new();
        tag.insert(frame(
            b"eng",
            &[
                (900, "\nHel"),
                (1_100, "lo "),
                (1_300, "you"),
                (2_000, "\nBye"),
            ],
        ));
        for (language, text) in [(*b"XXX", "Hello you"), (*b"hun", "Szia")] {
            tag.insert(Frame::UnsynchronizedText(UnsynchronizedTextFrame::new(
                TextEncoding::UTF8,
                language,
                "",
                text,
            )));
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("song.mp3");
        write_track(&path, "mp3", basic("Song", "Ann", "Album"));
        tag.save_to_path(&path, WriteOptions::default()).unwrap();

        let found = load(&path);
        let mut languages: Vec<_> = found
            .lyrics
            .iter()
            .map(|lyrics| (lyrics.language.as_str(), lyrics.synced))
            .collect();
        // The order of the plain ones has no meaning.
        languages[1..].sort_unstable();
        assert_eq!(languages, [("eng", true), ("hun", false), ("und", false)]);
        assert_eq!(
            found.lyrics[0].lines,
            synced(&[(900, "Hello you"), (2_000, "Bye")])
        );

        let lines = SynchronizedTextFrame::new(
            TextEncoding::UTF8,
            *b"eng",
            TimestampFormat::MS,
            SyncTextContentType::Lyrics,
            None,
            vec![(5, "One".to_owned()), (9, "Two".to_owned())],
        );
        assert_eq!(
            from_synced_frame(lines).unwrap().lines,
            synced(&[(5, "One"), (9, "Two")])
        );
    }

    #[test]
    fn files_and_tags_are_combined() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("No. 1.mp3");
        write_track(&path, "mp3", |tag| {
            push(tag, ItemKey::UnsyncLyrics, "[00:01.00]One");
        });
        let lrc = dir.path().join("No. 1.lrc");
        // The synced lyrics in the tag win over the plain file.
        fs::write(&lrc, "One").unwrap();
        let found = load(&path);
        assert_eq!(found.lyrics[0].lines, synced(&[(1_000, "One")]));
        assert_eq!(found.lyrics[1].lines, plain(&["One"]));
        // A changed file counts at once, and the same text is listed once.
        fs::write(&lrc, "[00:01.00]One").unwrap();
        assert_eq!(load(&path).lyrics.len(), 1);
        fs::write(&lrc, vec![b'x'; 2 * 1024 * 1024]).unwrap();
        assert_eq!(load(&path).lyrics.len(), 1);
        // Broken or missing files give no lyrics.
        fs::write(&path, b"nothing").unwrap();
        fs::remove_file(&lrc).unwrap();
        assert!(load(&path).lyrics.is_empty());
        assert!(load(&dir.path().join("gone.mp3")).lyrics.is_empty());
    }
}
