//! Starts the real server on a random port with a temporary database.

// The clippy.toml exception covers test functions, but not helper functions in this folder.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};

use tempfile::TempDir;

/// A command for the server that uses the example configuration, with paths in `dir`.
fn command(dir: &TempDir) -> Command {
    let secret = dir.path().join("secret");
    fs::write(&secret, "s3cret").unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_Rustonic"));
    command
        .arg("--config")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("config.example.toml"))
        .env("RUSTONIC_LISTEN", "127.0.0.1:0")
        .env("RUSTONIC_DATA_DIR", dir.path().join("data"))
        .env("RUSTONIC_CACHE_DIR", dir.path().join("cache"))
        .env("RUSTONIC_OIDC__CLIENT_SECRET_FILE", secret)
        .env_remove("RUST_LOG");
    command
}

struct Server {
    process: Child,
    address: String,
    /// What the server logged before it was ready.
    log: String,
}

impl Server {
    fn start(dir: &TempDir) -> Self {
        let mut process = command(dir).stdout(Stdio::piped()).spawn().unwrap();
        let mut lines = BufReader::new(process.stdout.take().unwrap()).lines();
        let mut log = String::new();
        let address = loop {
            let line = lines.next().expect("the server stopped early").unwrap();
            if let Some((_, address)) = line.split_once("listening on ") {
                break address.to_owned();
            }
            log.push_str(&line);
            log.push('\n');
        };
        // Keep reading, so the server never blocks on a full pipe.
        std::thread::spawn(move || lines.for_each(drop));
        Self {
            process,
            address,
            log,
        }
    }

    fn get(&self, path: &str) -> String {
        let mut stream = TcpStream::connect(&self.address).unwrap();
        write!(
            stream,
            "GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        response
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

fn healthcheck(dir: &TempDir, address: &str) -> Output {
    command(dir)
        .arg("healthcheck")
        .env("RUSTONIC_LISTEN", address)
        .output()
        .unwrap()
}

#[test]
fn health_endpoint_and_subcommand_agree() {
    let dir = TempDir::new().unwrap();
    let server = Server::start(&dir);
    let response = server.get("/health");
    assert!(response.starts_with("HTTP/1.1 200 "), "{response}");
    assert!(response.ends_with(r#"{"status":"ok"}"#), "{response}");
    assert!(healthcheck(&dir, &server.address).status.success());

    let address = server.address.clone();
    drop(server);
    assert!(!healthcheck(&dir, &address).status.success());
}

#[test]
fn starting_twice_applies_migrations_once() {
    let dir = TempDir::new().unwrap();
    let first = Server::start(&dir).log.clone();
    assert!(first.contains("migrations applied: 1"), "{first}");

    fs::remove_dir_all(dir.path().join("cache")).unwrap();
    let second = Server::start(&dir);
    assert!(
        second.log.contains("migrations applied: 0"),
        "{}",
        second.log
    );
    assert!(second.get("/health").starts_with("HTTP/1.1 200 "));
}

#[test]
fn invalid_setting_stops_startup_and_is_named() {
    let dir = TempDir::new().unwrap();
    let output = command(&dir)
        .env("RUSTONIC_PUBLIC_URL", "music")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(error.contains("public_url"), "{error}");
    assert!(!dir.path().join("data").exists());
}
