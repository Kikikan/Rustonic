//! `getLyrics` and `getLyricsBySongId`.

use std::fs;

use serde_json::{Value, json};

use crate::api::{App, create_key};
use crate::library::{wait_for, write_tagged};
use crate::sign_in::Setup;

struct Library {
    setup: Setup,
    app: App,
    key: String,
}

impl Library {
    /// Songs of the artist "Ann & Bob" with these file names, titles and `.lrc` files.
    async fn with(songs: &[(&str, &str, Option<&str>)]) -> Self {
        let setup = Setup::with(Default::default(), &[("RUSTONIC_SCAN__WATCH", "false")]).await;
        let mut browser = setup.sign_in("1", "ann", &[crate::sign_in::ADMINS]).await;
        let key = format!("apiKey={}", create_key(&mut browser, "phone").await);
        let app = App::new(&setup);
        for (file, title, lyrics) in songs {
            let path = setup.server.music_dir().join(file);
            write_tagged(&path, title, "Tests", "Ann & Bob");
            if let Some(lyrics) = lyrics {
                fs::write(path.with_extension("lrc"), lyrics).unwrap();
            }
        }
        wait_for(&app, &key, |status| status["scanning"] == false).await;
        app.json("startScan", &key).await;
        wait_for(&app, &key, |status| {
            status["scanning"] == false && status["count"] == songs.len()
        })
        .await;
        Self { setup, app, key }
    }

    async fn song(&self, title: &str) -> String {
        let query = format!("{}&query={title}", self.key);
        let found = self.app.json("search3", &query).await;
        let id = found["searchResult3"]["song"][0]["id"].as_str();
        id.unwrap().to_owned()
    }

    async fn by_id(&self, id: &str) -> Value {
        let query = format!("{}&id={id}", self.key);
        let answer = self.app.json("getLyricsBySongId", &query).await;
        answer["lyricsList"]["structuredLyrics"].clone()
    }

    async fn by_name(&self, query: &str) -> Value {
        let query = format!("{}&{query}", self.key);
        self.app.json("getLyrics", &query).await["lyrics"].take()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn lyrics_come_by_song_and_by_name() {
    let library = Library::with(&[
        (
            "synced.mp3",
            "Alpha",
            Some("[ti:Alpha (live)]\n[00:01.50]One <3\n[00:03.00]Two"),
        ),
        ("plain.mp3", "Beta", Some("Uno\n\nDos")),
        ("none.mp3", "Gamma", None),
    ])
    .await;
    let alpha = library.song("Alpha").await;
    assert_eq!(
        library.by_id(&alpha).await,
        json!([{
            "displayArtist": "Ann & Bob", "displayTitle": "Alpha (live)", "lang": "und",
            "synced": true,
            "line": [{"start": 1500, "value": "One <3"}, {"start": 3000, "value": "Two"}],
        }])
    );
    let beta = library.song("Beta").await;
    assert_eq!(
        library.by_id(&beta).await,
        json!([{
            "displayArtist": "Ann & Bob", "displayTitle": "Beta", "lang": "und", "synced": false,
            "line": [{"value": "Uno"}, {"value": ""}, {"value": "Dos"}],
        }])
    );
    let xml = library
        .app
        .get("getLyricsBySongId", &format!("{}&id={alpha}", library.key))
        .await;
    assert!(
        xml.body.contains(r#"lang="und" synced="true">"#)
            && xml.body.contains(r#"<line start="1500">One &lt;3</line>"#),
        "{}",
        xml.body
    );

    // No lyrics are not an error, unlike a song that does not exist.
    let gamma = library.song("Gamma").await;
    assert_eq!(library.by_id(&gamma).await, json!([]));
    for (query, code) in [("", 10), ("&id=tr-999", 70), ("&id=al-1", 70)] {
        let query = format!("{}{query}", library.key);
        library
            .app
            .assert_error("getLyricsBySongId", &query, code)
            .await;
    }

    let text = json!({"artist": "Ann & Bob", "title": "Beta", "value": "Uno\n\nDos"});
    for query in ["title=beta", "artist=ann%20%26%20BOB&title=B%C3%A9ta"] {
        assert_eq!(library.by_name(query).await, text, "{query}");
    }
    let plain = library.by_name("title=Alpha").await;
    assert_eq!(plain["value"], "One <3\nTwo");
    for query in [
        "",
        "artist=Ann%20%26%20Bob",
        "artist=Ann&title=Beta",
        "title=Bet",
        "title=%25",
        "title=Gamma",
    ] {
        assert_eq!(
            library.by_name(query).await,
            json!({"value": ""}),
            "{query}"
        );
    }

    // A changed file counts without a scan, and a missing song has no lyrics.
    let music = library.setup.server.music_dir();
    fs::write(music.join("none.lrc"), "Now").unwrap();
    assert_eq!(library.by_id(&gamma).await[0]["line"][0]["value"], "Now");
    fs::remove_file(music.join("none.mp3")).unwrap();
    library.app.json("startScan", &library.key).await;
    wait_for(&library.app, &library.key, |status| {
        status["scanning"] == false && status["count"] == 2
    })
    .await;
    library
        .app
        .assert_error(
            "getLyricsBySongId",
            &format!("{}&id={gamma}", library.key),
            70,
        )
        .await;
    assert_eq!(library.by_name("title=Gamma").await["value"], "");
}
