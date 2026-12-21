//! Conversions with the real ffmpeg.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use reqwest::header::{ACCEPT_RANGES, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, RANGE};
use reqwest::{Response, StatusCode};
use serde_json::{Value, json};
use tokio::time::{sleep, timeout};

use crate::schema;
use crate::streaming::{Audio, assert_error};

/// Long enough that a conversion runs for many seconds.
const LONG: &str = "sine=duration=5400:sample_rate=8000";
const TONE: &str = "sine=duration=8:sample_rate=44100";

impl Audio {
    async fn fetch(&self, method: &str, query: &str) -> Response {
        self.client
            .get(format!("{}?{}&{query}", self.url(method), self.key))
            .send()
            .await
            .unwrap()
    }

    async fn stream(&self, query: &str) -> Response {
        self.fetch("stream", &format!("id={}&{query}", self.id))
            .await
    }

    async fn transcoded(&self, query: &str) -> Response {
        let query = format!("mediaId={}&mediaType=song&{query}", self.id);
        self.fetch("getTranscodeStream", &query).await
    }

    async fn decide(&self, query: &str, body: String) -> Value {
        let url = format!("{}?{}", self.url("getTranscodeDecision"), self.key);
        let answer = self
            .client
            .post(format!("{url}&f=json&{query}"))
            .header(CONTENT_TYPE, "application/json")
            .body(body)
            .send()
            .await
            .unwrap();
        assert_eq!(answer.status(), StatusCode::OK);
        serde_json::from_str(&answer.text().await.unwrap()).unwrap()
    }

    async fn decision(&self, client: Value) -> Value {
        let query = format!("mediaId={}&mediaType=song", self.id);
        let answer = self.decide(&query, client.to_string()).await;
        schema::check("getTranscodeDecision", &answer);
        let decision = answer["subsonic-response"]["transcodeDecision"].clone();
        schema::check_part("TranscodeDecision", &decision);
        decision
    }

    fn cache(&self) -> PathBuf {
        self.setup.server.dir().path().join("cache/transcodes")
    }

    fn cached(&self, extension: &str) -> Vec<PathBuf> {
        fs::read_dir(self.cache())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().unwrap() == extension)
            .collect()
    }

    async fn wait_until(&self, what: &str, done: impl Fn(&Self) -> bool) {
        for _ in 0..80 {
            if done(self) {
                return;
            }
            sleep(Duration::from_millis(25)).await;
        }
        panic!("{what} did not happen within 2 seconds");
    }
}

/// Codec and length in seconds. Decodes everything, because a stream's header has no length.
fn played(folder: &Path, data: &[u8]) -> (String, f64) {
    let file = folder.join("result");
    fs::write(&file, data).unwrap();
    let probe = Command::new("ffprobe")
        .args(["-v", "error", "-show_entries", "stream=codec_name"])
        .args(["-of", "csv=p=0"])
        .arg(&file)
        .output()
        .unwrap();
    assert!(probe.status.success(), "{probe:?}");
    let decoded = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(&file)
        .args(["-ac", "1", "-ar", "8000", "-f", "s16le", "pipe:1"])
        .output()
        .unwrap();
    assert!(decoded.status.success(), "{decoded:?}");
    let codec = String::from_utf8(probe.stdout).unwrap().trim().to_owned();
    (codec, decoded.stdout.len() as f64 / 16_000.0)
}

/// How many processes the server started that still run.
fn children(server: u32) -> usize {
    #[cfg(windows)]
    let output = Command::new("powershell")
        .args(["-NoProfile", "-Command"])
        .arg(format!(
            "(Get-CimInstance Win32_Process -Filter \"ParentProcessId={server} and \
             Name like 'ffmpeg%'\").ProcessId"
        ))
        .output();
    #[cfg(not(windows))]
    let output = Command::new("ps")
        .args(["-o", "pid=", "--ppid", &server.to_string()])
        .output();
    String::from_utf8(output.unwrap().stdout)
        .unwrap()
        .split_whitespace()
        .count()
}

#[tokio::test(flavor = "multi_thread")]
async fn mp3_and_opus_play_from_the_start_and_from_an_offset() {
    let audio = Audio::scan_with(TONE, &[]).await;
    let folder = audio.setup.server.dir();
    for (query, codec, content_type, length) in [
        ("format=mp3", "mp3", "audio/mpeg", 8.0),
        ("format=opus&timeOffset=0", "opus", "audio/ogg", 8.0),
        ("format=mp3&timeOffset=5", "mp3", "audio/mpeg", 3.0),
        ("format=opus&timeOffset=5", "opus", "audio/ogg", 3.0),
        ("timeOffset=6", "mp3", "audio/mpeg", 2.0),
        ("maxBitRate=64", "mp3", "audio/mpeg", 8.0),
        ("format=flv&maxBitRate=64", "mp3", "audio/mpeg", 8.0),
    ] {
        let response = audio.stream(query).await;
        assert_eq!(response.status(), StatusCode::OK, "{query}");
        assert_eq!(response.headers()[CONTENT_TYPE], content_type, "{query}");
        let data = response.bytes().await.unwrap();
        let (found, seconds) = played(folder.path(), &data);
        assert_eq!(found, codec, "{query}");
        assert!((seconds - length).abs() < 0.2, "{query}: {seconds}");
        if query.contains("maxBitRate") {
            assert!(data.len() < 70_000, "{query}: {}", data.len());
        }
    }
    assert_error(
        &audio,
        "stream",
        &format!("{}&id={}&timeOffset=8", audio.key, audio.id),
        0,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn raw_and_fitting_requests_return_the_original() {
    let audio = Audio::scan_with(TONE, &[]).await;
    let original = fs::read(&audio.path).unwrap();
    for query in [
        "format=raw",
        "format=raw&maxBitRate=32&timeOffset=5&estimateContentLength=true",
        "maxBitRate=0",
        "maxBitRate=100000",
        "format=wav",
        "format=flv",
    ] {
        let response = audio.stream(query).await;
        assert_eq!(response.headers()[CONTENT_TYPE], "audio/wav", "{query}");
        assert_eq!(&response.bytes().await.unwrap()[..], original, "{query}");
    }
    let query = format!("id={}&format=mp3&maxBitRate=32", audio.id);
    let download = audio.fetch("download", &query).await;
    assert_eq!(&download.bytes().await.unwrap()[..], original);
    assert!(audio.cached("mp3").is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn finished_conversions_come_from_the_cache_with_ranges() {
    let audio = Audio::scan_with(TONE, &[]).await;
    let head = audio
        .client
        .head(format!(
            "{}?{}&id={}&format=mp3",
            audio.url("stream"),
            audio.key,
            audio.id
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(head.headers()[CONTENT_TYPE], "audio/mpeg");
    assert!(audio.cached("mp3").is_empty() && audio.cached("part").is_empty());

    // Equal requests at the same time share one conversion.
    let (first, second) = tokio::join!(audio.stream("format=mp3"), audio.stream("format=mp3"));
    let first = first.bytes().await.unwrap();
    assert_eq!(first, second.bytes().await.unwrap());
    audio
        .wait_until("caching", |audio| audio.cached("mp3").len() == 1)
        .await;
    let part = audio
        .client
        .get(format!(
            "{}?{}&id={}&format=mp3",
            audio.url("stream"),
            audio.key,
            audio.id
        ))
        .header(RANGE, "bytes=100-199")
        .send()
        .await
        .unwrap();
    assert_eq!(part.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(part.headers()[CONTENT_TYPE], "audio/mpeg");
    assert_eq!(
        part.headers()[CONTENT_RANGE],
        format!("bytes 100-199/{}", first.len())
    );
    assert_eq!(part.bytes().await.unwrap(), first.slice(100..200));

    // A changed song is converted again.
    audio
        .setup
        .server
        .database()
        .execute("UPDATE tracks SET mtime = mtime + 1", [])
        .unwrap();
    audio.stream("format=mp3").await.bytes().await.unwrap();
    audio
        .wait_until("caching", |audio| audio.cached("mp3").len() == 2)
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn estimated_lengths_are_kept() {
    let audio = Audio::scan_with(TONE, &[]).await;
    let folder = audio.setup.server.dir();
    for format in ["mp3", "opus"] {
        let response = audio
            .stream(&format!("format={format}&estimateContentLength=true"))
            .await;
        let length: usize = response.headers()[CONTENT_LENGTH]
            .to_str()
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(response.headers()[ACCEPT_RANGES], "none");
        let data = response.bytes().await.unwrap();
        assert_eq!(data.len(), length);
        let real = data.iter().rposition(|&byte| byte != 0).unwrap();
        let (codec, seconds) = played(folder.path(), &data[..=real]);
        assert_eq!(codec, format);
        assert!((seconds - 8.0).abs() < 0.2, "{seconds}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn disconnecting_stops_ffmpeg() {
    let audio = Audio::scan_with(LONG, &[]).await;
    let server = audio.setup.server.pid();
    let mut response = audio.stream("format=opus").await;
    assert_eq!(response.status(), StatusCode::OK);
    response.chunk().await.unwrap().unwrap();
    assert_eq!(children(server), 1);
    // The conversion goes on as long as one of its readers is there.
    let mut other = audio.stream("format=opus").await;
    drop(response);
    sleep(Duration::from_millis(500)).await;
    other.chunk().await.unwrap().unwrap();
    assert_eq!(audio.cached("part").len(), 1);
    drop(other);
    // The server removes the file after the process has ended.
    audio
        .wait_until("stopping ffmpeg", |audio| audio.cached("part").is_empty())
        .await;
    assert_eq!(children(server), 0);
    assert!(audio.cached("opus").is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn no_more_than_max_jobs_run_at_once() {
    let audio = Audio::scan_with(LONG, &[("RUSTONIC_TRANSCODING__MAX_JOBS", "1")]).await;
    let first = audio.stream("format=opus").await;
    assert_eq!(first.status(), StatusCode::OK);
    let mut second = std::pin::pin!(audio.stream("format=mp3"));
    assert!(
        timeout(Duration::from_secs(1), &mut second).await.is_err(),
        "the second conversion must wait"
    );
    assert_eq!(children(audio.setup.server.pid()), 1);
    // Someone who gives up waiting leaves the queue.
    let impatient = audio.stream("format=mp3&maxBitRate=64");
    assert!(
        timeout(Duration::from_millis(500), impatient)
            .await
            .is_err()
    );
    audio
        .wait_until("leaving the queue", |audio| audio.cached("part").len() == 2)
        .await;
    drop(first);
    let second = timeout(Duration::from_secs(3), second).await.unwrap();
    assert_eq!(second.status(), StatusCode::OK);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_cache_drops_what_was_not_used_for_the_longest_time() {
    // Each result has about 128 KB, so two fit.
    let audio = Audio::scan_with(TONE, &[("RUSTONIC_TRANSCODING__CACHE_SIZE", "300KB")]).await;
    let convert = async |rate: &str| {
        let query = format!("transcodeParams=mp3-128-{rate}-1");
        let before = audio.cached("mp3");
        let response = audio.transcoded(&query).await;
        assert_eq!(response.status(), StatusCode::OK);
        response.bytes().await.unwrap();
        // The cache is tidied a moment after the last byte.
        sleep(Duration::from_millis(300)).await;
        let after = audio.cached("mp3");
        after.into_iter().find(|path| !before.contains(path))
    };
    let first = convert("48000").await.unwrap();
    let second = convert("44100").await.unwrap();
    assert!(convert("48000").await.is_none(), "it must be cached");
    let third = convert("32000").await.unwrap();
    assert!(first.exists() && !second.exists() && third.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn unfinished_files_are_removed_at_startup() {
    let audio = Audio::scan_with(TONE, &[]).await;
    audio.stream("format=mp3").await.bytes().await.unwrap();
    audio
        .wait_until("caching", |audio| audio.cached("mp3").len() == 1)
        .await;
    fs::write(audio.cache().join("left-0.part"), "x").unwrap();
    let audio = Audio {
        setup: audio.setup.restart_without_scim(),
        ..audio
    };
    assert!(audio.cached("part").is_empty());
    assert_eq!(audio.cached("mp3").len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn decisions_cover_direct_play_conversion_and_neither() {
    let audio = Audio::scan_with(TONE, &[]).await;
    let app = |direct: &str, target: &str| {
        json!({
            "name": "Test", "platform": "Test", "maxTranscodingAudioBitrate": 96_000,
            "directPlayProfiles":
                [{"containers": [direct], "audioCodecs": [], "protocols": ["http"]}],
            "transcodingProfiles":
                [{"container": target, "audioCodec": target, "protocol": "http"}],
        })
    };
    let direct = audio.decision(app("wav", "mp3")).await;
    assert_eq!(direct["canDirectPlay"], true);
    assert_eq!(direct["canTranscode"], false);
    assert_eq!(
        direct["sourceStream"],
        json!({"protocol": "http", "container": "wav", "codec": "pcm", "audioChannels": 1,
               "audioBitrate": direct["sourceStream"]["audioBitrate"],
               "audioSamplerate": 44_100, "audioBitdepth": 16})
    );
    let bitrate = direct["sourceStream"]["audioBitrate"].as_i64().unwrap();
    assert!((700_000..=710_000).contains(&bitrate), "{bitrate}");

    let converted = audio.decision(app("flac", "opus")).await;
    assert_eq!(converted["canDirectPlay"], false);
    assert_eq!(converted["canTranscode"], true);
    assert_eq!(
        converted["transcodeReason"],
        json!(["ContainerNotSupported"])
    );
    assert_eq!(
        converted["transcodeStream"],
        json!({"protocol": "http", "container": "opus", "codec": "opus", "audioChannels": 1,
               "audioBitrate": 96_000, "audioSamplerate": 48_000})
    );
    let params = converted["transcodeParams"].as_str().unwrap();
    for (offset, length) in [(0, 8.0), (5, 3.0)] {
        let stream = audio
            .transcoded(&format!("transcodeParams={params}&offset={offset}"))
            .await;
        assert_eq!(stream.status(), StatusCode::OK);
        assert_eq!(stream.headers()[CONTENT_TYPE], "audio/ogg");
        let data = stream.bytes().await.unwrap();
        let (codec, seconds) = played(audio.setup.server.dir().path(), &data);
        assert_eq!(codec, "opus");
        assert!((seconds - length).abs() < 0.2, "{seconds}");
    }

    let neither = audio.decision(app("flac", "aac")).await;
    assert_eq!(neither["canDirectPlay"], false);
    assert_eq!(neither["canTranscode"], false);
    assert!(!neither["errorReason"].as_str().unwrap().is_empty());
    assert!(neither.get("transcodeParams").is_none());

    let song = format!("mediaId={}&mediaType=song", audio.id);
    for (query, body, code) in [
        (song.as_str(), "", 10),
        (song.as_str(), "{", 0),
        (song.as_str(), r#"{"directPlayProfiles": 1}"#, 0),
        ("mediaType=song", "{}", 10),
        ("mediaId=tr-1", "{}", 10),
        ("mediaId=tr-1&mediaType=film", "{}", 10),
        ("mediaId=tr-999&mediaType=song", "{}", 70),
        ("mediaId=tr-1&mediaType=podcast", "{}", 70),
    ] {
        let answer = audio.decide(query, body.to_owned()).await;
        assert_eq!(
            answer["subsonic-response"]["error"]["code"], code,
            "{query} {body}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn transcode_params_cannot_carry_arguments_or_paths() {
    let audio = Audio::scan_with(TONE, &[]).await;
    for params in [
        "",
        "mp3-320-44100-2+-i+secret",
        "mp3-320-44100-2%00",
        "mp3-320-44100-2%0A-y",
        "mp3-999999-44100-2",
        "file:secret",
        "..%2F..%2Fsecret",
        "-i",
    ] {
        let response = audio.transcoded(&format!("transcodeParams={params}")).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{params}");
    }
    assert!(audio.cached("part").is_empty() && audio.cached("mp3").is_empty());

    let good = "mediaType=song&transcodeParams=mp3-320-44100-2";
    for (query, status) in [
        (format!("{}&{good}&mediaId=tr-999", audio.key), 404),
        (format!("{}&{good}&mediaId=../secret", audio.key), 404),
        (format!("{}&{good}", audio.key), 400),
        (
            format!("{}&{good}&mediaId={}&offset=-1", audio.key, audio.id),
            400,
        ),
        (
            format!("{}&{good}&mediaId={}&offset=8", audio.key, audio.id),
            400,
        ),
        (format!("{good}&mediaId={}", audio.id), 401),
        (
            format!("apiKey=rustonic_x&{good}&mediaId={}", audio.id),
            401,
        ),
    ] {
        let url = format!("{}?{query}", audio.url("getTranscodeStream"));
        let response = audio.client.get(url).send().await.unwrap();
        assert_eq!(response.status(), status, "{query}");
        assert!(!response.text().await.unwrap().is_empty());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn failures_are_answered_and_explained_in_the_log() {
    let env = [("RUSTONIC_TRANSCODING__FFMPEG", "no-such-ffmpeg")];
    let audio = Audio::scan_with(TONE, &env).await;
    audio
        .setup
        .server
        .assert_logged("songs cannot be converted");
    let query = format!("{}&id={}&format=mp3", audio.key, audio.id);
    assert_error(&audio, "stream", &query, 0).await;
    audio.setup.server.assert_logged("cannot convert a song");
    let response = audio.transcoded("transcodeParams=mp3-320-44100-2").await;
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert!(audio.cached("part").is_empty());

    // A playlist with a song's name must not make ffmpeg open other files.
    let audio = Audio::scan_with(TONE, &[]).await;
    let other = audio.path.with_file_name("other.wav");
    fs::rename(&audio.path, other).unwrap();
    fs::write(&audio.path, "ffconcat version 1.0\nfile other.wav\n").unwrap();
    let query = format!("{}&id={}&format=mp3", audio.key, audio.id);
    assert_error(&audio, "stream", &query, 0).await;
    audio.setup.server.assert_logged("ffmpeg cannot convert");
    fs::remove_file(&audio.path).unwrap();
    assert_error(&audio, "stream", &query, 70).await;
}
