use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, LOCATION, WWW_AUTHENTICATE};
use reqwest::{Client, Method, Response, StatusCode};
use serde_json::{Value, json};

use crate::api::{App, create_key};
use crate::harness::PUBLIC_URL;
use crate::library::{wait_for, write_mp3};
use crate::provider::{Flavor, Options};
use crate::sign_in::{ADMINS, Setup};

const TOKEN: &str = "scim-fixture_opaque-token";
const BASE: &str = "/scim/v2";
const USER: &str = "urn:ietf:params:scim:schemas:core:2.0:User";
const GROUP: &str = "urn:ietf:params:scim:schemas:core:2.0:Group";

struct Provisioner {
    setup: Setup,
    client: Client,
}

impl Provisioner {
    async fn start(options: Options) -> Self {
        Self {
            setup: Setup::with_scim(options, TOKEN).await,
            client: Client::new(),
        }
    }

    fn request(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        self.client.request(
            method,
            format!("http://{}{BASE}{path}", self.setup.server.address),
        )
    }

    async fn send(&self, method: Method, path: &str, body: Option<Value>) -> Response {
        let mut request = self.request(method, path).bearer_auth(TOKEN);
        if let Some(body) = body {
            request = request
                .json(&body)
                .header(CONTENT_TYPE, "application/scim+json");
        }
        request.send().await.unwrap()
    }

    async fn json(&self, method: Method, path: &str, body: Option<Value>, status: u16) -> Value {
        let response = self.send(method, path, body).await;
        assert_eq!(response.headers()[CONTENT_TYPE], "application/scim+json");
        let actual = response.status();
        let value = response.json::<Value>().await.unwrap();
        assert_eq!(actual, status, "{path}: {value}");
        if status >= 400 {
            assert_eq!(
                value["schemas"][0],
                "urn:ietf:params:scim:api:messages:2.0:Error"
            );
            assert_eq!(value["status"], status.to_string());
        }
        value
    }

    async fn delete(&self, path: &str) {
        let response = self.send(Method::DELETE, path, None).await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        assert!(response.bytes().await.unwrap().is_empty());
    }
}

fn user(external: &str, name: &str, active: bool) -> Value {
    json!({
        "schemas": [USER], "externalId": external, "userName": name, "active": active,
        "displayName": format!("{name} Fixture"),
        "name": {"givenName": name, "familyName": "Fixture"},
        "emails": [{"value": format!("{name}@example.test"), "primary": true}],
    })
}

fn group(external: &str, name: &str, members: &[&str]) -> Value {
    let members: Vec<_> = members
        .iter()
        .map(|member| json!({"value": member}))
        .collect();
    json!({"schemas": [GROUP], "externalId": external, "displayName": name, "members": members})
}

fn resource(collection: &str, value: &Value) -> String {
    format!("/{collection}/{}", value["id"].as_str().unwrap())
}

#[tokio::test(flavor = "multi_thread")]
async fn scim_is_off_without_configuration() {
    let setup = Setup::new().await;
    for path in [
        "/scim",
        "/scim/v2",
        "/scim/v2/Users",
        "/scim/v2/Groups",
        "/scim/v2/ServiceProviderConfig",
    ] {
        assert_eq!(setup.browser().get(path).await.status, 404);
    }
    let mut admin = setup.sign_in("admin", "boss", &[ADMINS]).await;
    assert!(
        admin
            .get("/admin")
            .await
            .body
            .contains("SCIM provisioning is off")
    );
    let key = create_key(&mut admin, "music").await;
    assert_eq!(
        App::new(&setup)
            .json("ping", &format!("apiKey={key}"))
            .await["status"],
        "ok"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn scim_rejects_bad_credentials_before_accessing_resources_or_bodies() {
    let p = Provisioner::start(Options::default()).await;
    for (method, path) in [
        (Method::GET, "/ServiceProviderConfig"),
        (Method::POST, "/Users"),
        (Method::PUT, "/Users/u-1"),
        (Method::DELETE, "/Groups/g-1"),
    ] {
        let response = p
            .request(method, path)
            .bearer_auth("scim-fixture_opaque-tokeN")
            .header(CONTENT_TYPE, "application/scim+json")
            .body("bad json")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 401);
        assert_eq!(
            response.headers()[WWW_AUTHENTICATE],
            "Bearer realm=\"SCIM\""
        );
        assert_eq!(response.headers()[CONTENT_TYPE], "application/scim+json");
        let body = response.text().await.unwrap();
        assert!(!body.contains("scim-fixture"));
    }
    let body = user("subject", "ann", true);
    for request in [
        p.request(Method::POST, "/Users"),
        p.request(Method::POST, "/Users")
            .header(AUTHORIZATION, format!("Basic {TOKEN}")),
        p.request(Method::POST, "/Users")
            .header(AUTHORIZATION, format!("Bearer {TOKEN}"))
            .header(AUTHORIZATION, format!("Bearer {TOKEN}")),
        p.request(Method::POST, &format!("/Users?access_token={TOKEN}")),
    ] {
        assert_eq!(request.json(&body).send().await.unwrap().status(), 401);
    }
    for table in ["users", "scim_groups", "scim_activity"] {
        assert_eq!(p.setup.server.count(table), 0);
    }
    let response = p
        .request(Method::GET, "/ServiceProviderConfig")
        .header(AUTHORIZATION, format!("bEaReR  {TOKEN}"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(p.setup.server.count("scim_activity"), 1);
    let config = response.json::<Value>().await.unwrap();
    for feature in ["patch", "filter", "bulk", "etag", "changePassword", "sort"] {
        assert_eq!(config[feature]["supported"], false);
    }
    assert_eq!(
        config["authenticationSchemes"][0]["type"],
        "oauthbearertoken"
    );
    let log = p.setup.server.log();
    assert!(!log.contains("scim-fixture"));
}

#[tokio::test(flavor = "multi_thread")]
async fn pocket_id_sync_updates_and_removes_accounts_without_losing_personal_data() {
    let p = Provisioner::start(Options::default()).await;
    let mut ann = p.setup.sign_in("pocket-uid", "ann", &[]).await;
    let mut admin = p.setup.sign_in("scanner-uid", "scanner", &[ADMINS]).await;
    let key = format!("apiKey={}", create_key(&mut ann, "phone").await);
    let admin_key = format!("apiKey={}", create_key(&mut admin, "scanner").await);
    let app = App::new(&p.setup);

    let list = p
        .json(Method::GET, "/Users?startIndex=1&count=20", None, 200)
        .await;
    assert_eq!(list["totalResults"], 2);
    let mapped = list["Resources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["externalId"] == "pocket-uid")
        .unwrap();
    let path = resource("Users", mapped);
    assert!(
        p.json(Method::GET, &path, None, 200).await["active"]
            .as_bool()
            .unwrap()
    );
    let update = p
        .json(
            Method::PUT,
            &path,
            Some(user("pocket-uid", "renamed", true)),
            200,
        )
        .await;
    assert_eq!(update["userName"], "renamed");
    assert_eq!(update["displayName"], "renamed Fixture");
    assert!(ann.account().await.unwrap().contains("renamed Fixture"));
    assert_eq!(
        app.json("tokenInfo", &key).await["tokenInfo"]["username"],
        "ann"
    );

    write_mp3(&p.setup.server.music_dir().join("test.mp3"), "Sample");
    wait_for(&app, &admin_key, |status| status["scanning"] == false).await;
    app.json("startScan", &admin_key).await;
    wait_for(&app, &admin_key, |status| {
        status["scanning"] == false && status["count"] == 1
    })
    .await;
    let catalogue = app.json("search3", &format!("{key}&query=")).await;
    let song = catalogue["searchResult3"]["song"][0]["id"]
        .as_str()
        .unwrap();
    app.json("scrobble", &format!("{key}&id={song}")).await;
    let playlist = app
        .json("createPlaylist", &format!("{key}&name=Keep&songId={song}"))
        .await;
    let playlist_id = playlist["playlist"]["id"].as_str().unwrap();

    let added = p
        .json(
            Method::POST,
            "/Users",
            Some(user("other-pocket-uid", "other", true)),
            201,
        )
        .await;
    let members = [
        mapped["id"].as_str().unwrap(),
        added["id"].as_str().unwrap(),
    ];
    let music = p
        .json(
            Method::POST,
            "/Groups",
            Some(group("pocket-group", "Music", &members)),
            201,
        )
        .await;
    let group_path = resource("Groups", &music);
    assert_eq!(music["members"].as_array().unwrap().len(), 2);
    let changed = p
        .json(
            Method::PUT,
            &group_path,
            Some(group("pocket-group", ADMINS, &members[..1])),
            200,
        )
        .await;
    assert_eq!(changed["members"][0]["value"], members[0]);
    assert!(ann.get("/admin").await.status == 403);
    let disabled = p
        .json(
            Method::PUT,
            &path,
            Some(user("pocket-uid", "renamed", false)),
            200,
        )
        .await;
    assert_eq!(disabled["active"], false);
    assert!(ann.account().await.is_none());
    app.assert_error("ping", &key, 44).await;
    let mut browser = p.setup.browser();
    assert_eq!(
        p.setup
            .sign_in_with(&mut browser, ("pocket-uid", "ann", &[]), |_| {})
            .await
            .status,
        403
    );
    p.json(
        Method::PUT,
        &path,
        Some(user("pocket-uid", "renamed", true)),
        200,
    )
    .await;
    assert!(ann.account().await.is_none());
    assert_eq!(app.json("ping", &key).await["status"], "ok");

    p.delete(&path).await;
    p.json(Method::GET, &path, None, 404).await;
    assert_eq!(
        p.json(Method::GET, &group_path, None, 200).await["members"],
        json!([])
    );
    app.assert_error("ping", &key, 44).await;
    p.json(Method::DELETE, &path, None, 404).await;
    p.delete(&group_path).await;
    p.json(
        Method::PUT,
        &group_path,
        Some(group("pocket-group", "Gone", &[])),
        404,
    )
    .await;
    let restored = p
        .json(
            Method::POST,
            "/Users",
            Some(user("pocket-uid", "renamed", true)),
            201,
        )
        .await;
    assert_eq!(resource("Users", &restored), path);
    app.assert_error("ping", &key, 44).await;
    let mut ann = p.setup.sign_in("pocket-uid", "renamed", &[]).await;
    let replacement = format!("apiKey={}", create_key(&mut ann, "new phone").await);
    assert_eq!(
        app.json("getSong", &format!("{replacement}&id={song}"))
            .await["song"]["playCount"],
        1
    );
    assert_eq!(
        app.json("getPlaylist", &format!("{replacement}&id={playlist_id}"))
            .await["playlist"]["entry"][0]["id"],
        song
    );
    assert!(
        admin
            .get("/admin")
            .await
            .body
            .contains("Last successful SCIM request")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn authentik_post_claims_a_matching_oidc_account_and_put_replaces_members() {
    let p = Provisioner::start(Options {
        path: "/application/o/music/",
        flavor: Flavor::Both,
        ..Options::default()
    })
    .await;
    let _existing = p.setup.sign_in("hashed-subject", "old_name", &[]).await;
    let incoming = json!({
        "schemas": [USER], "userName": "new_name", "externalId": "hashed-subject",
        "displayName": "Authenticator User", "name": {"formatted": "Authenticator User"},
        "emails": [{"value":"name@example.test", "type":"other"}],
        "password": "do-not-store-this", "groups": [{"value": ADMINS}],
    });
    let created = p.send(Method::POST, "/Users", Some(incoming.clone())).await;
    assert_eq!(created.status(), 201);
    let location = created.headers()[LOCATION].to_str().unwrap().to_owned();
    let result = created.json::<Value>().await.unwrap();
    let path = resource("Users", &result);
    assert_eq!(location, format!("{PUBLIC_URL}{BASE}{path}"));
    assert_eq!(result["meta"]["location"], location);
    assert_eq!(result["active"], true);
    assert!(result["password"].is_null());
    assert!(result["groups"].is_null());
    assert_eq!(p.setup.server.count("users"), 1);
    let connection = p.setup.server.database();
    let saved: (String, bool, bool) = connection
        .query_row(
            "SELECT u.username, u.is_admin, instr(p.attributes, 'do-not-store-this') > 0
         FROM users AS u JOIN scim_profiles AS p ON p.user_id = u.id",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(saved, ("old_name".into(), false, false));
    let duplicate = p.json(Method::POST, "/Users", Some(incoming), 409).await;
    assert_eq!(duplicate["scimType"], "uniqueness");
    let name_conflict = p
        .json(
            Method::POST,
            "/Users",
            Some(user("distinct-id", "NEW_NAME", true)),
            409,
        )
        .await;
    assert_eq!(name_conflict["scimType"], "uniqueness");
    let replacement = p
        .json(
            Method::PUT,
            &path,
            Some(json!({"userName": "now_disabled", "active": false})),
            200,
        )
        .await;
    assert_eq!(replacement["externalId"], "hashed-subject");
    assert_eq!(replacement["active"], false);
    assert!(replacement["emails"].is_null());
    let still_off = p
        .json(
            Method::PUT,
            &path,
            Some(json!({"userName": "now_disabled"})),
            200,
        )
        .await;
    assert_eq!(still_off["active"], false);

    let restored = p
        .json(
            Method::PUT,
            &path,
            Some(user("hashed-subject", "now_enabled", true)),
            200,
        )
        .await;
    assert_eq!(restored["active"], true);
    let id = restored["id"].as_str().unwrap();
    let group = p
        .json(
            Method::POST,
            "/Groups",
            Some(group("42", "Authentik", &[id, id])),
            201,
        )
        .await;
    let group_path = resource("Groups", &group);
    assert_eq!(group["members"].as_array().unwrap().len(), 1);
    assert_eq!(group["members"][0]["$ref"], location);
    assert_eq!(
        p.json(
            Method::PUT,
            &group_path,
            Some(json!({"displayName": "Empty"})),
            200
        )
        .await["members"],
        json!([])
    );
    p.delete(&path).await;
    p.delete(&group_path).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn collection_paging_and_resource_selection_follow_scim() {
    let p = Provisioner::start(Options::default()).await;
    let issuer = p.setup.provider.issuer();
    let conn = p.setup.server.database();
    for index in 0..103 {
        conn.execute(
            "INSERT INTO users (issuer, subject, username, display_name, created_at)
             VALUES (?1, ?2, ?2, ?2, 1)",
            rusqlite::params![issuer, format!("user-{index:03}")],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO scim_groups (issuer, external_id, display_name, created_at, changed_at)
             VALUES (?1, ?2, ?2, 1, 1)",
            rusqlite::params![issuer, format!("group-{index:03}")],
        )
        .unwrap();
    }
    for (path, prefix) in [("/Users", "user"), ("/Groups", "group")] {
        let first = p
            .json(
                Method::GET,
                &format!("{path}?startIndex=-3&count=999"),
                None,
                200,
            )
            .await;
        assert_eq!(
            first["schemas"][0],
            "urn:ietf:params:scim:api:messages:2.0:ListResponse"
        );
        assert_eq!(first["startIndex"], 1);
        assert_eq!(first["totalResults"], 103);
        assert_eq!(first["itemsPerPage"], 100);
        assert_eq!(first["Resources"][0]["externalId"], format!("{prefix}-000"));
        let last = p
            .json(
                Method::GET,
                &format!("{path}?startIndex=101&count=4"),
                None,
                200,
            )
            .await;
        assert_eq!(last["startIndex"], 101);
        assert_eq!(last["itemsPerPage"], 3);
        assert_eq!(last["Resources"][0]["externalId"], format!("{prefix}-100"));
        for query in ["count=0", "count=-2", "startIndex=200"] {
            let empty = p
                .json(Method::GET, &format!("{path}?{query}"), None, 200)
                .await;
            assert_eq!(empty["totalResults"], 103);
            assert_eq!(empty["itemsPerPage"], 0);
            assert_eq!(empty["Resources"], json!([]));
        }
    }
    let new = p
        .json(
            Method::POST,
            "/Users",
            Some(user("extra", "name", true)),
            201,
        )
        .await;
    let path = resource("Users", &new);
    let include = p
        .json(
            Method::GET,
            &format!("{path}?attributes=displayName,name.givenName,emails.value"),
            None,
            200,
        )
        .await;
    assert_eq!(
        include,
        json!({"id": new["id"], "schemas": [USER], "displayName": "name Fixture",
        "name": {"givenName": "name"}, "emails": [{"value": "name@example.test"}]})
    );
    let full_name = p
        .json(Method::GET, &format!("{path}?attributes=name"), None, 200)
        .await;
    assert_eq!(full_name["name"]["familyName"], "Fixture");
    let excluded = p
        .json(
            Method::GET,
            &format!("{path}?excludedAttributes=id,schemas,name.familyName,emails.primary"),
            None,
            200,
        )
        .await;
    assert_eq!(excluded["id"], new["id"]);
    assert_eq!(excluded["schemas"], json!([USER]));
    assert_eq!(excluded["name"], json!({"givenName": "name"}));
    assert_eq!(excluded["emails"], json!([{"value": "name@example.test"}]));
}

#[tokio::test(flavor = "multi_thread")]
async fn scim_rejects_invalid_writes_and_never_accesses_another_issuer() {
    let p = Provisioner::start(Options::default()).await;
    let other: i64 = p
        .setup
        .server
        .database()
        .query_row(
            "INSERT INTO users (issuer, subject, username, display_name, created_at)
         VALUES ('https://other.example.test', 'foreign', 'foreign', 'Foreign', 1) RETURNING id",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let foreign = format!("u-{other}");
    for method in [Method::GET, Method::PUT, Method::DELETE] {
        p.json(
            method,
            &format!("/Users/{foreign}"),
            Some(user("foreign", "foreign", false)),
            404,
        )
        .await;
    }
    assert_eq!(
        p.json(Method::GET, "/Users", None, 200).await["totalResults"],
        0
    );
    let local = p
        .json(
            Method::POST,
            "/Users",
            Some(user("local", "local", true)),
            201,
        )
        .await;
    let other = p
        .json(
            Method::POST,
            "/Users",
            Some(user("another", "another", true)),
            201,
        )
        .await;
    let local_id = local["id"].as_str().unwrap();
    assert_ne!(other["id"], local_id);
    let path = resource("Users", &local);
    let immutable = p
        .json(
            Method::PUT,
            &path,
            Some(user("different", "local", false)),
            400,
        )
        .await;
    assert_eq!(immutable["scimType"], "mutability");
    p.json(
        Method::PUT,
        &path,
        Some(user("another", "local", false)),
        409,
    )
    .await;
    p.json(
        Method::PUT,
        "/Users/u-999",
        Some(user("new", "new", false)),
        404,
    )
    .await;
    p.json(Method::GET, "/Things", None, 404).await;
    p.json(Method::GET, "/Groups/u-1", None, 404).await;
    for invalid in [
        json!({"userName":"local"}),
        user(" ", "some", false),
        user("odd-subject", "  ", false),
        json!({"schemas":[GROUP], "userName":"local", "externalId":"local"}),
        json!({"userName":"local", "externalId":"local", "active":"true"}),
        json!([]),
    ] {
        p.json(Method::POST, "/Users", Some(invalid), 400).await;
    }
    for (query, kind) in [
        ("filter=userName%20eq%20%22local%22", "invalidFilter"),
        ("count=oops", "invalidValue"),
        ("startIndex=0.1", "invalidValue"),
        ("sortBy=userName", "invalidValue"),
        ("attributes=id&excludedAttributes=active", "invalidValue"),
    ] {
        assert_eq!(
            p.json(Method::GET, &format!("/Users?{query}"), None, 400)
                .await["scimType"],
            kind
        );
    }
    p.json(Method::PATCH, &path, Some(json!({})), 405).await;
    p.json(Method::POST, "/Bulk", Some(json!({})), 404).await;
    let malformed = p
        .request(Method::POST, "/Users")
        .bearer_auth(TOKEN)
        .header(CONTENT_TYPE, "application/json")
        .body("{")
        .send()
        .await
        .unwrap();
    assert_eq!(malformed.status(), 400);
    assert_eq!(
        malformed.json::<Value>().await.unwrap()["scimType"],
        "invalidSyntax"
    );
    let wrong_type = p
        .request(Method::POST, "/Users")
        .bearer_auth(TOKEN)
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_type.status(), 415);
    let large = p
        .request(Method::POST, "/Users")
        .bearer_auth(TOKEN)
        .header(CONTENT_TYPE, "application/json")
        .body(" ".repeat(2 * 1024 * 1024 + 1))
        .send()
        .await
        .unwrap();
    assert_eq!(large.status(), 413);

    let group_row = p
        .json(
            Method::POST,
            "/Groups",
            Some(group("known", "Known", &[local_id])),
            201,
        )
        .await;
    let group_path = resource("Groups", &group_row);
    p.json(
        Method::POST,
        "/Groups",
        Some(group("known", "Duplicate", &[])),
        409,
    )
    .await;
    p.json(Method::POST, "/Groups", Some(group(" ", "Group", &[])), 400)
        .await;
    p.json(Method::POST, "/Groups", Some(group("blank", " ", &[])), 400)
        .await;
    p.json(
        Method::PUT,
        &group_path,
        Some(group("known", "No change", &[local_id, &foreign])),
        400,
    )
    .await;
    p.json(
        Method::PUT,
        &group_path,
        Some(group("known", "No change", &["nonsense"])),
        400,
    )
    .await;
    p.json(
        Method::PUT,
        &group_path,
        Some(json!({"displayName":"Bad type",
        "members":[{"value":local_id, "type":"Group"}]})),
        400,
    )
    .await;
    let unchanged = p.json(Method::GET, &group_path, None, 200).await;
    assert_eq!(unchanged["displayName"], "Known");
    assert_eq!(unchanged["members"], group_row["members"]);
    assert_eq!(p.json(Method::GET, &path, None, 200).await["active"], true);
}

#[tokio::test(flavor = "multi_thread")]
async fn local_admin_disable_wins_over_scim_until_an_admin_enables_again() {
    let p = Provisioner::start(Options::default()).await;
    let remote = p
        .json(
            Method::POST,
            "/Users",
            Some(user("subject", "member", true)),
            201,
        )
        .await;
    let scim_path = resource("Users", &remote);
    let mut member = p.setup.sign_in("subject", "member", &[]).await;
    let mut admin = p.setup.sign_in("boss-subject", "boss", &[ADMINS]).await;
    let key = format!("apiKey={}", create_key(&mut member, "laptop").await);
    let app = App::new(&p.setup);
    let id = remote["id"].as_str().unwrap().strip_prefix("u-").unwrap();
    let disable = format!("/admin/users/{id}/disable");
    let enable = format!("/admin/users/{id}/enable");
    assert_eq!(
        p.setup.browser().get("/admin").await.location.as_deref(),
        Some("/")
    );
    assert_eq!(member.get("/admin").await.status, 403);
    assert_eq!(member.post(&disable).await.status, 403);
    assert_eq!(member.post("/admin/scan").await.status, 403);
    assert!(admin.account().await.unwrap().contains("href=\"/admin\""));
    let page = admin.get("/admin").await;
    assert_eq!(page.status, 200);
    assert!(page.body.contains("Library scan"));
    assert!(page.body.contains(&disable));
    assert_eq!(
        admin
            .send(Method::POST, &disable, Some("http://elsewhere.test"))
            .await
            .status,
        403
    );
    assert!(member.account().await.is_some());
    assert_eq!(admin.post("/admin/users/9999/disable").await.status, 404);
    let admin_id: i64 = p
        .setup
        .server
        .database()
        .query_row("SELECT id FROM users WHERE username = 'boss'", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(
        admin
            .post(&format!("/admin/users/{admin_id}/disable"))
            .await
            .status,
        403
    );
    assert_eq!(admin.post("/admin/scan").await.status, 303);
    assert_eq!(
        admin.post(&disable).await.location.as_deref(),
        Some("/admin")
    );
    assert!(
        admin
            .get("/admin")
            .await
            .body
            .contains("Disabled by an administrator")
    );
    assert!(member.account().await.is_none());
    app.assert_error("ping", &key, 44).await;
    assert_eq!(
        p.json(
            Method::PUT,
            &scim_path,
            Some(user("subject", "member", true)),
            200
        )
        .await["active"],
        true
    );
    app.assert_error("ping", &key, 44).await;
    // Removing the local hold cannot undo the provider's more recent disable.
    p.json(
        Method::PUT,
        &scim_path,
        Some(user("subject", "member", false)),
        200,
    )
    .await;
    assert_eq!(admin.post(&enable).await.status, 303);
    app.assert_error("ping", &key, 44).await;
    p.json(
        Method::PUT,
        &scim_path,
        Some(user("subject", "member", true)),
        200,
    )
    .await;
    assert_eq!(app.json("ping", &key).await["status"], "ok");
    assert!(member.account().await.is_none());
    assert_eq!(admin.post(&disable).await.status, 303);
    assert_eq!(admin.post(&enable).await.status, 303);
    assert_eq!(app.json("ping", &key).await["status"], "ok");
}

#[tokio::test(flavor = "multi_thread")]
async fn first_put_without_active_does_not_turn_a_local_disable_into_a_provider_disable() {
    let p = Provisioner::start(Options::default()).await;
    let mut member = p.setup.sign_in("local-subject", "local", &[]).await;
    let mut admin = p.setup.sign_in("boss-subject", "boss", &[ADMINS]).await;
    let key = format!("apiKey={}", create_key(&mut member, "laptop").await);
    let app = App::new(&p.setup);
    let list = p.json(Method::GET, "/Users", None, 200).await;
    let local = list["Resources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["externalId"] == "local-subject")
        .unwrap();
    let id = local["id"].as_str().unwrap().strip_prefix("u-").unwrap();
    assert_eq!(
        admin
            .post(&format!("/admin/users/{id}/disable"))
            .await
            .status,
        303
    );
    let replaced = p
        .json(
            Method::PUT,
            &resource("Users", local),
            Some(json!({"userName": "local"})),
            200,
        )
        .await;
    assert_eq!(replaced["active"], true);
    app.assert_error("ping", &key, 44).await;
    assert_eq!(
        admin
            .post(&format!("/admin/users/{id}/enable"))
            .await
            .status,
        303
    );
    assert_eq!(app.json("ping", &key).await["status"], "ok");
}

#[tokio::test(flavor = "multi_thread")]
async fn admins_can_restore_users_once_scim_is_off() {
    let p = Provisioner::start(Options::default()).await;
    let mut admin = p.setup.sign_in("boss-subject", "boss", &[ADMINS]).await;
    let mut ids = Vec::new();
    let mut keys = Vec::new();
    for name in ["disabled", "deleted"] {
        let created = p
            .json(Method::POST, "/Users", Some(user(name, name, true)), 201)
            .await;
        let mut browser = p.setup.sign_in(name, name, &[]).await;
        keys.push(format!(
            "apiKey={}",
            create_key(&mut browser, "phone").await
        ));
        let path = resource("Users", &created);
        if name == "disabled" {
            p.json(Method::PUT, &path, Some(user(name, name, false)), 200)
                .await;
        } else {
            p.delete(&path).await;
        }
        let id = created["id"].as_str().unwrap();
        ids.push(id.strip_prefix("u-").unwrap().to_owned());
    }
    let enable = |id: &str| format!("/admin/users/{id}/enable");
    // While SCIM is on, only the provider can undo what it did.
    let page = admin.get("/admin").await.body;
    assert!(!page.contains(&enable(&ids[0])));
    assert!(!page.contains("Deleted by the provider"));
    assert_eq!(admin.post(&enable(&ids[0])).await.status, 303);
    assert_eq!(admin.post(&enable(&ids[1])).await.status, 404);
    App::new(&p.setup).assert_error("ping", &keys[0], 44).await;

    let setup = p.setup.restart_without_scim();
    let app = App::new(&setup);
    let mut admin = setup.sign_in("boss-subject", "boss", &[ADMINS]).await;
    // Turning SCIM off alone lets nobody back in.
    app.assert_error("ping", &keys[0], 44).await;
    let page = admin.get("/admin").await.body;
    assert!(page.contains("Deleted by the provider"));
    for id in &ids {
        assert!(page.contains(&enable(id)));
        assert_eq!(admin.post(&enable(id)).await.status, 303);
    }
    let page = admin.get("/admin").await.body;
    assert!(!page.contains("Deleted by the provider"));
    assert_eq!(app.json("ping", &keys[0]).await["status"], "ok");
    // A deletion revoked the keys for good, but the user can sign in again.
    app.assert_error("ping", &keys[1], 44).await;
    setup.sign_in("deleted", "deleted", &[]).await;

    // An administrator can still disable and enable them.
    let disable = format!("/admin/users/{}/disable", ids[0]);
    assert_eq!(admin.post(&disable).await.status, 303);
    app.assert_error("ping", &keys[0], 44).await;
    assert_eq!(admin.post(&enable(&ids[0])).await.status, 303);
    assert_eq!(app.json("ping", &keys[0]).await["status"], "ok");
}

#[tokio::test(flavor = "multi_thread")]
async fn display_names_come_from_scim_while_it_is_on() {
    let p = Provisioner::start(Options::default()).await;
    p.json(Method::POST, "/Users", Some(user("sub", "ann", true)), 201)
        .await;
    let mut ann = p.setup.sign_in("sub", "ann", &[]).await;
    assert!(ann.account().await.unwrap().contains("ann Fixture"));
    // Without a SCIM profile, the name still comes from the sign-in.
    p.setup.sign_in("local", "old", &[]).await;
    let mut local = p.setup.sign_in("local", "newer", &[]).await;
    assert!(local.account().await.unwrap().contains("newer"));

    let setup = p.setup.restart_without_scim();
    let mut ann = setup.sign_in("sub", "ann", &[]).await;
    assert!(!ann.account().await.unwrap().contains("ann Fixture"));
}
