//! Internet radio stations, through the API and on the administrator page.

use std::io::ErrorKind;
use std::net::TcpListener;

use reqwest::StatusCode;
use serde_json::{Value, json};

use crate::api::{App, create_key};
use crate::harness::Browser;
use crate::sign_in::{ADMINS, Setup};

struct Radio {
    setup: Setup,
    app: App,
    admin: Browser,
    user: Browser,
    admin_key: String,
    user_key: String,
}

impl Radio {
    async fn start() -> Self {
        let setup = Setup::new().await;
        let mut admin = setup.sign_in("1", "boss", &[ADMINS]).await;
        let mut user = setup.sign_in("2", "ann", &[]).await;
        let admin_key = format!("apiKey={}", create_key(&mut admin, "phone").await);
        let user_key = format!("apiKey={}", create_key(&mut user, "phone").await);
        let app = App::new(&setup);
        Self {
            setup,
            app,
            admin,
            user,
            admin_key,
            user_key,
        }
    }

    async fn change(&self, method: &str, query: &str) {
        let query = format!("{}&{query}", self.admin_key);
        let answer = self.app.json(method, &query).await;
        assert_eq!(answer["status"], "ok", "{method}: {answer}");
    }

    async fn refused(&self, key: &str, method: &str, query: &str, code: i64) {
        let query = format!("{key}&{query}");
        self.app.assert_error(method, &query, code).await;
    }

    /// What an ordinary user sees.
    async fn stations(&self) -> Value {
        let answer = self
            .app
            .json("getInternetRadioStations", &self.user_key)
            .await;
        answer["internetRadioStations"]["internetRadioStation"].clone()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn everyone_lists_stations_and_only_admins_change_them() {
    let r = Radio::start().await;
    assert_eq!(r.stations().await, json!([]));

    let created = "name=Rock%20%26%20Roll&streamUrl=http://a.example/live?x=1%26y=2\
                   &homepageUrl=https://a.example/";
    r.change("createInternetRadioStation", created).await;
    r.change(
        "createInternetRadioStation",
        "name=jazz&streamUrl=https://b.example/jazz",
    )
    .await;
    let jazz = json!({"id": "ir-2", "name": "jazz", "streamUrl": "https://b.example/jazz"});
    let mut rock = json!({"id": "ir-1", "name": "Rock & Roll",
        "streamUrl": "http://a.example/live?x=1&y=2", "homePageUrl": "https://a.example/"});
    assert_eq!(r.stations().await, json!([jazz, rock]));
    let xml = r.app.get("getInternetRadioStations", &r.user_key).await;
    assert!(
        xml.body.contains(
            r#"<internetRadioStation id="ir-2" name="jazz" streamUrl="https://b.example/jazz"/>"#
        ),
        "{}",
        xml.body
    );

    for (method, query) in [
        (
            "createInternetRadioStation",
            "name=x&streamUrl=http://x.example",
        ),
        (
            "updateInternetRadioStation",
            "id=ir-1&name=x&streamUrl=http://x.example",
        ),
        ("deleteInternetRadioStation", "id=ir-1"),
        // Not even what is wrong with the request is said.
        ("createInternetRadioStation", ""),
        ("deleteInternetRadioStation", "id=ir-99"),
    ] {
        r.refused(&r.user_key, method, query, 50).await;
    }
    assert_eq!(r.stations().await, json!([jazz, rock]));

    // Without a homepage in the request it stays, and an empty one removes it.
    let update = "id=ir-1&name=Rock%20%26%20Roll&streamUrl=http://a.example/new";
    r.change("updateInternetRadioStation", update).await;
    rock["streamUrl"] = json!("http://a.example/new");
    assert_eq!(r.stations().await, json!([jazz, rock]));
    r.change(
        "updateInternetRadioStation",
        &format!("{update}&homepageUrl="),
    )
    .await;
    rock.as_object_mut().unwrap().remove("homePageUrl");
    assert_eq!(r.stations().await, json!([jazz, rock]));

    // The ID of a deleted station is not used again.
    r.change("deleteInternetRadioStation", "id=ir-2").await;
    r.change(
        "createInternetRadioStation",
        "name=New&streamUrl=http://c.example/",
    )
    .await;
    let stations = r.stations().await;
    assert_eq!(stations[0]["id"], "ir-3");
    assert_eq!(stations[1], rock);
}

#[tokio::test(flavor = "multi_thread")]
async fn wrong_stations_are_refused() {
    let r = Radio::start().await;
    let create = "createInternetRadioStation";
    let update = "updateInternetRadioStation";
    for (method, query, code) in [
        (create, "streamUrl=http://a.example", 10),
        (create, "name=x", 10),
        (create, "name=x&streamUrl=radio", 0),
        (create, "name=x&streamUrl=file:///etc/passwd", 0),
        (create, "name=x&streamUrl=ftp://a.example", 0),
        (
            create,
            "name=x&streamUrl=http://a.example&homepageUrl=javascript:alert(1)",
            0,
        ),
        (create, "name=%20&streamUrl=http://a.example", 0),
        (update, "name=x&streamUrl=http://a.example", 10),
        (update, "id=ir-1&name=x&streamUrl=http://a.example", 70),
        (update, "id=1&name=x&streamUrl=http://a.example", 70),
        ("deleteInternetRadioStation", "", 10),
        ("deleteInternetRadioStation", "id=ir-1", 70),
    ] {
        r.refused(&r.admin_key, method, query, code).await;
    }
    assert_eq!(r.stations().await, json!([]));
}

#[tokio::test(flavor = "multi_thread")]
async fn admins_manage_stations_on_their_page() {
    let mut r = Radio::start().await;
    let form = "name=%3Cb%3EJazz&stream_url=http://a.example/live&homepage_url=";
    let page = r.admin.submit("/admin/radio", form).await;
    assert_eq!(page.status, StatusCode::SEE_OTHER, "{}", page.body);
    assert_eq!(page.location.as_deref(), Some("/admin"));
    let page = r.admin.get("/admin").await;
    assert!(
        page.body.contains(r#"value="&#60;b&#62;Jazz""#),
        "{}",
        page.body
    );
    assert!(page.body.contains("/admin/radio/1/delete"));
    assert_eq!(r.stations().await[0]["name"], "<b>Jazz");

    let form = "name=Jazz&stream_url=http://a.example/2&homepage_url=http://a.example/";
    assert_eq!(r.user.submit("/admin/radio", form).await.status, 403);
    assert_eq!(r.user.submit("/admin/radio/1", form).await.status, 403);
    assert_eq!(r.user.post("/admin/radio/1/delete").await.status, 403);
    let page = r
        .admin
        .send_form(
            reqwest::Method::POST,
            "/admin/radio",
            Some("https://evil.example"),
            Some(form),
        )
        .await;
    assert_eq!(page.status, 403);

    let page = r.admin.submit("/admin/radio/1", form).await;
    assert_eq!(page.status, StatusCode::SEE_OTHER, "{}", page.body);
    let expected = json!([{"id": "ir-1", "name": "Jazz", "streamUrl": "http://a.example/2",
        "homePageUrl": "http://a.example/"}]);
    assert_eq!(r.stations().await, expected);

    let bad = "name=Jazz&stream_url=javascript:alert(1)&homepage_url=";
    for path in ["/admin/radio", "/admin/radio/1"] {
        let page = r.admin.submit(path, bad).await;
        assert_eq!(page.status, 400);
        assert!(
            page.body.contains("stream address must be"),
            "{}",
            page.body
        );
    }
    assert_eq!(r.admin.submit("/admin/radio/9", form).await.status, 404);
    assert_eq!(r.stations().await, expected);

    // The button sends the fields of its form along.
    let page = r.admin.submit("/admin/radio/1/delete", form).await;
    assert_eq!(page.status, StatusCode::SEE_OTHER);
    assert_eq!(r.stations().await, json!([]));
    assert_eq!(r.admin.post("/admin/radio/1/delete").await.status, 404);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_server_never_opens_a_station() {
    let mut r = Radio::start().await;
    let station = TcpListener::bind("127.0.0.1:0").unwrap();
    station.set_nonblocking(true).unwrap();
    let url = format!("http://{}/", station.local_addr().unwrap());
    let fields = format!("name=Local&streamUrl={url}live&homepageUrl={url}");
    r.change("createInternetRadioStation", &fields).await;
    r.change("updateInternetRadioStation", &format!("id=ir-1&{fields}"))
        .await;
    r.stations().await;
    let form = format!("name=Local&stream_url={url}live&homepage_url={url}");
    r.admin.submit("/admin/radio", &form).await;
    assert_eq!(r.admin.get("/admin").await.status, 200);
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let connection = station.accept();
    assert_eq!(connection.unwrap_err().kind(), ErrorKind::WouldBlock);
    assert_eq!(r.setup.server.count("radio_stations"), 2);
}
