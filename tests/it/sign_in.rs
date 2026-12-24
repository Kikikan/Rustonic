//! Signing in through fake providers, and web sessions.

use std::{fs, sync::Arc};

use reqwest::Method;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;

use crate::harness::{Browser, PUBLIC_URL, Page, Server};
use crate::provider::{Answer, AuthorizationRequest, Flavor, Options, Provider, Signature, now};

const SESSION: &str = "__Host-rustonic_session";
const LOGIN: &str = "__Host-rustonic_login";
pub const ADMINS: &str = "music-admins";
const WEEK: i64 = 7 * 24 * 60 * 60;

pub struct Setup {
    pub provider: Provider,
    pub server: Server,
}

impl Setup {
    pub async fn new() -> Self {
        Self::with(Options::default(), &[]).await
    }

    pub async fn with(options: Options, env: &[(&str, &str)]) -> Self {
        Self::start(options, env, None).await
    }

    pub async fn with_scim(options: Options, token: &str) -> Self {
        Self::start(options, &[], Some(token)).await
    }

    async fn start(options: Options, env: &[(&str, &str)], token: Option<&str>) -> Self {
        let provider = Provider::start(options).await;
        let dir = Arc::new(TempDir::new().unwrap());
        let issuer = provider.issuer();
        let mut env = env.to_vec();
        env.push(("RUSTONIC_OIDC__ISSUER", &issuer));
        let token_path = dir.path().join("scim-token");
        if let Some(token) = token {
            fs::write(&token_path, format!("{token}\n")).unwrap();
            env.push(("RUSTONIC_SCIM__TOKEN_FILE", token_path.to_str().unwrap()));
        }
        let server = Server::start_with(&dir, &env);
        Self { provider, server }
    }

    /// The same data and provider, with SCIM turned off.
    pub fn restart_without_scim(self) -> Self {
        self.restart(&[])
    }

    /// The same data and provider, with other settings.
    pub fn restart(self, env: &[(&str, &str)]) -> Self {
        let Self { provider, server } = self;
        let dir = server.dir();
        drop(server);
        let issuer = provider.issuer();
        let mut env = env.to_vec();
        env.push(("RUSTONIC_OIDC__ISSUER", &issuer));
        let server = Server::start_with(&dir, &env);
        Self { provider, server }
    }

    pub fn browser(&self) -> Browser {
        Browser::new(&self.server)
    }

    /// Signs in with a correct answer that `change` can spoil.
    pub async fn sign_in_with(
        &self,
        browser: &mut Browser,
        (subject, name, groups): (&str, &str, &[&str]),
        change: impl FnOnce(&mut Answer),
    ) -> Page {
        let request = begin(browser).await;
        let mut answer = self.provider.answer(&request, subject, name, groups);
        change(&mut answer);
        let code = self.provider.approve(&request, answer);
        browser.get(&callback(&code, request.state())).await
    }

    /// Signs in and returns the browser.
    pub async fn sign_in(&self, subject: &str, name: &str, groups: &[&str]) -> Browser {
        let mut browser = self.browser();
        let page = self
            .sign_in_with(&mut browser, (subject, name, groups), |_| {})
            .await;
        assert_signed_in(&page);
        browser
    }

    fn username(&self, subject: &str) -> String {
        self.server
            .database()
            .query_row(
                "SELECT username FROM users WHERE subject = ?1",
                [subject],
                |row| row.get(0),
            )
            .unwrap()
    }
}

async fn begin(browser: &mut Browser) -> AuthorizationRequest {
    let page = browser.post("/auth/login").await;
    assert_eq!(page.status, 303, "{}", page.body);
    AuthorizationRequest::parse(&page.location.unwrap())
}

pub fn callback(code: &str, state: &str) -> String {
    format!("/auth/callback?code={code}&state={state}")
}

#[track_caller]
pub fn assert_signed_in(page: &Page) {
    assert_eq!(page.status, 303, "{}", page.body);
    assert_eq!(page.location.as_deref(), Some("/account"));
}

#[track_caller]
fn assert_refused(page: &Page, status: u16, message: &str) {
    assert_eq!(page.status, status, "{}", page.body);
    assert!(page.body.contains(message), "{}", page.body);
    assert!(page.set_cookies.is_empty(), "{:?}", page.set_cookies);
}

#[tokio::test(flavor = "multi_thread")]
async fn second_sign_in_reuses_the_user() {
    let setup = Setup::new().await;
    let mut browser = setup.browser();
    let start = browser.get("/").await;
    assert!(start.body.contains("Sign in with Pocket ID"));
    assert_eq!(browser.account().await, None);

    let mut first = setup.sign_in("1", "ann", &[]).await;
    let mut second = setup.sign_in("1", "ann", &[]).await;
    assert_eq!(setup.server.count("users"), 1);
    assert_eq!(setup.server.count("sessions"), 2);
    assert!(first.account().await.unwrap().contains("ann"));
    assert!(second.account().await.unwrap().contains("ann"));
    assert_eq!(first.get("/").await.location.as_deref(), Some("/account"));
}

#[tokio::test(flavor = "multi_thread")]
async fn claims_are_found_wherever_the_provider_puts_them() {
    for flavor in [Flavor::Both, Flavor::UserinfoOnly, Flavor::Custom] {
        let options = Options {
            flavor,
            ..Options::default()
        };
        let env: &[_] = match flavor {
            Flavor::Custom => &[
                ("RUSTONIC_OIDC__USERNAME_CLAIM", "login"),
                ("RUSTONIC_OIDC__GROUPS_CLAIM", "role"),
            ],
            _ => &[],
        };
        let setup = Setup::with(options, env).await;
        let mut browser = setup.sign_in("1", "ann", &[ADMINS]).await;
        let account = browser.account().await.unwrap();
        assert!(account.contains("ann"), "{flavor:?}: {account}");
        assert!(account.contains("Administrator"), "{flavor:?}: {account}");
        assert_eq!(setup.username("1"), "ann", "{flavor:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn client_authentication_and_issuer_variants_work() {
    for auth_method in ["client_secret_basic", "client_secret_post"] {
        for path in ["", "/", "/application/o/rustonic/"] {
            let options = Options {
                path,
                auth_method,
                ..Options::default()
            };
            let setup = Setup::with(options, &[]).await;
            setup.sign_in("1", "ann", &[]).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn issuer_is_compared_exactly() {
    let provider = Provider::start(Options {
        path: "/",
        ..Options::default()
    })
    .await;
    let issuer = provider.issuer();
    let without_slash = issuer.trim_end_matches('/');
    let dir = Arc::new(TempDir::new().unwrap());
    let server = Server::start_with(&dir, &[("RUSTONIC_OIDC__ISSUER", without_slash)]);
    let page = Browser::new(&server).post("/auth/login").await;
    assert_refused(&page, 502, "cannot be used right now");
    server.assert_logged("discovery failed");
}

#[tokio::test(flavor = "multi_thread")]
async fn untrustworthy_id_tokens_are_refused() {
    type Change = fn(&mut Answer);
    let setup = Setup::new().await;
    let cases: &[(&str, &str, Change)] = &[
        ("audience", "Invalid audiences", |a| {
            a.id_token["aud"] = "other".into();
        }),
        ("second audience", "Invalid audiences", |a| {
            a.id_token["aud"] = json!(["rustonic", "other"]);
        }),
        ("issuer", "Invalid issuer", |a| {
            a.id_token["iss"] = "http://127.0.0.1:1".into();
        }),
        ("nonce", "Invalid nonce", |a| {
            a.id_token["nonce"] = "other".into();
        }),
        ("no nonce", "Invalid nonce", |a| {
            a.id_token["nonce"] = Value::Null;
        }),
        ("expired", "Expired", |a| {
            a.id_token["exp"] = (now() - 1).into();
        }),
        ("wrong key", "Signature verification failed", |a| {
            a.signature = Signature::WrongKey;
        }),
        ("shared secret", "symmetric signatures", |a| {
            a.signature = Signature::SharedSecret;
        }),
        ("no signature", "No signature found", |a| {
            a.signature = Signature::Missing;
        }),
    ];
    for (name, logged, change) in cases {
        let mut browser = setup.browser();
        let page = setup
            .sign_in_with(&mut browser, ("1", "ann", &[ADMINS]), change)
            .await;
        assert_eq!(page.status, 502, "{name}");
        assert_refused(&page, 502, "could not be verified");
        setup.server.assert_logged(logged);
        assert_eq!(browser.account().await, None, "{name}");
    }
    assert_eq!(setup.server.count("users"), 0);
    assert_eq!(setup.server.count("sessions"), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn callback_is_accepted_once_and_only_in_the_same_browser() {
    let setup = Setup::new().await;
    let expired = "expired or was already used";
    let mut browser = setup.browser();
    let request = begin(&mut browser).await;
    let answer = setup.provider.answer(&request, "1", "ann", &[]);
    let code = setup.provider.approve(&request, answer);
    let url = callback(&code, request.state());

    let mut stranger = setup.browser();
    assert_refused(&stranger.get(&url).await, 400, expired);
    let wrong_state = browser.get(&callback(&code, "wrong")).await;
    assert_refused(&wrong_state, 400, expired);
    let no_state = browser.get("/auth/callback?code=x").await;
    assert_refused(&no_state, 400, expired);
    assert_eq!(setup.server.count("users"), 0);

    let before = browser.clone();
    assert_signed_in(&browser.get(&url).await);
    assert!(!browser.cookies.contains_key(LOGIN));
    // The same request again, with the cookie it had the first time.
    assert_refused(&before.clone().get(&url).await, 400, expired);
    assert_eq!(setup.server.count("pending_logins"), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn sign_in_must_finish_within_ten_minutes() {
    let setup = Setup::new().await;
    let mut browser = setup.browser();
    let request = begin(&mut browser).await;
    let left = |setup: &Setup| -> i64 {
        setup
            .server
            .database()
            .query_row(
                "SELECT expires_at - unixepoch() FROM pending_logins",
                [],
                |row| row.get(0),
            )
            .unwrap()
    };
    assert!((595..=600).contains(&left(&setup)));

    let age = "UPDATE pending_logins SET expires_at = unixepoch()";
    setup.server.database().execute(age, []).unwrap();
    let answer = setup.provider.answer(&request, "1", "ann", &[]);
    let code = setup.provider.approve(&request, answer);
    let page = browser.get(&callback(&code, request.state())).await;
    assert_refused(&page, 400, "expired");

    begin(&mut browser).await;
    setup.server.database().execute(age, []).unwrap();
    begin(&mut browser).await;
    assert_eq!(setup.server.count("pending_logins"), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn declined_sign_in_is_explained() {
    let setup = Setup::new().await;
    let mut browser = setup.browser();
    let request = begin(&mut browser).await;
    let url = format!(
        "/auth/callback?error=access_denied&state={}",
        request.state()
    );
    let page = browser.get(&url).await;
    assert_refused(&page, 403, "cancelled or refused by the provider");
}

#[tokio::test(flavor = "multi_thread")]
async fn people_with_the_same_name_get_separate_accounts() {
    let setup = Setup::new().await;
    for subject in ["1", "2", "3"] {
        setup.sign_in(subject, "ann", &[]).await;
    }
    setup.sign_in("4", "Ann", &[]).await;
    let names = ["1", "2", "3", "4"].map(|subject| setup.username(subject));
    assert_eq!(names, ["ann", "ann2", "ann3", "Ann4"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn missing_username_is_replaced_and_rename_changes_only_the_display_name() {
    let setup = Setup::new().await;
    let mut browser = setup.browser();
    let page = setup
        .sign_in_with(&mut browser, ("1", "", &[]), |answer| {
            answer.id_token["preferred_username"] = Value::Null;
            answer.userinfo["preferred_username"] = Value::Null;
        })
        .await;
    assert_signed_in(&page);
    assert_eq!(setup.username("1"), "user");

    let mut browser = setup.sign_in("1", "<b>Ann</b>", &[]).await;
    assert_eq!(setup.username("1"), "user");
    let account = browser.account().await.unwrap();
    assert!(!account.contains("<b>"), "{account}");
    assert!(account.contains("Ann"), "{account}");
}

#[tokio::test(flavor = "multi_thread")]
async fn admin_role_follows_the_group() {
    let setup = Setup::new().await;
    let steps: [(&[&str], bool); 4] = [
        (&["other"], false),
        (&["other", ADMINS], true),
        (&[], false),
        (&["music-admins-2"], false),
    ];
    for (groups, admin) in steps {
        let mut browser = setup.sign_in("1", "ann", groups).await;
        let account = browser.account().await.unwrap();
        assert_eq!(account.contains("Administrator"), admin, "{groups:?}");
    }

    setup.sign_in("1", "ann", &[ADMINS]).await;
    let mut browser = setup.browser();
    let page = setup
        .sign_in_with(&mut browser, ("1", "ann", &[]), |answer| {
            answer.id_token["groups"] = Value::Null;
            answer.userinfo["groups"] = Value::Null;
        })
        .await;
    assert_signed_in(&page);
    assert!(!browser.account().await.unwrap().contains("Administrator"));
}

#[tokio::test(flavor = "multi_thread")]
async fn userinfo_wins_but_must_be_about_the_same_person() {
    let setup = Setup::new().await;
    let mut browser = setup.browser();
    let page = setup
        .sign_in_with(&mut browser, ("1", "ann", &[]), |answer| {
            answer.userinfo["groups"] = json!([ADMINS]);
            answer.userinfo["preferred_username"] = Value::Null;
        })
        .await;
    assert_signed_in(&page);
    assert!(browser.account().await.unwrap().contains("Administrator"));
    assert_eq!(setup.username("1"), "ann");

    for other in [json!("2"), Value::Null] {
        let mut browser = setup.browser();
        let page = setup
            .sign_in_with(&mut browser, ("1", "ann", &[]), |answer| {
                answer.userinfo["sub"] = other;
            })
            .await;
        assert_refused(&page, 502, "could not be verified");
        assert_eq!(browser.account().await, None);
    }
    setup.server.assert_logged("another subject");
}

#[tokio::test(flavor = "multi_thread")]
async fn allowed_group_refuses_everyone_else() {
    let env = [("RUSTONIC_OIDC__ALLOWED_GROUP", "music")];
    let setup = Setup::with(Options::default(), &env).await;
    let mut stranger = setup.browser();
    let page = setup
        .sign_in_with(&mut stranger, ("9", "eve", &["other"]), |_| {})
        .await;
    assert_refused(&page, 403, "not in the group");
    assert_eq!(setup.server.count("users"), 0);

    let no_groups = |answer: &mut Answer| {
        answer.id_token["groups"] = Value::Null;
        answer.userinfo["groups"] = Value::Null;
    };
    let refused = |setup: &Setup| -> bool {
        setup
            .server
            .database()
            .query_row("SELECT sign_in_refused FROM users", [], |row| row.get(0))
            .unwrap()
    };
    type Case = (&'static [&'static str], &'static str, fn(&mut Answer));
    let changes: [Case; 2] = [
        (&["other"], "not in the group", |_| {}),
        (&[], "groups claim is missing", no_groups),
    ];
    for (groups, message, change) in changes {
        // A known user who is refused loses the sessions they had.
        let mut earlier = setup.sign_in("1", "ann", &["music"]).await;
        assert!(earlier.account().await.is_some());
        assert!(!refused(&setup));
        let page = setup
            .sign_in_with(&mut setup.browser(), ("1", "ann", groups), change)
            .await;
        assert_refused(&page, 403, message);
        assert_eq!(earlier.account().await, None);
        assert_eq!(setup.server.count("sessions"), 0);
        assert!(refused(&setup));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn server_starts_while_the_provider_is_down() {
    let reserved = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = reserved.local_addr().unwrap();
    drop(reserved);
    let issuer = format!("http://{address}");
    let dir = Arc::new(TempDir::new().unwrap());
    let server = Server::start_with(&dir, &[("RUSTONIC_OIDC__ISSUER", &issuer)]);
    let page = Browser::new(&server).post("/auth/login").await;
    assert_refused(&page, 502, "cannot be used right now");

    let listener = TcpListener::bind(address).await.unwrap();
    let provider = Provider::start_on(listener, Options::default());
    Setup { provider, server }.sign_in("1", "ann", &[]).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn new_signing_key_is_picked_up() {
    let setup = Setup::new().await;
    setup.sign_in("1", "ann", &[]).await;
    setup.provider.rotate_key();
    setup.sign_in("1", "ann", &[]).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn provider_endpoints_must_use_https() {
    let options = Options {
        userinfo_endpoint: Some("http://id.example.com/userinfo"),
        ..Options::default()
    };
    let setup = Setup::with(options, &[]).await;
    let page = setup.browser().post("/auth/login").await;
    assert_refused(&page, 502, "cannot be used right now");
    setup.server.assert_logged("must use https");
}

#[tokio::test(flavor = "multi_thread")]
async fn requests_from_other_origins_change_nothing() {
    let setup = Setup::new().await;
    let mut browser = setup.sign_in("1", "ann", &[]).await;
    let other_port = format!("{PUBLIC_URL}0");
    for origin in [
        None,
        Some("null"),
        Some("https://evil.example"),
        Some(&*other_port),
    ] {
        for path in ["/auth/login", "/auth/logout"] {
            let page = browser.send(Method::POST, path, origin).await;
            assert_refused(&page, 403, "did not come from this site");
        }
    }
    assert!(browser.account().await.is_some());
    assert_eq!(setup.server.count("pending_logins"), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn signing_out_ends_the_session_on_the_server() {
    let setup = Setup::new().await;
    let mut browser = setup.sign_in("1", "ann", &[]).await;
    let mut other = setup.sign_in("1", "ann", &[]).await;
    let mut copy = browser.clone();
    let page = browser.post("/auth/logout").await;
    assert_eq!(page.status, 303);
    assert_eq!(page.location.as_deref(), Some("/"));
    assert!(!browser.cookies.contains_key(SESSION));
    assert_eq!(copy.account().await, None);
    assert!(other.account().await.is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn sessions_end_after_a_week_and_when_the_user_is_blocked() {
    let setup = Setup::new().await;
    let database = setup.server.database();
    let mut browser = setup.sign_in("1", "ann", &[]).await;
    let left: i64 = database
        .query_row("SELECT expires_at - unixepoch() FROM sessions", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert!((WEEK - 5..=WEEK).contains(&left), "{left}");

    for (block, restore) in [
        ("active = 0", "active = 1"),
        ("deleted_at = 1", "deleted_at = NULL"),
    ] {
        let set = |change| format!("UPDATE users SET {change}");
        database.execute(&set(block), []).unwrap();
        assert_eq!(browser.account().await, None, "{block}");
        let page = setup
            .sign_in_with(&mut setup.browser(), ("1", "ann", &[]), |_| {})
            .await;
        assert_refused(&page, 403, "disabled");
        database.execute(&set(restore), []).unwrap();
        assert!(browser.account().await.is_some(), "{restore}");
    }

    database
        .execute("UPDATE sessions SET expires_at = unixepoch()", [])
        .unwrap();
    assert_eq!(browser.account().await, None);
    setup.sign_in("1", "ann", &[]).await;
    assert_eq!(setup.server.count("sessions"), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn cookies_and_pages_are_protected() {
    let setup = Setup::new().await;
    let mut browser = setup.browser();
    let page = setup
        .sign_in_with(&mut browser, ("1", "ann", &[]), |_| {})
        .await;
    let session = &page.set_cookies[0];
    assert!(session.starts_with(SESSION));
    let attributes: Vec<_> = session.split("; ").skip(1).collect();
    let expected = [
        "Path=/",
        "Max-Age=604800",
        "HttpOnly",
        "Secure",
        "SameSite=Lax",
    ];
    assert_eq!(attributes, expected);
    // 32 bytes in base64 without padding.
    let token = browser.cookies[SESSION].clone();
    assert_eq!(token.len(), 43);

    let stored: Vec<u8> = setup
        .server
        .database()
        .query_row("SELECT token_hash FROM sessions", [], |row| row.get(0))
        .unwrap();
    assert_eq!(stored.len(), 32);
    assert_ne!(stored, token.as_bytes());

    let headers = browser.get("/account").await.headers;
    assert_eq!(headers["cache-control"], "no-store");
    assert_eq!(headers["referrer-policy"], "same-origin");
    assert!(
        headers["content-security-policy"]
            .to_str()
            .unwrap()
            .contains("frame-ancestors 'none'")
    );
    assert_eq!(browser.get("/style.css").await.status, 200);
}

#[tokio::test(flavor = "multi_thread")]
async fn logs_contain_no_secrets() {
    let setup = Setup::with(Options::default(), &[("RUST_LOG", "trace")]).await;
    let mut browser = setup.browser();
    let request = begin(&mut browser).await;
    let answer = setup.provider.answer(&request, "1", "ann", &[]);
    let code = setup.provider.approve(&request, answer);
    let page = browser.get(&callback(&code, request.state())).await;
    assert_signed_in(&page);
    browser.account().await.unwrap();

    let token = browser.cookies[SESSION].clone();
    let log = setup.server.log();
    for secret in [
        request.state(),
        &request.0["nonce"],
        &code,
        &token,
        "access-token",
        "eyJ",
        "s3cret",
    ] {
        assert!(!log.contains(secret), "`{secret}` is in the log");
    }
}
