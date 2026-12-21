//! Byte ranges and disconnects against the real HTTP server.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use reqwest::header::{
    ACCEPT_RANGES, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, IF_RANGE,
    RANGE,
};
use reqwest::{Client, Response, StatusCode};

use crate::api::{App, create_key};
use crate::library::wait_for;
use crate::sign_in::{ADMINS, Setup};

pub struct Audio {
    pub setup: Setup,
    pub client: Client,
    pub key: String,
    pub id: String,
    pub path: PathBuf,
}

impl Audio {
    async fn scan(source: &str) -> Self {
        Self::scan_with(source, &[]).await
    }

    pub async fn scan_with(source: &str, env: &[(&str, &str)]) -> Self {
        let env = [&[("RUSTONIC_SCAN__WATCH", "false")], env].concat();
        let setup = Setup::with(Default::default(), &env).await;
        let mut admin = setup.sign_in("1", "boss", &[ADMINS]).await;
        let mut listener = setup.sign_in("2", "listener", &[]).await;
        let admin_key = format!("apiKey={}", create_key(&mut admin, "scanner").await);
        let key = format!("apiKey={}", create_key(&mut listener, "player").await);
        let path = setup.server.music_dir().join("original.wav");
        let output = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                source,
                "-c:a",
                "pcm_s16le",
            ])
            .arg(&path)
            .output()
            .expect("ffmpeg must be installed to run the tests");
        assert!(output.status.success(), "{output:?}");

        let app = App::new(&setup);
        wait_for(&app, &admin_key, |status| status["scanning"] == false).await;
        app.json("startScan", &admin_key).await;
        wait_for(&app, &key, |status| {
            status["scanning"] == false && status["count"] == 1
        })
        .await;
        let catalogue = app.json("search3", &format!("{key}&query=")).await;
        let id = catalogue["searchResult3"]["song"][0]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let client = Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap();
        Self {
            setup,
            client,
            key,
            id,
            path,
        }
    }

    pub fn url(&self, method: &str) -> String {
        format!("http://{}/rest/{method}", self.setup.server.address)
    }

    fn query(&self) -> String {
        format!("{}&id={}&f=json", self.key, self.id)
    }

    async fn get(&self, method: &str, range: Option<&str>) -> Response {
        let mut request = self
            .client
            .get(format!("{}?{}", self.url(method), self.query()));
        if let Some(range) = range {
            request = request.header(RANGE, range);
        }
        request.send().await.unwrap()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn whole_files_ranges_head_and_form_post() {
    let audio = Audio::scan("sine=duration=1").await;
    let original = fs::read(&audio.path).unwrap();
    let size = original.len();
    for (method, is_download) in [("stream.view", false), ("download", true)] {
        let whole = audio.get(method, None).await;
        assert_eq!(whole.status(), StatusCode::OK);
        let headers = whole.headers().clone();
        assert_eq!(headers[CONTENT_TYPE], "audio/wav");
        assert_eq!(headers[CONTENT_LENGTH], size.to_string());
        assert_eq!(headers[ACCEPT_RANGES], "bytes");
        assert!(!headers.contains_key(CONTENT_RANGE));
        assert_eq!(headers.contains_key(CONTENT_DISPOSITION), is_download);
        if is_download {
            assert_eq!(headers[CONTENT_DISPOSITION], "attachment");
        }
        assert_eq!(&whole.bytes().await.unwrap()[..], original);

        let tail = size - 48;
        for (range, start, end) in [
            ("bytes=0-63".to_owned(), 0, 63),
            ("Bytes=0-63".to_owned(), 0, 63),
            ("bytes=32000-32100".to_owned(), 32000, 32100),
            (format!("bytes={tail}-"), tail, size - 1),
            ("bytes=-48".to_owned(), tail, size - 1),
            (format!("bytes={tail}-{}", size + 50), tail, size - 1),
        ] {
            let part = audio.get(method, Some(&range)).await;
            assert_eq!(part.status(), StatusCode::PARTIAL_CONTENT, "{range}");
            assert_eq!(part.headers()[CONTENT_TYPE], "audio/wav");
            assert_eq!(
                part.headers()[CONTENT_LENGTH],
                (end - start + 1).to_string()
            );
            assert_eq!(
                part.headers()[CONTENT_RANGE],
                format!("bytes {start}-{end}/{size}")
            );
            assert_eq!(&part.bytes().await.unwrap()[..], &original[start..=end]);
        }
        for range in [
            format!("bytes={size}-"),
            "bytes=90-10".to_owned(),
            "bytes=bogus".to_owned(),
        ] {
            let invalid = audio.get(method, Some(&range)).await;
            assert_eq!(
                invalid.status(),
                StatusCode::RANGE_NOT_SATISFIABLE,
                "{range}"
            );
            assert_eq!(invalid.headers()[CONTENT_RANGE], format!("bytes */{size}"));
            assert!(invalid.bytes().await.unwrap().is_empty());
        }
        for range in ["bytes=0-9,20-29", "items=0-9"] {
            let ignored = audio.get(method, Some(range)).await;
            assert_eq!(ignored.status(), StatusCode::OK);
            assert_eq!(&ignored.bytes().await.unwrap()[..], original);
        }
        let conditional = audio
            .client
            .get(format!("{}?{}", audio.url(method), audio.query()))
            .header(RANGE, "bytes=0-10")
            .header(IF_RANGE, "\"old-version\"")
            .send()
            .await
            .unwrap();
        assert_eq!(conditional.status(), StatusCode::OK);
        assert_eq!(&conditional.bytes().await.unwrap()[..], original);

        let head = audio
            .client
            .head(format!("{}?{}", audio.url(method), audio.query()))
            .header(RANGE, "bytes=0-10")
            .send()
            .await
            .unwrap();
        assert_eq!(head.status(), StatusCode::OK);
        for name in [
            CONTENT_LENGTH,
            CONTENT_TYPE,
            ACCEPT_RANGES,
            CONTENT_DISPOSITION,
            CONTENT_RANGE,
        ] {
            assert_eq!(head.headers().get(&name), headers.get(&name));
        }
        assert!(head.bytes().await.unwrap().is_empty());

        let post = audio
            .client
            .post(audio.url(method))
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(format!("{}&format=raw", audio.query()))
            .send()
            .await
            .unwrap();
        assert_eq!(post.status(), StatusCode::OK);
        assert_eq!(&post.bytes().await.unwrap()[..], original);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn media_errors_use_xml_and_require_a_key_and_visible_track() {
    let audio = Audio::scan("sine=duration=1").await;
    for method in ["stream", "download.view"] {
        assert_error(&audio, method, &format!("id={}&f=json", audio.id), 10).await;
        assert_error(
            &audio,
            method,
            &format!("apiKey=rustonic_wrong&id={}", audio.id),
            44,
        )
        .await;
        assert_error(&audio, method, &format!("{}&f=json", audio.key), 10).await;
        assert_error(&audio, method, &format!("{}&id=al-1&f=json", audio.key), 70).await;
        assert_error(
            &audio,
            method,
            &format!("{}&id=tr-9999&f=json", audio.key),
            70,
        )
        .await;
    }
    let moved = audio.path.with_extension("bak");
    fs::rename(&audio.path, &moved).unwrap();
    assert_error(&audio, "stream", &audio.query(), 70).await;
    fs::rename(&moved, &audio.path).unwrap();
    audio
        .setup
        .server
        .database()
        .execute("UPDATE tracks SET missing_since = 1", [])
        .unwrap();
    assert_error(&audio, "download", &audio.query(), 70).await;
}

pub async fn assert_error(audio: &Audio, method: &str, query: &str, code: u16) {
    let response = audio
        .client
        .get(format!("{}?{query}", audio.url(method)))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        response.headers()[CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/xml")
    );
    let body = response.text().await.unwrap();
    assert!(body.contains("status=\"failed\""), "{body}");
    assert!(body.contains(&format!("code=\"{code}\"")), "{body}");
}

#[cfg(any(target_os = "linux", windows))]
#[tokio::test(flavor = "multi_thread")]
async fn fifty_aborted_downloads_release_the_file() {
    // At 46 MB the file cannot be sent in full while the client is only reading headers.
    let audio = Audio::scan("sine=duration=120:sample_rate=192000").await;
    let size = fs::metadata(&audio.path).unwrap().len();
    assert!(size > 40_000_000);
    for attempt in 0..50 {
        let mut response = audio.get("download.view", None).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.content_length(), Some(size));
        let chunk = response.chunk().await.unwrap().unwrap();
        assert!((chunk.len() as u64) < size);
        if attempt == 0 {
            assert!(
                file_open(&audio),
                "the first download must still own the file"
            );
        }
        drop(response);
    }
    tokio::time::timeout(Duration::from_secs(5), async {
        while file_open(&audio) {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("an aborted download kept the file open");
}

#[cfg(target_os = "linux")]
fn file_open(audio: &Audio) -> bool {
    let path = audio.path.canonicalize().unwrap();
    fs::read_dir(format!("/proc/{}/fd", audio.setup.server.pid()))
        .unwrap()
        .flatten()
        .any(|entry| fs::read_link(entry.path()).is_ok_and(|target| target == path))
}

#[cfg(windows)]
fn file_open(audio: &Audio) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    match fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&audio.path)
    {
        Ok(_) => false,
        Err(error) if error.raw_os_error() == Some(32) => true, // ERROR_SHARING_VIOLATION
        Err(error) => panic!("cannot check the audio file handle: {error}"),
    }
}
