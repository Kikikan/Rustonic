//! Music folders that only some groups may use.

use std::fs;

use serde_json::{Value, json};

use crate::api::{Answer, App, create_key};
use crate::browse::{write_jpeg, write_mp3};
use crate::harness::{Browser, PUBLIC_URL};
use crate::library::wait_for;
use crate::sign_in::{ADMINS, Setup};

const FAMILY: &str = "family";
const ENV: [(&str, &str); 2] = [
    ("RUSTONIC_SCAN__WATCH", "false"),
    ("RUSTONIC_SHARES__ACCESS", "public"),
];

/// `Music` is open to all, and `Family` to one group. Everything that only `Family` has is called
/// "Hidden". The album Span has a song in each.
struct Library {
    setup: Setup,
    app: App,
    /// An administrator who is not in the group.
    boss: String,
    /// In the group.
    fay: String,
    /// Not in the group.
    ann: String,
}

pub async fn key_of(setup: &Setup, subject: &str, name: &str, groups: &[&str]) -> String {
    let mut browser = setup.sign_in(subject, name, groups).await;
    format!("apiKey={}", create_key(&mut browser, "phone").await)
}

/// Adds a second folder, with this line in its configuration from the next start on.
pub fn restrict(setup: &Setup, groups: &str) {
    let dir = setup.server.dir();
    let family = dir.path().join("family");
    fs::create_dir_all(&family).unwrap();
    let config = format!(
        "\n[[music_folder]]\nname = \"Family\"\npath = '{}'\n{groups}\n",
        family.display()
    );
    fs::write(dir.path().join("folders.toml"), config).unwrap();
}

impl Library {
    async fn start() -> Self {
        let setup = Setup::with(Default::default(), &ENV).await;
        restrict(&setup, r#"groups = ["other", "family"]"#);
        let setup = setup.restart(&ENV);
        let song = |file: &str, [title, artist, album, genre, track]: [&str; 5]| {
            let tags = [
                ("title", title),
                ("artist", artist),
                ("album", album),
                ("genre", genre),
                ("track", track),
            ];
            write_mp3(&setup.server.dir().path().join(file), &tags);
        };
        song("music/a/1.mp3", ["Open", "Ann", "Plain", "Rock", "1"]);
        song("music/s/1.mp3", ["Span one", "Sam", "Span", "Rock", "1"]);
        song(
            "family/Hidden dir/1.mp3",
            [
                "Hidden song",
                "Hidden artist",
                "Hidden album",
                "Hidden genre",
                "1",
            ],
        );
        song(
            "family/Hidden span/2.mp3",
            ["Hidden two", "Sam", "Span", "Hidden genre", "2"],
        );
        let family = setup.server.dir().path().join("family");
        write_jpeg(&family.join("Hidden dir/cover.jpg"), 60, 60);
        write_jpeg(&family.join("Hidden span/cover.jpg"), 80, 80);
        fs::write(family.join("Hidden dir/1.lrc"), "[00:00.10]Hidden words").unwrap();

        let boss = key_of(&setup, "1", "boss", &[ADMINS]).await;
        let fay = key_of(&setup, "2", "fay", &[FAMILY]).await;
        let ann = key_of(&setup, "3", "ann", &["unknown"]).await;
        let app = App::new(&setup);
        wait_for(&app, &boss, |status| status["scanning"] == false).await;
        app.json("startScan", &boss).await;
        wait_for(&app, &boss, |status| {
            status["scanning"] == false && status["count"] == 4
        })
        .await;
        Self {
            setup,
            app,
            boss,
            fay,
            ann,
        }
    }

    async fn call(&self, key: &str, method: &str, query: &str) -> Value {
        let answer = self.app.json(method, &format!("{key}&{query}")).await;
        assert_eq!(answer["status"], "ok", "{method}?{query}: {answer}");
        answer
    }

    /// The ID of the first thing that a search finds.
    async fn find(&self, kind: &str, name: &str) -> String {
        let found = self
            .call(&self.boss, "search3", &format!("query={name}"))
            .await;
        text(&found["searchResult3"][kind][0]["id"])
    }

    /// Any answer, also from methods that do not send JSON.
    async fn raw(&self, key: &str, method: &str, query: &str) -> Answer {
        let query = format!("{key}&{query}&f=json");
        if method == "getTranscodeDecision" {
            let url = format!("http://{}/rest/{method}?{query}", self.app.address);
            let request = self.app.http.post(url).body(
                json!({
                    "directPlayProfiles":
                        [{"containers": ["mp3"], "audioCodecs": ["mp3"], "protocols": ["http"]}],
                })
                .to_string(),
            );
            return self.app.send(request).await;
        }
        self.app.get(method, &query).await
    }

    async fn titles(&self, key: &str, method: &str, query: &str, list: [&str; 2]) -> Vec<String> {
        let answer = self.call(key, method, query).await;
        let songs = answer[list[0]][list[1]].as_array().unwrap();
        songs.iter().map(|song| text(&song["title"])).collect()
    }

    /// Signs `ann` in again, with these groups.
    async fn ann_joins(&self, groups: &[&str]) -> Browser {
        self.setup.sign_in("3", "ann", groups).await
    }

    async fn visit(&self, path: &str) -> Answer {
        let url = format!("http://{}{path}", self.app.address);
        self.app.send(self.app.http.get(url)).await
    }
}

fn text(value: &Value) -> String {
    value
        .as_str()
        .unwrap_or_else(|| panic!("no text: {value}"))
        .to_owned()
}

fn is_not_found(answer: &Answer) -> bool {
    answer.status == 404
        || answer.body.contains(r#""code":70"#)
        || answer.body.contains(r#"<error code="70""#)
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_shows_a_folder_that_the_user_may_not_use() {
    let l = Library::start().await;
    let song = l.find("song", "Hidden%20song").await;
    let span_song = l.find("song", "Hidden%20two").await;
    let album = l.find("album", "Hidden%20album").await;
    let artist = l.find("artist", "Hidden%20artist").await;
    let open = l.find("song", "Open").await;
    let span = l.find("album", "Span").await;
    let sam = l.find("artist", "Sam").await;
    let details = l.call(&l.boss, "getSong", &format!("id={song}")).await;
    let (directory, cover) = (
        text(&details["song"]["parent"]),
        text(&details["song"]["coverArt"]),
    );
    let span_cover = l.call(&l.boss, "getAlbum", &format!("id={span}")).await;
    let span_cover = text(&span_cover["album"]["coverArt"]);
    let top = l
        .call(&l.boss, "getMusicDirectory", &format!("id={directory}"))
        .await;
    let root = text(&top["directory"]["parent"]);
    let hidden_ids = [
        &song,
        &span_song,
        &album,
        &artist,
        &directory,
        &cover,
        &span_cover,
        &root,
    ];

    // What others do with the hidden songs.
    for id in [&song, &open] {
        l.call(&l.fay, "scrobble", &format!("id={id}&c={id}")).await;
    }
    let songs = format!("name=Mixed&songId={song}&songId={open}&songId={span_song}");
    let created = l.call(&l.fay, "createPlaylist", &songs).await;
    let playlist = text(&created["playlist"]["id"]);
    let public = format!("playlistId={playlist}&public=true");
    l.call(&l.fay, "updatePlaylist", &public).await;

    // Whatever takes an ID says that there is no such thing.
    let media = |id: &str| format!("mediaId={id}&mediaType=song");
    let mut refused = vec![
        ("getAlbum", format!("id={album}")),
        ("getArtist", format!("id={artist}")),
        ("createShare", format!("id={album}")),
        ("createShare", format!("id={open}&id={song}")),
        ("getIndexes", "musicFolderId=2".to_owned()),
        ("getAlbumList2", "type=newest&musicFolderId=2".to_owned()),
        ("search3", "query=&musicFolderId=2".to_owned()),
        ("getStarred2", "musicFolderId=2".to_owned()),
    ];
    for id in hidden_ids {
        refused.push(("getCoverArt", format!("id={id}")));
        refused.push(("getArtistInfo2", format!("id={id}")));
        refused.push(("getAlbumInfo2", format!("id={id}")));
        refused.push(("getMusicDirectory", format!("id={id}")));
    }
    for id in [&song, &album, &artist] {
        refused.push(("star", format!("id={id}")));
        refused.push(("setRating", format!("id={id}&rating=5")));
    }
    for id in [&song, &span_song] {
        for method in [
            "getSong",
            "stream",
            "download",
            "getLyricsBySongId",
            "scrobble",
        ] {
            refused.push((method, format!("id={id}")));
        }
        refused.push(("getTranscodeDecision", media(id)));
        refused.push((
            "getTranscodeStream",
            format!("{}&transcodeParams=mp3-64-44100-1", media(id)),
        ));
        refused.push((
            "reportPlayback",
            format!("{}&positionMs=0&state=starting", media(id)),
        ));
        refused.push(("createBookmark", format!("id={id}&position=1")));
        refused.push(("savePlayQueue", format!("id={id}&current={id}")));
        refused.push(("createPlaylist", format!("name=Mine&songId={id}")));
    }
    for (method, query) in &refused {
        let answer = l.raw(&l.ann, method, query).await;
        assert!(is_not_found(&answer), "{method}?{query}: {}", answer.body);
        // The same call works for others, so the refusal is about the folder.
        let by_id = matches!(*method, "getSong" | "stream" | "download" | "getAlbum");
        if by_id || query.contains("musicFolderId") {
            let answer = l.raw(&l.fay, method, query).await;
            assert!(!is_not_found(&answer), "{method}?{query}: {}", answer.body);
        }
    }

    // Nothing that lists or describes things mentions them.
    let mut lists = vec![
        ("getMusicFolders", String::new()),
        ("getIndexes", String::new()),
        ("getArtists", String::new()),
        ("getGenres", String::new()),
        ("getRandomSongs", "size=500".to_owned()),
        ("getSongsByGenre", "genre=Hidden%20genre".to_owned()),
        ("search", "any=".to_owned()),
        ("search2", "query=".to_owned()),
        ("search3", "query=".to_owned()),
        ("search3", "query=hidden".to_owned()),
        ("getStarred", String::new()),
        ("getStarred2", String::new()),
        ("getNowPlaying", String::new()),
        ("getTopSongs", "artist=Hidden%20artist".to_owned()),
        ("getPlaylists", String::new()),
        ("getPlaylist", format!("id={playlist}")),
        ("getPlayQueue", String::new()),
        ("getBookmarks", String::new()),
        ("getShares", String::new()),
        ("getLyrics", "title=Hidden%20song".to_owned()),
        ("getAlbum", format!("id={span}")),
        ("getArtist", format!("id={sam}")),
        ("getMusicDirectory", format!("id={span}")),
        ("getMusicDirectory", format!("id={sam}")),
        ("getArtistInfo2", format!("id={sam}")),
        ("getAlbumInfo2", format!("id={span}")),
        ("getUser", "username=ann".to_owned()),
    ];
    for kind in [
        "random",
        "newest",
        "alphabeticalByName",
        "alphabeticalByArtist",
        "frequent",
        "recent",
        "highest",
        "starred",
        "byYear&fromYear=0&toYear=3000",
        "byGenre&genre=Hidden%20genre",
    ] {
        lists.push(("getAlbumList", format!("size=500&type={kind}")));
        lists.push(("getAlbumList2", format!("size=500&type={kind}")));
    }
    for (method, query) in &lists {
        let answer = l.call(&l.ann, method, query).await.to_string();
        assert!(!answer.contains("Hidden"), "{method}?{query}: {answer}");
        for id in hidden_ids {
            let quoted = format!("\"{id}\"");
            assert!(!answer.contains(&quoted), "{method}?{query}: {answer}");
        }
    }
    // The checks above would also pass if nothing was shown at all.
    let seen = l
        .titles(&l.ann, "search3", "query=", ["searchResult3", "song"])
        .await;
    assert_eq!(seen, ["Open", "Span one"]);
    let playing = l
        .titles(&l.ann, "getNowPlaying", "", ["nowPlaying", "entry"])
        .await;
    assert_eq!(playing, ["Open"]);

    // Albums and playlists count only what is shown.
    for (key, count, has_cover) in [(&l.ann, 1, false), (&l.fay, 2, true), (&l.boss, 2, true)] {
        let album = l.call(key, "getAlbum", &format!("id={span}")).await["album"].take();
        assert_eq!(album["songCount"], count, "{album}");
        assert_eq!(album["song"].as_array().unwrap().len(), count);
        assert_eq!(album["coverArt"].is_string(), has_cover, "{album}");
        let list = l.call(key, "getPlaylist", &format!("id={playlist}")).await["playlist"].take();
        let shown = if has_cover { 3 } else { 1 };
        assert_eq!(list["songCount"], shown, "{list}");
        assert_eq!(list["entry"].as_array().unwrap().len(), shown);
        let artists = l.call(key, "getArtist", &format!("id={sam}")).await;
        assert_eq!(artists["artist"]["albumCount"], 1);
    }
    // One of these songs is known, so the rest of the request is kept.
    l.call(&l.ann, "scrobble", &format!("id={song}&id={open}"))
        .await;
    let query = format!("id={song}&id={open}&current={open}");
    l.call(&l.ann, "savePlayQueue", &query).await;
    let queue = l
        .titles(&l.ann, "getPlayQueue", "", ["playQueue", "entry"])
        .await;
    assert_eq!(queue, ["Open"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn groups_decide_at_every_sign_in() {
    let l = Library::start().await;
    let folders = |answer: &Value| answer["user"]["folder"].clone();
    for (key, name, expected) in [
        (&l.boss, "boss", json!([1, 2])),
        (&l.fay, "fay", json!([1, 2])),
        (&l.ann, "ann", json!([1])),
    ] {
        let user = l.call(key, "getUser", &format!("username={name}")).await;
        assert_eq!(folders(&user), expected, "{name}");
        let listed = l.call(key, "getMusicFolders", "").await;
        let listed = listed["musicFolders"]["musicFolder"].as_array().unwrap();
        assert_eq!(listed.len(), expected.as_array().unwrap().len(), "{name}");
    }
    let mut boss = l.setup.sign_in("1", "boss", &[ADMINS]).await;
    let page = boss.get("/admin").await.body;
    for shown in [
        "<td>Family</td>\n<td>Administrators and other, family</td>",
        "<td>Music</td>\n<td>Every user</td>",
        "<td>Active</td>\n<td>Music</td>",
        "<td>Active</td>\n<td>Music, Family</td>",
    ] {
        assert!(page.replace('\r', "").contains(shown), "{shown}: {page}");
    }

    // Personal data for hidden songs waits until the user may see them again.
    l.ann_joins(&[FAMILY]).await;
    let song = l.find("song", "Hidden%20song").await;
    let open = l.find("song", "Open").await;
    l.call(&l.ann, "star", &format!("id={song}")).await;
    l.call(&l.ann, "createBookmark", &format!("id={song}&position=1"))
        .await;
    let both = format!("id={song}&id={open}");
    l.call(&l.ann, "savePlayQueue", &format!("{both}&current={song}"))
        .await;
    let share = l.call(&l.ann, "createShare", &both).await;
    let url = text(&share["shares"]["share"][0]["url"]);
    let link = url.strip_prefix(PUBLIC_URL).unwrap();
    let personal = [
        ("getStarred2", ["starred2", "song"], 1, 0),
        ("getPlayQueue", ["playQueue", "entry"], 2, 1),
        ("getBookmarks", ["bookmarks", "bookmark"], 1, 0),
    ];
    for groups in [&[FAMILY] as &[_], &[], &["other"]] {
        l.ann_joins(groups).await;
        let may_see = !groups.is_empty();
        for (method, [outer, inner], all, some) in personal {
            let answer = l.call(&l.ann, method, "").await;
            let count = answer[outer][inner].as_array().unwrap().len();
            let expected = if may_see { all } else { some };
            assert_eq!(count, expected, "{method} {groups:?}: {answer}");
        }
        // The visitor of a link sees what its owner may see.
        let page = l.visit(link).await;
        assert_eq!(page.status, 200);
        assert_eq!(page.body.contains("Hidden"), may_see, "{}", page.body);
        assert!(page.body.contains("Open"));
        for (rest, open) in [("/1", may_see), ("/2", true), ("/cover", may_see)] {
            let status = if open { 200 } else { 404 };
            let answer = l.visit(&format!("{link}{rest}")).await;
            assert_eq!(answer.status, status, "{rest} {groups:?}");
        }
    }

    // Apps that ask for changes since their last visit get the new lists.
    let indexes = l.call(&l.ann, "getIndexes", "").await;
    let modified = indexes["indexes"]["lastModified"].as_i64().unwrap();
    let query = format!("ifModifiedSince={modified}");
    let same = l.call(&l.ann, "getIndexes", &query).await;
    assert_eq!(same["indexes"]["index"], json!([]));
    let database = l.setup.server.database();
    let later = "UPDATE users SET last_login_at = last_login_at + 100 WHERE username = 'ann'";
    database.execute(later, []).unwrap();
    let changed = l.call(&l.ann, "getIndexes", &query).await;
    assert_ne!(changed["indexes"]["index"], json!([]));

    // Someone who is no longer an administrator keeps only what the groups give.
    l.setup.sign_in("1", "boss", &[]).await;
    let user = l.call(&l.boss, "getUser", "username=boss").await;
    assert_eq!(folders(&user), json!([1]));
    // Without a groups claim, only the open folders are left.
    let mut browser = l.setup.browser();
    l.setup
        .sign_in_with(&mut browser, ("2", "fay", &[FAMILY]), |answer| {
            answer.id_token["groups"] = Value::Null;
            answer.userinfo["groups"] = Value::Null;
        })
        .await;
    let user = l.call(&l.fay, "getUser", "username=fay").await;
    assert_eq!(folders(&user), json!([1]));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_configuration_can_change() {
    let l = Library::start().await;
    let count = |answer: Value| {
        let folders = answer["musicFolders"]["musicFolder"].as_array().unwrap();
        folders.len()
    };
    let Library {
        mut setup,
        fay,
        ann,
        ..
    } = l;
    // A group that nobody was asked about at the last sign-in starts to count at the next one.
    for (groups, for_ann, for_fay) in [
        ("", 2, 2),
        (r#"groups = ["unknown"]"#, 1, 1),
        (r#"groups = ["family"]"#, 1, 2),
    ] {
        restrict(&setup, groups);
        setup = setup.restart(&ENV);
        let app = App::new(&setup);
        assert_eq!(count(app.json("getMusicFolders", &ann).await), for_ann);
        assert_eq!(count(app.json("getMusicFolders", &fay).await), for_fay);
    }
    restrict(&setup, r#"groups = ["unknown"]"#);
    let setup = setup.restart(&ENV);
    let app = App::new(&setup);
    setup.sign_in("3", "ann", &["unknown"]).await;
    assert_eq!(count(app.json("getMusicFolders", &ann).await), 2);
}
