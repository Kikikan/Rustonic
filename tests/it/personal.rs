use std::fs;

use serde_json::{Value, json};

use crate::api::{App, create_key};
use crate::library::{wait_for, write_mp3};
use crate::sign_in::{ADMINS, Setup};

struct Library {
    setup: Setup,
    app: App,
    alice: String,
    bob: String,
    first: String,
    second: String,
    album: String,
    artist: String,
}

impl Library {
    async fn start() -> Self {
        let setup = Setup::with(Default::default(), &[("RUSTONIC_SCAN__WATCH", "false")]).await;
        let mut alice = setup.sign_in("1", "alice", &[]).await;
        let mut bob = setup.sign_in("2", "bob", &[ADMINS]).await;
        let alice = format!("apiKey={}", create_key(&mut alice, "phone").await);
        let bob = format!("apiKey={}", create_key(&mut bob, "desktop").await);
        let app = App::new(&setup);
        for (file, title) in [("first.mp3", "First"), ("second.mp3", "Second")] {
            write_mp3(&setup.server.music_dir().join(file), title);
        }
        wait_for(&app, &bob, |status| status["scanning"] == false).await;
        app.json("startScan", &bob).await;
        wait_for(&app, &bob, |status| {
            status["scanning"] == false && status["count"] == 2
        })
        .await;
        let result = app.json("search3", &format!("{alice}&query=")).await;
        let catalogue = &result["searchResult3"];
        Self {
            setup,
            app,
            alice,
            bob,
            first: catalogue["song"][0]["id"].as_str().unwrap().to_owned(),
            second: catalogue["song"][1]["id"].as_str().unwrap().to_owned(),
            album: catalogue["album"][0]["id"].as_str().unwrap().to_owned(),
            artist: catalogue["artist"][0]["id"].as_str().unwrap().to_owned(),
        }
    }

    async fn call(&self, user: &str, method: &str, query: &str) -> Value {
        let answer = self.app.json(method, &format!("{user}&{query}")).await;
        assert_eq!(answer["status"], "ok", "{method}: {answer}");
        answer
    }

    async fn error(&self, user: &str, method: &str, query: &str, code: i64) {
        self.app
            .assert_error(method, &format!("{user}&{query}"), code)
            .await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn annotations_and_play_counts_only_follow_the_authenticated_user() {
    let l = Library::start().await;
    let Library {
        alice,
        bob,
        first,
        second,
        album,
        artist,
        ..
    } = &l;
    l.call(
        alice,
        "star",
        &format!("id={first}&albumId={album}&artistId={artist}"),
    )
    .await;
    for (method, child) in [("getStarred", "starred"), ("getStarred2", "starred2")] {
        let starred = l.call(alice, method, "musicFolderId=1").await;
        let other = l.call(bob, method, "username=alice").await;
        assert_eq!(other[child], json!({"artist":[],"album":[],"song":[]}));
        for (section, id) in [("artist", artist), ("album", album), ("song", first)] {
            assert_eq!(starred[child][section][0]["id"], *id);
            assert!(starred[child][section][0]["starred"].is_string());
        }
    }
    l.error(alice, "star", &format!("id={second}&id=tr-9999"), 70)
        .await;
    l.call(
        bob,
        "unstar",
        &format!("id={first}&albumId={album}&artistId={artist}"),
    )
    .await;
    assert_eq!(
        l.call(alice, "getStarred2", "").await["starred2"]["song"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    l.call(alice, "setRating", &format!("id={first}&rating=5"))
        .await;
    l.call(alice, "setRating", &format!("id={album}&rating=4"))
        .await;
    l.call(
        bob,
        "setRating",
        &format!("id={first}&rating=2&username=alice"),
    )
    .await;
    l.error(alice, "setRating", &format!("id={first}&rating=6"), 0)
        .await;
    l.call(alice, "scrobble", &format!("id={second}&submission=false"))
        .await;
    assert_eq!(
        l.call(alice, "getNowPlaying", "").await["nowPlaying"]["entry"][0]["id"],
        *second
    );
    assert_eq!(
        l.call(bob, "getNowPlaying", "username=alice").await["nowPlaying"]["entry"],
        json!([])
    );
    l.call(alice, "scrobble", &format!("id={first}&id={first}&id={second}&time=1700000000000&time=1600000000000&time=1500000000000")).await;
    l.error(alice, "scrobble", &format!("id={first}&id=tr-9999"), 70)
        .await;
    let song = l.call(alice, "getSong", &format!("id={first}")).await;
    assert_eq!(song["song"]["playCount"], 2);
    assert_eq!(song["song"]["played"], "2023-11-14T22:13:20Z");
    assert_eq!(song["song"]["userRating"], 5);
    let other = l.call(bob, "getSong", &format!("id={first}")).await;
    assert_eq!(other["song"]["userRating"], 2);
    for field in ["starred", "playCount", "played", "averageRating"] {
        assert!(other["song"][field].is_null(), "{field}: {other}");
    }
    let album_answer = l.call(alice, "getAlbum", &format!("id={album}")).await;
    assert_eq!(album_answer["album"]["playCount"], 3);
    assert_eq!(album_answer["album"]["userRating"], 4);
    for kind in ["frequent", "recent", "highest", "starred"] {
        assert_eq!(
            l.call(alice, "getAlbumList2", &format!("type={kind}"))
                .await["albumList2"]["album"][0]["id"],
            *album
        );
        assert_eq!(
            l.call(bob, "getAlbumList", &format!("type={kind}")).await["albumList"]["album"],
            json!([])
        );
    }
    for query in [
        format!("id={artist}&artist=wrong&count=1"),
        "artist=ann&count=1".to_owned(),
    ] {
        assert_eq!(
            l.call(alice, "getTopSongs", &query).await["topSongs"]["song"][0]["id"],
            *first
        );
        assert_eq!(
            l.call(bob, "getTopSongs", &query).await["topSongs"]["song"],
            json!([])
        );
    }
    l.call(
        alice,
        "unstar",
        &format!("id={first}&albumId={album}&artistId={artist}"),
    )
    .await;
    l.call(alice, "setRating", &format!("id={first}&rating=0"))
        .await;
    let song = l.call(alice, "search3", "query=first").await;
    assert!(song["searchResult3"]["song"][0]["starred"].is_null());
    assert!(song["searchResult3"]["song"][0]["userRating"].is_null());
}

#[tokio::test(flavor = "multi_thread")]
async fn playback_reports_estimate_position_and_count_once_on_stop() {
    let l = Library::start().await;
    let Library {
        alice, bob, first, ..
    } = &l;
    let report = format!("mediaId={first}&mediaType=song");
    l.call(
        alice,
        "reportPlayback",
        &format!("{report}&positionMs=200&state=starting&playbackRate=1.5"),
    )
    .await;
    let playing = l.call(alice, "getNowPlaying", "").await;
    let entry = &playing["nowPlaying"]["entry"][0];
    assert_eq!(entry["positionMs"], 200);
    assert_eq!(entry["playbackRate"], 1.5);
    assert_eq!(entry["state"], "starting");
    assert_eq!(
        l.call(bob, "getNowPlaying", "").await["nowPlaying"]["entry"],
        json!([])
    );
    l.call(
        bob,
        "reportPlayback",
        &format!("{report}&positionMs=0&state=playing&ignoreScrobble=true"),
    )
    .await;
    l.setup
        .server
        .database()
        .execute(
            "UPDATE now_playing SET updated_ms = updated_ms - 700
         WHERE user_id = (SELECT id FROM users WHERE username = 'bob')",
            [],
        )
        .unwrap();
    assert_eq!(
        l.call(alice, "getNowPlaying", "").await["nowPlaying"]["entry"][0]["state"],
        "starting"
    );
    l.call(
        bob,
        "reportPlayback",
        &format!("{report}&positionMs=900&state=stopped"),
    )
    .await;
    l.call(
        alice,
        "reportPlayback",
        &format!("{report}&positionMs=0&state=playing"),
    )
    .await;
    l.setup
        .server
        .database()
        .execute("UPDATE now_playing SET updated_ms = updated_ms - 700", [])
        .unwrap();
    assert!(
        l.call(alice, "getNowPlaying", "").await["nowPlaying"]["entry"][0]["positionMs"]
            .as_i64()
            .unwrap()
            >= 700
    );
    assert!(l.call(alice, "getSong", &format!("id={first}")).await["song"]["playCount"].is_null());
    for _ in 0..2 {
        l.call(
            alice,
            "reportPlayback",
            &format!("{report}&positionMs=900&state=stopped"),
        )
        .await;
    }
    assert_eq!(
        l.call(alice, "getNowPlaying", "").await["nowPlaying"]["entry"],
        json!([])
    );
    assert_eq!(
        l.call(alice, "getSong", &format!("id={first}")).await["song"]["playCount"],
        1
    );
    assert!(l.call(bob, "getSong", &format!("id={first}")).await["song"]["playCount"].is_null());

    l.call(
        alice,
        "reportPlayback",
        &format!("{report}&positionMs=0&state=playing"),
    )
    .await;
    l.setup
        .server
        .database()
        .execute(
            "UPDATE now_playing SET updated_ms = updated_ms - 1900000",
            [],
        )
        .unwrap();
    for state in ["playing", "playing", "stopped"] {
        l.call(
            alice,
            "reportPlayback",
            &format!("{report}&positionMs=900&state={state}"),
        )
        .await;
    }
    assert_eq!(
        l.call(alice, "getNowPlaying", "").await["nowPlaying"]["entry"],
        json!([])
    );
    assert_eq!(
        l.call(alice, "getSong", &format!("id={first}")).await["song"]["playCount"],
        1
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn playlists_keep_post_order_and_duplicates_and_only_the_owner_can_edit() {
    let l = Library::start().await;
    let Library {
        alice,
        bob,
        first,
        second,
        ..
    } = &l;
    let wanted = [first, second, second, first];
    let mut form = String::from("name=Road+trip");
    let ordered: Vec<_> = wanted.into_iter().cycle().take(6_600).collect();
    for song in &ordered {
        form.push_str("&songId=");
        form.push_str(song);
    }
    assert!(form.len() > 64 * 1024);
    let response = l
        .app
        .post("createPlaylist.view", &format!("{alice}&f=json"), &form)
        .await
        .json();
    crate::schema::check("createPlaylist", &json!({"subsonic-response": response}));
    let playlist = &response["playlist"];
    let id = playlist["id"].as_str().unwrap();
    assert_eq!(playlist["public"], false);
    assert_eq!(playlist["songCount"], ordered.len());
    assert_eq!(
        playlist["entry"]
            .as_array()
            .unwrap()
            .iter()
            .map(|song| song["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ordered
    );
    assert_eq!(
        l.call(bob, "getPlaylists", "username=alice").await["playlists"]["playlist"],
        json!([])
    );
    l.error(bob, "getPlaylist", &format!("id={id}"), 70).await;
    l.error(bob, "deletePlaylist", &format!("id={id}"), 70)
        .await;
    l.call(
        alice,
        "updatePlaylist",
        &format!("playlistId={id}&public=true&comment=Read+me"),
    )
    .await;
    assert_eq!(
        l.call(bob, "getPlaylists", "username=alice").await["playlists"]["playlist"][0]["id"],
        id
    );
    let public = l.call(bob, "getPlaylist", &format!("id={id}")).await;
    assert_eq!(public["playlist"]["readonly"], true);
    assert_eq!(public["playlist"]["comment"], "Read me");
    l.error(
        bob,
        "createPlaylist",
        &format!("playlistId={id}&songId={first}"),
        50,
    )
    .await;
    l.error(
        bob,
        "updatePlaylist",
        &format!("playlistId={id}&public=false"),
        50,
    )
    .await;
    l.error(bob, "deletePlaylist", &format!("id={id}"), 50)
        .await;
    l.call(
        alice,
        "createPlaylist",
        &format!("playlistId={id}&songId={first}&songId={second}&songId={second}"),
    )
    .await;
    l.call(
        alice,
        "updatePlaylist",
        &format!("playlistId={id}&songIndexToRemove=1&songIndexToRemove=0&songIdToAdd={first}"),
    )
    .await;
    l.error(
        alice,
        "updatePlaylist",
        &format!("playlistId={id}&name=Wrong&songIndexToRemove=3"),
        0,
    )
    .await;
    let response = l.call(alice, "getPlaylist", &format!("id={id}")).await;
    assert_eq!(response["playlist"]["name"], "Road trip");
    assert_eq!(response["playlist"]["entry"][0]["id"], *second);
    assert_eq!(response["playlist"]["entry"][1]["id"], *first);
    l.call(alice, "deletePlaylist", &format!("id={id}")).await;
    l.error(bob, "getPlaylist", &format!("id={id}"), 70).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn queue_formats_and_bookmarks_are_private_and_handle_missing_tracks() {
    let l = Library::start().await;
    let Library {
        alice,
        bob,
        first,
        second,
        ..
    } = &l;
    let ids = format!("id={first}&id={second}&id={first}");
    l.call(
        alice,
        "savePlayQueueByIndex",
        &format!("{ids}&currentIndex=2&position=600"),
    )
    .await;
    l.error(
        alice,
        "savePlayQueueByIndex",
        &format!("{ids}&currentIndex=-1"),
        10,
    )
    .await;
    l.error(
        alice,
        "savePlayQueueByIndex",
        &format!("{ids}&currentIndex=3"),
        10,
    )
    .await;
    l.error(alice, "savePlayQueueByIndex", "currentIndex=0", 10)
        .await;
    l.call(
        bob,
        "savePlayQueue",
        &format!("id={second}&current={second}&username=alice"),
    )
    .await;
    let legacy = l.call(alice, "getPlayQueue", "").await;
    assert_eq!(legacy["playQueue"]["current"], *first);
    assert_eq!(legacy["playQueue"]["position"], 600);
    let indexed = l.call(alice, "getPlayQueueByIndex", "").await;
    assert_eq!(indexed["playQueueByIndex"]["currentIndex"], 2);
    assert_eq!(indexed["playQueueByIndex"]["entry"][2]["id"], *first);
    assert_eq!(
        l.call(bob, "getPlayQueueByIndex", "username=alice").await["playQueueByIndex"]["entry"][0]
            ["id"],
        *second
    );
    l.call(
        alice,
        "createBookmark",
        &format!("id={first}&position=83&comment=chapter"),
    )
    .await;
    l.call(
        bob,
        "createBookmark",
        &format!("id={first}&position=42&username=alice"),
    )
    .await;
    l.call(bob, "deleteBookmark", &format!("id={first}&username=alice"))
        .await;
    assert_eq!(
        l.call(bob, "getBookmarks", "username=alice").await["bookmarks"]["bookmark"],
        json!([])
    );
    let bookmarks = l.call(alice, "getBookmarks", "").await;
    assert_eq!(bookmarks["bookmarks"]["bookmark"][0]["entry"]["id"], *first);
    assert_eq!(bookmarks["bookmarks"]["bookmark"][0]["position"], 83);
    // Hide the track without purging its references.
    fs::remove_file(l.setup.server.music_dir().join("first.mp3")).unwrap();
    l.call(bob, "startScan", "").await;
    wait_for(&l.app, bob, |status| {
        status["scanning"] == false && status["count"] == 1
    })
    .await;
    assert_eq!(
        l.call(alice, "getBookmarks", "").await["bookmarks"]["bookmark"],
        json!([])
    );
    let remaining = l.call(alice, "getPlayQueueByIndex", "").await;
    assert_eq!(remaining["playQueueByIndex"]["currentIndex"], 0);
    assert_eq!(remaining["playQueueByIndex"]["position"], 0);
    assert_eq!(remaining["playQueueByIndex"]["entry"][0]["id"], *second);
    l.call(alice, "savePlayQueueByIndex", "").await;
    assert_eq!(
        l.call(alice, "getPlayQueue", "").await["playQueue"]["entry"],
        json!([])
    );
    assert_eq!(
        l.call(bob, "getPlayQueue", "").await["playQueue"]["current"],
        *second
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn moving_and_retagging_keep_personal_data_until_the_track_is_purged() {
    let l = Library::start().await;
    let Library {
        alice, bob, first, ..
    } = &l;
    let folder = l.setup.server.music_dir();
    let relocated = folder.join("moved.mp3");
    l.call(alice, "star", &format!("id={first}")).await;
    let created = l
        .call(
            alice,
            "createPlaylist",
            &format!("name=Moved&songId={first}"),
        )
        .await;
    let playlist = created["playlist"]["id"].as_str().unwrap();

    fs::rename(folder.join("first.mp3"), &relocated).unwrap();
    l.call(bob, "startScan", "").await;
    wait_for(&l.app, bob, |status| {
        status["scanning"] == false && status["count"] == 2
    })
    .await;
    let moved = l.call(alice, "getSong", &format!("id={first}")).await;
    assert_eq!(moved["song"]["path"], "moved.mp3");
    assert!(moved["song"]["starred"].is_string());

    write_mp3(&relocated, "Retagged");
    l.call(bob, "startScan", "").await;
    wait_for(&l.app, bob, |status| {
        status["scanning"] == false && status["count"] == 2
    })
    .await;
    let retagged = l
        .call(alice, "getPlaylist", &format!("id={playlist}"))
        .await;
    assert_eq!(retagged["playlist"]["entry"][0]["id"], *first);
    assert_eq!(retagged["playlist"]["entry"][0]["title"], "Retagged");
    assert!(retagged["playlist"]["entry"][0]["starred"].is_string());

    fs::remove_file(relocated).unwrap();
    l.call(bob, "startScan", "").await;
    wait_for(&l.app, bob, |status| {
        status["scanning"] == false && status["count"] == 1
    })
    .await;
    assert_eq!(l.setup.server.count("annotations"), 1);
    assert_eq!(l.setup.server.count("playlist_tracks"), 1);
    l.setup
        .server
        .database()
        .execute(
            "UPDATE tracks SET missing_since = 1 WHERE missing_since IS NOT NULL",
            [],
        )
        .unwrap();
    l.call(bob, "startScan", "").await;
    wait_for(&l.app, bob, |status| {
        status["scanning"] == false && status["count"] == 1
    })
    .await;
    assert_eq!(l.setup.server.count("annotations"), 0);
    assert_eq!(l.setup.server.count("playlist_tracks"), 0);
}
