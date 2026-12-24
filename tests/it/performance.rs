//! Measures the performance targets with 50,000 songs. It takes minutes and needs a release build:
//! `cargo test --release -- --ignored --nocapture performance`

use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use tokio::time::sleep;

use crate::api::App;
use crate::folders::{key_of, restrict};
use crate::sign_in::{ADMINS, Setup};

const ARTISTS: usize = 500;
const ALBUMS: usize = 10;
const SONGS: usize = 10;
const TRACKS: usize = ARTISTS * ALBUMS * SONGS;
const REQUESTS: usize = 200;

const MEMORY_TARGET: u64 = 50_000_000;
const ANSWER_TARGET: Duration = Duration::from_millis(100);
const RESCAN_TARGET: Duration = Duration::from_secs(30);

/// An ID3v2.4 tag. ffmpeg would need a process for each file.
fn tag(fields: &[(&str, String)]) -> Vec<u8> {
    let size = |length: usize| [21, 14, 7, 0].map(|shift| (length >> shift & 0x7f) as u8);
    let mut frames = Vec::new();
    for (name, text) in fields {
        frames.extend(name.as_bytes());
        frames.extend(size(text.len() + 1));
        // No flags, then UTF-8.
        frames.extend([0, 0, 3]);
        frames.extend(text.as_bytes());
    }
    let mut tag = b"ID3\x04\0\0".to_vec();
    tag.extend(size(frames.len()));
    tag.extend(frames);
    tag
}

fn write_library(music: &Path) {
    let sound = music.with_file_name("sound.mp3");
    let output = Command::new("ffmpeg")
        .args(["-v", "error", "-f", "lavfi", "-i", "sine=duration=1"])
        .args(["-b:a", "32k", "-write_xing", "0", "-id3v2_version", "0"])
        .arg(&sound)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let sound = fs::read(sound).unwrap();
    for artist in 0..ARTISTS {
        for album in 0..ALBUMS {
            let folder = music.join(format!("Artist {artist:03}/Album {album}"));
            fs::create_dir_all(&folder).unwrap();
            for song in 1..=SONGS {
                let mut data = tag(&[
                    ("TIT2", format!("Song {artist}-{album}-{song}")),
                    ("TPE1", format!("Ártist {artist:03}")),
                    ("TALB", format!("Album {artist}-{album}")),
                    ("TRCK", song.to_string()),
                    ("TCON", format!("Genre {}", artist % 20)),
                    ("TDRC", (1970 + artist % 50).to_string()),
                ]);
                data.extend(&sound);
                fs::write(folder.join(format!("{song:02}.mp3")), data).unwrap();
            }
        }
    }
}

/// The memory of the process that is really in use, in bytes.
fn memory(pid: u32) -> u64 {
    if cfg!(windows) {
        let script = format!("(Get-Process -Id {pid}).WorkingSet64");
        let output = Command::new("powershell")
            .args(["-NoProfile", "-Command", &script])
            .output()
            .unwrap();
        String::from_utf8(output.stdout).unwrap().trim().parse()
    } else {
        let status = fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
        let line = status.lines().find(|line| line.starts_with("VmRSS:"));
        let kilobytes = line.unwrap().split_whitespace().nth(1).unwrap();
        format!("{kilobytes}000").parse()
    }
    .unwrap()
}

async fn scan(app: &App, key: &str) -> Duration {
    let start = Instant::now();
    app.json("startScan", key).await;
    loop {
        let status = app.json("getScanStatus", key).await["scanStatus"].take();
        if status["scanning"] == false {
            assert_eq!(status["count"], TRACKS);
            return start.elapsed();
        }
        sleep(Duration::from_millis(20)).await;
    }
}

/// The 95th percentile of the time until the whole answer has arrived.
async fn answer_time(app: &App, method: &str, query: impl Fn(usize) -> String) -> Duration {
    let mut times = Vec::new();
    for number in 0..REQUESTS {
        let query = query(number);
        let start = Instant::now();
        let answer = app.get(method, &query).await;
        times.push(start.elapsed());
        assert!(answer.body.contains(r#""status":"ok""#), "{}", answer.body);
    }
    times.sort();
    times[REQUESTS * 95 / 100 - 1]
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "takes minutes and needs a release build"]
async fn performance_targets_are_met() {
    let setup = Setup::with(Default::default(), &[]).await;
    restrict(&setup, r#"groups = ["family"]"#);
    let setup = setup.restart(&[]);
    let key = key_of(&setup, "1", "ann", &[ADMINS]).await;
    // Sees every song, but through the filter for users who may not use every folder.
    let limited = key_of(&setup, "2", "bob", &[]).await;
    let app = App::new(&setup);
    let empty = memory(setup.server.pid());
    write_library(&setup.server.music_dir());
    let first = scan(&app, &key).await;
    // Folder watching may have started one more scan.
    sleep(Duration::from_secs(10)).await;
    let rescan = scan(&app, &key).await;
    sleep(Duration::from_secs(10)).await;
    let idle = memory(setup.server.pid());

    let artists = answer_time(&app, "getArtists", |_| format!("{key}&f=json")).await;
    let pages = answer_time(&app, "search3", |number| {
        let offset = number * TRACKS / REQUESTS;
        format!("{key}&f=json&query=&songCount=500&songOffset={offset}")
    })
    .await;
    let words = answer_time(&app, "search3", |number| {
        let query = match number % 3 {
            0 => format!("song%20{number}-3"),
            1 => format!("artist%20{number:03}"),
            _ => format!("nothing{number}"),
        };
        format!("{key}&f=json&query={query}")
    })
    .await;
    let limited_artists = answer_time(&app, "getArtists", |_| format!("{limited}&f=json")).await;
    let limited_albums = answer_time(&app, "getAlbumList2", |number| {
        let offset = number * ARTISTS * ALBUMS / REQUESTS;
        format!("{limited}&f=json&type=alphabeticalByName&size=500&offset={offset}")
    })
    .await;
    let limited_pages = answer_time(&app, "search3", |number| {
        let offset = number * TRACKS / REQUESTS;
        format!("{limited}&f=json&query=&songCount=500&songOffset={offset}")
    })
    .await;
    let busy = memory(setup.server.pid());

    let megabytes = |bytes: u64| bytes / 1_000_000;
    println!("tracks                 {TRACKS}");
    println!("first scan             {first:.1?}");
    println!("rescan without changes {rescan:.1?}");
    println!("getArtists, 95 %       {artists:.1?}");
    println!("search3 pages, 95 %    {pages:.1?}");
    println!("search3 words, 95 %    {words:.1?}");
    println!("getArtists, limited    {limited_artists:.1?}");
    println!("albums, limited        {limited_albums:.1?}");
    println!("search3 pages, limited {limited_pages:.1?}");
    println!("memory at the start    {} MB", megabytes(empty));
    println!("memory after the scans {} MB", megabytes(idle));
    println!("memory after requests  {} MB", megabytes(busy));
    assert!(rescan < RESCAN_TARGET);
    assert!(artists < ANSWER_TARGET);
    assert!(pages < ANSWER_TARGET);
    assert!(words < ANSWER_TARGET);
    assert!(limited_artists < ANSWER_TARGET);
    assert!(limited_albums < ANSWER_TARGET);
    assert!(limited_pages < ANSWER_TARGET);
    assert!(idle < MEMORY_TARGET);
}
