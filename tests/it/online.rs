//! Information from the internet, with one fake server that stands in for all services.

use std::collections::HashSet;
use std::io::Cursor;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::http::header::{CONTENT_TYPE, LOCATION, USER_AGENT};
use axum::response::{IntoResponse, Json, Response};
use serde_json::{Value, json};
use tokio::net::TcpListener;

use crate::api::{App, create_key};
use crate::info::{write_cover, write_with_ids};
use crate::library::{wait_for, write_tagged};
use crate::sign_in::{ADMINS, Setup};

const ANN: &str = "11111111-2222-3333-4444-555555555555";
const FIRST: &str = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
const FIRST_GROUP: &str = "99999999-bbbb-cccc-dddd-eeeeeeeeeeee";
/// The services do not know this artist, and link the album directly to an article.
const CID: &str = "33333333-2222-3333-4444-555555555555";
const THIRD: &str = "cccccccc-bbbb-cccc-dddd-eeeeeeeeeeee";

const MUSICBRAINZ: &str = "musicbrainz.org";
const COMMONS: &str = "commons.wikimedia.org";
const COVERS: &str = "coverartarchive.org";
const UPLOAD: &str = "upload.wikimedia.org";

const BIOGRAPHY: &str = "Ann is a singer & <writer>.\n\
    \n\
    Text: Wikipedia, https://en.wikipedia.org/wiki/Ann_(singer) (CC BY-SA 4.0)\n\
    Picture: Wikimedia Commons, https://commons.wikimedia.org/wiki/File:Ann.jpg (CC BY 4.0)";
const NOTES: &str = "First is an album.\n\
    \n\
    Text: Wikipedia, https://en.wikipedia.org/wiki/First_(album) (CC BY-SA 4.0)";

struct Seen {
    at: Instant,
    /// Host, path and query.
    url: String,
    agent: String,
    /// Everything that was sent, to look for what must not be there.
    everything: String,
}

#[derive(Default)]
struct Shared {
    address: String,
    seen: Vec<Seen>,
    down: HashSet<&'static str>,
    /// How many requests MusicBrainz still refuses because it is busy.
    busy: usize,
    delay: Duration,
}

/// Answers like the real services, as far as the server uses them.
struct Services(Arc<Mutex<Shared>>);

// Made once and before they are asked for, because this is slow without optimization.
static PORTRAIT: LazyLock<Vec<u8>> = LazyLock::new(|| picture(1280, 640));
static COVER: LazyLock<Vec<u8>> = LazyLock::new(|| picture(1200, 1200));

fn picture(width: u32, height: u32) -> Vec<u8> {
    let mut data = Vec::new();
    image::RgbImage::from_fn(width, height, |x, y| {
        image::Rgb([(x * 7 % 256) as u8, (y * 5 % 256) as u8, 90])
    })
    .write_to(&mut Cursor::new(&mut data), image::ImageFormat::Jpeg)
    .unwrap();
    data
}

fn width(data: &[u8]) -> u32 {
    image::load_from_memory(data).unwrap().width()
}

async fn answer(State(shared): State<Arc<Mutex<Shared>>>, request: Request) -> Response {
    let url = request.uri().to_string();
    let url = url.trim_start_matches('/').to_owned();
    let (host, path) = url.split_once('/').unwrap();
    let (delay, address, refused) = {
        let mut shared = shared.lock().unwrap();
        shared.seen.push(Seen {
            at: Instant::now(),
            url: url.clone(),
            agent: request.headers()[USER_AGENT].to_str().unwrap().to_owned(),
            everything: format!("{url} {:?}", request.headers()),
        });
        let busy = host == MUSICBRAINZ && shared.busy > 0;
        shared.busy -= usize::from(busy);
        let refused = busy || shared.down.contains(host);
        (shared.delay, shared.address.clone(), refused)
    };
    tokio::time::sleep(delay).await;
    if refused {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let linked = |item: &str| {
        json!([
            {"type": "discogs", "url": {"resource": "https://www.discogs.com/artist/1"}},
            {"type": "wikidata", "ended": false,
                "url": {"resource": format!("https://www.wikidata.org/wiki/{item}")}},
        ])
    };
    let page = |page: Value| Json(json!({"query": {"pages": [page]}})).into_response();
    let jpeg = |data: Vec<u8>| ([(CONTENT_TYPE, "image/jpeg")], data).into_response();
    let items = "w/rest.php/wikibase/v1/entities/items";
    match host {
        MUSICBRAINZ if path == format!("ws/2/artist/{ANN}?inc=url-rels&fmt=json") => {
            Json(json!({"id": ANN, "relations": linked("Q1")})).into_response()
        }
        MUSICBRAINZ if path.starts_with(&format!("ws/2/release/{FIRST}?")) => {
            let group = json!({"id": FIRST_GROUP, "relations": linked("Q2")});
            Json(json!({"id": FIRST, "relations": [], "release-group": group})).into_response()
        }
        MUSICBRAINZ if path.starts_with(&format!("ws/2/release/{THIRD}?")) => {
            let article = json!({"type": "wikipedia",
                "url": {"resource": "https://en.wikipedia.org/wiki/First_(album)"}});
            let group = json!({"id": THIRD, "relations": [article]});
            Json(json!({"id": THIRD, "relations": [], "release-group": group})).into_response()
        }
        "www.wikidata.org" if path == format!("{items}/Q1/sitelinks/enwiki") => {
            Json(json!({"title": "Ann (singer)"})).into_response()
        }
        "www.wikidata.org" if path == format!("{items}/Q2/sitelinks/enwiki") => {
            Json(json!({"title": "First (album)"})).into_response()
        }
        "www.wikidata.org" if path == format!("{items}/Q1/statements?property=P18") => {
            let picture = json!({"rank": "normal", "value": {"content": "Ann.jpg"}});
            Json(json!({"P18": [picture]})).into_response()
        }
        "en.wikipedia.org" if path.contains("titles=Ann+%28singer%29") => page(json!({
            "extract": "Ann is a singer & <writer>.\n",
            "fullurl": "https://en.wikipedia.org/wiki/Ann_(singer)",
        })),
        "en.wikipedia.org" if path.contains("titles=First+%28album%29") => page(json!({
            "extract": "First is an album.",
            "fullurl": "https://en.wikipedia.org/wiki/First_(album)",
        })),
        COMMONS if path.contains("titles=File%3AAnn.jpg") => page(json!({"imageinfo": [{
            "thumburl": format!("{address}/{UPLOAD}/ann.jpg"),
            "descriptionurl": "https://commons.wikimedia.org/wiki/File:Ann.jpg",
            "extmetadata": {"LicenseShortName": {"value": "CC BY 4.0"}},
        }]})),
        UPLOAD => jpeg(PORTRAIT.clone()),
        // Only another edition has a cover, and the image is somewhere else.
        COVERS if path == format!("release-group/{FIRST_GROUP}/front-1200") => {
            let target = format!("{address}/archive.org/first.jpg");
            (StatusCode::TEMPORARY_REDIRECT, [(LOCATION, target)]).into_response()
        }
        "archive.org" => jpeg(COVER.clone()),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

impl Services {
    async fn start() -> Self {
        LazyLock::force(&PORTRAIT);
        LazyLock::force(&COVER);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let shared = Arc::new(Mutex::new(Shared {
            address: format!("http://{}", listener.local_addr().unwrap()),
            ..Shared::default()
        }));
        let router = Router::new()
            .fallback(answer)
            .with_state(Arc::clone(&shared));
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self(shared)
    }

    fn change(&self, change: impl FnOnce(&mut Shared)) {
        change(&mut self.0.lock().unwrap());
    }

    /// The requests since the last call, as host, path and query.
    fn take(&self) -> Vec<String> {
        let mut shared = self.0.lock().unwrap();
        shared.seen.drain(..).map(|seen| seen.url).collect()
    }
}

struct Test {
    setup: Setup,
    services: Services,
    app: App,
    key: String,
}

impl Test {
    /// Three artists: Ann is known everywhere, Bob has no IDs, and nobody knows Cid.
    async fn start(env: &[(&str, &str)], with_cover: bool) -> Self {
        let services = Services::start().await;
        let address = services.0.lock().unwrap().address.clone();
        let mut all = vec![
            ("RUSTONIC_SCAN__WATCH", "false"),
            ("RUSTONIC_ONLINE__TEST_URL", address.as_str()),
        ];
        all.extend(env);
        let setup = Setup::with(Default::default(), &all).await;
        let mut browser = setup.sign_in("1", "private-user-name", &[ADMINS]).await;
        let key = format!("apiKey={}", create_key(&mut browser, "phone").await);
        let app = App::new(&setup);
        let music = setup.server.music_dir();
        let first = music.join("Ann/First");
        write_with_ids(
            &first.join("one.mp3"),
            ("One", "Ann", "First"),
            (ANN, FIRST),
        );
        if with_cover {
            write_cover(&first.join("cover.jpg"));
        }
        write_tagged(&music.join("Bob/Second/two.mp3"), "Two", "Second", "Bob");
        let third = music.join("Cid/Third/three.mp3");
        write_with_ids(&third, ("Three", "Cid", "Third"), (CID, THIRD));
        wait_for(&app, &key, |status| status["scanning"] == false).await;
        app.json("startScan", &key).await;
        wait_for(&app, &key, |status| {
            status["scanning"] == false && status["count"] == 3
        })
        .await;
        Self {
            setup,
            services,
            app,
            key,
        }
    }

    async fn id(&self, kind: &str, name: &str) -> String {
        let query = format!("{}&query={name}", self.key);
        let found = self.app.json("search3", &query).await;
        let id = &found["searchResult3"][kind][0]["id"];
        id.as_str().unwrap().to_owned()
    }

    async fn artist(&self, name: &str) -> Value {
        let query = format!("{}&id={}", self.key, self.id("artist", name).await);
        self.app.json("getArtistInfo2", &query).await["artistInfo2"].take()
    }

    async fn album(&self, name: &str) -> Value {
        let query = format!("{}&id={}", self.key, self.id("album", name).await);
        self.app.json("getAlbumInfo2", &query).await["albumInfo"].take()
    }

    /// Waits until everything about an artist or album was found. An app that asks only once gets
    /// the local information if that takes too long, as it may on a busy computer.
    async fn wait_until_known(&self, id: &str) {
        let start = Instant::now();
        // After a failure, the answer would be kept for a shorter time.
        let sql = "SELECT EXISTS (SELECT 1 FROM online_info
             WHERE musicbrainz_id = ?1 AND expires_at > unixepoch() + 86400)";
        let database = self.setup.server.database();
        while !database
            .query_row(sql, [id], |row| row.get::<_, bool>(0))
            .unwrap()
        {
            if start.elapsed() > Duration::from_secs(20) {
                let asked = self.services.take();
                panic!("{id}: {asked:#?}\n{}", self.setup.server.log());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn known_artist(&self, name: &str, id: &str) -> Value {
        self.artist(name).await;
        self.wait_until_known(id).await;
        self.artist(name).await
    }

    async fn known_album(&self, name: &str, id: &str) -> Value {
        self.album(name).await;
        self.wait_until_known(id).await;
        self.album(name).await
    }

    /// Loads a picture address as an app does.
    async fn load(&self, info: &Value, field: &str) -> Vec<u8> {
        let url = info[field].as_str().unwrap();
        assert!(url.starts_with("http://localhost:4533/rest/"), "{url}");
        let url = url.replace("localhost:4533", &self.app.address);
        let response = self.app.http.get(url).send().await.unwrap();
        assert_eq!(response.headers()[CONTENT_TYPE], "image/jpeg");
        response.bytes().await.unwrap().to_vec()
    }

    fn pictures(&self) -> std::path::PathBuf {
        self.setup.server.dir().path().join("cache/pictures")
    }

    fn expire(&self) {
        let database = self.setup.server.database();
        database
            .execute("UPDATE online_info SET expires_at = unixepoch() - 1", [])
            .unwrap();
    }
}

const ON: (&str, &str) = ("RUSTONIC_ONLINE__ENABLED", "true");

#[tokio::test(flavor = "multi_thread")]
async fn information_is_completed_and_kept() {
    let test = Test::start(&[ON], false).await;
    // Browsing, searching and covers never ask the services.
    let query = &test.key;
    let ann = test.id("artist", "Ann").await;
    let first = test.id("album", "First").await;
    for id in [&ann, &first] {
        test.app
            .assert_error("getCoverArt", &format!("{query}&id={id}"), 70)
            .await;
    }
    test.app
        .json("getArtist", &format!("{query}&id={ann}"))
        .await;
    // Neither does an artist without an ID.
    assert_eq!(test.artist("Bob").await, json!({}));
    assert_eq!(test.services.take(), [""; 0]);

    // Busy at first, which is normal for MusicBrainz.
    test.services.change(|services| services.busy = 1);
    let info = test.known_artist("Ann", ANN).await;
    assert_eq!(info["biography"], BIOGRAPHY);
    assert_eq!(info["musicBrainzId"], ANN);
    assert_eq!(width(&test.load(&info, "largeImageUrl").await), 1200);
    assert_eq!(width(&test.load(&info, "smallImageUrl").await), 250);

    let info = test.known_album("First", FIRST).await;
    assert_eq!(info["notes"], NOTES);
    assert_eq!(width(&test.load(&info, "mediumImageUrl").await), 500);
    let info = test.known_artist("Cid", CID).await;
    assert_eq!(info, json!({"musicBrainzId": CID}));

    // Nothing about users, and MusicBrainz is asked slowly.
    test.services.change(|services| {
        let agent = format!(
            "Rustonic/{} (https://github.com/Kikikan/Rustonic)",
            env!("CARGO_PKG_VERSION")
        );
        for seen in &services.seen {
            assert_eq!(seen.agent, agent);
            for private in [
                "private-user-name",
                "apiKey",
                "rustonic_",
                "cookie",
                "referer",
            ] {
                assert!(!seen.everything.contains(private), "{}", seen.everything);
            }
            // By ID only.
            let is_search = seen.url.starts_with(MUSICBRAINZ) && seen.url.contains("query");
            assert!(!is_search, "{}", seen.url);
        }
        let times: Vec<_> = services
            .seen
            .iter()
            .filter(|seen| seen.url.starts_with(MUSICBRAINZ))
            .map(|seen| seen.at)
            .collect();
        assert_eq!(times.len(), 4);
        for pair in times.windows(2) {
            assert!(pair[1] - pair[0] >= Duration::from_secs(1));
        }
    });

    // The answers are kept, also that nothing was found.
    test.services.take();
    assert_eq!(test.artist("Ann").await["biography"], BIOGRAPHY);
    assert_eq!(test.album("First").await["notes"], NOTES);
    test.artist("Cid").await;
    assert_eq!(test.services.take(), [""; 0]);

    // A lost cache only means that the picture is loaded again.
    std::fs::remove_dir_all(test.pictures()).unwrap();
    let info = test.artist("Ann").await;
    assert_eq!(width(&test.load(&info, "smallImageUrl").await), 250);
    assert_eq!(test.services.take(), [format!("{UPLOAD}/ann.jpg")]);

    // Old answers are renewed.
    test.expire();
    test.known_artist("Ann", ANN).await;
    assert!(test.services.take()[0].starts_with(MUSICBRAINZ));

    // MusicBrainz may link to the article itself.
    let info = test.known_album("Third", THIRD).await;
    assert_eq!(info["notes"], NOTES);
    let asked = test.services.take();
    assert!(
        asked.iter().all(|url| !url.contains("wikidata.org")),
        "{asked:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_sent_while_the_setting_is_off() {
    let test = Test::start(&[], true).await;
    let info = test.artist("Ann").await;
    assert_eq!(info["musicBrainzId"], ANN);
    assert!(info["biography"].is_null());
    test.album("First").await;
    test.artist("Cid").await;
    test.load(&info, "smallImageUrl").await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(test.services.take(), [""; 0]);
}

#[tokio::test(flavor = "multi_thread")]
async fn slow_and_failing_services_do_not_hold_up_apps() {
    let test = Test::start(&[ON], true).await;
    test.services
        .change(|services| services.delay = Duration::from_secs(4));
    let start = Instant::now();
    let info = test.artist("Ann").await;
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "{:?}",
        start.elapsed()
    );
    assert!(info["biography"].is_null());
    // The album's cover, as without the internet.
    assert_eq!(info["musicBrainzId"], ANN);
    assert_eq!(width(&test.load(&info, "smallImageUrl").await), 250);

    // The lookup goes on, and one service that is down does not spoil the others.
    test.services.change(|services| {
        services.delay = Duration::ZERO;
        services.down.insert(COMMONS);
    });
    let start = Instant::now();
    let info = loop {
        let info = test.artist("Ann").await;
        if !info["biography"].is_null() {
            break info;
        }
        assert!(start.elapsed() < Duration::from_secs(20));
    };
    let text = BIOGRAPHY.split("\nPicture").next().unwrap();
    assert_eq!(info["biography"], text);
    test.setup
        .server
        .assert_logged("cannot complete the information about an artist");

    // It is not asked again with every request.
    test.services.take();
    test.artist("Ann").await;
    assert_eq!(test.services.take(), [""; 0]);

    // The library's own cover is used, and no other is loaded.
    let info = test.known_album("First", FIRST).await;
    assert_eq!(info["notes"], NOTES);
    assert!(
        test.services
            .take()
            .iter()
            .all(|url| !url.starts_with(COVERS))
    );

    // What was known stays while MusicBrainz is down.
    test.expire();
    test.services.change(|services| {
        services.down.insert(MUSICBRAINZ);
    });
    assert_eq!(test.artist("Ann").await["biography"], text);
    assert_eq!(test.artist("Cid").await["musicBrainzId"], CID);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_picture_cache_has_a_limit() {
    // Enough for one picture, but not for both.
    let limit = COVER.len() as u64 + 10_000;
    let kilobytes = format!("{}KB", limit / 1000);
    let test = Test::start(&[ON, ("RUSTONIC_ONLINE__CACHE_SIZE", &kilobytes)], false).await;
    let artist = test.known_artist("Ann", ANN).await;
    let album = test.known_album("First", FIRST).await;
    for size in ["smallImageUrl", "mediumImageUrl", "largeImageUrl"] {
        for info in [&artist, &album] {
            test.load(info, size).await;
            let files = std::fs::read_dir(test.pictures()).unwrap().flatten();
            let total: u64 = files.map(|file| file.metadata().unwrap().len()).sum();
            assert!(total <= limit, "{total} of {limit}");
        }
    }
}
