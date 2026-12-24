//! The shared library: scanning, change detection and folder watching.

pub mod covers;
pub mod lyrics;
pub mod names;
mod scan;
pub mod tags;
#[cfg(test)]
pub mod tests;
mod walk;

pub use scan::{Folder, UNKNOWN_ALBUM, UNKNOWN_ARTIST};

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::{Notify, mpsc};
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};

use crate::auth::now;
use crate::config::Config;
use crate::db::library as stored;
use crate::db::viewer::Viewer;
use crate::db::{Db, DbError};

/// After a change in a watched folder, the scan waits until nothing has changed for this long,
/// so that copying an album causes one scan.
const WATCH_QUIET: Duration = Duration::from_secs(3);

/// Scans in the background, one at a time.
pub struct Library {
    db: Db,
    folders: Vec<Folder>,
    /// When the server started, in Unix seconds.
    opened_at: i64,
    interval: Duration,
    watch: bool,
    scanning: AtomicBool,
    /// Files looked at in the running scan, or tracks in the library between scans.
    count: AtomicU64,
    /// Missing permissions that the last scan found, for the administrator page.
    denied: Mutex<Option<String>>,
    requested: Notify,
    stop: AtomicBool,
}

impl Library {
    /// Stores the configured music folders and returns the library. Blocks.
    pub fn open(db: Db, config: &Config) -> Result<Arc<Self>, DbError> {
        let configured: Vec<(String, String)> = config
            .music_folders
            .iter()
            .map(|folder| (folder.name.clone(), folder.path.display().to_string()))
            .collect();
        let (ids, count) = db.write_blocking(|connection| {
            Ok((
                stored::sync_folders(connection, &configured)?,
                stored::count_tracks(connection)?,
            ))
        })?;
        let folders = config
            .music_folders
            .iter()
            .zip(ids)
            .map(|(folder, id)| Folder {
                id,
                name: folder.name.clone(),
                path: folder.path.clone(),
                groups: folder.groups.clone(),
            })
            .collect();
        Ok(Arc::new(Self {
            db,
            folders,
            opened_at: now(),
            interval: config.scan.interval,
            watch: config.scan.watch,
            scanning: AtomicBool::new(false),
            count: AtomicU64::new(count),
            denied: Mutex::default(),
            requested: Notify::new(),
            stop: AtomicBool::new(false),
        }))
    }

    pub fn folders(&self) -> &[Folder] {
        &self.folders
    }

    /// When the server started, in Unix seconds. Folders may have other groups since then.
    pub fn opened_at(&self) -> i64 {
        self.opened_at
    }

    /// The groups that music folders name, some perhaps more than once.
    pub fn named_groups(&self) -> impl Iterator<Item = &String> {
        self.folders
            .iter()
            .filter_map(|f| f.groups.as_ref())
            .flatten()
    }

    /// The folders of a user who was in these groups at the last sign-in. Administrators may use
    /// every folder.
    pub fn folders_for(&self, is_admin: bool, groups: &[String]) -> impl Iterator<Item = &Folder> {
        self.folders.iter().filter(move |folder| {
            is_admin
                || folder
                    .groups
                    .as_ref()
                    .is_none_or(|named| named.iter().any(|group| groups.contains(group)))
        })
    }

    /// How this user sees the library.
    pub fn viewer(&self, user: i64, is_admin: bool, groups: &[String]) -> Viewer {
        let folders: Vec<i64> = self
            .folders_for(is_admin, groups)
            .map(|folder| folder.id)
            .collect();
        let is_all = folders.len() == self.folders.len();
        Viewer::new(user, (!is_all).then_some(folders))
    }

    /// Whether a scan is running, and the count that goes with it.
    pub fn status(&self) -> (bool, u64) {
        (
            self.scanning.load(Ordering::Relaxed),
            self.count.load(Ordering::Relaxed),
        )
    }

    /// What the last scan could not read because of missing permissions.
    pub fn denied(&self) -> Option<String> {
        self.denied
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Starts a scan soon, unless one is running.
    pub fn request_scan(&self) {
        if !self.scanning.load(Ordering::Relaxed) {
            self.requested.notify_one();
        }
    }

    /// Asks a running scan to stop. The scheduler does not start another.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.requested.notify_one();
    }

    /// Scans now, then whenever asked, after the interval, or after changes in a watched folder.
    pub fn start(self: &Arc<Self>) -> JoinHandle<()> {
        let watcher = if self.watch {
            self.watch_folders()
        } else {
            None
        };
        let library = Arc::clone(self);
        tokio::spawn(async move {
            // Dropping the watcher ends the watching.
            let _watcher = watcher;
            loop {
                library.scan_now().await;
                if library.stop.load(Ordering::Relaxed) {
                    return;
                }
                tokio::select! {
                    () = library.requested.notified() => {}
                    () = sleep(library.interval) => {}
                }
                if library.stop.load(Ordering::Relaxed) {
                    return;
                }
            }
        })
    }

    async fn scan_now(self: &Arc<Self>) {
        let library = Arc::clone(self);
        self.scanning.store(true, Ordering::Relaxed);
        self.count.store(0, Ordering::Relaxed);
        tracing::info!("scan started");
        let result = tokio::task::spawn_blocking(move || {
            let report = scan::scan(&library.db, &library.folders, &library.count, &library.stop)?;
            let total = library.db.write_blocking(|c| stored::count_tracks(c))?;
            Ok::<_, DbError>((report, total))
        })
        .await;
        match result {
            Ok(Ok((report, total))) => {
                self.count.store(total, Ordering::Relaxed);
                let denied = report.denied.summary();
                if let Some(problem) = &denied {
                    tracing::error!("{problem}");
                }
                *self.denied.lock().unwrap_or_else(PoisonError::into_inner) = denied;
                if report.interrupted {
                    tracing::info!("scan stopped early");
                } else {
                    tracing::info!(
                        "scan finished: {total} tracks, tags read from {} files, {} files \
                         skipped, folders left as they were: {}",
                        report.tags_read,
                        report.failed,
                        report.skipped_folders.len()
                    );
                }
            }
            Ok(Err(error)) => tracing::error!("scan failed: {error}"),
            Err(error) => tracing::error!("scan failed: {error}"),
        }
        self.scanning.store(false, Ordering::Relaxed);
    }

    /// Watches every folder that can be watched. Folders that cannot are scanned on the
    /// interval only.
    fn watch_folders(self: &Arc<Self>) -> Option<RecommendedWatcher> {
        let (sender, mut changes) = mpsc::unbounded_channel();
        let watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            // Reading files is not a change. Only creating, changing and removing is.
            let relevant = event.is_ok_and(|event| {
                matches!(
                    event.kind,
                    EventKind::Create(_) | EventKind::Remove(_) | EventKind::Any
                ) || matches!(event.kind, EventKind::Modify(kind)
                    if !matches!(kind, notify::event::ModifyKind::Metadata(_)))
            });
            if relevant {
                let _ = sender.send(());
            }
        });
        let mut watcher = match watcher {
            Ok(watcher) => watcher,
            Err(error) => {
                tracing::warn!("cannot watch the music folders: {error}");
                return None;
            }
        };
        for folder in &self.folders {
            if let Err(error) = watcher.watch(&folder.path, RecursiveMode::Recursive) {
                tracing::warn!(
                    "cannot watch music folder `{}`, it is scanned every {:?} instead: {error}",
                    folder.name,
                    self.interval
                );
            }
        }
        let library = Arc::clone(self);
        tokio::spawn(async move {
            while changes.recv().await.is_some() {
                // Wait for a quiet moment.
                while let Ok(Some(())) = timeout(WATCH_QUIET, changes.recv()).await {}
                if library.stop.load(Ordering::Relaxed) {
                    return;
                }
                tracing::debug!("a music folder changed");
                library.requested.notify_one();
            }
        });
        Some(watcher)
    }
}
