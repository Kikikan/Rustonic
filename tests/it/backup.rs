//! Copying the database while the server runs, and starting from the copy somewhere else.

use std::fs;
use std::path::Path;
use std::process::Output;
use std::sync::Arc;

use tempfile::TempDir;

use crate::api::{App, create_key};
use crate::harness::{Server, command};
use crate::library::{wait_for, write_mp3};
use crate::sign_in::{ADMINS, Setup};

fn backup(dir: &TempDir, target: &Path) -> Output {
    command(dir).arg("backup").arg(target).output().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_backup_restores_accounts_keys_and_personal_data() {
    let env = [("RUSTONIC_SCAN__WATCH", "false")];
    let setup = Setup::with(Default::default(), &env).await;
    write_mp3(&setup.server.music_dir().join("Ann/one.mp3"), "One");
    let mut browser = setup.sign_in("1", "ann", &[ADMINS]).await;
    let key = format!("apiKey={}", create_key(&mut browser, "phone").await);
    let app = App::new(&setup);
    app.json("startScan", &key).await;
    wait_for(&app, &key, |status| {
        status["scanning"] == false && status["count"] == 1
    })
    .await;
    let found = app.json("search3", &format!("{key}&query=")).await;
    let song = found["searchResult3"]["song"][0]["id"].as_str().unwrap();
    app.json("star", &format!("{key}&id={song}")).await;
    let query = format!("{key}&name=Mine&songId={song}&songId={song}");
    app.json("createPlaylist", &query).await;

    // The server keeps running, and the newest changes are still in its write-ahead log.
    let old = setup.server.dir();
    let target = old.path().join("backup.db");
    let output = backup(&old, &target);
    assert!(output.status.success(), "{output:?}");
    let names: Vec<_> = fs::read_dir(old.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.starts_with("backup"))
        .collect();
    assert_eq!(names, ["backup.db"]);
    app.json("createPlaylist", &format!("{key}&name=Later"))
        .await;

    let clean = Arc::new(TempDir::new().unwrap());
    fs::create_dir(clean.path().join("data")).unwrap();
    fs::copy(&target, clean.path().join("data/rustonic.db")).unwrap();
    let Setup { provider, server } = setup;
    write_mp3(&clean.path().join("music/Ann/one.mp3"), "One");
    drop(server);
    let issuer = provider.issuer();
    let env = [env[0], ("RUSTONIC_OIDC__ISSUER", &*issuer)];
    let server = Server::start_with(&clean, &env);
    server.assert_logged("migrations applied: 0");
    let restored = Setup { provider, server };
    restored.server.assert_logged("scan finished");
    let app = App::new(&restored);
    let starred = app.json("getStarred2", &key).await;
    assert_eq!(starred["starred2"]["song"][0]["id"], song);
    let playlists = app.json("getPlaylists", &key).await;
    let playlists = playlists["playlists"]["playlist"].as_array().unwrap();
    assert_eq!(playlists.len(), 1);
    assert_eq!(playlists[0]["name"], "Mine");
    assert_eq!(playlists[0]["songCount"], 2);
    // The same person gets the same account.
    let mut browser = restored.sign_in("1", "ann", &[ADMINS]).await;
    assert!(browser.account().await.unwrap().contains("phone"));
    assert_eq!(restored.server.count("users"), 1);
}

#[test]
fn a_backup_replaces_nothing_and_needs_a_database() {
    let dir = Arc::new(TempDir::new().unwrap());
    let target = dir.path().join("backup.db");
    let output = backup(&dir, &target);
    assert_eq!(output.status.code(), Some(1));
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(error.contains("cannot open the database"), "{error}");
    assert!(!target.exists());

    drop(Server::start(&dir));
    fs::write(&target, "precious").unwrap();
    let output = backup(&dir, &target);
    assert_eq!(output.status.code(), Some(1));
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(error.contains("already exists"), "{error}");
    assert_eq!(fs::read_to_string(&target).unwrap(), "precious");
}
