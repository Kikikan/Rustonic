//! Startup, router and graceful shutdown.

mod access;
mod auth;
mod cache;
mod config;
mod db;
mod health;
mod library;
mod listenbrainz;
mod online;
mod radio;
mod scim;
mod shares;
mod subsonic;
mod time;
mod transcode;
mod web;

use std::error::Error;
use std::fs;
use std::future::Future;
use std::io::{self, IsTerminal};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::FromRef;
use axum::routing::get;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::time::timeout;
use tracing_subscriber::EnvFilter;

use crate::access::{Access, explain};
use crate::auth::Oidc;
use crate::auth::rest::FailureLimit;
use crate::config::Config;
use crate::db::Db;
use crate::library::Library;
use crate::listenbrainz::ListenBrainz;
use crate::online::Online;
use crate::shares::Links;
use crate::transcode::Transcoder;

const DEFAULT_CONFIG: &str = "/config/config.toml";
const USAGE: &str = "usage: rustonic [--config FILE] [healthcheck | backup FILE]";
const DATABASE: &str = "rustonic.db";

// Together these stay below the 10 seconds a container gets to stop.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(5);
const DATABASE_CLOSE_TIMEOUT: Duration = Duration::from_secs(1);
const RUNTIME_STOP_TIMEOUT: Duration = Duration::from_secs(1);

/// What request handlers share.
#[derive(Clone)]
struct AppState {
    config: Arc<Config>,
    db: Db,
    oidc: Arc<Oidc>,
    failures: Arc<FailureLimit>,
    library: Arc<Library>,
    /// Limits how many cover images are resized at once.
    resizes: Arc<tokio::sync::Semaphore>,
    transcoder: Arc<Transcoder>,
    /// Only there if the owner turned it on.
    online: Option<Arc<Online>>,
    listenbrainz: Arc<ListenBrainz>,
    /// Only there if sharing is on.
    links: Option<Arc<Links>>,
}

impl FromRef<AppState> for Db {
    fn from_ref(state: &AppState) -> Self {
        state.db.clone()
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

enum Command {
    Serve,
    Healthcheck,
    /// Copies the database into this new file.
    Backup(PathBuf),
}

struct Arguments {
    config: PathBuf,
    command: Command,
}

fn parse_arguments(mut arguments: impl Iterator<Item = String>) -> Result<Arguments, String> {
    let mut parsed = Arguments {
        config: PathBuf::from(DEFAULT_CONFIG),
        command: Command::Serve,
    };
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--config" => parsed.config = arguments.next().ok_or(USAGE)?.into(),
            "healthcheck" => parsed.command = Command::Healthcheck,
            "backup" => {
                parsed.command = Command::Backup(arguments.next().ok_or(USAGE)?.into());
            }
            _ => return Err(format!("unknown argument `{argument}`\n{USAGE}")),
        }
    }
    Ok(parsed)
}

/// Like `std::env::vars`, but skips variables that are not valid text instead of panicking.
fn environment() -> impl Iterator<Item = (String, String)> {
    std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
}

fn run() -> Result<(), Box<dyn Error>> {
    let arguments = parse_arguments(std::env::args().skip(1))?;
    match arguments.command {
        Command::Serve => {}
        Command::Healthcheck => {
            let listen = config::load_listen(&arguments.config, environment())?;
            return Ok(health::check(listen)?);
        }
        Command::Backup(target) => {
            let data_dir = config::load_data_dir(&arguments.config, environment())?;
            db::backup(&data_dir.join(DATABASE), &target)?;
            println!("the database was copied to {}", target.display());
            return Ok(());
        }
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_ansi(io::stdout().is_terminal())
        .init();

    let config = Config::load(&arguments.config, environment())?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(start(config));
    // Dropping the runtime would wait for blocking tasks without a limit.
    runtime.shutdown_timeout(RUNTIME_STOP_TIMEOUT);
    result
}

async fn start(config: Config) -> Result<(), Box<dyn Error>> {
    // Registered first: as process 1 in a container, the signal is ignored until this is done.
    let stop = stop_signal()?;

    prepare_directory("data_dir", &config.data_dir)?;
    prepare_directory("cache_dir", &config.cache_dir)?;
    for folder in &config.music_folders {
        // Not an error: the disk may be mounted later.
        if let Err(error) = fs::read_dir(&folder.path) {
            let problem = explain(&error, &folder.path, Access::Read);
            if access::is_denied(&error) {
                tracing::error!("music folder `{}`: {problem}", folder.name);
            } else {
                tracing::warn!(
                    "music folder `{}` is not available at {}: {problem}",
                    folder.name,
                    folder.path.display()
                );
            }
        }
    }

    check_database_files(&config.data_dir)?;
    let db = Db::open(&config.data_dir.join(DATABASE))?;
    if config.scim.is_some() {
        let (issuer, named) = (&config.oidc.issuer, config.named_groups());
        db.write_blocking(|connection| {
            let transaction = connection.transaction()?;
            db::synced_groups::apply_all(&transaction, issuer, &named, auth::now())?;
            transaction.commit()
        })?;
    }
    let links = Links::open(&config)?;
    let listener = TcpListener::bind(config.listen)
        .await
        .map_err(|error| format!("setting `listen`: cannot use {}: {error}", config.listen))?;
    let library = Library::open(db.clone(), &config)?;
    let transcoder = Arc::new(Transcoder::open(&config).map_err(|error| {
        format!(
            "setting `cache_dir`: cannot use {}: {}",
            config.cache_dir.display(),
            explain(&error, &config.cache_dir, Access::Write)
        )
    })?);
    let online = Online::open(&config, &db)?;
    let listenbrainz = ListenBrainz::open(&config, &db)?;
    let scanner = library.start();
    let config = Arc::new(config);
    let state = AppState {
        oidc: Arc::new(Oidc::new(Arc::clone(&config))?),
        config,
        db: db.clone(),
        failures: Arc::default(),
        library: Arc::clone(&library),
        resizes: subsonic::media::resize_permits(),
        transcoder: Arc::clone(&transcoder),
        online,
        listenbrainz: Arc::clone(&listenbrainz),
        links,
    };
    // Stops with the runtime. A play that is on its way stays in the database.
    tokio::spawn(listenbrainz.run());
    tokio::spawn(async move { transcoder.check().await });
    tracing::info!("listening on {}", listener.local_addr()?);

    serve(listener, router(state), stop).await?;
    library.stop();
    // A scan stops between two files; the database is consistent either way.
    if timeout(DATABASE_CLOSE_TIMEOUT, scanner).await.is_err() {
        tracing::warn!("the scan was still busy while stopping");
    }

    let optimize = db.write(|connection| connection.execute_batch("PRAGMA optimize"));
    match timeout(DATABASE_CLOSE_TIMEOUT, optimize).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => tracing::warn!("could not optimize the database: {error}"),
        Err(_) => tracing::warn!("the database was still busy while stopping"),
    }
    tracing::info!("stopped");
    Ok(())
}

fn router(state: AppState) -> Router {
    Router::new()
        .route("/health", get(health::health))
        .merge(subsonic::router())
        .merge(web::router(&state))
        .merge(scim::router(&state))
        .with_state(state)
}

/// Serves until `stop` completes, then gives open requests a short time to finish.
async fn serve(
    listener: TcpListener,
    router: Router,
    stop: impl Future<Output = ()>,
) -> io::Result<()> {
    let (start_drain, drain) = oneshot::channel::<()>();
    // The client address is needed to limit failed sign-ins.
    let service = router.into_make_service_with_connect_info::<SocketAddr>();
    let server = axum::serve(listener, service).with_graceful_shutdown(async {
        // An error means the sender is gone, which is a reason to stop as well.
        let _ = drain.await;
    });
    let mut server = std::pin::pin!(server.into_future());

    tokio::select! {
        result = &mut server => return result,
        () = stop => {}
    }
    tracing::info!("stopping");
    let _ = start_drain.send(());
    timeout(DRAIN_TIMEOUT, server).await.unwrap_or_else(|_| {
        tracing::info!("closing connections that are still open");
        Ok(())
    })
}

/// Completes on SIGTERM or Ctrl+C. The handlers are active as soon as this function returns.
#[cfg(unix)]
fn stop_signal() -> io::Result<impl Future<Output = ()>> {
    use tokio::signal::unix::{SignalKind, signal};

    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    Ok(async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
    })
}

#[cfg(windows)]
fn stop_signal() -> io::Result<impl Future<Output = ()>> {
    let mut interrupt = tokio::signal::windows::ctrl_c()?;
    Ok(async move {
        interrupt.recv().await;
    })
}

/// Creates the directory if needed and checks that the server can write to it.
fn prepare_directory(setting: &str, path: &Path) -> Result<(), String> {
    let probe = path.join(".rustonic-write-test");
    fs::create_dir_all(path)
        .and_then(|()| fs::write(&probe, b""))
        .and_then(|()| fs::remove_file(&probe))
        .map_err(|error| {
            format!(
                "setting `{setting}`: cannot write to {}: {}",
                path.display(),
                explain(&error, path, Access::Write)
            )
        })
}

/// SQLite does not say why it cannot open a file. After a change of the container's user, the
/// folder may be writable while the files in it still belong to the old one.
fn check_database_files(data_dir: &Path) -> Result<(), String> {
    for name in ["rustonic.db", "rustonic.db-wal", "rustonic.db-shm"] {
        let path = data_dir.join(name);
        match fs::OpenOptions::new().read(true).write(true).open(&path) {
            Err(error) if access::is_denied(&error) => {
                return Err(format!(
                    "cannot open the database file {}: {}",
                    path.display(),
                    explain(&error, &path, Access::Write)
                ));
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;
    use std::net::TcpStream;
    use std::sync::Arc;
    use std::time::Instant;

    use tokio::sync::Notify;

    use super::*;

    #[tokio::test(flavor = "multi_thread")]
    async fn stops_in_time_while_a_request_never_ends() {
        let started = Arc::new(Notify::new());
        let handler = {
            let started = Arc::clone(&started);
            async move || {
                started.notify_one();
                std::future::pending::<()>().await;
            }
        };
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        client
            .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .unwrap();

        let mut stopping = None;
        let stop = async {
            started.notified().await;
            stopping = Some(Instant::now());
        };
        let router = Router::new().route("/", get(handler));
        serve(listener, router, stop).await.unwrap();

        let elapsed = stopping.unwrap().elapsed();
        assert!(elapsed >= DRAIN_TIMEOUT, "the request got no time to end");
        assert!(elapsed < Duration::from_secs(8), "took {elapsed:?}");
    }
}
