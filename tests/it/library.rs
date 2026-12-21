//! Scanning through the API, and folder watching.

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::api::{App, create_key};
use crate::sign_in::{ADMINS, Setup};

/// Writes a short tagged MP3 with ffmpeg.
pub fn write_mp3(path: &Path, title: &str) {
    write_tagged(path, title, "Tests", "Ann");
}

pub fn write_tagged(path: &Path, title: &str, album: &str, artist: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let output = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i", "sine=duration=1"])
        .args(["-c:a", "libmp3lame", "-metadata"])
        .arg(format!("title={title}"))
        .arg("-metadata")
        .arg(format!("artist={artist}"))
        .arg("-metadata")
        .arg(format!("album={album}"))
        .arg(path)
        .output()
        .expect("ffmpeg must be installed to run the tests");
    assert!(output.status.success(), "{output:?}");
}

/// Polls the scan status until `done` accepts it.
pub async fn wait_for(app: &App, key: &str, done: impl Fn(&Value) -> bool) -> Value {
    let start = Instant::now();
    loop {
        let status = app.json("getScanStatus", key).await["scanStatus"].take();
        if done(&status) {
            return status;
        }
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "the scan status stayed at {status}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn admins_start_scans_and_everyone_sees_the_status() {
    let setup = Setup::with(Default::default(), &[("RUSTONIC_SCAN__WATCH", "false")]).await;
    let mut admin = setup.sign_in("1", "boss", &[ADMINS]).await;
    let mut user = setup.sign_in("2", "ann", &[]).await;
    let admin_key = format!("apiKey={}", create_key(&mut admin, "phone").await);
    let user_key = format!("apiKey={}", create_key(&mut user, "phone").await);
    let app = App::new(&setup);
    let idle = wait_for(&app, &user_key, |status| status["scanning"] == false).await;
    assert_eq!(idle, json!({"scanning": false, "count": 0}));

    let music = setup.server.music_dir();
    write_mp3(&music.join("Ann/Tests/one.mp3"), "One");
    write_mp3(&music.join("Ann/Tests/two.mp3"), "Two");
    app.assert_error("startScan", &user_key, 50).await;
    let started = app.json("startScan", &admin_key).await;
    assert_eq!(started["scanStatus"]["scanning"], true);
    let done = wait_for(&app, &user_key, |status| {
        status["scanning"] == false && status["count"] == 2
    })
    .await;
    assert_eq!(done["count"], 2);
    setup.server.assert_logged("scan finished: 2 tracks");

    let xml = app.get("getScanStatus", &user_key).await;
    assert!(
        xml.body
            .contains(r#"<scanStatus scanning="false" count="2"/>"#),
        "{}",
        xml.body
    );
    let user = app
        .json("getUser", &format!("{user_key}&username=ann"))
        .await;
    assert_eq!(user["user"]["folder"], json!([1]));
}

#[tokio::test(flavor = "multi_thread")]
async fn changes_in_a_watched_folder_start_a_scan() {
    let setup = Setup::new().await;
    let mut browser = setup.sign_in("1", "ann", &[]).await;
    let key = format!("apiKey={}", create_key(&mut browser, "phone").await);
    let app = App::new(&setup);
    wait_for(&app, &key, |status| status["scanning"] == false).await;

    write_mp3(&setup.server.music_dir().join("new.mp3"), "New");
    wait_for(&app, &key, |status| {
        status["scanning"] == false && status["count"] == 1
    })
    .await;
}
