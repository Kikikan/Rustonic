//! Scans of generated music folders. ffmpeg creates the audio and lofty writes the tags, so no
//! recorded music enters the repository.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64};

use lofty::config::{ParseOptions, WriteOptions};
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::id3::v2::Id3v2Tag;
use lofty::mpeg::MpegFile;
use lofty::picture::{MimeType, Picture, PictureType};
use lofty::tag::{Accessor, ItemKey, ItemValue, Tag, TagExt, TagItem, TagType};
use rusqlite::{Connection, params};
use tempfile::TempDir;

use super::scan::{self, Folder, Report, UNKNOWN_ALBUM, UNKNOWN_ARTIST, VARIOUS_ARTISTS};
use crate::db::Db;
use crate::db::library as stored;

pub const FORMATS: &[&str] = &["mp3", "flac", "ogg", "opus", "m4a"];

/// A small JPEG header; enough for the scanner, which only recognizes the type.
pub const JPEG: &[u8] = b"\xFF\xD8\xFF\xE0\0\x10JFIF\0cover one";
pub const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDRcover two";

/// One second of a tone per format, made once per test run.
fn base(format: &str) -> PathBuf {
    static DIR: OnceLock<TempDir> = OnceLock::new();
    let dir = DIR.get_or_init(|| {
        let dir = TempDir::new().unwrap();
        for (index, format) in FORMATS.iter().enumerate() {
            let codec = match *format {
                "mp3" => "libmp3lame",
                "flac" => "flac",
                "ogg" => "libvorbis",
                "opus" => "libopus",
                _ => "aac",
            };
            let frequency = 440 + 110 * index;
            let output = Command::new("ffmpeg")
                .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
                .arg(format!("sine=frequency={frequency}:duration=1"))
                .args(["-c:a", codec, "-map_metadata", "-1"])
                .arg(dir.path().join(format!("base.{format}")))
                .output()
                .expect("ffmpeg must be installed to run the scanner tests");
            assert!(output.status.success(), "{output:?}");
        }
        dir
    });
    dir.path().join(format!("base.{format}"))
}

/// Writes an audio file and gives `edit` its primary tag to fill.
pub fn write_track(path: &Path, format: &str, edit: impl FnOnce(&mut Tag)) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::copy(base(format), path).unwrap();
    let file = lofty::read_from_path(path).unwrap();
    let mut tag = Tag::new(file.primary_tag_type());
    edit(&mut tag);
    tag.save_to_path(path, WriteOptions::default()).unwrap();
}

/// Sets the usual tags.
pub fn basic(title: &str, artist: &str, album: &str) -> impl FnOnce(&mut Tag) {
    let (title, artist, album) = (title.to_owned(), artist.to_owned(), album.to_owned());
    move |tag: &mut Tag| {
        tag.set_title(title);
        tag.set_artist(artist);
        tag.set_album(album);
    }
}

pub fn push(tag: &mut Tag, key: ItemKey, value: &str) {
    tag.push(TagItem::new(key, ItemValue::Text(value.to_owned())));
}

struct Library {
    dir: TempDir,
    db: Db,
    folder: Folder,
}

impl Library {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let music = dir.path().join("music");
        fs::create_dir(&music).unwrap();
        let db = Db::open(&dir.path().join("test.db")).unwrap();
        let folder = Self::folder(&db, "Music", &music);
        Self { dir, db, folder }
    }

    fn folder(db: &Db, name: &str, path: &Path) -> Folder {
        let configured = [(name.to_owned(), path.display().to_string())];
        let ids = db
            .write_blocking(|c| stored::sync_folders(c, &configured))
            .unwrap();
        Folder {
            id: ids[0],
            name: name.to_owned(),
            path: path.to_owned(),
            groups: None,
        }
    }

    fn music(&self) -> PathBuf {
        self.folder.path.clone()
    }

    fn add(&self, path: &str, format: &str, edit: impl FnOnce(&mut Tag)) {
        write_track(&self.music().join(path), format, edit);
    }

    fn scan(&self) -> Report {
        self.scan_folders(std::slice::from_ref(&self.folder))
    }

    fn scan_folders(&self, folders: &[Folder]) -> Report {
        let report = scan::scan(
            &self.db,
            folders,
            &AtomicU64::new(0),
            &AtomicBool::new(false),
        );
        report.unwrap()
    }

    fn connection(&self) -> Connection {
        Connection::open(self.dir.path().join("test.db")).unwrap()
    }

    fn one<T: rusqlite::types::FromSql>(&self, sql: &str, value: &str) -> T {
        self.connection()
            .query_row(sql, [value], |row| row.get(0))
            .unwrap()
    }

    fn count(&self, sql: &str) -> i64 {
        self.connection()
            .query_row(sql, [], |row| row.get(0))
            .unwrap()
    }

    /// The ID of the track at this path, and whether it is missing.
    fn track(&self, path: &str) -> (i64, bool) {
        self.connection()
            .query_row(
                "SELECT id, missing_since IS NOT NULL FROM tracks WHERE path = ?1",
                [path],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap()
    }

    fn visible_tracks(&self) -> i64 {
        self.count("SELECT count(*) FROM tracks WHERE missing_since IS NULL")
    }
}

#[test]
fn every_format_gives_the_expected_catalogue() {
    let library = Library::new();
    for (index, format) in FORMATS.iter().enumerate() {
        let number = u32::try_from(index + 1).unwrap();
        library.add(
            &format!("Ann/Formats/{number:02}.{format}"),
            format,
            |tag| {
                basic(&format!("Song {format}"), "Ann", "Formats")(tag);
                push(tag, ItemKey::AlbumArtist, "Ann");
                tag.set_track(number);
                tag.set_disk(1);
                tag.set_genre("Jazz".to_owned());
                push(tag, ItemKey::Year, "2020");
                push(tag, ItemKey::RecordingDate, "2020");
            },
        );
    }
    let report = library.scan();
    assert_eq!(report.tags_read, 5);
    assert_eq!(report.failed, 0);

    let connection = library.connection();
    let mut statement = connection
        .prepare(
            "SELECT tracks.title, tracks.artist_name, albums.name, albums.artist_name,
                 track_number, disc_number, tracks.year, tracks.duration_ms, bitrate, sample_rate,
                 channels, suffix, content_type, genres.name
             FROM tracks JOIN albums ON albums.id = album_id
                 JOIN track_genres ON track_id = tracks.id JOIN genres ON genres.id = genre_id
             ORDER BY track_number",
        )
        .unwrap();
    let rows: Vec<_> = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, Option<i64>>(5)?,
                row.get::<_, Option<i64>>(6)?,
                row.get::<_, i64>(7)?,
                row.get::<_, Option<i64>>(8)?,
                row.get::<_, Option<i64>>(9)?,
                row.get::<_, Option<i64>>(10)?,
                row.get::<_, String>(11)?,
                row.get::<_, String>(12)?,
                row.get::<_, String>(13)?,
            ))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(rows.len(), 5);
    for (row, format) in rows.iter().zip(FORMATS) {
        assert_eq!(row.0, format!("Song {format}"));
        assert_eq!(
            (row.1.as_str(), row.2.as_str(), row.3.as_str()),
            ("Ann", "Formats", "Ann")
        );
        assert_eq!(row.5, Some(1), "{format}");
        assert_eq!(row.6, Some(2020), "{format}");
        assert!((900..=1200).contains(&row.7), "{format}: {} ms", row.7);
        assert!(row.8.is_some_and(|bitrate| bitrate > 0), "{format}");
        assert!(row.9.is_some_and(|rate| rate >= 8000), "{format}");
        assert_eq!(row.10, Some(1), "{format}");
        assert_eq!(row.11, *format);
        let expected_type = match *format {
            "mp3" => "audio/mpeg",
            "flac" => "audio/flac",
            "m4a" => "audio/mp4",
            _ => "audio/ogg",
        };
        assert_eq!(row.12, expected_type);
        assert_eq!(row.13, "Jazz", "{format}");
    }
    assert_eq!(library.count("SELECT count(*) FROM albums"), 1);
    // Totals and search text for browsing.
    let total: i64 = rows.iter().map(|row| row.7).sum();
    assert_eq!(
        library.count(&format!(
            "SELECT count(*) FROM albums WHERE song_count = 5 AND duration_ms = {total}
                 AND genre = 'Jazz' AND search_text = 'formats ann'"
        )),
        1
    );
    assert_eq!(
        library.count("SELECT count(*) FROM artists WHERE album_count = 1 AND search_text = 'ann'"),
        1
    );
    assert_eq!(
        library.count("SELECT count(*) FROM tracks WHERE search_text LIKE 'song % ann%formats'"),
        5
    );
    assert_eq!(library.count("SELECT count(*) FROM artists"), 1);
    assert_eq!(library.count("SELECT count(*) FROM genres"), 1);
    // The root folder and two below it.
    assert_eq!(library.count("SELECT count(*) FROM directories"), 3);
    let parent: Option<i64> = library.one(
        "SELECT parent_id FROM directories WHERE path = ?1",
        "Ann/Formats",
    );
    let ann: i64 = library.one("SELECT id FROM directories WHERE path = ?1", "Ann");
    assert_eq!(parent, Some(ann));
    let root: String = library.one("SELECT name FROM directories WHERE path = ?1", "");
    assert_eq!(root, "Music");
}

#[test]
fn second_scan_without_changes_reads_no_tags() {
    let library = Library::new();
    library.add("a.mp3", "mp3", basic("A", "Ann", "X"));
    library.add("b/b.flac", "flac", basic("B", "Ann", "X"));
    fs::write(library.music().join("b/cover.jpg"), JPEG).unwrap();
    assert_eq!(library.scan().tags_read, 2);
    let report = library.scan();
    assert_eq!(report.tags_read, 0);
    assert_eq!(report.failed, 0);
    assert_eq!(library.visible_tracks(), 2);
}

#[test]
fn moving_and_retagging_keep_the_id() {
    let library = Library::new();
    library.add("Old/song.flac", "flac", basic("Song", "Ann", "First"));
    library.add("Old/other.mp3", "mp3", basic("Other", "Ann", "First"));
    library.scan();
    let (id, _) = library.track("Old/song.flac");
    let (other, _) = library.track("Old/other.mp3");

    fs::create_dir(library.music().join("New")).unwrap();
    fs::rename(
        library.music().join("Old/song.flac"),
        library.music().join("New/renamed.flac"),
    )
    .unwrap();
    library.scan();
    assert_eq!(library.track("New/renamed.flac"), (id, false));
    assert_eq!(library.count("SELECT count(*) FROM tracks"), 2);
    let directory: i64 = library.one(
        "SELECT directory_id FROM tracks WHERE path = ?1",
        "New/renamed.flac",
    );
    let new: i64 = library.one("SELECT id FROM directories WHERE path = ?1", "New");
    assert_eq!(directory, new);

    // Retagging changes the size and the modification time, but not the path.
    let path = library.music().join("Old/other.mp3");
    let mut tag = lofty::read_from_path(&path)
        .unwrap()
        .primary_tag()
        .unwrap()
        .clone();
    tag.set_title("Other, longer title".to_owned());
    tag.set_album("Second".to_owned());
    tag.save_to_path(&path, WriteOptions::default()).unwrap();
    assert_eq!(library.scan().tags_read, 1);
    assert_eq!(library.track("Old/other.mp3"), (other, false));
    let title: String = library.one("SELECT title FROM tracks WHERE path = ?1", "Old/other.mp3");
    assert_eq!(title, "Other, longer title");
    let albums: Vec<String> = {
        let connection = library.connection();
        let mut statement = connection
            .prepare("SELECT name FROM albums ORDER BY name")
            .unwrap();
        statement
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    assert_eq!(albums, ["First", "Second"]);
}

#[test]
fn vanished_files_are_hidden_and_purged_after_30_days() {
    let library = Library::new();
    library.add("keep.mp3", "mp3", basic("Keep", "Ann", "Stay"));
    library.add("gone/gone.mp3", "mp3", basic("Gone", "Bob", "Leave"));
    library.scan();
    let (id, _) = library.track("gone/gone.mp3");

    let moved_away = library.dir.path().join("gone.mp3");
    fs::rename(library.music().join("gone/gone.mp3"), &moved_away).unwrap();
    library.scan();
    assert_eq!(library.track("gone/gone.mp3"), (id, true));
    let hidden: bool = library.one(
        "SELECT missing_since IS NOT NULL FROM directories WHERE path = ?1",
        "gone",
    );
    assert!(hidden);

    // Back where it was: the same record.
    fs::rename(&moved_away, library.music().join("gone/gone.mp3")).unwrap();
    assert_eq!(library.scan().tags_read, 0);
    assert_eq!(library.track("gone/gone.mp3"), (id, false));

    fs::remove_file(library.music().join("gone/gone.mp3")).unwrap();
    library.scan();
    let long_ago = 1_000;
    library
        .connection()
        .execute(
            "UPDATE tracks SET missing_since = ?1 WHERE id = ?2",
            params![long_ago, id],
        )
        .unwrap();
    library.scan();
    assert_eq!(library.count("SELECT count(*) FROM tracks"), 1);
    assert_eq!(library.count("SELECT count(*) FROM albums"), 1);
    assert_eq!(library.count("SELECT count(*) FROM artists"), 1);
}

#[test]
fn an_empty_or_unreadable_folder_changes_nothing() {
    let library = Library::new();
    library.add("a/one.mp3", "mp3", basic("One", "Ann", "X"));
    library.add("a/two.flac", "flac", basic("Two", "Ann", "X"));
    library.scan();
    assert_eq!(library.visible_tracks(), 2);

    // An unmounted disk: the mount point is there, but empty.
    let away = library.dir.path().join("away");
    fs::rename(library.music(), &away).unwrap();
    fs::create_dir(library.music()).unwrap();
    let report = library.scan();
    assert_eq!(report.skipped_folders, ["Music"]);
    assert_eq!(library.visible_tracks(), 2);

    // No mount point at all.
    fs::remove_dir(library.music()).unwrap();
    let report = library.scan();
    assert_eq!(report.skipped_folders, ["Music"]);
    assert_eq!(library.visible_tracks(), 2);
    assert_eq!(
        library.count("SELECT count(*) FROM directories WHERE missing_since IS NULL"),
        2
    );

    fs::rename(&away, library.music()).unwrap();
    let report = library.scan();
    assert!(report.skipped_folders.is_empty());
    assert_eq!(report.tags_read, 0);
}

#[test]
fn an_empty_folder_that_was_empty_is_fine() {
    let library = Library::new();
    let report = library.scan();
    assert!(report.skipped_folders.is_empty());
    assert_eq!(library.count("SELECT count(*) FROM directories"), 0);
}

#[cfg(unix)]
#[test]
fn files_below_an_unreadable_folder_are_kept() {
    use std::os::unix::fs::PermissionsExt;

    let library = Library::new();
    library.add("open/a.mp3", "mp3", basic("A", "Ann", "X"));
    library.add("locked/b.mp3", "mp3", basic("B", "Ann", "X"));
    library.scan();
    let locked = library.music().join("locked");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    // Root can read anything, and then there is nothing to test.
    if fs::read_dir(&locked).is_err() {
        library.scan();
        assert_eq!(library.visible_tracks(), 2);
    }
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn corrupt_files_and_missing_tags() {
    let library = Library::new();
    library.add("fine.mp3", "mp3", basic("Fine", "Ann", "X"));
    fs::write(library.music().join("corrupt.mp3"), b"this is not audio").unwrap();
    fs::write(library.music().join("empty.flac"), b"").unwrap();
    library.add("Untagged Song.opus", "opus", |_| {});
    let report = library.scan();
    assert_eq!(report.failed, 2);
    assert_eq!(library.visible_tracks(), 2);
    let (title, artist, album): (String, String, String) = library
        .connection()
        .query_row(
            "SELECT title, tracks.artist_name, albums.name FROM tracks
             JOIN albums ON albums.id = album_id WHERE path = 'Untagged Song.opus'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(title, "Untagged Song");
    assert_eq!(artist, UNKNOWN_ARTIST);
    assert_eq!(album, UNKNOWN_ALBUM);

    // Corrupt files are tried again only when they change.
    let report = library.scan();
    assert_eq!((report.failed, report.tags_read), (0, 0));
    fs::write(library.music().join("corrupt.mp3"), b"still not audio").unwrap();
    let report = library.scan();
    assert_eq!((report.failed, report.tags_read), (1, 1));
    assert_eq!(library.count("SELECT count(*) FROM unreadable_files"), 2);
    fs::remove_file(library.music().join("corrupt.mp3")).unwrap();
    library.scan();
    assert_eq!(library.count("SELECT count(*) FROM unreadable_files"), 1);
}

#[test]
fn several_artists_compilations_and_non_latin_names() {
    let library = Library::new();
    library.add("duet.flac", "flac", |tag| {
        basic("Duet", "Ann & Bob", "Pairs")(tag);
        push(tag, ItemKey::TrackArtists, "Ann");
        push(tag, ItemKey::TrackArtists, "Bob");
    });
    library.add("Hits/1.mp3", "mp3", |tag| {
        basic("One", "Ann", "Hits")(tag);
        push(tag, ItemKey::FlagCompilation, "1");
    });
    library.add("Hits/2.m4a", "m4a", |tag| {
        basic("Two", "Cid", "Hits")(tag);
        push(tag, ItemKey::FlagCompilation, "1");
    });
    library.add(
        "Кино/Группа крови.ogg",
        "ogg",
        basic("Группа крови", "Кино", "Группа крови"),
    );
    library.add(
        "Ákos/Ilyenek voltunk.mp3",
        "mp3",
        basic("Ilyenek voltunk", "Ákos", "Andante"),
    );
    library.add(
        "坂本龍一/戦場.flac",
        "flac",
        basic("戦場のメリークリスマス", "坂本龍一", "戦メリ"),
    );
    library.add(
        "The Band/x.opus",
        "opus",
        basic("The Weight", "The Band", "The Band"),
    );
    assert_eq!(library.scan().failed, 0);

    let duet: i64 = library.one("SELECT id FROM tracks WHERE title = ?1", "Duet");
    let artists: Vec<String> = {
        let connection = library.connection();
        let mut statement = connection
            .prepare(
                "SELECT artists.name FROM track_artists JOIN artists ON artists.id = artist_id
                 WHERE track_id = ?1 ORDER BY position",
            )
            .unwrap();
        statement
            .query_map([duet], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    assert_eq!(artists, ["Ann", "Bob"]);
    let display: String = library.one("SELECT artist_name FROM tracks WHERE title = ?1", "Duet");
    assert_eq!(display, "Ann & Bob");

    let hits: Vec<(String, i64)> = {
        let connection = library.connection();
        let mut statement = connection
            .prepare("SELECT artist_name, compilation FROM albums WHERE name = 'Hits'")
            .unwrap();
        statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    assert_eq!(hits, [(VARIOUS_ARTISTS.to_owned(), 1)]);

    for (name, sort) in [
        ("Кино", "кино"),
        ("Ákos", "akos"),
        ("坂本龍一", "坂本龍一"),
        ("The Band", "band"),
    ] {
        let stored: String = library.one("SELECT sort_name FROM artists WHERE name = ?1", name);
        assert_eq!(stored, sort, "{name}");
    }
    let path: String = library.one("SELECT path FROM tracks WHERE title = ?1", "Группа крови");
    assert_eq!(path, "Кино/Группа крови.ogg");
}

#[test]
fn albums_with_a_release_id_stay_together() {
    let library = Library::new();
    for (path, artist, year) in [("a/1.flac", "Ann", "2001"), ("b/2.flac", "Bob", "2002")] {
        library.add(path, "flac", |tag| {
            basic(path, artist, "Split")(tag);
            push(tag, ItemKey::MusicBrainzReleaseId, "release-1");
            push(tag, ItemKey::RecordingDate, year);
        });
    }
    library.add("c/3.flac", "flac", |tag| basic("3", "Ann", "Split")(tag));
    library.scan();
    assert_eq!(library.count("SELECT count(*) FROM albums"), 2);
    let tracks: i64 = library.one(
        "SELECT count(*) FROM tracks JOIN albums ON albums.id = album_id
         WHERE albums.musicbrainz_id = ?1",
        "release-1",
    );
    assert_eq!(tracks, 2);
}

/// ffmpeg keeps the Vorbis names when it converts a FLAC file to MP3, so the IDs end up in ID3
/// frames named `MUSICBRAINZ_ALBUMID` instead of `MusicBrainz Album Id`.
#[test]
fn mp3_files_with_vorbis_names_for_musicbrainz_ids_join_their_album() {
    let library = Library::new();
    library.add("a/1.flac", "flac", |tag| {
        basic("One", "Ann", "Album")(tag);
        push(tag, ItemKey::MusicBrainzReleaseId, "release-1");
    });
    let path = library.music().join("a/2.mp3");
    write_track(&path, "mp3", |tag| basic("Two", "Ann", "Album")(tag));
    let mpeg =
        MpegFile::read_from(&mut fs::File::open(&path).unwrap(), ParseOptions::new()).unwrap();
    let mut id3: Id3v2Tag = mpeg.id3v2().unwrap().clone();
    id3.insert_user_text("MUSICBRAINZ_ALBUMID".to_owned(), "release-1".to_owned());
    id3.insert_user_text("MUSICBRAINZ_TRACKID".to_owned(), "recording-2".to_owned());
    id3.save_to_path(&path, WriteOptions::default()).unwrap();

    library.scan();
    assert_eq!(library.count("SELECT count(*) FROM albums"), 1);
    let recording: String = library.one(
        "SELECT musicbrainz_id FROM tracks WHERE path = ?1",
        "a/2.mp3",
    );
    assert_eq!(recording, "recording-2");
}

type Gains = (Option<f64>, Option<f64>, Option<f64>, Option<f64>);

fn gains(library: &Library, path: &str) -> Gains {
    library
        .connection()
        .query_row(
            "SELECT track_gain, album_gain, track_peak, album_peak FROM tracks WHERE path = ?1",
            [path],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap()
}

fn push_gains(tag: &mut Tag) {
    push(tag, ItemKey::ReplayGainTrackGain, "-7.03 dB");
    push(tag, ItemKey::ReplayGainAlbumGain, "+1.50 dB");
    push(tag, ItemKey::ReplayGainTrackPeak, "0.988553");
    push(tag, ItemKey::ReplayGainAlbumPeak, "1.021");
}

#[test]
fn replay_gain_is_read_from_every_format() {
    let library = Library::new();
    for format in FORMATS {
        library.add(&format!("full.{format}"), format, |tag| {
            basic("Song", "Ann", "Album")(tag);
            push_gains(tag);
        });
    }
    library.add("none.mp3", "mp3", basic("None", "Ann", "Album"));
    library.add("bad.flac", "flac", |tag| {
        basic("Bad", "Ann", "Album")(tag);
        push(tag, ItemKey::ReplayGainTrackGain, "NaN dB");
        push(tag, ItemKey::ReplayGainTrackPeak, "0.5");
    });
    library.add("r128.opus", "opus", |tag| {
        basic("R128", "Ann", "Album")(tag);
        push_gains(tag);
        push(tag, ItemKey::R128TrackGain, "-1408");
    });
    // As mp3gain does it: a second tag, next to the ID3 one.
    library.add("ape.mp3", "mp3", basic("Ape", "Ann", "Album"));
    let mut ape = Tag::new(TagType::Ape);
    push_gains(&mut ape);
    ape.save_to_path(library.music().join("ape.mp3"), WriteOptions::default())
        .unwrap();

    assert_eq!(library.scan().failed, 0);
    let all = (Some(-7.03), Some(1.5), Some(0.988553), Some(1.021));
    for format in FORMATS {
        assert_eq!(gains(&library, &format!("full.{format}")), all, "{format}");
    }
    assert_eq!(gains(&library, "ape.mp3"), all);
    let title: String = library.one("SELECT title FROM tracks WHERE path = ?1", "ape.mp3");
    assert_eq!(title, "Ape");
    assert_eq!(gains(&library, "none.mp3"), (None, None, None, None));
    assert_eq!(gains(&library, "bad.flac"), (None, None, Some(0.5), None));
    assert_eq!(
        gains(&library, "r128.opus"),
        (Some(-0.5), Some(1.5), Some(0.988553), Some(1.021))
    );

    // Removed tags are forgotten.
    library.add("full.flac", "flac", basic("Song", "Ann", "Album"));
    library.scan();
    assert_eq!(gains(&library, "full.flac"), (None, None, None, None));
}

#[test]
fn covers_come_from_folder_images_then_embedded_pictures() {
    let library = Library::new();
    library.add("A/1.mp3", "mp3", basic("1", "Ann", "With folder image"));
    fs::write(library.music().join("A/cover.jpg"), JPEG).unwrap();
    library.add("B/1.flac", "flac", |tag| {
        basic("1", "Ann", "Embedded")(tag);
        let picture = Picture::unchecked(PNG.to_vec())
            .pic_type(PictureType::CoverFront)
            .mime_type(MimeType::Png)
            .build();
        tag.push_picture(picture);
    });
    library.add("C/1.ogg", "ogg", basic("1", "Ann", "Without"));
    library.scan();

    let album_art = |album: &str| -> Option<(String, bool)> {
        library
            .connection()
            .query_row(
                "SELECT artwork.path, artwork.embedded FROM albums
                 LEFT JOIN artwork ON artwork.id = albums.artwork_id WHERE name = ?1",
                [album],
                |row| {
                    let path: Option<String> = row.get(0)?;
                    let embedded: Option<bool> = row.get(1)?;
                    Ok(path.zip(embedded))
                },
            )
            .unwrap()
    };
    assert_eq!(
        album_art("With folder image"),
        Some(("A/cover.jpg".to_owned(), false))
    );
    assert_eq!(album_art("Embedded"), Some(("B/1.flac".to_owned(), true)));
    assert_eq!(album_art("Without"), None);
    let mime: String = library.one("SELECT mime_type FROM artwork WHERE path = ?1", "B/1.flac");
    assert_eq!(mime, "image/png");

    // A changed image is read again; a removed one is forgotten.
    fs::write(
        library.music().join("A/cover.jpg"),
        [JPEG, b"changed"].concat(),
    )
    .unwrap();
    library.scan();
    assert_eq!(library.count("SELECT count(*) FROM artwork"), 2);
    fs::remove_file(library.music().join("A/cover.jpg")).unwrap();
    library.scan();
    assert_eq!(album_art("With folder image"), None);
    assert_eq!(library.count("SELECT count(*) FROM artwork"), 1);
}

#[test]
fn folders_removed_from_the_configuration_are_hidden() {
    let library = Library::new();
    library.add("a.mp3", "mp3", basic("A", "Ann", "X"));
    let second_path = library.dir.path().join("second");
    let second = Library::folder(&library.db, "Second", &second_path);
    write_track(&second_path.join("b.mp3"), "mp3", basic("B", "Bob", "Y"));
    library.scan_folders(&[library.folder.clone(), second.clone()]);
    assert_eq!(library.visible_tracks(), 2);
    library.scan();
    assert_eq!(library.visible_tracks(), 1);
    library.scan_folders(&[library.folder.clone(), second]);
    assert_eq!(library.visible_tracks(), 2);
}

#[test]
fn a_stop_request_ends_the_scan_early() {
    let library = Library::new();
    library.add("a.mp3", "mp3", basic("A", "Ann", "X"));
    let stop = AtomicBool::new(true);
    let report = scan::scan(
        &library.db,
        std::slice::from_ref(&library.folder),
        &AtomicU64::new(0),
        &stop,
    )
    .unwrap();
    assert!(report.interrupted);
    assert_eq!(library.visible_tracks(), 0);
}

#[test]
fn artists_get_their_musicbrainz_ids() {
    const ANN: &str = "11111111-1111-1111-1111-111111111111";
    const BOB: &str = "22222222-2222-2222-2222-222222222222";
    let library = Library::new();
    for format in FORMATS.iter().filter(|&&format| format != "m4a") {
        library.add(&format!("{format}.{format}"), format, |tag| {
            basic("Song", &format!("Ann {format}"), "Album")(tag);
            push(tag, ItemKey::MusicBrainzArtistId, ANN);
        });
    }
    // Two IDs for one name: it is unclear whose they are.
    library.add("both.flac", "flac", |tag| {
        basic("Both", "Ann & Bob", "Album")(tag);
        push(tag, ItemKey::MusicBrainzArtistId, ANN);
        push(tag, ItemKey::MusicBrainzArtistId, BOB);
    });
    // A file without an ID does not remove the one another file gave.
    library.add("z.flac", "flac", basic("Later", "Ann flac", "Other"));
    library.scan();

    let ids: Vec<(String, Option<String>)> = library
        .db
        .write_blocking(|connection| {
            let mut statement =
                connection.prepare("SELECT name, musicbrainz_id FROM artists ORDER BY name")?;
            let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            rows.collect()
        })
        .unwrap();
    assert_eq!(ids.len(), 5, "{ids:?}");
    for (name, id) in ids {
        let expected = (name != "Ann & Bob").then_some(ANN);
        assert_eq!(id.as_deref(), expected, "{name}");
    }
}
