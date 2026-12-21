//! Lists the audio files, folders and cover images of one music folder.

use std::collections::BTreeSet;
use std::fs::{self, Metadata};
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::UNIX_EPOCH;

use super::tags::audio_type;
use crate::access::Denied;

/// Names of cover images, best first. Other images in the folder come after these.
const COVER_NAMES: &[&str] = &["cover", "folder", "front", "album"];
const IMAGE_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp"];

/// What one walk found. Paths are relative to the music folder, with `/` between parts.
#[derive(Debug, Default)]
pub struct Listing {
    /// Folders that contain audio files, directly or further down, parents first.
    pub directories: Vec<Directory>,
    pub files: Vec<FileInfo>,
    /// Folders that could not be read. What was known below them stays as it was.
    pub unreadable: Vec<String>,
    /// What could not be read because of missing permissions.
    pub denied: Denied,
}

#[derive(Debug)]
pub struct Directory {
    pub path: String,
    pub cover: Option<FileInfo>,
}

#[derive(Debug, Clone)]
pub struct FileInfo {
    pub path: String,
    pub size: u64,
    /// Nanoseconds since 1970.
    pub mtime: i64,
}

/// Walks the folder. Fails only if the folder itself cannot be read, and stops early if `stop`
/// is set.
pub fn walk(root: &Path, stop: &AtomicBool) -> io::Result<Listing> {
    // Read the root first, so that an unreadable or missing folder is an error.
    fs::read_dir(root)?;
    let mut listing = Listing::default();
    let mut all_directories = Vec::new();
    let mut pending = vec![String::new()];
    while let Some(relative) = pending.pop() {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let absolute = if relative.is_empty() {
            root.to_owned()
        } else {
            root.join(&relative)
        };
        let entries = match fs::read_dir(&absolute) {
            Ok(entries) => entries,
            Err(error) => {
                if !listing.denied.note(&error, &absolute) {
                    tracing::warn!("cannot read the folder {}: {error}", absolute.display());
                }
                listing.unreadable.push(relative);
                continue;
            }
        };
        let mut images = Vec::new();
        let mut children = Vec::new();
        for entry in entries {
            let Ok(entry) = entry else {
                listing.unreadable.push(relative.clone());
                continue;
            };
            let Ok(name) = entry.file_name().into_string() else {
                tracing::warn!(
                    "skipping a name that is not valid text in {}",
                    absolute.display()
                );
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            let path = join(&relative, &name);
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            // Folders reached through links are not followed, so that a loop cannot occur.
            if file_type.is_dir() {
                children.push(path);
                continue;
            }
            // Links to files are followed.
            let metadata = match fs::metadata(entry.path()) {
                Ok(metadata) => metadata,
                Err(error) => {
                    // The folder may be listed but not entered. Its files are not gone.
                    if listing.denied.note(&error, &entry.path())
                        && listing.unreadable.last() != Some(&relative)
                    {
                        listing.unreadable.push(relative.clone());
                    }
                    continue;
                }
            };
            if !metadata.is_file() {
                continue;
            }
            let extension = Path::new(&name)
                .extension()
                .and_then(|extension| extension.to_str())
                .unwrap_or_default();
            let info = FileInfo {
                path,
                size: metadata.len(),
                mtime: mtime(&metadata),
            };
            if audio_type(extension).is_some() {
                listing.files.push(info);
            } else if IMAGE_EXTENSIONS
                .iter()
                .any(|known| extension.eq_ignore_ascii_case(known))
            {
                images.push((name, info));
            }
        }
        all_directories.push(Directory {
            path: relative,
            cover: choose_cover(images),
        });
        pending.extend(children);
    }

    // Keep the folders on the way to an audio file.
    let mut needed = BTreeSet::new();
    for file in &listing.files {
        let mut path = parent(&file.path);
        loop {
            if !needed.insert(path.to_owned()) {
                break;
            }
            if path.is_empty() {
                break;
            }
            path = parent(path);
        }
    }
    all_directories.retain(|directory| needed.contains(&directory.path));
    // Parents before children: a parent's path is shorter.
    all_directories.sort_by(|a, b| a.path.len().cmp(&b.path.len()).then(a.path.cmp(&b.path)));
    listing.directories = all_directories;
    Ok(listing)
}

/// The image that is most likely the cover.
fn choose_cover(mut images: Vec<(String, FileInfo)>) -> Option<FileInfo> {
    let rank = |name: &str| {
        let stem = Path::new(name)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or_default()
            .to_lowercase();
        COVER_NAMES
            .iter()
            .position(|cover| *cover == stem)
            .unwrap_or(COVER_NAMES.len())
    };
    images.sort_by(|(a, _), (b, _)| rank(a).cmp(&rank(b)).then(a.cmp(b)));
    images.into_iter().next().map(|(_, info)| info)
}

fn join(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_owned()
    } else {
        format!("{parent}/{name}")
    }
}

/// The folder part of a relative path, `` for the top.
pub fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

/// Whether `path` is `folder` or lies inside it.
pub fn is_inside(path: &str, folder: &str) -> bool {
    folder.is_empty()
        || path == folder
        || path
            .strip_prefix(folder)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn mtime(metadata: &Metadata) -> i64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .and_then(|elapsed| i64::try_from(elapsed.as_nanos()).ok())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(root: &Path, path: &str) {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"x").unwrap();
    }

    #[test]
    fn finds_audio_folders_and_covers() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for path in [
            "A/One/01.mp3",
            "A/One/02.FLAC",
            "A/One/back.jpg",
            "A/One/Folder.PNG",
            "A/One/notes.txt",
            "A/Two/x.opus",
            "A/Two/b.webp",
            "A/Two/a.jpeg",
            "B/only.jpg",
            ".hidden/x.mp3",
            "A/.x.mp3",
            "top.m4a",
        ] {
            touch(root, path);
        }
        let listing = walk(root, &AtomicBool::new(false)).unwrap();
        let mut files: Vec<_> = listing.files.iter().map(|f| f.path.as_str()).collect();
        files.sort_unstable();
        assert_eq!(
            files,
            ["A/One/01.mp3", "A/One/02.FLAC", "A/Two/x.opus", "top.m4a"]
        );
        let directories: Vec<_> = listing
            .directories
            .iter()
            .map(|d| (d.path.as_str(), d.cover.as_ref().map(|c| c.path.as_str())))
            .collect();
        assert_eq!(
            directories,
            [
                ("", None),
                ("A", None),
                ("A/One", Some("A/One/Folder.PNG")),
                ("A/Two", Some("A/Two/a.jpeg")),
            ]
        );
        assert!(listing.unreadable.is_empty());
        assert!(listing.files.iter().all(|f| f.size == 1 && f.mtime > 0));
    }

    #[test]
    fn a_missing_folder_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert!(walk(&dir.path().join("nope"), &AtomicBool::new(false)).is_err());
    }

    #[test]
    fn paths_and_folders() {
        assert_eq!(parent("a/b/c.mp3"), "a/b");
        assert_eq!(parent("c.mp3"), "");
        assert!(is_inside("a/b/c.mp3", "a/b"));
        assert!(is_inside("a/b", "a/b"));
        assert!(is_inside("x", ""));
        assert!(!is_inside("a/bc/d.mp3", "a/b"));
        assert!(!is_inside("a", "a/b"));
    }
}
