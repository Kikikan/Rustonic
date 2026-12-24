//! Database connections and migrations.

pub mod api_keys;
pub mod browse;
pub mod info;
pub mod library;
pub mod listenbrainz;
pub mod online;
pub mod personal;
pub mod radio;
pub mod scim;
pub mod sessions;
pub mod shares;
pub mod synced_groups;
pub mod users;
pub mod viewer;

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use rusqlite::backup::{Backup, StepResult};
use rusqlite::{Connection, OpenFlags, TransactionBehavior};
use tokio::sync::Semaphore;

use crate::access::{Access, explain};

/// Applied in order. The position is the schema version, so only ever add to the end.
const MIGRATIONS: &[&str] = &[
    include_str!("../../migrations/0001_init.sql"),
    include_str!("../../migrations/0002_sessions.sql"),
    include_str!("../../migrations/0003_api_keys.sql"),
    include_str!("../../migrations/0004_library.sql"),
    include_str!("../../migrations/0005_browse.sql"),
    include_str!("../../migrations/0006_personal.sql"),
    include_str!("../../migrations/0007_scim.sql"),
    include_str!("../../migrations/0008_radio.sql"),
    include_str!("../../migrations/0009_artist_ids.sql"),
    include_str!("../../migrations/0010_online.sql"),
    include_str!("../../migrations/0011_listenbrainz.sql"),
    include_str!("../../migrations/0012_shares.sql"),
    include_str!("../../migrations/0013_replay_gain.sql"),
    include_str!("../../migrations/0014_folder_groups.sql"),
    include_str!("../../migrations/0015_synced_roles.sql"),
];

const MAX_READERS: usize = 4;
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug)]
pub enum DbError {
    Sqlite(rusqlite::Error),
    /// The database was written by a newer version of the server.
    TooNew {
        found: usize,
    },
    /// The database task panicked or the server is shutting down.
    Interrupted,
}

impl fmt::Display for DbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sqlite(error) => write!(f, "database error: {error}"),
            Self::TooNew { found } => write!(
                f,
                "the database has schema version {found}, but this version of the server only \
                 knows versions up to {}",
                MIGRATIONS.len()
            ),
            Self::Interrupted => f.write_str("the database task was interrupted"),
        }
    }
}

impl std::error::Error for DbError {}

impl From<rusqlite::Error> for DbError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

/// One connection for writing and a small pool for reading. All work runs on blocking threads.
#[derive(Clone)]
pub struct Db(Arc<Inner>);

struct Inner {
    path: PathBuf,
    writer: Mutex<Connection>,
    idle_readers: Mutex<Vec<Connection>>,
    reader_permits: Arc<Semaphore>,
}

impl Db {
    /// Opens or creates the database and brings its schema up to date. Blocks.
    pub fn open(path: &Path) -> Result<Self, DbError> {
        let mut writer = Connection::open(path)?;
        configure(&writer)?;
        writer.pragma_update(None, "journal_mode", "WAL")?;
        let applied = migrate(&mut writer, MIGRATIONS)?;
        tracing::info!(
            "database ready: schema version {}, migrations applied: {applied}",
            MIGRATIONS.len()
        );
        Ok(Self(Arc::new(Inner {
            path: path.to_owned(),
            writer: Mutex::new(writer),
            idle_readers: Mutex::new(Vec::new()),
            reader_permits: Arc::new(Semaphore::new(MAX_READERS)),
        })))
    }

    pub async fn read<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static,
    ) -> Result<T, DbError> {
        let permit = Arc::clone(&self.0.reader_permits)
            .acquire_owned()
            .await
            .map_err(|_| DbError::Interrupted)?;
        let inner = Arc::clone(&self.0);
        run_blocking(move || {
            // Held by the task, not the caller, so a cancelled request still counts until it ends.
            let _permit = permit;
            let idle = lock(&inner.idle_readers).pop();
            let connection = match idle {
                Some(connection) => connection,
                None => open_reader(&inner.path)?,
            };
            let result = work(&connection);
            lock(&inner.idle_readers).push(connection);
            Ok(result?)
        })
        .await
    }

    pub async fn write<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Connection) -> rusqlite::Result<T> + Send + 'static,
    ) -> Result<T, DbError> {
        let inner = Arc::clone(&self.0);
        run_blocking(move || Ok(work(&mut lock(&inner.writer))?)).await
    }

    /// Like `write`, for work that already runs on a blocking thread, such as a scan.
    pub fn write_blocking<T>(
        &self,
        work: impl FnOnce(&mut Connection) -> rusqlite::Result<T>,
    ) -> Result<T, DbError> {
        Ok(work(&mut lock(&self.0.writer))?)
    }

    /// Reads from the database file and confirms that it has the schema this server expects.
    pub async fn is_healthy(&self) -> Result<bool, DbError> {
        let version = self.read(schema_version).await?;
        Ok(version == MIGRATIONS.len())
    }
}

async fn run_blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, DbError> + Send + 'static,
) -> Result<T, DbError> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or(Err(DbError::Interrupted))
}

/// Ignores poisoning: a panic cannot leave a connection half-changed, because an open transaction
/// is rolled back when it is dropped.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn open_reader(path: &Path) -> rusqlite::Result<Connection> {
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    configure(&connection)?;
    Ok(connection)
}

/// Copies the database into a new file, also while the server is using it. Blocks.
pub fn backup(source: &Path, target: &Path) -> Result<(), String> {
    let from = open_reader(source)
        .map_err(|error| format!("cannot open the database {}: {error}", source.display()))?;
    create_private(target).map_err(|error| {
        let problem = match error.kind() {
            io::ErrorKind::AlreadyExists => "the file already exists".to_owned(),
            _ => explain(&error, target, Access::Write),
        };
        format!("cannot create {}: {problem}", target.display())
    })?;
    copy(&from, target).map_err(|error| {
        // Half a copy must not look like a backup.
        let _ = fs::remove_file(target);
        format!("cannot back up to {}: {error}", target.display())
    })
}

/// Creates a file that only the server's user may read. Fails if it exists.
pub fn create_private(path: &Path) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

fn copy(from: &Connection, target: &Path) -> Result<(), String> {
    let text = |error: rusqlite::Error| error.to_string();
    let mut to = Connection::open(target).map_err(text)?;
    configure(&to).map_err(text)?;
    // All pages in one step, so that no write can come in between.
    let step = Backup::new(from, &mut to).and_then(|backup| backup.step(-1));
    if step.map_err(text)? != StepResult::Done {
        return Err("the database is busy".to_owned());
    }
    // The copy is one file, without a write-ahead log next to it.
    to.pragma_update(None, "journal_mode", "DELETE")
        .map_err(text)?;
    let check: String = to
        .pragma_query_value(None, "integrity_check", |row| row.get(0))
        .map_err(text)?;
    if check != "ok" {
        return Err(format!("the copy is damaged: {check}"));
    }
    to.close().map_err(|(_, error)| text(error))
}

fn configure(connection: &Connection) -> rusqlite::Result<()> {
    connection.busy_timeout(BUSY_TIMEOUT)?;
    connection.pragma_update(None, "foreign_keys", true)?;
    // The container has no writable /tmp.
    connection.pragma_update(None, "temp_store", "MEMORY")
}

/// A configured database with the current schema, for tests.
#[cfg(test)]
pub fn in_memory() -> Connection {
    let mut connection = Connection::open_in_memory().unwrap_or_else(|error| panic!("{error}"));
    configure(&connection).unwrap_or_else(|error| panic!("{error}"));
    migrate(&mut connection, MIGRATIONS).unwrap_or_else(|error| panic!("{error}"));
    connection
}

fn schema_version(connection: &Connection) -> rusqlite::Result<usize> {
    connection.pragma_query_value(None, "user_version", |row| row.get(0))
}

/// Applies the missing migrations, all or nothing, and returns how many there were.
fn migrate(connection: &mut Connection, migrations: &[&str]) -> Result<usize, DbError> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let found = schema_version(&transaction)?;
    let missing = migrations.get(found..).ok_or(DbError::TooNew { found })?;
    for migration in missing {
        transaction.execute_batch(migration)?;
    }
    transaction.pragma_update(None, "user_version", migrations.len())?;
    transaction.commit()?;
    Ok(missing.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIRST: &str = "CREATE TABLE a (x);";
    const SECOND: &str = "CREATE TABLE b (x);";

    #[test]
    fn migrations_run_once_and_continue_from_the_last_one() {
        let mut connection = Connection::open_in_memory().unwrap();
        assert_eq!(migrate(&mut connection, &[FIRST]).unwrap(), 1);
        assert_eq!(migrate(&mut connection, &[FIRST]).unwrap(), 0);
        assert_eq!(migrate(&mut connection, &[FIRST, SECOND]).unwrap(), 1);
        assert_eq!(schema_version(&connection).unwrap(), 2);
    }

    #[test]
    fn failed_migration_changes_nothing() {
        let mut connection = Connection::open_in_memory().unwrap();
        assert!(migrate(&mut connection, &[FIRST, "not sql"]).is_err());
        assert_eq!(schema_version(&connection).unwrap(), 0);
        assert_eq!(migrate(&mut connection, &[FIRST]).unwrap(), 1);
    }

    #[test]
    fn newer_database_is_refused() {
        let mut connection = Connection::open_in_memory().unwrap();
        migrate(&mut connection, &[FIRST, SECOND]).unwrap();
        assert!(matches!(
            migrate(&mut connection, &[FIRST]),
            Err(DbError::TooNew { found: 2 })
        ));
    }

    #[tokio::test]
    async fn connections_are_configured() {
        fn settings(connection: &Connection) -> rusqlite::Result<(i64, String)> {
            let foreign_keys =
                connection.pragma_query_value(None, "foreign_keys", |row| row.get(0))?;
            let journal = connection.pragma_query_value(None, "journal_mode", |row| row.get(0))?;
            Ok((foreign_keys, journal))
        }

        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("test.db")).unwrap();
        let expected = (1, "wal".to_owned());
        assert_eq!(db.read(settings).await.unwrap(), expected);
        assert_eq!(db.write(|c| settings(c)).await.unwrap(), expected);

        let write_through_reader = db.read(|c| c.execute("DELETE FROM users", [])).await;
        assert!(write_through_reader.is_err());
    }
}
