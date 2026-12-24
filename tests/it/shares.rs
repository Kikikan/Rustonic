//! Shared links: managing them in apps, and what they open for whom.

use reqwest::header::{CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, RANGE};
use reqwest::{Method, StatusCode};
use serde_json::Value;

use crate::api::{Answer, App, create_key};
use crate::harness::{Browser, PUBLIC_URL, Page};
use crate::info::write_cover;
use crate::library::{wait_for, write_tagged};
use crate::provider::AuthorizationRequest;
use crate::sign_in::{ADMINS, Setup, callback};

const DAY: i64 = 24 * 60 * 60;
const SIGNED_IN: &str = "signed_in";
const PUBLIC: &str = "public";
const SHARERS: &str = "music-sharers";

struct Sharing {
    setup: Setup,
    app: App,
    /// The key of `ann`, who shares.
    ann: String,
    /// The browser of an administrator.
    boss: Browser,
    songs: Vec<String>,
    album: String,
}

impl Sharing {
    /// A library with the songs One and Two on one album, and Secret on another.
    async fn start(access: &str, env: &[(&str, &str)]) -> Self {
        let own = [
            ("RUSTONIC_SCAN__WATCH", "false"),
            ("RUSTONIC_SHARES__ACCESS", access),
        ];
        let setup = Setup::with(Default::default(), &[&own, env].concat()).await;
        let boss = setup.sign_in("1", "boss", &[ADMINS]).await;
        let mut browser = setup.sign_in("2", "ann", &[SHARERS]).await;
        let ann = format!("apiKey={}", create_key(&mut browser, "phone").await);
        let app = App::new(&setup);
        let mut sharing = Self {
            setup,
            app,
            ann,
            boss,
            songs: Vec::new(),
            album: String::new(),
        };
        let music = sharing.setup.server.music_dir();
        write_tagged(&music.join("a/1.mp3"), "One", "Tea", "Ann & Bob");
        write_tagged(&music.join("a/2.mp3"), "Two", "Tea", "Ann & Bob");
        write_cover(&music.join("a/cover.png"));
        write_tagged(&music.join("b/3.mp3"), "Secret", "Other", "Eve");
        sharing.scan(3).await;
        for title in ["One", "Two", "Secret"] {
            let found = sharing.call("search3", &format!("query={title}")).await;
            let song = &found["searchResult3"]["song"][0];
            sharing.songs.push(song["id"].as_str().unwrap().to_owned());
            if title == "One" {
                sharing.album = song["albumId"].as_str().unwrap().to_owned();
            }
        }
        sharing
    }

    async fn scan(&mut self, songs: i64) {
        wait_for(&self.app, &self.ann, |status| status["scanning"] == false).await;
        assert_eq!(self.boss.post("/admin/scan").await.status, 303);
        wait_for(&self.app, &self.ann, |status| {
            status["scanning"] == false && status["count"] == songs
        })
        .await;
    }

    async fn call(&self, method: &str, query: &str) -> Value {
        let answer = self
            .app
            .json(method, &format!("{}&{query}", self.ann))
            .await;
        assert_eq!(answer["status"], "ok", "{method}: {answer}");
        answer
    }

    async fn refused(&self, method: &str, query: &str, code: i64) {
        let query = format!("{}&{query}", self.ann);
        self.app.assert_error(method, &query, code).await;
    }

    /// Creates a share and returns it as the API shows it.
    async fn share(&self, query: &str) -> Value {
        let answer = self.call("createShare", query).await;
        crate::schema::check_part(
            "GetSharesResponse",
            &serde_json::json!({ "subsonic-response": answer }),
        );
        let shares = answer["shares"]["share"].as_array().unwrap();
        assert_eq!(shares.len(), 1);
        shares[0].clone()
    }

    async fn shares(&self) -> Vec<Value> {
        let answer = self.call("getShares", "").await;
        answer["shares"]["share"].as_array().unwrap().clone()
    }

    /// Opens a path without any cookie or key.
    async fn visit(&self, path: &str) -> Answer {
        let url = format!("http://{}{path}", self.app.address);
        self.app.send(self.app.http.get(url)).await
    }

    /// Checks that the page, a song and the cover all give this status.
    async fn assert_all(&self, path: &str, status: u16) {
        for rest in ["", "/1", "/cover"] {
            let answer = self.visit(&format!("{path}{rest}")).await;
            assert_eq!(answer.status, status, "{rest}: {}", answer.body);
        }
    }

    fn sql(&self, sql: &str) {
        assert_eq!(self.setup.server.database().execute(sql, []).unwrap(), 1);
    }

    /// Restarts with the same data and other settings.
    async fn restart(self, env: &[(&str, &str)]) -> Self {
        let setup = self
            .setup
            .restart(&[&[("RUSTONIC_SCAN__WATCH", "false")], env].concat());
        let app = App::new(&setup);
        let boss = setup.sign_in("1", "boss", &[ADMINS]).await;
        Self {
            setup,
            app,
            boss,
            ..self
        }
    }
}

/// The path of a share's link.
fn path(share: &Value) -> String {
    let url = share["url"].as_str().unwrap();
    let path = url.strip_prefix(PUBLIC_URL).unwrap();
    assert_eq!(path.strip_prefix("/share/").unwrap().len(), 64, "{path}");
    path.to_owned()
}

/// Unix seconds of a time in ISO 8601, calculated by SQLite.
fn seconds(time: &Value) -> i64 {
    rusqlite::Connection::open_in_memory()
        .unwrap()
        .query_row("SELECT unixepoch(?1)", [time.as_str().unwrap()], |row| {
            row.get(0)
        })
        .unwrap()
}

#[track_caller]
fn assert_days(share: &Value, days: i64) {
    let lifetime = seconds(&share["expires"]) - seconds(&share["created"]);
    assert!((lifetime - days * DAY).abs() < 60, "{share}");
}

#[tokio::test(flavor = "multi_thread")]
async fn public_links_open_their_songs_and_nothing_else() {
    let mut s = Sharing::start(PUBLIC, &[]).await;
    let query = format!("id={}&description=%3Cb%3ETea%3C/b%3E", s.album);
    let share = s.share(&query).await;
    assert_eq!(share["username"], "ann");
    assert_eq!(share["visitCount"], 0);
    assert_eq!(share["entry"][0]["title"], "One");
    assert_eq!(share["entry"][1]["title"], "Two");
    let path = path(&share);

    let page = s.visit(&path).await;
    assert_eq!(page.status, 200, "{}", page.body);
    for text in ["One", "Two", "Ann &#38; Bob", "&#60;b&#62;Tea"] {
        assert!(page.body.contains(text), "{text}: {}", page.body);
    }
    // Neither who shares, nor IDs, nor where the files are.
    let start = page.body.find("<h1>").unwrap();
    // Without the random link, which may contain anything.
    let shown = page.body[start..].replace(&path, "");
    for text in ["ann", "tr-", "al-", ".mp3", "Secret", "<b>"] {
        assert!(!shown.contains(text), "{text}: {shown}");
    }
    let policy = page.headers[CONTENT_SECURITY_POLICY].to_str().unwrap();
    assert!(policy.contains("default-src 'none'"), "{policy}");
    assert!(policy.contains("media-src 'self'"), "{policy}");
    assert_eq!(page.headers["x-robots-tag"], "noindex");
    assert_eq!(page.headers["referrer-policy"], "same-origin");

    let file = std::fs::read(s.setup.server.music_dir().join("a/2.mp3")).unwrap();
    let song = s.visit(&format!("{path}/2")).await;
    assert_eq!(song.status, 200);
    assert_eq!(song.headers[CONTENT_TYPE], "audio/mpeg");
    assert_eq!(song.headers[CACHE_CONTROL], "no-store");
    assert_eq!(song.headers["x-content-type-options"], "nosniff");
    assert_eq!(song.bytes, file);
    let url = format!("http://{}{path}/2", s.app.address);
    let part = s.app.http.get(url).header(RANGE, "bytes=10-19");
    let part = s.app.send(part).await;
    assert_eq!(part.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(part.bytes, file[10..20]);
    let cover = s.visit(&format!("{path}/cover")).await;
    assert_eq!(cover.status, 200);
    assert_eq!(cover.headers[CONTENT_TYPE], "image/jpeg");

    for rest in ["/0", "/3", "/-1", "/99999999999"] {
        let answer = s.visit(&format!("{path}{rest}")).await;
        assert_eq!(answer.status, 404, "{rest}");
    }
    let id = share["id"].as_str().unwrap();
    for wrong in [
        format!("/share/{id}"),
        format!("/share/{}", "A".repeat(64)),
        format!("{path}A"),
        format!("{path}/{}", s.songs[2]),
    ] {
        let status = s.visit(&wrong).await.status;
        assert!(matches!(status.as_u16(), 400 | 404), "{wrong}: {status}");
    }
    // The token is no API key.
    let token = path.strip_prefix("/share/").unwrap();
    s.app
        .assert_error("ping", &format!("apiKey={token}"), 44)
        .await;

    // Only opening the page counts.
    let seen = &s.shares().await[0];
    assert_eq!(seen["visitCount"], 1);
    assert!(seen["lastVisited"].is_string());
    assert_eq!(seen["url"], share["url"]);

    // A new song on the album is not shared.
    let new = s.setup.server.music_dir().join("a/0.mp3");
    write_tagged(&new, "Later", "Tea", "Ann & Bob");
    s.scan(4).await;
    assert!(!s.visit(&path).await.body.contains("Later"));
}

/// Signs in with the button on the page of a share.
async fn sign_in_from(s: &Sharing, browser: &mut Browser, page: &Page) -> Page {
    let start = page.body.find("/auth/login?share=").unwrap();
    let action = &page.body[start..start + page.body[start..].find('"').unwrap()];
    let login = browser.post(action).await;
    let request = AuthorizationRequest::parse(&login.location.unwrap());
    let answer = s.setup.provider.answer(&request, "3", "bob", &[]);
    let code = s.setup.provider.approve(&request, answer);
    browser.get(&callback(&code, request.state())).await
}

#[tokio::test(flavor = "multi_thread")]
async fn other_links_need_a_sign_in_which_leads_back_to_them() {
    let s = Sharing::start(SIGNED_IN, &[]).await;
    let path = path(&s.share(&format!("id={}", s.album)).await);
    s.assert_all(&path, 403).await;
    assert_eq!(s.shares().await[0]["visitCount"], 0);

    let mut browser = s.setup.browser();
    let page = browser.get(&path).await;
    assert!(!page.body.contains("One"), "{}", page.body);
    let back = sign_in_from(&s, &mut browser, &page).await;
    assert_eq!(back.status, 303, "{}", back.body);
    assert_eq!(back.location.as_deref(), Some(&*path));
    assert!(browser.get(&path).await.body.contains("One"));
    assert_eq!(browser.get(&format!("{path}/cover")).await.status, 200);
    let head = browser.send(Method::HEAD, &format!("{path}/1"), None).await;
    assert_eq!(head.status, 200);
    // The next sign-in goes to the account page again.
    assert!(!browser.cookies.contains_key("__Host-rustonic_share"));

    // Nothing but a token is remembered.
    let mut browser = s.setup.browser();
    for wrong in ["//evil.example", "https://evil.example", "x%0d%0aa:b", ""] {
        let page = browser.post(&format!("/auth/login?share={wrong}")).await;
        assert_eq!(page.status, 303);
        assert_eq!(page.set_cookies.len(), 1, "{:?}", page.set_cookies);
    }
    let page = browser.get(&path).await;
    browser.cookies.clear();
    let forged = "/evil.example".to_owned();
    let start = page.body.find("/auth/login?share=").unwrap();
    let action = &page.body[start..start + page.body[start..].find('"').unwrap()];
    let login = browser.post(action).await;
    browser
        .cookies
        .insert("__Host-rustonic_share".to_owned(), forged);
    let request = AuthorizationRequest::parse(&login.location.unwrap());
    let answer = s.setup.provider.answer(&request, "3", "bob", &[]);
    let code = s.setup.provider.approve(&request, answer);
    let back = browser.get(&callback(&code, request.state())).await;
    assert_eq!(back.location.as_deref(), Some("/account"));
}

#[tokio::test(flavor = "multi_thread")]
async fn links_stop_with_their_time_and_their_owner() {
    let env = [
        ("RUSTONIC_SHARES__ALLOWED_GROUP", SHARERS),
        ("RUSTONIC_OIDC__MAX_LOGIN_AGE", "90d"),
    ];
    let mut s = Sharing::start(PUBLIC, &env).await;
    let share = s.share(&format!("id={}", s.album)).await;
    let path = path(&share);
    s.assert_all(&path, 200).await;

    for (block, restore) in [
        (
            "UPDATE shares SET expires_at = 1",
            "UPDATE shares SET expires_at = 9999999999",
        ),
        (
            "UPDATE users SET sign_in_refused = 1 WHERE username = 'ann'",
            "UPDATE users SET sign_in_refused = 0 WHERE username = 'ann'",
        ),
        (
            "UPDATE users SET deleted_at = 1 WHERE username = 'ann'",
            "UPDATE users SET deleted_at = NULL WHERE username = 'ann'",
        ),
        (
            "UPDATE users SET last_login_at = last_login_at - 7776000 WHERE username = 'ann'",
            "UPDATE users SET last_login_at = last_login_at + 7776000 WHERE username = 'ann'",
        ),
        (
            "UPDATE users SET share_group = 'old' WHERE username = 'ann'",
            "UPDATE users SET share_group = 'music-sharers' WHERE username = 'ann'",
        ),
    ] {
        s.sql(block);
        println!("{block}");
        s.assert_all(&path, 404).await;
        s.sql(restore);
        s.assert_all(&path, 200).await;
    }

    // Disabled on the administrator page.
    let id: i64 = s
        .setup
        .server
        .database()
        .query_row("SELECT id FROM users WHERE username = 'ann'", [], |row| {
            row.get(0)
        })
        .unwrap();
    for (action, status) in [("disable", 404), ("enable", 200)] {
        let page = s.boss.post(&format!("/admin/users/{id}/{action}")).await;
        assert_eq!(page.status, 303);
        s.assert_all(&path, status).await;
    }

    // Signing in without the group ends sharing, but not managing what is there.
    let role = |user: Value| user["user"]["shareRole"].clone();
    assert_eq!(role(s.call("getUser", "username=ann").await), true);
    s.setup.sign_in("2", "ann", &[]).await;
    assert_eq!(role(s.call("getUser", "username=ann").await), false);
    s.assert_all(&path, 404).await;
    let id = share["id"].as_str().unwrap();
    s.refused("createShare", &format!("id={}", s.album), 50)
        .await;
    s.refused("updateShare", &format!("id={id}&expires=0"), 50)
        .await;
    assert_eq!(s.shares().await.len(), 1);
    s.call("deleteShare", &format!("id={id}")).await;
    assert_eq!(s.setup.server.count("share_tracks"), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn every_share_expires() {
    let s = Sharing::start(PUBLIC, &[]).await;
    let song = format!("id={}", s.songs[0]);
    assert_days(&s.share(&song).await, 7);
    assert_days(&s.share(&format!("{song}&expires=0")).await, 7);
    assert_days(
        &s.share(&format!("{song}&expires=99999999999999")).await,
        30,
    );
    let created = s.share(&song).await;
    let day = (seconds(&created["created"]) + DAY) * 1000;
    let share = s.share(&format!("{song}&expires={day}")).await;
    assert_days(&share, 1);

    let id = share["id"].as_str().unwrap();
    s.call("updateShare", &format!("id={id}&expires=0")).await;
    assert_days(&s.shares().await[0], 30);
    // What is not sent stays.
    s.call("updateShare", &format!("id={id}&description=Tea"))
        .await;
    let changed = &s.shares().await[0];
    assert_days(changed, 30);
    assert_eq!(changed["description"], "Tea");
    s.call("updateShare", &format!("id={id}&expires=1")).await;
    s.assert_all(&path(&share), 404).await;
    assert_eq!(s.shares().await[0]["description"], "Tea");

    for (query, code) in [
        ("", 10),
        ("id=", 10),
        ("id=tr-999", 70),
        ("id=al-999", 70),
        ("id=ar-1", 70),
        ("id=x", 70),
    ] {
        s.refused("createShare", query, code).await;
    }
    for wrong in ["expires=1", "expires=1000", "expires=-1", "expires=x"] {
        s.refused("createShare", &format!("{song}&{wrong}"), 0)
            .await;
    }
    let long = format!("{song}&description={}", "x".repeat(1001));
    s.refused("createShare", &long, 0).await;
    let many = vec![&*song; 1001].join("&");
    s.refused("createShare", &many, 0).await;
    assert_eq!(s.setup.server.count("shares"), 5);
}

#[tokio::test(flavor = "multi_thread")]
async fn shares_belong_to_their_owner() {
    let mut s = Sharing::start(PUBLIC, &[]).await;
    let share = s.share(&format!("id={}", s.songs[0])).await;
    let id = share["id"].as_str().unwrap();
    let number = id.strip_prefix("sh-").unwrap();
    let path = path(&share);

    // Not even administrators get at the links of others through the API.
    let boss = format!("apiKey={}", create_key(&mut s.boss, "phone").await);
    let theirs = s.app.json("getShares", &boss).await;
    assert_eq!(theirs["shares"]["share"], serde_json::json!([]));
    for method in ["updateShare", "deleteShare"] {
        let query = format!("{boss}&id={id}&expires=1");
        s.app.assert_error(method, &query, 70).await;
    }

    let mut ann = s.setup.sign_in("2", "ann", &[]).await;
    let mut bob = s.setup.sign_in("3", "bob", &[]).await;
    assert!(ann.account().await.unwrap().contains(&path));
    assert!(!bob.account().await.unwrap().contains(&path));
    let own = format!("/account/shares/{number}/delete");
    let any = format!("/admin/shares/{number}/delete");
    assert_eq!(bob.post(&own).await.status, 303);
    assert_eq!(bob.post(&any).await.status, 403);
    let foreign = Some("https://evil.example");
    let page = s.boss.send(Method::POST, &any, foreign).await;
    assert_eq!(page.status, 403);
    s.assert_all(&path, 200).await;

    let page = s.boss.get("/admin").await;
    assert!(page.body.contains(&any), "{}", page.body);
    assert!(!page.body.contains(&path), "{}", page.body);
    assert_eq!(s.boss.post(&any).await.status, 303);
    s.assert_all(&path, 404).await;

    let share = s.share(&format!("id={}", s.songs[0])).await;
    let number = share["id"].as_str().unwrap().strip_prefix("sh-").unwrap();
    let page = ann.post(&format!("/account/shares/{number}/delete")).await;
    assert_eq!(page.status, 303);
    assert_eq!(s.setup.server.count("shares"), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn settings_and_the_key_decide_about_existing_links() {
    let access = |value| [("RUSTONIC_SHARES__ACCESS", value)];
    let s = Sharing::start(SIGNED_IN, &[]).await;
    let query = format!("id={}", s.album);
    let internal = path(&s.share(&query).await);

    // Nobody expected this one to become public.
    let s = s.restart(&access(PUBLIC)).await;
    s.assert_all(&internal, 403).await;
    let public = path(&s.share(&query).await);
    s.assert_all(&public, 200).await;

    let s = s.restart(&access(SIGNED_IN)).await;
    s.assert_all(&public, 403).await;

    let s = s.restart(&access("off")).await;
    s.assert_all(&public, 404).await;
    for method in ["getShares", "createShare", "updateShare", "deleteShare"] {
        s.refused(method, &query, 0).await;
    }
    let user = s.call("getUser", "username=ann").await;
    assert_eq!(user["user"]["shareRole"], false);

    // The database alone does not have the links.
    let key = s.setup.server.database_dir().join("share.key");
    std::fs::remove_file(&key).unwrap();
    let s = s.restart(&access(PUBLIC)).await;
    s.assert_all(&public, 404).await;
    let renewed = path(&s.shares().await[0]);
    assert_ne!(renewed, public);
    s.assert_all(&renewed, 200).await;
    assert!(!s.setup.server.log().contains(&renewed));
}
