//! API keys on the account page, and signing in to `/rest` with them.

use std::fs;

use reqwest::header::{CONTENT_TYPE, HeaderMap};
use reqwest::{Method, StatusCode};
use serde_json::Value;

use crate::harness::{Browser, PUBLIC_URL};
use crate::provider::Options;
use crate::sign_in::{ADMINS, Setup};

const HELP: &str = "http://localhost:4533/account";
const DAY: i64 = 24 * 60 * 60;

/// A music app.
pub struct App {
    pub http: reqwest::Client,
    pub address: String,
}

pub struct Answer {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: String,
    /// The body as it came, for images.
    pub bytes: Vec<u8>,
}

impl Answer {
    /// The `subsonic-response` object of a JSON answer.
    pub fn json(&self) -> Value {
        assert_eq!(self.status, 200, "{}", self.body);
        assert_eq!(self.headers[CONTENT_TYPE], "application/json");
        let mut value: Value = serde_json::from_str(&self.body).unwrap();
        value["subsonic-response"].take()
    }
}

impl App {
    pub fn new(setup: &Setup) -> Self {
        Self {
            http: reqwest::Client::new(),
            address: setup.server.address.clone(),
        }
    }

    pub async fn get(&self, path: &str, query: &str) -> Answer {
        let url = format!("http://{}/rest/{path}?{query}", self.address);
        self.send(self.http.get(url)).await
    }

    pub async fn post(&self, path: &str, query: &str, form: &str) -> Answer {
        let url = format!("http://{}/rest/{path}?{query}", self.address);
        let request = self
            .http
            .post(url)
            .header(
                CONTENT_TYPE,
                "application/x-www-form-urlencoded; charset=UTF-8",
            )
            .body(form.to_owned());
        self.send(request).await
    }

    async fn send(&self, request: reqwest::RequestBuilder) -> Answer {
        let response = request.send().await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response.bytes().await.unwrap().to_vec();
        Answer {
            status,
            headers,
            body: String::from_utf8_lossy(&bytes).into_owned(),
            bytes,
        }
    }

    /// Calls a method with `f=json` and returns the `subsonic-response` object.
    /// Calls a method in JSON, checks the answer against the OpenSubsonic schema and returns
    /// its `subsonic-response` object.
    pub async fn json(&self, method: &str, query: &str) -> Value {
        let answer = self
            .get(method, &format!("{query}&f=json&v=1.16.1&c=test"))
            .await;
        let json = answer.json();
        crate::schema::check(method, &serde_json::json!({ "subsonic-response": json }));
        json
    }

    /// Checks that a call fails with this code, in JSON and in XML.
    pub async fn assert_error(&self, method: &str, query: &str, code: i64) -> Value {
        let json = self.json(method, query).await;
        assert_eq!(json["status"], "failed", "{query}: {json}");
        assert_eq!(json["error"]["code"], code, "{query}: {json}");
        assert!(
            json["error"]["message"]
                .as_str()
                .is_some_and(|m| !m.is_empty())
        );

        let xml = self.get(method, query).await;
        assert_eq!(xml.status, 200);
        assert_eq!(xml.headers[CONTENT_TYPE], "text/xml; charset=utf-8");
        assert!(xml.body.contains(r#"status="failed""#), "{}", xml.body);
        assert!(
            xml.body
                .contains(&format!(r#"<error code="{code}" message=""#)),
            "{query}: {}",
            xml.body
        );
        let help = json["error"]["helpUrl"].as_str();
        let xml_help = help.map(|url| format!(r#"helpUrl="{url}""#));
        assert_eq!(
            xml_help.is_some_and(|attribute| xml.body.contains(&attribute)),
            help.is_some()
        );
        json["error"].clone()
    }
}

/// Creates a key on the account page and returns it.
pub async fn create_key(browser: &mut Browser, name: &str) -> String {
    let page = browser
        .submit("/account/keys", &format!("name={name}"))
        .await;
    assert_eq!(page.status, 200, "{}", page.body);
    assert!(page.body.contains(PUBLIC_URL));
    let start = page.body.find("rustonic_").unwrap();
    let key: String = page.body[start..]
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        .collect();
    assert_eq!(key.len(), "rustonic_".len() + 43, "{key}");
    key
}

/// The revoke paths on the account page, in the order shown.
async fn revoke_paths(browser: &mut Browser) -> Vec<String> {
    let account = browser.account().await.unwrap();
    account
        .match_indices("/account/keys/")
        .map(|(start, _)| {
            let rest = &account[start..];
            rest[..rest.find('"').unwrap()].to_owned()
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn every_error_code_is_answered_in_xml_and_json() {
    let setup = Setup::new().await;
    let mut browser = setup.sign_in("1", "ann", &[]).await;
    let key = create_key(&mut browser, "phone").await;
    let app = App::new(&setup);
    let with_key = format!("apiKey={key}");

    app.assert_error("ping", "c=test", 10).await;
    let error = app.assert_error("ping", "u=ann&t=abc&s=salt1", 41).await;
    assert_eq!(error["helpUrl"], HELP);
    let error = app.assert_error("ping", "u=ann&p=secret", 42).await;
    assert_eq!(error["helpUrl"], HELP);
    let error = app
        .assert_error("ping", "u=ann&p=enc:736563726574", 42)
        .await;
    assert_eq!(error["helpUrl"], HELP);
    app.assert_error("ping", &format!("{with_key}&u=ann"), 43)
        .await;
    app.assert_error("ping", "apiKey=rustonic_wrong", 44).await;
    app.assert_error("getUsers", &with_key, 50).await;
    app.assert_error("getUser", &with_key, 10).await;
    app.assert_error("getUser", &format!("{with_key}&username=bob"), 50)
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn api_keys_work_through_get_and_form_post() {
    let setup = Setup::new().await;
    let mut browser = setup.sign_in("1", "ann", &[]).await;
    let key = create_key(&mut browser, "phone").await;
    let app = App::new(&setup);

    let json = app.json("tokenInfo", &format!("apiKey={key}")).await;
    assert_eq!(json["status"], "ok");
    assert_eq!(json["tokenInfo"]["username"], "ann");
    assert_eq!(json["openSubsonic"], true);
    assert_eq!(json["type"], "rustonic");
    assert_eq!(json["version"], "1.16.1");
    assert!(json["serverVersion"].is_string());

    let posted = app
        .post("tokenInfo.view", "", &format!("apiKey={key}&f=json&c=test"))
        .await
        .json();
    assert_eq!(posted["tokenInfo"]["username"], "ann");
    // Parameters may be split between the query and the body.
    let split = app
        .post("ping", "f=json", &format!("apiKey={key}"))
        .await
        .json();
    assert_eq!(split["status"], "ok");

    let xml = app.get("tokenInfo.view", &format!("apiKey={key}")).await;
    assert!(
        xml.body.starts_with(
            r#"<?xml version="1.0" encoding="UTF-8"?><subsonic-response xmlns="http://subsonic.org/restapi" status="ok""#
        ),
        "{}",
        xml.body
    );
    assert!(
        xml.body.contains(r#"<tokenInfo username="ann"/>"#),
        "{}",
        xml.body
    );

    let license = app.json("getLicense", &format!("apiKey={key}")).await;
    assert_eq!(license["license"]["valid"], true);

    let jsonp = app
        .get("ping", &format!("apiKey={key}&f=jsonp&callback=done"))
        .await;
    assert_eq!(jsonp.headers[CONTENT_TYPE], "application/javascript");
    assert!(
        jsonp
            .body
            .starts_with(r#"done({"subsonic-response":{"status":"ok""#)
    );
    let bad = app
        .get("ping", &format!("apiKey={key}&f=jsonp&callback=x;alert(1)"))
        .await;
    assert!(!bad.body.contains("alert"));
    assert_eq!(bad.json()["error"]["code"], 10);
}

#[tokio::test(flavor = "multi_thread")]
async fn extensions_are_listed_without_signing_in() {
    let setup = Setup::new().await;
    let app = App::new(&setup);
    let json = app.json("getOpenSubsonicExtensions", "").await;
    assert_eq!(json["status"], "ok");
    let names: Vec<_> = json["openSubsonicExtensions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|extension| {
            assert_eq!(extension["versions"], serde_json::json!([1]));
            extension["name"].as_str().unwrap().to_owned()
        })
        .collect();
    assert_eq!(
        names,
        [
            "apiKeyAuthentication",
            "formPost",
            "indexBasedQueue",
            "playbackReport",
            "songLyrics",
            "topSongsByArtistId",
            "transcodeOffset",
            "transcoding"
        ]
    );

    let xml = app.get("getOpenSubsonicExtensions.view", "").await;
    assert!(xml.body.contains(
        r#"<openSubsonicExtensions name="formPost"><versions>1</versions></openSubsonicExtensions>"#
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn other_methods_answer_with_an_error() {
    let setup = Setup::new().await;
    let mut browser = setup.sign_in("1", "ann", &[]).await;
    let key = format!("apiKey={}", create_key(&mut browser, "phone").await);
    let app = App::new(&setup);
    for method in ["createUser", "updateUser", "deleteUser", "changePassword"] {
        let error = app.assert_error(method, &key, 50).await;
        assert_eq!(error["helpUrl"], HELP);
    }
    for method in ["getVideos", "hls", "nothing"] {
        let error = app.assert_error(method, &key, 0).await;
        assert!(error["message"].as_str().unwrap().contains(method));
    }
    // The key is checked first.
    app.assert_error("getVideos", "apiKey=rustonic_wrong", 44)
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn users_see_themselves_and_admins_see_everyone() {
    let setup = Setup::new().await;
    let mut ann = setup.sign_in("1", "ann", &[]).await;
    let mut boss = setup.sign_in("2", "boss", &[ADMINS]).await;
    let ann_key = format!("apiKey={}", create_key(&mut ann, "phone").await);
    let boss_key = format!("apiKey={}", create_key(&mut boss, "laptop").await);
    let app = App::new(&setup);

    let own = app
        .json("getUser", &format!("{ann_key}&username=ANN"))
        .await;
    let user = &own["user"];
    assert_eq!(user["username"], "ann");
    assert_eq!(user["adminRole"], false);
    assert_eq!(user["streamRole"], true);
    assert_eq!(user["settingsRole"], false);
    app.assert_error("getUser", &format!("{ann_key}&username=boss"), 50)
        .await;
    app.assert_error("getUsers", &ann_key, 50).await;

    let other = app
        .json("getUser", &format!("{boss_key}&username=ann"))
        .await;
    assert_eq!(other["user"]["username"], "ann");
    app.assert_error("getUser", &format!("{boss_key}&username=nobody"), 70)
        .await;
    let all = app.json("getUsers", &boss_key).await;
    let users = all["users"]["user"].as_array().unwrap();
    assert_eq!(users.len(), 2);
    assert_eq!(users[1]["username"], "boss");
    assert_eq!(users[1]["adminRole"], true);

    // Losing the group takes the role away at the next sign-in.
    setup.sign_in("2", "boss", &[]).await;
    app.assert_error("getUsers", &boss_key, 50).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn revoked_keys_stop_working_at_once() {
    let setup = Setup::new().await;
    let mut browser = setup.sign_in("1", "ann", &[]).await;
    let phone = format!("apiKey={}", create_key(&mut browser, "phone").await);
    let car = format!(
        "apiKey={}",
        create_key(&mut browser, "car%20%3Cradio%3E").await
    );
    let app = App::new(&setup);
    assert_eq!(app.json("ping", &phone).await["status"], "ok");

    let account = browser.account().await.unwrap();
    assert!(account.contains("car &#60;radio&#62;"), "{account}");
    assert!(account.contains("never"), "{account}");
    let paths = revoke_paths(&mut browser).await;
    assert_eq!(paths.len(), 2);

    // Newest first: the car's key.
    let page = browser.post(&paths[0]).await;
    assert_eq!(page.status, 303);
    assert_eq!(page.location.as_deref(), Some("/account"));
    app.assert_error("ping", &car, 44).await;
    assert_eq!(app.json("ping", &phone).await["status"], "ok");
    let account = browser.account().await.unwrap();
    assert!(!account.contains("car &#60;radio&#62;"), "{account}");
    assert_eq!(revoke_paths(&mut browser).await.len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn keys_belong_to_their_owner_and_need_a_name() {
    let setup = Setup::new().await;
    let mut ann = setup.sign_in("1", "ann", &[]).await;
    let mut bob = setup.sign_in("2", "bob", &[]).await;
    let ann_key = format!("apiKey={}", create_key(&mut ann, "phone").await);
    let app = App::new(&setup);

    // Bob cannot see or revoke Ann's key.
    let ann_path = revoke_paths(&mut ann).await.remove(0);
    assert!(revoke_paths(&mut bob).await.is_empty());
    let page = bob.post(&ann_path).await;
    assert_eq!(page.status, 303);
    assert_eq!(app.json("ping", &ann_key).await["status"], "ok");

    for name in ["", "%20%20", &"x".repeat(101)] {
        let page = bob.submit("/account/keys", &format!("name={name}")).await;
        assert_eq!(page.status, 400, "{name}");
        assert!(page.body.contains("No key created"));
    }
    assert_eq!(setup.server.count("api_keys"), 1);

    // Only our own pages may create or revoke keys, and only for a signed-in user.
    let forged = bob
        .send_form(
            Method::POST,
            "/account/keys",
            Some("https://evil.example"),
            Some("name=x"),
        )
        .await;
    assert_eq!(forged.status, 403);
    let forged = bob
        .send_form(Method::POST, &ann_path, Some("https://evil.example"), None)
        .await;
    assert_eq!(forged.status, 403);
    let mut stranger = setup.browser();
    let page = stranger.submit("/account/keys", "name=x").await;
    assert_eq!(page.status, 303);
    assert_eq!(page.location.as_deref(), Some("/"));
    assert_eq!(setup.server.count("api_keys"), 1);
    assert_eq!(app.json("ping", &ann_key).await["status"], "ok");
}

#[tokio::test(flavor = "multi_thread")]
async fn blocked_users_lose_their_keys_until_allowed_again() {
    let setup = Setup::new().await;
    let mut browser = setup.sign_in("1", "ann", &[]).await;
    let key = format!("apiKey={}", create_key(&mut browser, "phone").await);
    let app = App::new(&setup);
    let database = setup.server.database();
    for (block, restore) in [
        ("active = 0", "active = 1"),
        ("deleted_at = 1", "deleted_at = NULL"),
        ("sign_in_refused = 1", "sign_in_refused = 0"),
    ] {
        let set = |change| format!("UPDATE users SET {change}");
        database.execute(&set(block), []).unwrap();
        app.assert_error("ping", &key, 44).await;
        database.execute(&set(restore), []).unwrap();
        assert_eq!(app.json("ping", &key).await["status"], "ok", "{restore}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn last_use_is_shown_on_the_account_page() {
    let setup = Setup::new().await;
    let mut browser = setup.sign_in("1", "ann", &[]).await;
    let key = format!("apiKey={}", create_key(&mut browser, "phone").await);
    let app = App::new(&setup);
    app.json("ping", &key).await;
    let used: Option<i64> = setup
        .server
        .database()
        .query_row("SELECT last_used_at FROM api_keys", [], |row| row.get(0))
        .unwrap();
    let used = used.unwrap();
    assert!((crate::provider::now() as i64 - used).abs() < 5);
    let account = browser.account().await.unwrap();
    assert!(!account.contains("never"), "{account}");
}

#[tokio::test(flavor = "multi_thread")]
async fn keys_pause_after_max_login_age_and_resume_at_sign_in() {
    let env = [("RUSTONIC_OIDC__MAX_LOGIN_AGE", "30d")];
    let setup = Setup::with(Options::default(), &env).await;
    let mut browser = setup.sign_in("1", "ann", &[]).await;
    let key = format!("apiKey={}", create_key(&mut browser, "phone").await);
    let app = App::new(&setup);
    let database = setup.server.database();
    let age_login = |days: i64| {
        database
            .execute(
                "UPDATE users SET last_login_at = unixepoch() - ?1",
                [days * DAY],
            )
            .unwrap();
    };

    let account = browser.account().await.unwrap();
    assert!(
        account.contains("Your keys keep working until"),
        "{account}"
    );
    age_login(29);
    assert_eq!(app.json("ping", &key).await["status"], "ok");
    age_login(30);
    let error = app.assert_error("ping", &key, 44).await;
    assert!(error["message"].as_str().unwrap().contains("paused"));
    assert_eq!(error["helpUrl"], HELP);
    let account = browser.account().await.unwrap();
    assert!(account.contains("Your keys are paused"), "{account}");

    setup.sign_in("1", "ann", &[]).await;
    assert_eq!(app.json("ping", &key).await["status"], "ok");
}

#[tokio::test(flavor = "multi_thread")]
async fn keys_never_pause_without_max_login_age() {
    let setup = Setup::new().await;
    let mut browser = setup.sign_in("1", "ann", &[]).await;
    let key = format!("apiKey={}", create_key(&mut browser, "phone").await);
    setup
        .server
        .database()
        .execute("UPDATE users SET last_login_at = 0", [])
        .unwrap();
    assert_eq!(App::new(&setup).json("ping", &key).await["status"], "ok");
    let account = browser.account().await.unwrap();
    assert!(!account.contains("keep working until"), "{account}");
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_attempts_are_limited_per_client_address() {
    let env = [("RUSTONIC_TRUSTED_PROXIES", "127.0.0.1")];
    let setup = Setup::with(Options::default(), &env).await;
    let mut browser = setup.sign_in("1", "ann", &[]).await;
    let key = format!("apiKey={}", create_key(&mut browser, "phone").await);
    let app = App::new(&setup);
    let from = |address: &'static str, query: String| {
        let url = format!("http://{}/rest/ping?{query}&f=json", app.address);
        app.http.get(url).header("x-forwarded-for", address)
    };

    for _ in 0..10 {
        let answer = app
            .send(from("9.9.9.9", "apiKey=rustonic_guess".into()))
            .await;
        assert_eq!(answer.json()["error"]["code"], 44);
    }
    // Even the right key is refused for the rest of the minute.
    let blocked = app.send(from("9.9.9.9", key.clone())).await;
    assert_eq!(blocked.status, 429);
    assert_eq!(blocked.headers["retry-after"], "60");
    let error: Value = serde_json::from_str(&blocked.body).unwrap();
    assert_eq!(error["subsonic-response"]["status"], "failed");

    let other = app.send(from("8.8.8.8", key.clone())).await;
    assert_eq!(other.json()["status"], "ok");
    // Errors that do not guess a key are not counted.
    for _ in 0..12 {
        app.send(from("7.7.7.7", "u=ann&p=x".into())).await;
    }
    assert_eq!(app.send(from("7.7.7.7", key)).await.json()["status"], "ok");
}

#[tokio::test(flavor = "multi_thread")]
async fn forwarded_addresses_are_ignored_from_other_proxies() {
    let setup = Setup::new().await;
    let mut browser = setup.sign_in("1", "ann", &[]).await;
    let key = format!("apiKey={}", create_key(&mut browser, "phone").await);
    let app = App::new(&setup);
    for n in 0..10 {
        let url = format!(
            "http://{}/rest/ping?apiKey=rustonic_guess&f=json",
            app.address
        );
        let request = app
            .http
            .get(url)
            .header("x-forwarded-for", format!("9.9.9.{n}"));
        app.send(request).await;
    }
    // All attempts came from 127.0.0.1, whatever the header said.
    let answer = app.get("ping", &key).await;
    assert_eq!(answer.status, 429);
}

#[tokio::test(flavor = "multi_thread")]
async fn database_copy_and_logs_contain_no_usable_secret() {
    let setup = Setup::with(Options::default(), &[("RUST_LOG", "trace")]).await;
    let mut browser = setup.sign_in("1", "ann", &[]).await;
    let session = browser.cookies["__Host-rustonic_session"].clone();
    let raw_key = create_key(&mut browser, "phone").await;
    let key = format!("apiKey={raw_key}");
    let app = App::new(&setup);
    app.json("ping", &key).await;
    app.post("ping", "f=json", &key).await.json();
    app.json("ping", "apiKey=rustonic_wrong-guess").await;
    app.json("ping", "u=ann&p=hunter2&c=test").await;
    app.json("ping", "u=ann&t=token123&s=salt456").await;

    // The database and its write-ahead log, as a backup would copy them.
    let data = setup.server.database_dir();
    let mut copy = Vec::new();
    for entry in fs::read_dir(data).unwrap() {
        copy.extend(fs::read(entry.unwrap().path()).unwrap());
    }
    assert!(copy.len() > 4096);
    let copy = String::from_utf8_lossy(&copy);
    for secret in [
        raw_key.as_str(),
        &raw_key["rustonic_".len()..],
        &session,
        "s3cret",
    ] {
        assert!(!copy.contains(secret), "`{secret}` is in the database");
    }

    let log = setup.server.log();
    for secret in [
        raw_key.as_str(),
        &raw_key["rustonic_".len()..],
        &session,
        "wrong-guess",
        "hunter2",
        "token123",
        "salt456",
        "apiKey",
    ] {
        assert!(!log.contains(secret), "`{secret}` is in the log");
    }
}
