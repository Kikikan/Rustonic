//! Browsing, lists, search and cover art, on a small library made with ffmpeg.

use std::collections::HashSet;
use std::io::Cursor;
use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};

use crate::api::{App, create_key};
use crate::library::wait_for;
use crate::sign_in::{ADMINS, Setup};

/// Writes a short MP3 with these tags.
pub fn write_mp3(path: &Path, tags: &[(&str, &str)]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut command = Command::new("ffmpeg");
    command
        .args(["-v", "error", "-y", "-f", "lavfi", "-i", "sine=duration=2"])
        .args(["-c:a", "libmp3lame"]);
    for (name, value) in tags {
        command.arg("-metadata").arg(format!("{name}={value}"));
    }
    let output = command
        .arg(path)
        .output()
        .expect("ffmpeg must be installed to run the tests");
    assert!(output.status.success(), "{output:?}");
}

/// Writes a JPEG of one colour.
pub fn write_jpeg(path: &Path, width: u32, height: u32) {
    let output = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg(format!("color=c=red:s={width}x{height}"))
        .args(["-frames:v", "1"])
        .arg(path)
        .output()
        .expect("ffmpeg must be installed to run the tests");
    assert!(output.status.success(), "{output:?}");
}

struct Library {
    setup: Setup,
    app: App,
    key: String,
}

impl Library {
    async fn get(&self, method: &str, query: &str) -> Value {
        let json = self
            .app
            .json(method, &format!("{}&{query}", self.key))
            .await;
        assert_eq!(json["status"], "ok", "{method}?{query}: {json}");
        json
    }

    async fn assert_error(&self, method: &str, query: &str, code: i64) {
        self.app
            .assert_error(method, &format!("{}&{query}", self.key), code)
            .await;
    }
}

/// Ákos (2 songs, with a folder cover), The Beatles (2 songs) and 2Pac (1 song).
async fn library() -> Library {
    let setup = Setup::with(Default::default(), &[("RUSTONIC_SCAN__WATCH", "false")]).await;
    let mut admin = setup.sign_in("1", "boss", &[ADMINS]).await;
    let key = format!("apiKey={}", create_key(&mut admin, "phone").await);
    let app = App::new(&setup);
    let music = setup.server.music_dir();
    let albums: [(&str, &str, &str, &str, &[&str]); 3] = [
        ("Ákos", "Andante", "2003", "Pop", &["Ébredés", "Ikon"]),
        (
            "The Beatles",
            "Abbey Road",
            "1969",
            "Rock",
            &["Come Together", "Something"],
        ),
        (
            "2Pac",
            "Me Against the World",
            "1995",
            "Hip-Hop",
            &["Dear Mama"],
        ),
    ];
    for (artist, album, year, genre, titles) in albums {
        for (number, title) in titles.iter().enumerate() {
            let track = (number + 1).to_string();
            write_mp3(
                &music.join(artist).join(album).join(format!("{track}.mp3")),
                &[
                    ("title", title),
                    ("artist", artist),
                    ("album_artist", artist),
                    ("album", album),
                    ("date", year),
                    ("genre", genre),
                    ("track", &track),
                ],
            );
        }
    }
    write_jpeg(&music.join("Ákos/Andante/cover.jpg"), 1600, 800);
    wait_for(&app, &key, |status| status["scanning"] == false).await;
    app.json("startScan", &key).await;
    wait_for(&app, &key, |status| {
        status["scanning"] == false && status["count"] == 5
    })
    .await;
    Library { setup, app, key }
}

fn names(list: &Value, field: &str) -> Vec<String> {
    list.as_array()
        .unwrap_or_else(|| panic!("not a list: {list}"))
        .iter()
        .map(|item| item[field].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn browsing_by_tags() {
    let library = library().await;
    let folders = library.get("getMusicFolders", "").await;
    assert_eq!(
        folders["musicFolders"]["musicFolder"],
        json!([{"id": 1, "name": "Music"}])
    );

    let artists = library.get("getArtists", "").await["artists"].take();
    assert_eq!(artists["ignoredArticles"], "The El La Los Las Le Les");
    assert_eq!(names(&artists["index"], "name"), ["#", "A", "B"]);
    let beatles = &artists["index"][2]["artist"][0];
    assert_eq!(
        (beatles["name"].as_str(), beatles["albumCount"].as_i64()),
        (Some("The Beatles"), Some(1))
    );
    assert_eq!(beatles["sortName"], "Beatles");

    let akos_id = artists["index"][1]["artist"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let akos = library.get("getArtist", &format!("id={akos_id}")).await["artist"].take();
    assert_eq!(akos["name"], "Ákos");
    let album = &akos["album"][0];
    assert_eq!(album["name"], "Andante");
    assert_eq!(
        (album["songCount"].as_i64(), album["year"].as_i64()),
        (Some(2), Some(2003))
    );
    assert_eq!(album["genre"], "Pop");
    assert_eq!(album["artistId"], akos_id.as_str());
    assert!(album["coverArt"].as_str().unwrap().starts_with("ca-"));

    let album_id = album["id"].as_str().unwrap().to_owned();
    let album = library.get("getAlbum", &format!("id={album_id}")).await["album"].take();
    assert_eq!(names(&album["song"], "title"), ["Ébredés", "Ikon"]);
    let song = &album["song"][0];
    assert_eq!(
        (song["track"].as_i64(), song["duration"].as_i64()),
        (Some(1), Some(2))
    );
    assert_eq!(song["albumId"], album_id.as_str());
    assert_eq!(song["coverArt"], album["coverArt"]);
    assert_eq!(song["suffix"], "mp3");
    assert_eq!(song["contentType"], "audio/mpeg");
    assert_eq!(song["path"], "Ákos/Andante/1.mp3");
    assert!(song["created"].as_str().unwrap().ends_with('Z'));

    let song_id = song["id"].as_str().unwrap().to_owned();
    let again = library.get("getSong", &format!("id={song_id}")).await;
    assert_eq!(&again["song"], song);

    let genres = library.get("getGenres", "").await["genres"]["genre"].take();
    assert_eq!(names(&genres, "value"), ["Hip-Hop", "Pop", "Rock"]);
    assert_eq!(
        (
            genres[1]["songCount"].as_i64(),
            genres[1]["albumCount"].as_i64()
        ),
        (Some(2), Some(1))
    );

    for (method, wrong) in [
        ("getArtist", &album_id),
        ("getAlbum", &song_id),
        ("getSong", &akos_id),
    ] {
        library
            .assert_error(method, &format!("id={wrong}"), 70)
            .await;
        library.assert_error(method, "id=al-999999", 70).await;
        library.assert_error(method, "", 10).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn browsing_by_folders() {
    let library = library().await;
    let indexes = library.get("getIndexes", "").await["indexes"].take();
    assert_eq!(names(&indexes["index"], "name"), ["#", "A", "B"]);
    let modified = indexes["lastModified"].as_i64().unwrap();
    assert!(modified > 1_700_000_000_000, "{modified}");
    let unchanged = library
        .get("getIndexes", &format!("ifModifiedSince={modified}"))
        .await;
    assert_eq!(unchanged["indexes"]["index"], json!([]));

    let akos = indexes["index"][1]["artist"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(akos.starts_with("dir-"));
    let artist = library
        .get("getMusicDirectory", &format!("id={akos}"))
        .await["directory"]
        .take();
    assert_eq!(artist["name"], "Ákos");
    let album = &artist["child"][0];
    assert_eq!(
        (album["title"].as_str(), album["isDir"].as_bool()),
        (Some("Andante"), Some(true))
    );
    let album_dir = album["id"].as_str().unwrap().to_owned();
    let songs = library
        .get("getMusicDirectory", &format!("id={album_dir}"))
        .await["directory"]
        .take();
    assert_eq!(songs["parent"], akos.as_str());
    assert_eq!(names(&songs["child"], "title"), ["Ébredés", "Ikon"]);
    assert_eq!(songs["child"][0]["parent"], album_dir.as_str());

    // Albums and artists from the tag views open as folders too.
    let list = library.get("getAlbumList", "type=alphabeticalByName").await;
    let abbey = &list["albumList"]["album"][0];
    assert_eq!(
        (abbey["title"].as_str(), abbey["isDir"].as_bool()),
        (Some("Abbey Road"), Some(true))
    );
    let opened = library
        .get(
            "getMusicDirectory",
            &format!("id={}", abbey["id"].as_str().unwrap()),
        )
        .await;
    assert_eq!(
        names(&opened["directory"]["child"], "title"),
        ["Come Together", "Something"]
    );
    let by_artist = library
        .get(
            "getMusicDirectory",
            &format!("id={}", abbey["parent"].as_str().unwrap()),
        )
        .await;
    assert_eq!(by_artist["directory"]["name"], "The Beatles");

    library
        .assert_error("getMusicDirectory", "id=dir-999999", 70)
        .await;
    library
        .assert_error("getMusicDirectory", "id=tr-1", 70)
        .await;
    library
        .assert_error("getIndexes", "musicFolderId=2", 70)
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn album_lists() {
    let library = library().await;
    let list = |query: &'static str| {
        let library = &library;
        async move {
            let answer = library.get("getAlbumList2", query).await;
            names(&answer["albumList2"]["album"], "name")
        }
    };
    let all = ["Abbey Road", "Andante", "Me Against the World"];
    assert_eq!(list("type=alphabeticalByName").await, all);
    // Sorted by "Beatles", after "2Pac" and "Ákos".
    assert_eq!(
        list("type=alphabeticalByArtist").await,
        ["Me Against the World", "Andante", "Abbey Road"]
    );
    assert_eq!(
        list("type=byYear&fromYear=1960&toYear=2000").await,
        ["Abbey Road", "Me Against the World"]
    );
    assert_eq!(
        list("type=byYear&fromYear=2000&toYear=1960").await,
        ["Me Against the World", "Abbey Road"]
    );
    assert_eq!(list("type=byGenre&genre=Rock").await, ["Abbey Road"]);
    assert_eq!(list("type=newest").await.len(), 3);
    let mut random = list("type=random").await;
    random.sort();
    assert_eq!(random, all);
    for empty in ["frequent", "recent", "highest", "starred"] {
        let answer = library.get("getAlbumList2", &format!("type={empty}")).await;
        assert_eq!(answer["albumList2"], json!({"album": []}), "{empty}");
    }

    // Limits.
    assert_eq!(
        list("type=alphabeticalByName&size=1&offset=1").await,
        ["Andante"]
    );
    assert_eq!(
        list("type=alphabeticalByName&size=0").await,
        Vec::<String>::new()
    );
    assert_eq!(
        list("type=alphabeticalByName&offset=3").await,
        Vec::<String>::new()
    );
    assert_eq!(list("type=alphabeticalByName&size=100000").await, all);
    assert_eq!(
        list("type=alphabeticalByName&offset=9223372036854775807").await,
        Vec::<String>::new()
    );
    assert_eq!(list("type=alphabeticalByName&musicFolderId=1").await, all);
    for bad in [
        "size=-1",
        "size=x",
        "offset=-5",
        "musicFolderId=x",
        "size=1.5",
    ] {
        library
            .assert_error("getAlbumList2", &format!("type=newest&{bad}"), 0)
            .await;
    }
    library
        .assert_error("getAlbumList2", "type=newest&musicFolderId=2", 70)
        .await;
    library
        .assert_error("getAlbumList2", "type=sideways", 0)
        .await;
    library.assert_error("getAlbumList2", "", 10).await;
    library
        .assert_error("getAlbumList2", "type=byYear&fromYear=1960", 10)
        .await;
    library
        .assert_error("getAlbumList2", "type=byGenre", 10)
        .await;

    let folders = library
        .get("getAlbumList", "type=alphabeticalByName&size=1")
        .await;
    assert_eq!(folders["albumList"]["album"][0]["title"], "Abbey Road");

    let random = library.get("getRandomSongs", "size=3").await;
    assert_eq!(random["randomSongs"]["song"].as_array().unwrap().len(), 3);
    let pop = library.get("getRandomSongs", "genre=Pop&size=500").await;
    assert_eq!(pop["randomSongs"]["song"].as_array().unwrap().len(), 2);
    let old = library.get("getRandomSongs", "toYear=1990").await;
    assert_eq!(
        names(&old["randomSongs"]["song"], "album"),
        ["Abbey Road", "Abbey Road"]
    );

    let rock = library.get("getSongsByGenre", "genre=Rock").await;
    assert_eq!(
        names(&rock["songsByGenre"]["song"], "title"),
        ["Come Together", "Something"]
    );
    let second = library
        .get("getSongsByGenre", "genre=Rock&count=1&offset=1")
        .await;
    assert_eq!(
        names(&second["songsByGenre"]["song"], "title"),
        ["Something"]
    );
    let none = library.get("getSongsByGenre", "genre=Jazz").await;
    assert_eq!(none["songsByGenre"], json!({"song": []}));
    library.assert_error("getSongsByGenre", "", 10).await;
    library
        .assert_error("getSongsByGenre", "genre=Rock&count=-1", 0)
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn search() {
    let library = library().await;
    let found = library.get("search3", "query=akos").await["searchResult3"].take();
    assert_eq!(names(&found["artist"], "name"), ["Ákos"]);
    assert_eq!(names(&found["album"], "name"), ["Andante"]);
    assert_eq!(names(&found["song"], "title"), ["Ébredés", "Ikon"]);
    let found = library.get("search3", "query=EBRED").await["searchResult3"].take();
    assert_eq!(names(&found["song"], "title"), ["Ébredés"]);
    // Every word must match, in any field.
    let found = library.get("search3", "query=beatles%20some").await["searchResult3"].take();
    assert_eq!(names(&found["song"], "title"), ["Something"]);
    assert_eq!(found["artist"], json!([]));
    let found = library.get("search3", "query=%25").await["searchResult3"].take();
    assert_eq!(found, json!({"artist": [], "album": [], "song": []}));

    // An empty query pages through everything, in a stable order.
    for query in ["query=", "query=%22%22", ""] {
        let mut seen = HashSet::new();
        for offset in [0, 2, 4] {
            let page = library
                .get(
                    "search3",
                    &format!("{query}&artistCount=0&albumCount=0&songCount=2&songOffset={offset}"),
                )
                .await["searchResult3"]
                .take();
            assert_eq!(page["artist"], json!([]));
            for id in names(&page["song"], "id") {
                assert!(seen.insert(id), "{query}: songs repeat");
            }
        }
        assert_eq!(seen.len(), 5, "{query}");
        let all = library
            .get("search3", &format!("{query}&songCount=500&albumCount=500"))
            .await;
        assert_eq!(all["searchResult3"]["album"].as_array().unwrap().len(), 3);
        assert_eq!(all["searchResult3"]["artist"].as_array().unwrap().len(), 3);
    }
    let past = library
        .get(
            "search3",
            "query=&songOffset=5&albumOffset=3&artistOffset=3",
        )
        .await;
    assert_eq!(
        past["searchResult3"],
        json!({"artist": [], "album": [], "song": []})
    );
    library
        .assert_error("search3", "query=a&songCount=-1", 0)
        .await;
    library
        .assert_error("search3", "query=a&musicFolderId=7", 70)
        .await;

    let found = library.get("search2", "query=abbey").await["searchResult2"].take();
    assert_eq!(found["album"][0]["title"], "Abbey Road");
    assert_eq!(found["album"][0]["isDir"], true);
    let found = library.get("search2", "query=2pac").await["searchResult2"].take();
    assert_eq!(
        found["artist"],
        json!([{"id": found["artist"][0]["id"], "name": "2Pac"}])
    );

    let old = library.get("search", "any=mama").await["searchResult"].take();
    assert_eq!(
        (old["offset"].as_i64(), old["totalHits"].as_i64()),
        (Some(0), Some(1))
    );
    assert_eq!(old["match"][0]["title"], "Dear Mama");
    let old = library
        .get("search", "artist=beatles&count=1&offset=1")
        .await["searchResult"]
        .take();
    assert_eq!(
        (old["offset"].as_i64(), old["totalHits"].as_i64()),
        (Some(1), Some(2))
    );
    assert_eq!(old["match"][0]["title"], "Something");
    let future = library
        .get("search", "any=mama&newerThan=99999999999999")
        .await;
    assert_eq!(future["searchResult"]["totalHits"], 0);
}

fn dimensions(data: &[u8]) -> (u32, u32) {
    image::ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .unwrap()
        .into_dimensions()
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn cover_art() {
    let library = library().await;
    let album = library.get("search3", "query=andante").await["searchResult3"]["album"][0].take();
    let cover = album["coverArt"].as_str().unwrap();
    let get = |query: String| {
        let library = &library;
        async move {
            library
                .app
                .get("getCoverArt", &format!("{}&{query}", library.key))
                .await
        }
    };

    let file = std::fs::read(
        library
            .setup
            .server
            .music_dir()
            .join("Ákos/Andante/cover.jpg"),
    )
    .unwrap();
    let original = get(format!("id={cover}")).await;
    assert_eq!(original.status, 200);
    assert_eq!(original.headers["content-type"], "image/jpeg");
    assert_eq!(original.bytes, file);

    let small = get(format!("id={cover}&size=100")).await;
    assert_eq!(small.headers["content-type"], "image/jpeg");
    assert_eq!(dimensions(&small.bytes), (100, 50));
    // Sizes are capped at 1200.
    let capped = get(format!("id={cover}&size=100000")).await;
    assert_eq!(dimensions(&capped.bytes), (1200, 600));
    let capped = get(format!("id={cover}&size=1300")).await;
    assert_eq!(
        capped.bytes,
        get(format!("id={cover}&size=1200")).await.bytes
    );
    assert_eq!(get(format!("id={cover}&size=0")).await.bytes, file);

    // Albums, songs, folders and artists have covers too.
    let song = library
        .get("getAlbum", &format!("id={}", album["id"].as_str().unwrap()))
        .await;
    let song = &song["album"]["song"][0];
    for owner in [
        &album["id"],
        &song["id"],
        &song["parent"],
        &album["artistId"],
    ] {
        let answer = get(format!("id={}&size=100", owner.as_str().unwrap())).await;
        assert_eq!(answer.bytes, small.bytes, "{owner}");
    }

    // Errors are Subsonic errors, in the format asked for.
    for missing in ["ca-999999", "al-999999", "nothing", "ca-"] {
        library
            .assert_error("getCoverArt", &format!("id={missing}"), 70)
            .await;
    }
    let beatles = library.get("search3", "query=abbey").await;
    let no_cover = beatles["searchResult3"]["album"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    library
        .assert_error("getCoverArt", &format!("id={no_cover}"), 70)
        .await;
    library.assert_error("getCoverArt", "", 10).await;
    library
        .assert_error("getCoverArt", &format!("id={cover}&size=-1"), 0)
        .await;
    library.assert_error("getAvatar", "username=boss", 70).await;
    library.assert_error("getAvatar", "", 10).await;

    // A deleted image is not found, but its cached copies still serve.
    std::fs::remove_file(
        library
            .setup
            .server
            .music_dir()
            .join("Ákos/Andante/cover.jpg"),
    )
    .unwrap();
    library
        .assert_error("getCoverArt", &format!("id={cover}"), 70)
        .await;
    assert_eq!(get(format!("id={cover}&size=100")).await.bytes, small.bytes);
}

#[tokio::test(flavor = "multi_thread")]
async fn missing_files_are_hidden() {
    let library = library().await;
    let pac = library.get("search3", "query=2pac").await["searchResult3"].take();
    let pac_artist = pac["artist"][0]["id"].as_str().unwrap().to_owned();
    let pac_song = pac["song"][0]["id"].as_str().unwrap().to_owned();
    let andante = album_id(&library, "andante").await;

    let music = library.setup.server.music_dir();
    std::fs::remove_file(music.join("Ákos/Andante/2.mp3")).unwrap();
    std::fs::remove_dir_all(music.join("2Pac")).unwrap();
    library.get("startScan", "").await;
    wait_for(&library.app, &library.key, |status| {
        status["scanning"] == false && status["count"] == 3
    })
    .await;

    let album = library.get("getAlbum", &format!("id={andante}")).await["album"].take();
    assert_eq!(names(&album["song"], "title"), ["Ébredés"]);
    assert_eq!(album["songCount"], 1);
    let found = library.get("search3", "query=ikon").await;
    assert_eq!(found["searchResult3"]["song"], json!([]));
    let artists = library.get("getArtists", "").await;
    assert_eq!(names(&artists["artists"]["index"], "name"), ["A", "B"]);
    library
        .assert_error("getArtist", &format!("id={pac_artist}"), 70)
        .await;
    library
        .assert_error("getSong", &format!("id={pac_song}"), 70)
        .await;
    let indexes = library.get("getIndexes", "").await;
    assert_eq!(names(&indexes["indexes"]["index"], "name"), ["A", "B"]);
    let all = library.get("search3", "query=&songCount=500").await;
    assert_eq!(all["searchResult3"]["song"].as_array().unwrap().len(), 3);
    let genres = library.get("getGenres", "").await;
    assert_eq!(names(&genres["genres"]["genre"], "value"), ["Pop", "Rock"]);
}

async fn album_id(library: &Library, query: &str) -> String {
    let found = library.get("search3", &format!("query={query}")).await;
    found["searchResult3"]["album"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn songs_have_their_replay_gain() {
    let library = library().await;
    let path = library.setup.server.music_dir().join("Gain/1.mp3");
    write_mp3(
        &path,
        &[
            ("title", "Quiet please"),
            ("artist", "Gain"),
            ("REPLAYGAIN_TRACK_GAIN", "-7.03 dB"),
            ("REPLAYGAIN_TRACK_PEAK", "0.988553"),
        ],
    );
    library.get("startScan", "").await;
    wait_for(&library.app, &library.key, |status| {
        status["scanning"] == false && status["count"] == 6
    })
    .await;

    let found = library.get("search3", "query=quiet").await;
    let song = &found["searchResult3"]["song"][0];
    let expected = json!({"trackGain": -7.03, "trackPeak": 0.988553});
    assert_eq!(song["replayGain"], expected);
    let id = song["id"].as_str().unwrap();
    let song = library.get("getSong", &format!("id={id}")).await;
    assert_eq!(song["song"]["replayGain"], expected);
    let query = format!("{}&id={id}", library.key);
    let xml = library.app.get("getSong", &query).await.body;
    assert!(
        xml.contains(r#"<replayGain trackGain="-7.03" trackPeak="0.988553""#),
        "{xml}"
    );

    // Without the tags it is there, but empty.
    let found = library.get("search3", "query=something").await;
    assert_eq!(found["searchResult3"]["song"][0]["replayGain"], json!({}));
}
