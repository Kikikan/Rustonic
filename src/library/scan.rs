//! One scan of every music folder. It runs on a blocking thread and writes in batches.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use rusqlite::Connection;
use sha2::{Digest, Sha256};

use crate::access::{Denied, is_denied};
use crate::auth::now;
use crate::db::library::{self as stored, AlbumRecord, KnownTrack, TrackRecord};
use crate::db::{Db, DbError};

use super::tags::{self, Image, Tags, audio_type};
use super::walk::{self, FileInfo, Listing, is_inside, parent};

/// Files written per transaction, so that requests are not held up for long.
const BATCH: usize = 100;
/// Bytes read from each of three places in a file for its fingerprint.
const SAMPLE: u64 = 64 * 1024;

pub const UNKNOWN_ARTIST: &str = "[Unknown Artist]";
pub const UNKNOWN_ALBUM: &str = "[Unknown Album]";
pub const VARIOUS_ARTISTS: &str = "Various Artists";

/// A configured music folder with its ID.
#[derive(Clone, Debug)]
pub struct Folder {
    pub id: i64,
    pub name: String,
    pub path: PathBuf,
    /// The groups that may use the folder, or `None` for every user.
    pub groups: Option<Vec<String>>,
}

/// What a scan did.
#[derive(Debug, Default)]
pub struct Report {
    /// Files whose tags were read, because they were new or had changed.
    pub tags_read: usize,
    /// Files that could not be read and were skipped.
    pub failed: usize,
    /// Folders left as they were, because they were unreadable or suddenly empty.
    pub skipped_folders: Vec<String>,
    /// What could not be read because of missing permissions.
    pub denied: Denied,
    /// The scan stopped early because the server is stopping.
    pub interrupted: bool,
}

/// One change to write.
enum Change {
    /// A known file is back where it was, unchanged.
    Show(i64),
    /// The ID of a known file at this path, or `None` for a new path.
    Write(Option<i64>, Box<TrackRecord>),
}

/// Scans every folder. `progress` counts the files looked at.
pub fn scan(
    db: &Db,
    folders: &[Folder],
    progress: &AtomicU64,
    stop: &AtomicBool,
) -> Result<Report, DbError> {
    let mut report = Report::default();
    let configured: Vec<i64> = folders.iter().map(|folder| folder.id).collect();
    db.write_blocking(|connection| stored::hide_other_folders(connection, &configured, now()))?;
    for folder in folders {
        scan_folder(db, folder, progress, stop, &mut report)?;
        if stop.load(Ordering::Relaxed) {
            report.interrupted = true;
            return Ok(report);
        }
    }
    db.write_blocking(|connection| {
        let transaction = connection.transaction()?;
        stored::finish(&transaction, now())?;
        transaction.commit()
    })?;
    Ok(report)
}

fn scan_folder(
    db: &Db,
    folder: &Folder,
    progress: &AtomicU64,
    stop: &AtomicBool,
    report: &mut Report,
) -> Result<(), DbError> {
    let mut listing = match walk::walk(&folder.path, stop) {
        Ok(listing) => listing,
        Err(error) => {
            report.denied.note(&error, &folder.path);
            tracing::warn!(
                "music folder `{}` at {} cannot be read, so it is left as it was: {error}",
                folder.name,
                folder.path.display()
            );
            report.skipped_folders.push(folder.name.clone());
            return Ok(());
        }
    };
    report.denied.add(std::mem::take(&mut listing.denied));
    if stop.load(Ordering::Relaxed) {
        return Ok(());
    }
    let (known, known_directories, failed_before) = db.write_blocking(|connection| {
        Ok((
            stored::known_tracks(connection, folder.id)?,
            stored::known_directories(connection, folder.id)?,
            stored::unreadable_files(connection, folder.id)?,
        ))
    })?;
    if listing.files.is_empty() && known.values().any(|track| !track.missing) {
        tracing::warn!(
            "music folder `{}` at {} is suddenly empty, so it is left as it was; \
             is the disk mounted?",
            folder.name,
            folder.path.display()
        );
        report.skipped_folders.push(folder.name.clone());
        return Ok(());
    }
    let under_unreadable = |path: &str| {
        listing
            .unreadable
            .iter()
            .any(|folder| is_inside(path, folder))
    };

    let directory_ids = db.write_blocking(|connection| {
        let transaction = connection.transaction()?;
        let ids = write_directories(
            &transaction,
            folder,
            &listing,
            &known_directories,
            &mut report.denied,
        )?;
        let gone: Vec<i64> = known_directories
            .iter()
            .filter(|(path, _)| !ids.contains_key(*path) && !under_unreadable(path))
            .map(|(_, directory)| directory.id)
            .collect();
        stored::hide_directories(&transaction, &gone, now())?;
        transaction.commit()?;
        Ok(ids)
    })?;

    // Hidden first, so that a file that moved can find its old record.
    let present: HashSet<&str> = listing
        .files
        .iter()
        .map(|file| file.path.as_str())
        .collect();
    let vanished: Vec<i64> = known
        .iter()
        .filter(|(path, track)| {
            !track.missing && !present.contains(path.as_str()) && !under_unreadable(path)
        })
        .map(|(_, track)| track.id)
        .collect();
    db.write_blocking(|connection| stored::hide_tracks(connection, &vanished, now()))?;

    let mut files: Vec<&FileInfo> = listing.files.iter().collect();
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let mut changes = Vec::new();
    let mut unreadable = Vec::new();
    for file in files {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        progress.fetch_add(1, Ordering::Relaxed);
        let size = i64::try_from(file.size).unwrap_or(i64::MAX);
        let known_track = known.get(&file.path);
        if let Some(KnownTrack {
            id,
            size: known_size,
            mtime,
            missing,
        }) = known_track
            && *known_size == size
            && *mtime == file.mtime
        {
            if *missing {
                changes.push(Change::Show(*id));
            }
        } else if failed_before.get(&file.path) == Some(&(size, file.mtime)) {
            unreadable.push((file.path.clone(), size, file.mtime));
        } else {
            let Some(&directory_id) = directory_ids.get(parent(&file.path)) else {
                continue;
            };
            report.tags_read += 1;
            match read_file(folder, directory_id, file) {
                Ok(record) => {
                    changes.push(Change::Write(known_track.map(|t| t.id), Box::new(record)));
                }
                // Not remembered: correcting the permissions does not change the file's
                // modification time, so it would never be tried again.
                Err(ReadError::Io(error)) if is_denied(&error) => {
                    report.failed += 1;
                    report.denied.note(&error, &folder.path.join(&file.path));
                }
                Err(problem) => {
                    report.failed += 1;
                    unreadable.push((file.path.clone(), size, file.mtime));
                    tracing::warn!(
                        "skipping {}: {problem}",
                        folder.path.join(&file.path).display()
                    );
                }
            }
        }
        if changes.len() >= BATCH {
            write_changes(db, folder.id, std::mem::take(&mut changes))?;
        }
    }
    write_changes(db, folder.id, changes)?;
    if !stop.load(Ordering::Relaxed) {
        db.write_blocking(|connection| {
            stored::set_unreadable_files(connection, folder.id, &unreadable)
        })?;
    }
    Ok(())
}

/// Creates or updates the folders of the listing, with their covers. Returns their IDs.
fn write_directories(
    connection: &Connection,
    folder: &Folder,
    listing: &Listing,
    known: &HashMap<String, stored::KnownDirectory>,
    denied: &mut Denied,
) -> rusqlite::Result<HashMap<String, i64>> {
    let mut ids = HashMap::new();
    for directory in &listing.directories {
        let (parent_id, name) = if directory.path.is_empty() {
            (None, folder.name.as_str())
        } else {
            let name = directory.path.rsplit('/').next().unwrap_or(&directory.path);
            (ids.get(parent(&directory.path)).copied(), name)
        };
        let id = stored::upsert_directory(connection, folder.id, &directory.path, name, parent_id)?;
        ids.insert(directory.path.clone(), id);

        let wanted = directory.cover.as_ref().map(|cover| {
            let size = i64::try_from(cover.size).unwrap_or(i64::MAX);
            (cover.path.clone(), size, cover.mtime)
        });
        let current = known
            .get(&directory.path)
            .and_then(|known| known.cover.clone());
        if wanted == current {
            continue;
        }
        let cover = match &wanted {
            Some((path, size, mtime)) => match read_image(&folder.path.join(path), denied) {
                Some(image) => {
                    let artwork =
                        stored::upsert_artwork(connection, &image, folder.id, path, false)?;
                    Some((path.as_str(), *size, *mtime, artwork))
                }
                None => None,
            },
            None => None,
        };
        stored::set_directory_cover(connection, id, cover)?;
    }
    Ok(ids)
}

fn read_image(path: &Path, denied: &mut Denied) -> Option<Image> {
    match fs::read(path) {
        Ok(data) => Image::from_bytes(&data),
        Err(error) => {
            if !denied.note(&error, path) {
                tracing::warn!("cannot read the image {}: {error}", path.display());
            }
            None
        }
    }
}

fn write_changes(db: &Db, folder_id: i64, changes: Vec<Change>) -> Result<(), DbError> {
    if changes.is_empty() {
        return Ok(());
    }
    db.write_blocking(|connection| {
        let transaction = connection.transaction()?;
        let now = now();
        for change in changes {
            match change {
                Change::Show(id) => stored::show_track(&transaction, id)?,
                Change::Write(id, record) => {
                    let id = match id {
                        Some(id) => Some(id),
                        None => stored::find_moved(&transaction, &record.fingerprint)?,
                    };
                    stored::write_track(&transaction, id, &record, now)?;
                }
            }
        }
        transaction.commit()
    })?;
    tracing::debug!("wrote a batch of changes in folder {folder_id}");
    Ok(())
}

enum ReadError {
    Io(io::Error),
    Tags(String),
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => error.fmt(f),
            Self::Tags(problem) => f.write_str(problem),
        }
    }
}

/// Reads the tags and the fingerprint of one file.
fn read_file(
    folder: &Folder,
    directory_id: i64,
    file: &FileInfo,
) -> Result<TrackRecord, ReadError> {
    let path = folder.path.join(&file.path);
    // First, because it tells a missing permission from a broken file.
    let fingerprint = fingerprint(&path, file.size).map_err(ReadError::Io)?;
    let tags = tags::read(&path).map_err(|error| ReadError::Tags(error.to_string()))?;
    Ok(record(folder.id, directory_id, file, tags, fingerprint))
}

/// A hash of the size and of three samples of the content. Enough to recognize a moved file
/// without reading all of it.
fn fingerprint(path: &Path, size: u64) -> io::Result<[u8; 32]> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    hasher.update(size.to_le_bytes());
    let middle = (size / 2).saturating_sub(SAMPLE / 2);
    let end = size.saturating_sub(SAMPLE);
    let mut buffer = Vec::new();
    for offset in [0, middle, end] {
        file.seek(SeekFrom::Start(offset))?;
        buffer.clear();
        (&mut file).take(SAMPLE).read_to_end(&mut buffer)?;
        hasher.update(&buffer);
    }
    Ok(hasher.finalize().into())
}

/// Turns tags into a track, with the fallbacks and album grouping rules.
pub fn record(
    folder_id: i64,
    directory_id: i64,
    file: &FileInfo,
    tags: Tags,
    fingerprint: [u8; 32],
) -> TrackRecord {
    let file_name = file.path.rsplit('/').next().unwrap_or(&file.path);
    let (stem, suffix) = file_name.rsplit_once('.').unwrap_or((file_name, ""));
    let suffix = suffix.to_lowercase();
    let content_type = audio_type(&suffix).unwrap_or("application/octet-stream");

    let artists = if tags.artists.is_empty() {
        vec![UNKNOWN_ARTIST.to_owned()]
    } else {
        tags.artists
    };
    let artist_name = tags.artist_display.unwrap_or_else(|| artists.join(", "));
    // IDs belong to names by their place, so both lists must be as long as each other.
    let matching = |ids: Vec<String>, names: &[String]| {
        if ids.len() == names.len() {
            ids
        } else {
            Vec::new()
        }
    };
    let artist_ids = matching(tags.artist_ids, &artists);

    let (album_artists, album_artist_ids, album_artist_name) = if !tags.album_artists.is_empty() {
        let name = tags
            .album_artist_display
            .unwrap_or_else(|| tags.album_artists.join(", "));
        let ids = matching(tags.album_artist_ids, &tags.album_artists);
        (tags.album_artists, ids, name)
    } else if tags.compilation {
        let various = VARIOUS_ARTISTS.to_owned();
        (vec![various.clone()], Vec::new(), various)
    } else {
        (artists.clone(), artist_ids.clone(), artist_name.clone())
    };
    let album_name = tags.album.unwrap_or_else(|| UNKNOWN_ALBUM.to_owned());
    let group_key = match &tags.release_id {
        Some(release) => format!("mb:{release}"),
        None => format!(
            "tag:{}\u{1f}{}\u{1f}{}",
            album_artist_name.to_lowercase(),
            album_name.to_lowercase(),
            tags.year.map(|year| year.to_string()).unwrap_or_default()
        ),
    };

    TrackRecord {
        folder_id,
        directory_id,
        path: file.path.clone(),
        size: i64::try_from(file.size).unwrap_or(i64::MAX),
        mtime: file.mtime,
        fingerprint,
        title: tags.title.unwrap_or_else(|| stem.to_owned()),
        artists,
        artist_ids,
        artist_name,
        album: AlbumRecord {
            group_key,
            name: album_name,
            artists: album_artists,
            artist_ids: album_artist_ids,
            artist_name: album_artist_name,
            year: tags.year,
            compilation: tags.compilation,
            musicbrainz_id: tags.release_id,
        },
        genres: tags.genres,
        track_number: tags.track,
        disc_number: tags.disc,
        year: tags.year,
        duration_ms: i64::try_from(tags.duration_ms).unwrap_or(i64::MAX),
        bitrate: tags.bitrate,
        sample_rate: tags.sample_rate,
        bit_depth: tags.bit_depth,
        channels: tags.channels,
        replay_gain: tags.replay_gain,
        suffix,
        content_type: content_type.to_owned(),
        musicbrainz_id: tags.recording_id,
        picture: tags.picture,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str) -> FileInfo {
        FileInfo {
            path: path.to_owned(),
            size: 10,
            mtime: 1,
        }
    }

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|&name| name.to_owned()).collect()
    }

    #[test]
    fn missing_tags_get_fallbacks() {
        let track = record(1, 2, &file("a/b/Song Name.MP3"), Tags::default(), [0; 32]);
        assert_eq!(track.title, "Song Name");
        assert_eq!(track.artists, [UNKNOWN_ARTIST]);
        assert_eq!(track.artist_name, UNKNOWN_ARTIST);
        assert_eq!(track.album.name, UNKNOWN_ALBUM);
        assert_eq!(track.album.artists, [UNKNOWN_ARTIST]);
        assert_eq!(track.suffix, "mp3");
        assert_eq!(track.content_type, "audio/mpeg");
        assert_eq!(
            track.album.group_key,
            "tag:[unknown artist]\u{1f}[unknown album]\u{1f}"
        );
    }

    #[test]
    fn albums_group_by_release_then_by_album_artist_name_and_year() {
        let tags = || Tags {
            artists: names(&["Ann", "Bob"]),
            artist_display: Some("Ann feat. Bob".to_owned()),
            album: Some("Blue".to_owned()),
            year: Some(2001),
            ..Tags::default()
        };
        let track = record(1, 2, &file("x.flac"), tags(), [0; 32]);
        assert_eq!(track.artist_name, "Ann feat. Bob");
        assert_eq!(track.album.artists, ["Ann", "Bob"]);
        assert_eq!(
            track.album.group_key,
            "tag:ann feat. bob\u{1f}blue\u{1f}2001"
        );

        let with_album_artist = Tags {
            album_artists: names(&["Ann"]),
            ..tags()
        };
        let track = record(1, 2, &file("x.flac"), with_album_artist, [0; 32]);
        assert_eq!(track.album.artists, ["Ann"]);
        assert_eq!(track.album.group_key, "tag:ann\u{1f}blue\u{1f}2001");

        let compilation = Tags {
            compilation: true,
            ..tags()
        };
        let track = record(1, 2, &file("x.flac"), compilation, [0; 32]);
        assert_eq!(track.album.artists, [VARIOUS_ARTISTS]);
        assert!(track.album.compilation);
        assert_eq!(track.artists, ["Ann", "Bob"]);

        let release = Tags {
            release_id: Some("r-1".to_owned()),
            ..tags()
        };
        let track = record(1, 2, &file("x.flac"), release, [0; 32]);
        assert_eq!(track.album.group_key, "mb:r-1");
        assert_eq!(track.album.musicbrainz_id.as_deref(), Some("r-1"));
    }

    #[test]
    fn fingerprints_cover_size_and_content() {
        let dir = tempfile::tempdir().unwrap();
        let print = |name: &str, content: &[u8]| {
            let path = dir.path().join(name);
            fs::write(&path, content).unwrap();
            fingerprint(&path, content.len() as u64).unwrap()
        };
        let big: Vec<u8> = (0..500_000u32).map(|n| (n % 251) as u8).collect();
        let mut changed_middle = big.clone();
        changed_middle[250_000] ^= 1;
        let mut changed_end = big.clone();
        changed_end[499_999] ^= 1;
        let original = print("a", &big);
        assert_eq!(original, print("b", &big));
        assert_ne!(original, print("c", &changed_middle));
        assert_ne!(original, print("d", &changed_end));
        assert_ne!(print("e", b"x"), print("f", b"y"));
        assert_ne!(print("g", b""), print("h", b"\0"));
    }
}
