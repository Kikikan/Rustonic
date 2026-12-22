//! Folders in the cache that have a size limit.

use std::fs;
use std::path::Path;

/// A file that is still being written.
pub fn is_part(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension == "part")
}

/// Removes the files that were not used for the longest time until the rest fits. Blocks.
pub fn shrink(folder: &Path, limit: u64) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    let mut files: Vec<_> = entries
        .flatten()
        .filter(|entry| !is_part(&entry.path()))
        .filter_map(|entry| {
            let metadata = entry.metadata().ok()?;
            Some((metadata.modified().ok()?, entry.path(), metadata.len()))
        })
        .collect();
    files.sort();
    let mut total: u64 = files.iter().map(|(_, _, size)| size).sum();
    for (_, path, size) in files {
        if total <= limit {
            break;
        }
        match fs::remove_file(&path) {
            Ok(()) => total -= size,
            Err(error) => tracing::warn!("cannot remove {}: {error}", path.display()),
        }
    }
}
