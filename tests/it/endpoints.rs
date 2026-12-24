//! Every method of the OpenSubsonic API description: what it answers, and who may call it.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;

use reqwest::header::CONTENT_TYPE;
use serde_json::{Value, json};

use crate::api::{Answer, App, create_key};
use crate::info::write_cover;
use crate::library::{wait_for, write_mp3};
use crate::schema;
use crate::sign_in::{ADMINS, Setup};

/// The only method the spec lets everyone call.
const PUBLIC: &str = "getOpenSubsonicExtensions";
/// Answers errors in XML, whatever `f` says.
const MEDIA: [&str; 2] = ["stream", "download"];

/// What a correct call has to give.
enum Expected {
    /// A successful answer that matches the schema.
    Answer(String),
    /// Data of this type.
    Data(String, &'static str),
    /// A Subsonic error, on purpose.
    Error(i64),
}

use Expected::{Answer as Ok, Data, Error};

struct Library {
    setup: Setup,
    app: App,
    admin: String,
}

impl Library {
    async fn start(env: &[(&str, &str)]) -> Self {
        let own = [
            ("RUSTONIC_SCAN__WATCH", "false"),
            ("RUSTONIC_SHARES__ACCESS", "signed_in"),
        ];
        let env = [&own, env].concat();
        let setup = Setup::with(Default::default(), &env).await;
        let mut browser = setup.sign_in("1", "boss", &[ADMINS]).await;
        let admin = format!("apiKey={}", create_key(&mut browser, "phone").await);
        let app = App::new(&setup);
        Self { setup, app, admin }
    }

    async fn call(&self, method: &str, query: &str) -> Value {
        let query = format!("{}&{query}", self.admin);
        let answer = self.app.json(method, &query).await;
        assert_eq!(answer["status"], "ok", "{method}: {answer}");
        answer
    }

    /// Creates something twice and returns the IDs, one to change and one to delete.
    async fn two_playlists(&self) -> [String; 2] {
        let mut ids = Vec::new();
        for name in ["First", "Second"] {
            let created = self.call("createPlaylist", &format!("name={name}")).await;
            ids.push(created["playlist"]["id"].as_str().unwrap().to_owned());
        }
        ids.try_into().unwrap()
    }

    async fn two_shares(&self, song: &str) -> [String; 2] {
        let mut ids = Vec::new();
        for _ in 0..2 {
            let created = self.call("createShare", &format!("id={song}")).await;
            ids.push(
                created["shares"]["share"][0]["id"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
            );
        }
        ids.try_into().unwrap()
    }

    async fn two_stations(&self) -> [String; 2] {
        for name in ["First", "Second"] {
            let query = format!("name={name}&streamUrl=https://radio.example.com/{name}");
            self.call("createInternetRadioStation", &query).await;
        }
        let stations = self.call("getInternetRadioStations", "").await;
        let id = |index: usize| {
            let station = &stations["internetRadioStations"]["internetRadioStation"][index];
            station["id"].as_str().unwrap().to_owned()
        };
        [id(0), id(1)]
    }

    /// The expected answers of all methods, with a library of one song.
    async fn expectations(&self) -> BTreeMap<&'static str, Expected> {
        let music = self.setup.server.music_dir();
        write_mp3(&music.join("Ann/Tests/one.mp3"), "One");
        write_cover(&music.join("Ann/Tests/cover.png"));
        fs::write(music.join("Ann/Tests/one.lrc"), "[00:01.00]Hello").unwrap();
        wait_for(&self.app, &self.admin, |status| status["scanning"] == false).await;
        self.call("startScan", "").await;
        wait_for(&self.app, &self.admin, |status| {
            status["scanning"] == false && status["count"] == 1
        })
        .await;

        let found = self.call("search3", "query=").await["searchResult3"].take();
        let id = |kind: &str| found[kind][0]["id"].as_str().unwrap().to_owned();
        let (song, album, artist) = (id("song"), id("album"), id("artist"));
        let indexes = self.call("getIndexes", "").await;
        let folder = indexes["indexes"]["index"][0]["artist"][0]["id"].as_str();
        let folder = folder.unwrap().to_owned();
        let [playlist, old_playlist] = self.two_playlists().await;
        let [station, old_station] = self.two_stations().await;
        let [share, old_share] = self.two_shares(&song).await;
        let media = format!("mediaId={song}&mediaType=song");
        let plain = || Ok(String::new());
        let with = |query: String| Ok(query);

        BTreeMap::from([
            ("addChatMessage", Error(0)),
            ("changePassword", Error(50)),
            ("createBookmark", with(format!("id={song}&position=1"))),
            (
                "createInternetRadioStation",
                with("name=Third&streamUrl=https://radio.example.com/3".to_owned()),
            ),
            ("createPlaylist", with(format!("name=New&songId={song}"))),
            ("createPodcastChannel", Error(0)),
            ("createShare", with(format!("id={song}&description=Tea"))),
            ("createUser", Error(50)),
            ("deleteBookmark", with(format!("id={song}"))),
            (
                "deleteInternetRadioStation",
                with(format!("id={old_station}")),
            ),
            ("deletePlaylist", with(format!("id={old_playlist}"))),
            ("deletePodcastChannel", Error(0)),
            ("deletePodcastEpisode", Error(0)),
            ("deleteShare", with(format!("id={old_share}"))),
            ("deleteUser", Error(50)),
            ("download", Data(format!("id={song}"), "audio/mpeg")),
            ("downloadPodcastEpisode", Error(0)),
            ("findSonicPath", Error(0)),
            ("getAlbum", with(format!("id={album}"))),
            ("getAlbumInfo", with(format!("id={album}"))),
            ("getAlbumInfo2", with(format!("id={album}"))),
            ("getAlbumList", with("type=newest".to_owned())),
            ("getAlbumList2", with("type=newest".to_owned())),
            ("getArtist", with(format!("id={artist}"))),
            ("getArtistInfo", with(format!("id={artist}"))),
            ("getArtistInfo2", with(format!("id={artist}"))),
            ("getArtists", plain()),
            // Identity providers do not share pictures.
            ("getAvatar", Error(70)),
            ("getBookmarks", plain()),
            ("getCaptions", Error(0)),
            ("getChatMessages", Error(0)),
            ("getCoverArt", Data(format!("id={album}"), "image/png")),
            ("getGenres", plain()),
            ("getIndexes", plain()),
            ("getInternetRadioStations", plain()),
            ("getLicense", plain()),
            ("getLyrics", with("artist=Ann&title=One".to_owned())),
            ("getLyricsBySongId", with(format!("id={song}"))),
            ("getMusicDirectory", with(format!("id={folder}"))),
            ("getMusicFolders", plain()),
            ("getNewestPodcasts", Error(0)),
            ("getNowPlaying", plain()),
            (PUBLIC, plain()),
            ("getPlayQueue", plain()),
            ("getPlayQueueByIndex", plain()),
            ("getPlaylist", with(format!("id={playlist}"))),
            ("getPlaylists", plain()),
            ("getPodcastEpisode", Error(0)),
            ("getPodcasts", Error(0)),
            ("getRandomSongs", plain()),
            ("getScanStatus", plain()),
            ("getShares", plain()),
            ("getSimilarSongs", Error(0)),
            ("getSimilarSongs2", Error(0)),
            ("getSong", with(format!("id={song}"))),
            ("getSongsByGenre", with("genre=Rock".to_owned())),
            ("getSonicSimilarTracks", Error(0)),
            ("getStarred", plain()),
            ("getStarred2", plain()),
            ("getTopSongs", with("artist=Ann".to_owned())),
            ("getTranscodeDecision", with(media.clone())),
            (
                "getTranscodeStream",
                Data(
                    format!("{media}&transcodeParams=mp3-64-44100-1"),
                    "audio/mpeg",
                ),
            ),
            ("getUser", with("username=boss".to_owned())),
            ("getUsers", plain()),
            ("getVideoInfo", Error(0)),
            ("getVideos", Error(0)),
            ("hls.m3u8", Error(0)),
            ("jukeboxControl", Error(0)),
            ("ping", plain()),
            ("refreshPodcasts", Error(0)),
            (
                "reportPlayback",
                with(format!("{media}&positionMs=0&state=starting")),
            ),
            ("savePlayQueue", with(format!("id={song}&current={song}"))),
            (
                "savePlayQueueByIndex",
                with(format!("id={song}&currentIndex=0")),
            ),
            ("scrobble", with(format!("id={song}"))),
            ("search", with("any=One".to_owned())),
            ("search2", with("query=One".to_owned())),
            ("search3", with("query=One".to_owned())),
            ("setRating", with(format!("id={song}&rating=5"))),
            ("star", with(format!("id={song}"))),
            ("startScan", plain()),
            ("stream", Data(format!("id={song}"), "audio/mpeg")),
            ("tokenInfo", plain()),
            ("unstar", with(format!("id={song}"))),
            (
                "updateInternetRadioStation",
                with(format!(
                    "id={station}&name=Same&streamUrl=https://radio.example.com/1"
                )),
            ),
            (
                "updatePlaylist",
                with(format!("playlistId={playlist}&songIdToAdd={song}")),
            ),
            ("updateShare", with(format!("id={share}&expires=0"))),
            ("updateUser", Error(50)),
        ])
    }
}

/// A profile of an app that plays MP3.
fn capabilities() -> String {
    json!({
        "name": "Test", "platform": "Test",
        "directPlayProfiles":
            [{"containers": ["mp3"], "audioCodecs": ["mp3"], "protocols": ["http"]}],
        "transcodingProfiles": [],
    })
    .to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn every_documented_method_answers_or_fails_on_purpose() {
    let library = Library::start(&[]).await;
    let expectations = library.expectations().await;
    let documented = schema::methods();
    let known: BTreeSet<String> = expectations.keys().map(|&name| name.to_owned()).collect();
    assert_eq!(known, documented, "the table above does not fit the schema");

    let app = &library.app;
    for (method, expected) in &expectations {
        println!("{method}");
        match expected {
            Error(code) => {
                let query = format!("{}&username=boss", library.admin);
                app.assert_error(method, &query, *code).await;
            }
            Data(query, kind) => {
                let answer = app.get(method, &format!("{}&{query}", library.admin)).await;
                assert_eq!(answer.status, 200, "{method}: {}", answer.body);
                assert_eq!(answer.headers[CONTENT_TYPE], *kind, "{method}");
                assert!(!answer.bytes.is_empty(), "{method}");
            }
            Ok(query) if *method == "getTranscodeDecision" => {
                let url = format!(
                    "http://{}/rest/{method}?{}&{query}&f=json",
                    app.address, library.admin
                );
                let request = app.http.post(url).body(capabilities());
                let answer: Value = request.send().await.unwrap().json().await.unwrap();
                assert_eq!(answer["subsonic-response"]["status"], "ok", "{answer}");
                schema::check(method, &answer);
            }
            Ok(query) => {
                library.call(method, query).await;
                let query = format!("{}&{query}", library.admin);
                // Some calls cannot be repeated.
                if !method.starts_with("delete") {
                    let xml = app.get(&format!("{method}.view"), &query).await;
                    assert_eq!(xml.headers[CONTENT_TYPE], "text/xml; charset=utf-8");
                    assert!(
                        xml.body.contains(r#"status="ok""#),
                        "{method}: {}",
                        xml.body
                    );
                }
            }
        }
    }
}

/// Checks that a method was refused with this error, in the way it reports errors.
fn assert_refused(method: &str, answer: &Answer, code: i64) {
    if method == "getTranscodeStream" {
        assert_eq!(answer.status, 401, "{method}: {}", answer.body);
        return;
    }
    assert_eq!(answer.status, 200, "{method}: {}", answer.body);
    if MEDIA.contains(&method) {
        let error = format!(r#"<error code="{code}""#);
        assert!(answer.body.contains(&error), "{method}: {}", answer.body);
        return;
    }
    let json = answer.json();
    assert_eq!(json["status"], "failed", "{method}: {json}");
    assert_eq!(json["error"]["code"], code, "{method}: {json}");
    let fields: Vec<_> = json.as_object().unwrap().keys().collect();
    assert_eq!(fields.len(), 6, "{method} says more than the error: {json}");
}

#[tokio::test(flavor = "multi_thread")]
async fn every_method_refuses_missing_revoked_and_disabled_keys() {
    // Each call comes from another address, because failed attempts are limited per address.
    let library = Library::start(&[("RUSTONIC_TRUSTED_PROXIES", "127.0.0.1")]).await;
    let expectations = library.expectations().await;
    let server = &library.setup.server;

    let mut ann = library.setup.sign_in("2", "ann", &[ADMINS]).await;
    let revoked = format!("apiKey={}", create_key(&mut ann, "old").await);
    let page = ann.account().await.unwrap();
    let start = page.find("/account/keys/").unwrap();
    let path = &page[start..start + page[start..].find('"').unwrap()];
    assert_eq!(ann.post(path).await.status, 303);

    let mut bob = library.setup.sign_in("3", "bob", &[ADMINS]).await;
    let disabled = format!("apiKey={}", create_key(&mut bob, "phone").await);
    assert_eq!(library.app.json("ping", &disabled).await["status"], "ok");
    let id: i64 = server
        .database()
        .query_row("SELECT id FROM users WHERE username = 'bob'", [], |row| {
            row.get(0)
        })
        .unwrap();
    let mut boss = library.setup.sign_in("1", "boss", &[ADMINS]).await;
    let page = boss.post(&format!("/admin/users/{id}/disable")).await;
    assert_eq!(page.status, 303);

    let tables = [
        "playlists",
        "radio_stations",
        "bookmarks",
        "annotations",
        "shares",
    ];
    let before = tables.map(|table| server.count(table));
    let mut number = 0_u32;
    for (method, expected) in &expectations {
        let query = match expected {
            Ok(query) | Data(query, _) => query.as_str(),
            Error(_) => "",
        };
        for (key, code) in [("", 10), (&*revoked, 44), (&*disabled, 44)] {
            for post in [false, true] {
                number += 1;
                let [_, a, b, c] = number.to_be_bytes();
                let url = format!("http://{}/rest/{method}", library.app.address);
                let parameters = format!("{key}&{query}&f=json");
                // This method takes its parameters from the address only.
                let request = if post && *method != "getTranscodeDecision" {
                    let form = "application/x-www-form-urlencoded";
                    let request = library.app.http.post(url).header(CONTENT_TYPE, form);
                    request.body(parameters)
                } else {
                    library.app.http.get(format!("{url}?{parameters}"))
                };
                let request = request.header("x-forwarded-for", format!("9.{a}.{b}.{c}"));
                let answer = library.app.send(request).await;
                if *method == PUBLIC {
                    assert_eq!(answer.json()["status"], "ok");
                } else {
                    assert_refused(method, &answer, code);
                }
            }
        }
    }
    assert_eq!(tables.map(|table| server.count(table)), before);
}

#[test]
fn the_compatibility_page_lists_every_method() {
    let page = include_str!("../../docs/compatibility.md");
    let listed: BTreeSet<String> = page
        .lines()
        .filter(|line| line.starts_with("| `"))
        .filter_map(|line| line.split('`').nth(1))
        .map(str::to_owned)
        .collect();
    let missing: Vec<_> = schema::methods().difference(&listed).cloned().collect();
    assert!(
        missing.is_empty(),
        "not in docs/compatibility.md: {missing:?}"
    );
}
