//! Configuration, migrations and the health check.

use std::fs;
use std::process::Output;
use std::sync::Arc;

use tempfile::TempDir;

use crate::harness::{Browser, Server, command};

fn healthcheck(dir: &TempDir, address: &str) -> Output {
    command(dir)
        .arg("healthcheck")
        .env("RUSTONIC_LISTEN", address)
        .output()
        .unwrap()
}

#[tokio::test]
async fn health_endpoint_and_subcommand_agree() {
    let dir = Arc::new(TempDir::new().unwrap());
    let server = Server::start(&dir);
    let page = Browser::new(&server).get("/health").await;
    assert_eq!(page.status, 200);
    assert_eq!(page.body, r#"{"status":"ok"}"#);
    assert!(healthcheck(&dir, &server.address).status.success());

    let address = server.address.clone();
    drop(server);
    assert!(!healthcheck(&dir, &address).status.success());
}

#[tokio::test]
async fn starting_twice_applies_migrations_once() {
    let dir = Arc::new(TempDir::new().unwrap());
    let first = Server::start(&dir).log();
    assert!(!first.contains("migrations applied: 0"), "{first}");

    fs::remove_dir_all(dir.path().join("cache")).unwrap();
    let second = Server::start(&dir);
    second.assert_logged("migrations applied: 0");
    assert_eq!(Browser::new(&second).get("/health").await.status, 200);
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
