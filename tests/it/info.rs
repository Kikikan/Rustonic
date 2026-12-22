//! `getArtistInfo`, `getArtistInfo2`, `getAlbumInfo` and `getAlbumInfo2`.

use std::fs;
use std::path::Path;
use std::process::Command;

use reqwest::header::CONTENT_TYPE;
use serde_json::{Value, json};

use crate::api::{App, create_key};
use crate::library::{wait_for, write_tagged};
use crate::sign_in::{ADMINS, Setup};

const ARTIST_ID: &str = "11111111-2222-3333-4444-555555555555";
const ALBUM_ID: &str = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";

/// A short MP3 with MusicBrainz IDs, named as ffmpeg names them.
pub fn write_with_ids(path: &Path, (title, artist, album): (&str, &str, &str), ids: (&str, &str)) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let output = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i", "sine=duration=1"])
        .args(["-c:a", "libmp3lame", "-metadata"])
        .arg(format!("title={title}"))
        .arg("-metadata")
        .arg(format!("artist={artist}"))
        .arg("-metadata")
        .arg(format!("album={album}"))
        .arg("-metadata")
        .arg(format!("MUSICBRAINZ_ARTISTID={}", ids.0))
        .arg("-metadata")
        .arg(format!("MUSICBRAINZ_ALBUMID={}", ids.1))
        .arg(path)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

pub fn write_cover(path: &Path) {
    let output = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
        .args(["color=red:size=600x600", "-frames:v", "1"])
        .arg(path)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn artists_and_albums_are_described_from_the_library() {
    let setup = Setup::with(Default::default(), &[("RUSTONIC_SCAN__WATCH", "false")]).await;
    let mut browser = setup.sign_in("1", "ann", &[ADMINS]).await;
    let secret = create_key(&mut browser, "phone").await;
    let key = format!("apiKey={secret}");
    let app = App::new(&setup);
    let music = setup.server.music_dir();
    let ids = (ARTIST_ID, ALBUM_ID);
    write_with_ids(
        &music.join("Ann/First/one.mp3"),
        ("One", "Ann", "First"),
        ids,
    );
    write_cover(&music.join("Ann/First/cover.jpg"));
    // No IDs and no cover.
    write_tagged(&music.join("Bob/Second/two.mp3"), "Two", "Second", "Bob");
    wait_for(&app, &key, |status| status["scanning"] == false).await;
    app.json("startScan", &key).await;
    wait_for(&app, &key, |status| {
        status["scanning"] == false && status["count"] == 2
    })
    .await;

    let found = app.json("search3", &format!("{key}&query=")).await;
    let id_of = |kind: &str, field: &str, value: &str| {
        let list = found["searchResult3"][kind].as_array().unwrap();
        let item = list.iter().find(|item| item[field] == value).unwrap();
        item["id"].as_str().unwrap().to_owned()
    };
    let artist = id_of("artist", "name", "Ann");
    let album = id_of("album", "name", "First");
    let song = id_of("song", "title", "One");
    let folder = app
        .json("getMusicDirectory", &format!("{key}&id={album}"))
        .await["directory"]["child"][0]["parent"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(folder.starts_with("dir-"), "{folder}");

    let info = async |method: &str, field: &str, id: &str| -> Value {
        app.json(
            method,
            &format!("{key}&id={id}&count=5&includeNotPresent=true"),
        )
        .await[field]
            .take()
    };
    let images = |id: &str| {
        let url = |size| {
            format!("http://localhost:4533/rest/getCoverArt?id={id}&size={size}&apiKey={secret}")
        };
        (url(250), url(500), url(1200))
    };
    let expected = |musicbrainz: &str, id: &str| {
        let (small, medium, large) = images(id);
        json!({"musicBrainzId": musicbrainz, "smallImageUrl": small,
            "mediumImageUrl": medium, "largeImageUrl": large})
    };
    let ann = expected(ARTIST_ID, &artist);
    let first = expected(ALBUM_ID, &album);
    for id in [&artist, &album, &song, &folder] {
        assert_eq!(info("getArtistInfo", "artistInfo", id).await, ann, "{id}");
        assert_eq!(info("getArtistInfo2", "artistInfo2", id).await, ann, "{id}");
    }
    for id in [&album, &song, &folder] {
        assert_eq!(info("getAlbumInfo", "albumInfo", id).await, first, "{id}");
        assert_eq!(info("getAlbumInfo2", "albumInfo", id).await, first, "{id}");
    }

    // The address works as it is.
    let url = first["smallImageUrl"].as_str().unwrap();
    let url = url.replace("localhost:4533", &app.address);
    let picture = app.http.get(url).send().await.unwrap();
    assert_eq!(picture.headers()[CONTENT_TYPE], "image/jpeg");

    // What the library does not have is left out.
    let bob = id_of("artist", "name", "Bob");
    assert_eq!(info("getArtistInfo2", "artistInfo2", &bob).await, json!({}));

    let xml = app
        .get("getArtistInfo", &format!("{key}&id={artist}"))
        .await;
    let element = format!("<artistInfo><musicBrainzId>{ARTIST_ID}</musicBrainzId><smallImageUrl>");
    assert!(xml.body.contains(&element), "{}", xml.body);

    for method in [
        "getArtistInfo",
        "getArtistInfo2",
        "getAlbumInfo",
        "getAlbumInfo2",
    ] {
        app.assert_error(method, &key, 10).await;
        for id in ["ar-99", "al-99", "tr-99", "dir-99", "ca-1", "1", "x"] {
            app.assert_error(method, &format!("{key}&id={id}"), 70)
                .await;
        }
    }
    // An artist has no single album.
    for method in ["getAlbumInfo", "getAlbumInfo2"] {
        app.assert_error(method, &format!("{key}&id={artist}"), 70)
            .await;
    }
}
