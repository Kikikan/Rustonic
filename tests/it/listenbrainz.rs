//! Plays that are sent to ListenBrainz, with a fake server in its place.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::to_bytes;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::http::header::{AUTHORIZATION, USER_AGENT};
use axum::response::{IntoResponse, Json, Response};
use serde_json::{Value, json};
use tokio::net::TcpListener;

use crate::api::{App, create_key};
use crate::harness::Browser;
use crate::info::write_with_ids;
use crate::library::{wait_for, write_tagged};
use crate::sign_in::{ADMINS, Setup};

const TOKEN: &str = "0a1b2c3d-1111-2222-3333-444455556666";
const NEW_TOKEN: &str = "ffffffff-1111-2222-3333-444455556666";
const ARTIST_ID: &str = "11111111-2222-3333-4444-555555555555";
const ALBUM_ID: &str = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";

#[derive(Default)]
struct Shared {
    /// The tokens that work. All belong to the same account.
    tokens: Vec<&'static str>,
    down: bool,
    /// What was accepted.
    listens: Vec<Value>,
    times: Vec<Instant>,
}

struct Service {
    address: String,
    shared: Arc<Mutex<Shared>>,
}

async fn answer(State(shared): State<Arc<Mutex<Shared>>>, request: Request) -> Response {
    let (head, body) = request.into_parts();
    let body = to_bytes(body, 1_000_000).await.unwrap();
    let mut shared = shared.lock().unwrap();
    shared.times.push(Instant::now());
    let agent = head.headers[USER_AGENT].to_str().unwrap();
    assert!(agent.starts_with("Rustonic/"), "{agent}");
    if shared.down {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let token = head.headers[AUTHORIZATION].to_str().unwrap();
    let token = token.strip_prefix("Token ").unwrap();
    let is_known = shared.tokens.contains(&token);
    match head.uri.to_string().as_str() {
        "/api.listenbrainz.org/1/validate-token" if is_known => {
            Json(json!({"code": 200, "valid": true, "user_name": "ann <there>"})).into_response()
        }
        "/api.listenbrainz.org/1/validate-token" => {
            Json(json!({"code": 200, "message": "Token invalid.", "valid": false})).into_response()
        }
        "/api.listenbrainz.org/1/submit-listens" if !is_known => {
            StatusCode::UNAUTHORIZED.into_response()
        }
        "/api.listenbrainz.org/1/submit-listens" => {
            let sent: Value = serde_json::from_slice(&body).unwrap();
            let mut listens = sent["payload"].as_array().unwrap().iter();
            if listens.any(|listen| listen["track_metadata"]["track_name"] == "Bad") {
                return StatusCode::BAD_REQUEST.into_response();
            }
            shared.listens.push(sent);
            Json(json!({"status": "ok"})).into_response()
        }
        path => panic!("{path}"),
    }
}

impl Service {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let shared = Arc::new(Mutex::new(Shared {
            tokens: vec![TOKEN],
            ..Shared::default()
        }));
        let router = Router::new()
            .fallback(answer)
            .with_state(Arc::clone(&shared));
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self { address, shared }
    }

    fn change(&self, change: impl FnOnce(&mut Shared)) {
        change(&mut self.shared.lock().unwrap());
    }

    /// The next accepted requests, in order. Waits for them.
    async fn take(&self, count: usize) -> Vec<Value> {
        let start = Instant::now();
        while self.shared.lock().unwrap().listens.len() < count {
            assert!(start.elapsed() < Duration::from_secs(20), "nothing came");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        std::mem::take(&mut self.shared.lock().unwrap().listens)
    }
}

struct Test {
    setup: Setup,
    service: Service,
    app: App,
    ann: Browser,
    ann_key: String,
    bob_key: String,
}

impl Test {
    async fn start() -> Self {
        let service = Service::start().await;
        let env = [
            ("RUSTONIC_SCAN__WATCH", "false"),
            ("RUSTONIC_ONLINE__TEST_URL", service.address.as_str()),
        ];
        let setup = Setup::with(Default::default(), &env).await;
        let mut ann = setup.sign_in("1", "ann", &[ADMINS]).await;
        let mut bob = setup.sign_in("2", "bob", &[]).await;
        let ann_key = format!("apiKey={}", create_key(&mut ann, "phone").await);
        let bob_key = format!("apiKey={}", create_key(&mut bob, "phone").await);
        let app = App::new(&setup);
        let music = setup.server.music_dir();
        write_with_ids(
            &music.join("one.mp3"),
            ("One", "Ann", "First"),
            (ARTIST_ID, ALBUM_ID),
        );
        write_tagged(&music.join("two.mp3"), "Two", "Second", "Bob");
        write_tagged(&music.join("bad.mp3"), "Bad", "Second", "Bob");
        wait_for(&app, &ann_key, |status| status["scanning"] == false).await;
        app.json("startScan", &ann_key).await;
        wait_for(&app, &ann_key, |status| {
            status["scanning"] == false && status["count"] == 3
        })
        .await;
        Self {
            setup,
            service,
            app,
            ann,
            ann_key,
            bob_key,
        }
    }

    async fn song(&self, title: &str) -> String {
        let query = format!("{}&query={title}", self.ann_key);
        let found = self.app.json("search3", &query).await;
        let id = &found["searchResult3"]["song"][0]["id"];
        id.as_str().unwrap().to_owned()
    }

    async fn call(&self, key: &str, method: &str, query: &str) {
        let answer = self.app.json(method, &format!("{key}&{query}")).await;
        assert_eq!(
            answer["status"],
            "ok",
            "{answer} {}",
            self.setup.server.log()
        );
    }

    /// Submits the token and returns the status.
    async fn connect(&mut self, token: &str) -> u16 {
        let form = format!("token={token}");
        let page = self.ann.submit("/account/listenbrainz", &form).await;
        assert!(token.is_empty() || !page.body.contains(token));
        page.status.as_u16()
    }

    async fn account(&mut self) -> String {
        let page = self.ann.account().await.unwrap();
        assert!(!page.contains(TOKEN) && !page.contains(NEW_TOKEN));
        page
    }

    /// Moves the start of everything that plays into the past.
    fn started_earlier(&self, milliseconds: i64) {
        let sql =
            "UPDATE now_playing SET started_ms = started_ms - ?1, updated_ms = updated_ms - ?1";
        let database = self.setup.server.database();
        assert!(database.execute(sql, [milliseconds]).unwrap() > 0);
    }
}

fn now() -> i64 {
    crate::provider::now().try_into().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn plays_are_sent_for_connected_users_only() {
    let mut test = Test::start().await;
    let (one, two) = (test.song("One").await, test.song("Two").await);
    let (ann, bob) = (test.ann_key.clone(), test.bob_key.clone());

    // No account yet, and none after a wrong token or during an outage.
    assert!(test.account().await.contains("Everyone can see"));
    test.call(&ann, "scrobble", &format!("id={one}")).await;
    for token in ["wrong", "", "a%0Ab", "%C3%A9"] {
        assert_eq!(test.connect(token).await, 400);
    }
    test.service.change(|service| service.down = true);
    assert_eq!(test.connect(TOKEN).await, 502);
    test.service.change(|service| service.down = false);
    assert_eq!(test.setup.server.count("listenbrainz_accounts"), 0);

    assert_eq!(test.connect(&format!("+{TOKEN}+")).await, 303);
    let page = test.account().await;
    assert!(page.contains("ann &#60;there&#62;"), "{page}");
    assert!(!page.contains("name=\"token\""));

    // The song that starts, without a time.
    let query = format!("c=Player&id={one}&submission=false");
    test.call(&bob, "scrobble", &query).await;
    test.call(&ann, "scrobble", &query).await;
    let song = json!({
        "artist_name": "Ann",
        "track_name": "One",
        "release_name": "First",
        "additional_info": {
            "submission_client": "Rustonic",
            "submission_client_version": env!("CARGO_PKG_VERSION"),
            "media_player": "Player",
            "duration_ms": test.setup.server.database()
                .query_row("SELECT duration_ms FROM tracks WHERE title = 'One'", [], |row| {
                    row.get::<_, i64>(0)
                })
                .unwrap(),
            "release_mbid": ALBUM_ID,
            "artist_mbids": [ARTIST_ID],
        },
    });
    assert_eq!(
        test.service.take(1).await,
        [json!({"listen_type": "playing_now", "payload": [{"track_metadata": song}]})]
    );

    // It counts from its start, not from when the app says that it was played.
    test.started_earlier(100_000);
    let query = format!("c=Player&id={one}");
    test.call(&bob, "scrobble", &query).await;
    test.call(&ann, "scrobble", &query).await;
    let sent = &test.service.take(1).await[0];
    assert_eq!(sent["listen_type"], "single");
    assert_eq!(sent["payload"][0]["track_metadata"], song);
    let listened_at = sent["payload"][0]["listened_at"].as_i64().unwrap();
    assert!((99..=115).contains(&(now() - listened_at)), "{listened_at}");

    // Plays from before keep their times. The one from 1980 is not a time that is accepted.
    let query = format!(
        "id={one}&id={two}&id={two}&time=1700000000000&time=1600000000000&time=320000000000"
    );
    test.call(&ann, "scrobble", &query).await;
    let sent = &test.service.take(1).await[0];
    assert_eq!(sent["listen_type"], "import");
    let times: Vec<_> = sent["payload"].as_array().unwrap().iter().collect();
    assert_eq!(times.len(), 2);
    assert_eq!(times[0]["listened_at"], 1_700_000_000);
    assert_eq!(times[1]["listened_at"], 1_600_000_000);

    // Detailed reports: once when it starts and once when it ends, unless the app says not to.
    for (ignore, count) in [("true", 0), ("false", 2)] {
        let report = format!("c=Other&mediaId={two}&mediaType=song&ignoreScrobble={ignore}");
        for state in ["starting", "playing"] {
            let query = format!("{report}&positionMs=0&state={state}");
            test.call(&ann, "reportPlayback", &query).await;
        }
        if count > 0 {
            let sent = &test.service.take(1).await[0];
            assert_eq!(sent["listen_type"], "playing_now");
        }
        test.started_earlier(50_000);
        let query = format!("{report}&positionMs=1000&state=stopped");
        test.call(&ann, "reportPlayback", &query).await;
    }
    let sent = &test.service.take(1).await[0];
    assert_eq!(sent["listen_type"], "single");
    assert_eq!(sent["payload"][0]["track_metadata"]["track_name"], "Two");
    let listened_at = sent["payload"][0]["listened_at"].as_i64().unwrap();
    assert!((49..=65).contains(&(now() - listened_at)), "{listened_at}");

    let page = test
        .ann
        .submit("/account/listenbrainz/disconnect", "")
        .await;
    assert_eq!(page.status, 303);
    assert_eq!(test.setup.server.count("listenbrainz_accounts"), 0);
    test.call(&ann, "scrobble", &format!("id={one}")).await;
    assert_eq!(test.setup.server.count("listens"), 0);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    test.service.change(|service| {
        assert_eq!(service.listens, [json!(null); 0]);
        for pair in service.times.windows(2) {
            let pause = pair[1] - pair[0];
            assert!(pause > Duration::from_millis(950), "{pause:?}");
        }
    });
}

#[tokio::test(flavor = "multi_thread")]
async fn plays_wait_until_they_can_be_sent() {
    let mut test = Test::start().await;
    let mut query = String::new();
    for (title, time) in [("One", 1), ("Bad", 2), ("Two", 3)] {
        let id = test.song(title).await;
        query.push_str(&format!("&id={id}&time={}", 1_700_000_000_000_i64 + time));
    }
    let key = test.ann_key.clone();
    assert_eq!(test.connect(TOKEN).await, 303);

    // The token stops working.
    test.service.change(|service| service.tokens.clear());
    test.call(&key, "scrobble", &query).await;
    let start = Instant::now();
    while !test.account().await.contains("no longer accepts") {
        assert!(start.elapsed() < Duration::from_secs(20));
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(test.account().await.contains("waiting to be sent: 3"));

    // A new one sends what waited.
    test.service
        .change(|service| service.tokens.push(NEW_TOKEN));
    assert_eq!(test.connect(NEW_TOKEN).await, 303);
    // The three together are refused because of one of them. The others arrive on their own.
    let sent = test.service.take(2).await;
    let titles: Vec<_> = sent
        .iter()
        .map(|sent| &sent["payload"][0]["track_metadata"]["track_name"])
        .collect();
    assert_eq!(titles, ["One", "Two"]);

    // An outage, and then a restart.
    test.service.change(|service| service.down = true);
    let seen = test.service.shared.lock().unwrap().times.len();
    test.call(&key, "scrobble", &query).await;
    let start = Instant::now();
    while test.service.shared.lock().unwrap().times.len() == seen {
        assert!(start.elapsed() < Duration::from_secs(20));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(test.setup.server.count("listens"), 3);
    test.setup.server.assert_logged("trying again in 60s");
    let log = test.setup.server.log();
    assert!(!log.contains(TOKEN) && !log.contains(NEW_TOKEN), "{log}");
    let Test { setup, service, .. } = test;
    let setup = setup.restart(&[("RUSTONIC_ONLINE__TEST_URL", &service.address)]);
    // Down at first after the start as well, which must not lose anything either.
    assert_eq!(setup.server.count("listens"), 3);
    service.change(|service| service.down = false);
    let setup = setup.restart(&[("RUSTONIC_ONLINE__TEST_URL", &service.address)]);
    assert_eq!(service.take(2).await.len(), 2);
    let start = Instant::now();
    while setup.server.count("listens") > 0 {
        assert!(start.elapsed() < Duration::from_secs(20));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn songs_without_an_artist_are_not_sent() {
    let mut test = Test::start().await;
    let path = test.setup.server.music_dir().join("untagged.mp3");
    write_tagged(&path, "Untagged", "Tests", "");
    let key = test.ann_key.clone();
    test.app.json("startScan", &key).await;
    wait_for(&test.app, &key, |status| {
        status["scanning"] == false && status["count"] == 4
    })
    .await;
    assert_eq!(test.connect(TOKEN).await, 303);
    let id = test.song("Untagged").await;
    let query = format!("id={id}&submission=false");
    test.call(&key, "scrobble", &query).await;
    test.call(&key, "scrobble", &format!("id={id}")).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(test.setup.server.count("listens"), 0);
    assert!(test.service.shared.lock().unwrap().listens.is_empty());
}
