//! Explains file errors. In containers most of them are missing permissions, and the system's
//! own message does not say whose, or what to change.

use std::io;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy)]
pub enum Access {
    Read,
    Write,
}

pub fn is_denied(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::PermissionDenied
}

/// The error as text. A missing permission is explained, with a way to fix it.
pub fn explain(error: &io::Error, path: &Path, access: Access) -> String {
    if !is_denied(error) {
        return error.to_string();
    }
    let verb = match access {
        Access::Read => "read",
        Access::Write => "write to",
    };
    format!(
        "PERMISSION DENIED. {} Allow the server's user to {verb} it on the host, or run the \
         container as a user who may. If the owner and mode already allow it, SELinux may be \
         blocking the mount: add `:z` to it.",
        situation(path)
    )
}

#[cfg(unix)]
fn situation(path: &Path) -> String {
    use std::os::unix::fs::MetadataExt;

    let server = std::fs::metadata("/proc/self").map_or_else(
        |_| "The server".to_owned(),
        |own| {
            format!(
                "The server runs as user {} and group {}",
                own.uid(),
                own.gid()
            )
        },
    );
    // If the path cannot even be looked at, a folder above it is in the way.
    let blocking = path
        .ancestors()
        .find_map(|part| Some((part, std::fs::metadata(part).ok()?)));
    match blocking {
        Some((part, found)) => format!(
            "{server}, but {} belongs to user {} and group {} with mode {:03o}.",
            part.display(),
            found.uid(),
            found.gid(),
            found.mode() & 0o7777
        ),
        None => format!("{server}, which may not use {}.", path.display()),
    }
}

#[cfg(not(unix))]
fn situation(path: &Path) -> String {
    format!("The server's user may not use {}.", path.display())
}

/// Collects missing permissions, so that a library with thousands of unreadable files gives one
/// clear message instead of thousands.
#[derive(Debug, Default)]
pub struct Denied {
    count: usize,
    first: Option<(PathBuf, String)>,
}

impl Denied {
    /// Notes the error if it is a missing permission, and returns whether it was.
    pub fn note(&mut self, error: &io::Error, path: &Path) -> bool {
        if !is_denied(error) {
            return false;
        }
        self.count += 1;
        if self.first.is_none() {
            self.first = Some((path.to_owned(), explain(error, path, Access::Read)));
        }
        true
    }

    pub fn add(&mut self, other: Self) {
        self.count += other.count;
        if self.first.is_none() {
            self.first = other.first;
        }
    }

    pub fn summary(&self) -> Option<String> {
        let (path, reason) = self.first.as_ref()?;
        let others = match self.count {
            0 | 1 => String::new(),
            count => format!(" and {} more files or folders", count - 1),
        };
        Some(format!("cannot read {}{others}: {reason}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_missing_permissions_are_explained_and_counted() {
        let path = Path::new("/music/a.mp3");
        let gone = io::Error::from(io::ErrorKind::NotFound);
        let denied = io::Error::from(io::ErrorKind::PermissionDenied);
        assert_eq!(explain(&gone, path, Access::Read), gone.to_string());
        let text = explain(&denied, path, Access::Write);
        assert!(text.starts_with("PERMISSION DENIED."), "{text}");
        assert!(text.contains("write to it on the host"), "{text}");

        let mut all = Denied::default();
        assert!(!all.note(&gone, path));
        assert_eq!(all.summary(), None);
        assert!(all.note(&denied, path));
        let one = all.summary().unwrap();
        assert!(one.starts_with("cannot read /music/a.mp3: PERMISSION DENIED."));
        let mut more = Denied::default();
        more.note(&denied, Path::new("/music/b.mp3"));
        more.note(&denied, Path::new("/music/c.mp3"));
        all.add(more);
        let text = all.summary().unwrap();
        assert!(text.starts_with("cannot read /music/a.mp3 and 2 more files or folders:"));
    }

    #[cfg(unix)]
    #[test]
    fn owner_and_mode_of_the_blocking_folder_are_named() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o750)).unwrap();
        let uid = std::fs::metadata(dir.path()).unwrap().uid();
        let denied = io::Error::from(io::ErrorKind::PermissionDenied);
        let text = explain(&denied, &dir.path().join("none/x.mp3"), Access::Read);
        let expected = format!("{} belongs to user {uid}", dir.path().display());
        assert!(text.contains(&expected), "{text}");
        assert!(text.contains("with mode 750"), "{text}");
    }
}
