//! Texts and pictures of artists and albums from the internet, if the owner turned them on.
//!
//! Only `getArtistInfo` and its relatives start a lookup, always by MusicBrainz ID. It runs on
//! its own, so that an app gets what the library knows if the services take too long. The answer
//! is kept for the next time.

mod services;

use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use sha2::{Digest, Sha256};
use tokio::sync::watch;
use tokio::task::spawn_blocking;
use tokio::time::timeout;

use crate::access::{Access, explain};
use crate::auth::now;
use crate::cache;
use crate::config::Config;
use crate::db::online::{self as stored, Entry, Kind, Picture};
use crate::db::{Db, DbError};
use crate::library::covers::{Copies, Source};
use crate::library::tags::is_musicbrainz_id;

use services::Services;
pub use services::USER_AGENT;

const DAY: i64 = 24 * 60 * 60;
/// How long an answer counts, also if it is that nothing was found.
const KEEP: i64 = 30 * DAY;
/// When to ask again after a service failed.
const RETRY: i64 = 10 * 60;
/// Expired answers are still used if a service is down. After this time they are removed.
const FORGET: i64 = 90 * DAY;
/// How long an app waits for the services.
const PATIENCE: Duration = Duration::from_secs(3);
/// After a picture could not be loaded, no other is tried for this long, so that a list of
/// artists does not wait for each one.
const PICTURE_PAUSE: Duration = Duration::from_secs(60);
/// MusicBrainz takes at least a second for each. More are not started; the app can ask again.
const MAX_JOBS: usize = 100;

pub struct Online {
    services: Services,
    db: Db,
    /// Pictures, and smaller copies of them.
    folder: PathBuf,
    cache_size: u64,
    /// What is being loaded. The channel closes when it is done.
    jobs: Mutex<HashMap<String, watch::Receiver<()>>>,
    pictures_failed: Mutex<Option<Instant>>,
}

impl Online {
    /// `None` if the setting is off. Then nothing exists that could send a request.
    pub fn open(config: &Config, db: &Db) -> Result<Option<Arc<Self>>, Box<dyn std::error::Error>> {
        if !config.online.enabled {
            return Ok(None);
        }
        Ok(Some(Arc::new(Self {
            services: Services::new(config.online.test_url.as_deref())?,
            db: db.clone(),
            folder: config.cache_dir.join("pictures"),
            cache_size: config.online.cache_size,
            jobs: Mutex::default(),
            pictures_failed: Mutex::default(),
        })))
    }

    /// Smaller copies are next to the pictures and count for the same limit.
    pub fn copies(&self) -> Copies {
        Copies {
            folder: self.folder.clone(),
            limit: Some(self.cache_size),
        }
    }

    /// What is known about an artist or album. Asks the services if that is missing or old, and
    /// waits a short time for them.
    pub async fn describe(
        self: &Arc<Self>,
        kind: Kind,
        musicbrainz_id: &str,
        wants_picture: bool,
    ) -> Option<Entry> {
        let id = musicbrainz_id.to_ascii_lowercase();
        if !is_musicbrainz_id(&id) {
            return None;
        }
        let known = self.entry(kind, &id).await;
        if known.as_ref().is_some_and(is_current) {
            return known;
        }
        let this = Arc::clone(self);
        let name = format!("{} {id}", kind.name());
        let key = id.clone();
        self.run(name, async move {
            if let Err(error) = this.look_up(kind, &key, wants_picture).await {
                tracing::error!("cannot store information from the internet: {error}");
            }
        })
        .await;
        self.entry(kind, &id).await
    }

    /// The picture of an artist or album, if one was found before. Never starts a lookup, but
    /// loads the picture again if the cache has lost it.
    pub async fn picture(self: &Arc<Self>, kind: Kind, id: i64) -> Option<Source> {
        let find = || async move {
            let found = self
                .db
                .read(move |connection| stored::picture_of(connection, kind, id))
                .await;
            found.unwrap_or_else(|error| {
                tracing::error!("cannot read information from the internet: {error}");
                None
            })
        };
        let (musicbrainz_id, picture) = find().await?;
        if let Some(source) = self.cached(&picture).await {
            return Some(source);
        }
        if self.pictures_are_paused() {
            return None;
        }
        let this = Arc::clone(self);
        self.run(format!("picture {musicbrainz_id}"), async move {
            this.load_again(kind, musicbrainz_id, picture).await;
        })
        .await;
        let (_, picture) = find().await?;
        self.cached(&picture).await
    }

    async fn entry(&self, kind: Kind, id: &str) -> Option<Entry> {
        let id = id.to_owned();
        self.db
            .read(move |connection| stored::find(connection, kind, &id))
            .await
            .unwrap_or_else(|error| {
                tracing::error!("cannot read information from the internet: {error}");
                None
            })
    }

    /// Does the work in the background and waits for it, but not for long. Work with the same
    /// name is done once.
    async fn run(self: &Arc<Self>, name: String, work: impl Future<Output = ()> + Send + 'static) {
        let mut done = {
            let mut jobs = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(running) = jobs.get(&name) {
                running.clone()
            } else if jobs.len() >= MAX_JOBS {
                return;
            } else {
                let (sender, receiver) = watch::channel(());
                jobs.insert(name.clone(), receiver.clone());
                let job = Job {
                    online: Arc::clone(self),
                    name,
                    _done: sender,
                };
                tokio::spawn(async move {
                    let _job = job;
                    work.await;
                });
                receiver
            }
        };
        // An error means that the work is done. After a timeout it goes on.
        let _ = timeout(PATIENCE, done.changed()).await;
    }

    async fn look_up(&self, kind: Kind, id: &str, wants_picture: bool) -> Result<(), DbError> {
        let old = self.entry(kind, id).await;
        // Another request may have finished this in the meantime.
        if old.as_ref().is_some_and(is_current) {
            return Ok(());
        }
        let found = match kind {
            Kind::Artist => self.services.artist(id).await,
            Kind::Album => self.services.album(id, wants_picture).await,
        };
        let mut complete = true;
        let mut failed = |problem: &services::Problem| {
            complete = false;
            tracing::warn!(
                "cannot complete the information about an {}: {problem}",
                kind.name()
            );
        };
        let (old_text, old_picture) = old.map_or((None, None), |old| (old.text, old.picture));
        let text = found.text.unwrap_or_else(|problem| {
            failed(&problem);
            old_text
        });
        let picture = match found.picture {
            Ok(Some(download)) => Some(Picture {
                hash: self.keep(download.data).await,
                url: download.url,
                page: download.page,
                licence: download.licence,
            }),
            Ok(None) => None,
            Err(problem) => {
                failed(&problem);
                old_picture
            }
        };
        let entry = Entry {
            text,
            picture,
            expires_at: now() + if complete { KEEP } else { RETRY },
        };
        let id = id.to_owned();
        self.db
            .write(move |connection| stored::store(connection, kind, &id, &entry, now() - FORGET))
            .await
    }

    async fn load_again(&self, kind: Kind, musicbrainz_id: String, picture: Picture) {
        let hash = match self.services.download(&picture.url).await {
            Ok(Some(data)) => Some(self.keep(data).await),
            Ok(None) => None,
            Err(problem) => {
                tracing::warn!("cannot load a picture: {problem}");
                *self
                    .pictures_failed
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
                return;
            }
        };
        if hash.as_ref() == Some(&picture.hash) {
            return;
        }
        let changed = self
            .db
            .write(move |connection| {
                stored::change_picture(connection, kind, &musicbrainz_id, hash.as_deref())
            })
            .await;
        if let Err(error) = changed {
            tracing::error!("cannot store information from the internet: {error}");
        }
    }

    fn pictures_are_paused(&self) -> bool {
        self.pictures_failed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some_and(|failed| failed.elapsed() < PICTURE_PAUSE)
    }

    fn path(&self, hash: &[u8]) -> PathBuf {
        let mut name = String::new();
        for byte in hash {
            let _ = write!(name, "{byte:02x}");
        }
        self.folder.join(name)
    }

    /// The picture's file, if the cache still has it.
    async fn cached(&self, picture: &Picture) -> Option<Source> {
        let path = self.path(&picture.hash);
        let hash = picture.hash.clone();
        let work = move || {
            let file = fs::File::options().write(true).open(&path).ok()?;
            // The time of the last use decides what is removed first.
            let _ = file.set_modified(SystemTime::now());
            Some(Source {
                path,
                embedded: false,
                hash,
            })
        };
        spawn_blocking(work).await.ok().flatten()
    }

    /// Writes a picture to the cache and returns its hash. A failure only costs the cache.
    async fn keep(&self, data: Vec<u8>) -> Vec<u8> {
        let hash = Sha256::digest(&data).to_vec();
        let path = self.path(&hash);
        let folder = self.folder.clone();
        let cache_size = self.cache_size;
        let work = move || {
            if let Err(error) = write(&path, &data) {
                tracing::warn!(
                    "cannot store a picture in the cache: {}",
                    explain(&error, &folder, Access::Write)
                );
            }
            cache::shrink(&folder, cache_size);
        };
        let _ = spawn_blocking(work).await;
        hash
    }
}

/// Ends the entry in the list of jobs, even if the work panics.
struct Job {
    online: Arc<Online>,
    name: String,
    _done: watch::Sender<()>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.online
            .jobs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.name);
    }
}

fn is_current(entry: &Entry) -> bool {
    entry.expires_at > now()
}

/// Writes next to the final place first, so that a reader never sees half a file.
fn write(path: &Path, data: &[u8]) -> io::Result<()> {
    let temporary = path.with_extension("part");
    path.parent().map_or(Ok(()), fs::create_dir_all)?;
    fs::write(&temporary, data)
        .and_then(|()| fs::rename(&temporary, path))
        .inspect_err(|_| {
            let _ = fs::remove_file(&temporary);
        })
}
