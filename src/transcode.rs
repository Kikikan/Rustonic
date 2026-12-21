//! Converts songs with ffmpeg. Results go to a cache of limited size.
//!
//! ffmpeg writes as fast as it can into a file that the requests read while it grows. A paused
//! app therefore does not keep one of the few jobs busy. When nobody reads the file any more,
//! ffmpeg is stopped.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fmt::{self, Write as _};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::SystemTime;

use axum::body::{Body, Bytes};
use futures_util::stream;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};
use tokio::sync::{Semaphore, oneshot, watch};
use tokio::task::spawn_blocking;

use crate::access::{Access, explain};
use crate::config::Config;

const CHUNK: usize = 64 * 1024;
/// How much of ffmpeg's error output is kept for the log.
const MAX_ERROR_OUTPUT: usize = 2000;
/// The container formats that the scanner knows, as ffmpeg calls them. Others, such as
/// playlists that refer to more files, are refused even if a song's content looks like one.
const INPUT_FORMATS: &str = "mp3,flac,ogg,mov,aac,wav,aiff,wv,ape,mpc,mpc8";

/// In kbit/s. What MP3 allows is fine for Opus too.
const BITRATES: &[i64] = &[
    32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    Mp3,
    Opus,
}

impl Codec {
    pub fn name(self) -> &'static str {
        match self {
            Self::Mp3 => "mp3",
            Self::Opus => "opus",
        }
    }

    pub fn container(self) -> &'static str {
        match self {
            Self::Mp3 => "mp3",
            Self::Opus => "ogg",
        }
    }

    pub fn content_type(self) -> &'static str {
        match self {
            Self::Mp3 => "audio/mpeg",
            Self::Opus => "audio/ogg",
        }
    }

    fn encoder(self) -> &'static str {
        match self {
            Self::Mp3 => "libmp3lame",
            Self::Opus => "libopus",
        }
    }

    fn sample_rates(self) -> &'static [i64] {
        match self {
            Self::Mp3 => &[48_000, 44_100, 32_000],
            Self::Opus => &[48_000],
        }
    }

    /// The bitrate if nobody asks for less. More makes no audible difference.
    fn best_bitrate(self) -> i64 {
        match self {
            Self::Mp3 => 320,
            Self::Opus => 160,
        }
    }
}

/// What the conversion starts from, as far as the scanner knows it.
#[derive(Debug, Clone, Copy, Default)]
pub struct Properties {
    /// In kbit/s.
    pub bitrate: Option<i64>,
    pub sample_rate: Option<i64>,
    /// Only lossless formats have one.
    pub bit_depth: Option<i64>,
    pub channels: Option<i64>,
}

/// The result of a conversion. Every value comes from a fixed list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Target {
    pub codec: Codec,
    /// In kbit/s.
    pub bitrate: i64,
    pub sample_rate: i64,
    pub channels: i64,
}

impl Target {
    /// The best result of at most `limit` kbit/s that is accepted.
    pub fn choose(
        codec: Codec,
        source: Properties,
        limit: Option<i64>,
        accepts: impl Fn(&Self) -> bool,
    ) -> Option<Self> {
        let mut highest = codec.best_bitrate();
        // A lossy song does not get better from more bits.
        if let (None, Some(bitrate)) = (source.bit_depth, source.bitrate) {
            highest = BITRATES
                .iter()
                .copied()
                .find(|&step| step >= bitrate)
                .unwrap_or(highest)
                .min(highest);
        }
        // An impossibly low limit gets the lowest bitrate.
        let highest = highest.min(limit.unwrap_or(highest)).max(BITRATES[0]);
        let rate = match source.sample_rate {
            Some(rate) if codec.sample_rates().contains(&rate) => rate,
            Some(rate) if codec == Codec::Mp3 && rate % 11_025 == 0 => 44_100,
            _ => 48_000,
        };
        let channels = source.channels.unwrap_or(2).clamp(1, 2);
        let rates = || {
            let others = codec.sample_rates().iter().copied();
            std::iter::once(rate).chain(others.filter(move |&other| other != rate))
        };
        (1..=channels)
            .rev()
            .flat_map(|channels| rates().map(move |rate| (channels, rate)))
            .flat_map(|(channels, sample_rate)| {
                BITRATES
                    .iter()
                    .rev()
                    .filter(move |&&bitrate| bitrate <= highest)
                    .map(move |&bitrate| Self {
                        codec,
                        bitrate,
                        sample_rate,
                        channels,
                    })
            })
            .find(accepts)
    }

    /// Reads what `Display` wrote. Anything else is refused.
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split('-');
        let codec = match parts.next()? {
            "mp3" => Codec::Mp3,
            "opus" => Codec::Opus,
            _ => return None,
        };
        let mut number = || parts.next()?.parse::<i64>().ok();
        let target = Self {
            codec,
            bitrate: number()?,
            sample_rate: number()?,
            channels: number()?,
        };
        let known = BITRATES.contains(&target.bitrate)
            && target.bitrate <= codec.best_bitrate()
            && codec.sample_rates().contains(&target.sample_rate)
            && (1..=2).contains(&target.channels);
        // Comparing the text refuses extra parts and other spellings of a number.
        (known && target.to_string() == text).then_some(target)
    }

    /// At least as many bytes as the conversion will have, for apps that ask for an estimate.
    pub fn estimated_size(&self, duration_ms: i64) -> u64 {
        let audio = duration_ms.max(0).saturating_mul(self.bitrate) / 8;
        let packaging = audio / 50 + duration_ms.max(0) / 8 + 16 * 1024;
        audio.saturating_add(packaging).unsigned_abs()
    }
}

/// The form used in `transcodeParams` and in cache keys. It needs no escaping in a URL.
impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}-{}-{}-{}",
            self.codec.name(),
            self.bitrate,
            self.sample_rate,
            self.channels
        )
    }
}

/// One conversion: which song, into what, from which second.
pub struct Request {
    pub path: PathBuf,
    /// Changes when the song's content does.
    pub version: Vec<u8>,
    pub target: Target,
    pub offset: i64,
}

impl Request {
    fn key(&self) -> String {
        let mut hash = Sha256::new();
        hash.update(format!("{} {} ", self.target, self.offset));
        hash.update(&self.version);
        hash.update(self.path.as_os_str().as_encoded_bytes());
        let mut key = String::new();
        for byte in hash.finalize() {
            let _ = write!(key, "{byte:02x}");
        }
        key
    }

    /// ffmpeg's arguments. All of them are fixed or numbers, except for the path from the
    /// database, whose prefix keeps it from being read as an option or as another protocol.
    fn arguments(&self) -> Vec<OsString> {
        let mut input = OsString::from("file:");
        input.push(&self.path);
        let mut arguments: Vec<OsString> = ["-nostdin", "-hide_banner", "-v", "error"]
            .into_iter()
            .chain(["-protocol_whitelist", "file,pipe"])
            .chain(["-format_whitelist", INPUT_FORMATS, "-ss"])
            .map(OsString::from)
            .collect();
        arguments.push(self.offset.to_string().into());
        arguments.push("-i".into());
        arguments.push(input);
        arguments.extend(
            ["-map", "0:a:0", "-map_metadata", "-1", "-c:a"]
                .into_iter()
                .chain([self.target.codec.encoder()])
                .map(OsString::from),
        );
        for (option, value) in [
            ("-b:a", self.target.bitrate * 1000),
            ("-ar", self.target.sample_rate),
            ("-ac", self.target.channels),
        ] {
            arguments.push(option.into());
            arguments.push(value.to_string().into());
        }
        let output: &[&str] = match self.target.codec {
            // The skipped header would need the length, which is not known yet.
            Codec::Mp3 => &["-write_xing", "0", "-id3v2_version", "0", "-f", "mp3"],
            Codec::Opus => &["-vbr", "constrained", "-f", "opus"],
        };
        arguments.extend(output.iter().chain(&["pipe:1"]).map(OsString::from));
        arguments
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Running,
    Finished,
    Failed,
}

#[derive(Debug, Clone, Copy)]
struct Progress {
    written: u64,
    phase: Phase,
}

/// A running conversion. Dropping the last reference stops it.
struct Job {
    part: PathBuf,
    progress: watch::Receiver<Progress>,
    _stop: oneshot::Sender<()>,
}

pub enum Output {
    /// The complete result.
    Cached(PathBuf),
    Growing(Growing),
}

/// The conversion failed. The reason is in the log.
#[derive(Debug)]
pub struct Failed;

/// The result of a conversion that may still be running.
pub struct Growing {
    file: tokio::fs::File,
    progress: watch::Receiver<Progress>,
    _job: Arc<Job>,
}

pub struct Transcoder {
    ffmpeg: PathBuf,
    folder: PathBuf,
    cache_size: u64,
    permits: Arc<Semaphore>,
    jobs: Mutex<HashMap<String, Weak<Job>>>,
    parts: AtomicU64,
}

impl Transcoder {
    /// Removes what an earlier run left unfinished. Blocks.
    pub fn open(config: &Config) -> io::Result<Self> {
        let folder = config.cache_dir.join("transcodes");
        fs::create_dir_all(&folder)?;
        for entry in fs::read_dir(&folder)?.flatten() {
            if is_part(&entry.path()) {
                let _ = fs::remove_file(entry.path());
            }
        }
        Ok(Self {
            ffmpeg: config.transcoding.ffmpeg.clone(),
            folder,
            cache_size: config.transcoding.cache_size,
            permits: Arc::new(Semaphore::new(config.transcoding.max_jobs.get())),
            jobs: Mutex::default(),
            parts: AtomicU64::new(0),
        })
    }

    /// Warns at startup if ffmpeg cannot be run, not only when the first song needs it.
    pub async fn check(&self) {
        let result = Command::new(&self.ffmpeg)
            .arg("-version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .status()
            .await;
        if let Err(error) = result {
            tracing::warn!("songs cannot be converted: {}", self.cannot_run(&error));
        }
    }

    fn cannot_run(&self, error: &io::Error) -> String {
        format!(
            "setting `transcoding.ffmpeg`: cannot run {}: {error}",
            self.ffmpeg.display()
        )
    }

    /// Returns the cached result, or joins or starts the conversion.
    pub async fn start(self: &Arc<Self>, request: Request) -> Result<Output, Failed> {
        let transcoder = Arc::clone(self);
        spawn_blocking(move || transcoder.find_or_start(request))
            .await
            .map_err(|_| Failed)?
            .map_err(|error| {
                tracing::error!(
                    "cannot store a converted song: {}",
                    explain(&error, &self.folder, Access::Write)
                );
                Failed
            })
    }

    fn find_or_start(self: Arc<Self>, request: Request) -> io::Result<Output> {
        let key = request.key();
        let result = self
            .folder
            .join(&key)
            .with_extension(request.target.codec.name());
        // Held until the job is known, so that two equal requests share one.
        let mut jobs = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
        jobs.retain(|_, job| job.strong_count() > 0);
        if let Some(job) = jobs.get(&key).and_then(Weak::upgrade)
            && job.progress.borrow().phase != Phase::Failed
            // Fails if the job has just finished, and then the result is there.
            && let Ok(file) = fs::File::open(&job.part)
        {
            return Ok(Output::Growing(Growing::new(file, job)));
        }
        if let Ok(file) = fs::File::options().write(true).open(&result) {
            // The time of the last use decides what is removed first.
            let _ = file.set_modified(SystemTime::now());
            return Ok(Output::Cached(result));
        }

        // The number keeps a new job apart from a stopped one that still cleans up.
        let number = self.parts.fetch_add(1, Ordering::Relaxed);
        let part = self.folder.join(format!("{key}-{number}.part"));
        fs::create_dir_all(&self.folder)?;
        let output = fs::File::create(&part)?;
        let file = fs::File::open(&part)?;
        let (progress, receiver) = watch::channel(Progress {
            written: 0,
            phase: Phase::Running,
        });
        let (stop, stopped) = oneshot::channel();
        let job = Arc::new(Job {
            part: part.clone(),
            progress: receiver,
            _stop: stop,
        });
        jobs.insert(key, Arc::downgrade(&job));
        drop(jobs);
        let output = tokio::fs::File::from_std(output);
        let transcoder = Arc::clone(&self);
        tokio::spawn(async move {
            let finished = transcoder
                .convert(&request, output, &progress, stopped)
                .await
                && transcoder.keep(&part, &result);
            if !finished {
                let _ = fs::remove_file(&part);
            }
            progress.send_modify(|progress| {
                progress.phase = if finished {
                    Phase::Finished
                } else {
                    Phase::Failed
                };
            });
            if finished {
                let _ = spawn_blocking(move || transcoder.shrink()).await;
            }
        });
        Ok(Output::Growing(Growing::new(file, job)))
    }

    /// Runs ffmpeg. Returns whether the output is complete.
    async fn convert(
        &self,
        request: &Request,
        mut output: tokio::fs::File,
        progress: &watch::Sender<Progress>,
        mut stopped: oneshot::Receiver<()>,
    ) -> bool {
        let _permit = tokio::select! {
            permit = self.permits.acquire() => permit,
            _ = &mut stopped => return false,
        };
        let child = Command::new(&self.ffmpeg)
            .args(request.arguments())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn();
        let mut child = match child {
            Ok(child) => child,
            Err(error) => {
                tracing::error!("cannot convert a song: {}", self.cannot_run(&error));
                return false;
            }
        };
        // Read all the time, so that ffmpeg never waits for it.
        let errors = tokio::spawn(error_output(child.stderr.take()));
        let copied = tokio::select! {
            copied = copy(&mut child, &mut output, progress) => copied,
            _ = &mut stopped => {
                // Also waits until the process is gone.
                if let Err(error) = child.kill().await {
                    tracing::warn!("cannot stop ffmpeg: {error}");
                }
                return false;
            }
        };
        if let Err(error) = copied {
            let _ = child.kill().await;
            tracing::error!(
                "cannot store a converted song: {}",
                explain(&error, &self.folder, Access::Write)
            );
            return false;
        }
        let status = child.wait().await;
        if status.as_ref().is_ok_and(std::process::ExitStatus::success)
            && progress.borrow().written > 0
        {
            return true;
        }
        let status = status.map_or_else(|error| error.to_string(), |status| status.to_string());
        tracing::error!(
            "ffmpeg cannot convert {} ({status}): {}",
            request.path.display(),
            errors.await.unwrap_or_default().trim()
        );
        false
    }

    fn keep(&self, part: &Path, result: &Path) -> bool {
        fs::rename(part, result)
            .inspect_err(|error| {
                tracing::error!(
                    "cannot store a converted song: {}",
                    explain(error, &self.folder, Access::Write)
                );
            })
            .is_ok()
    }

    /// Removes the results that were not used for the longest time until the rest fits. Blocks.
    fn shrink(&self) {
        let Ok(entries) = fs::read_dir(&self.folder) else {
            return;
        };
        let mut files: Vec<_> = entries
            .flatten()
            .filter(|entry| !is_part(&entry.path()))
            .filter_map(|entry| {
                let metadata = entry.metadata().ok()?;
                Some((metadata.modified().ok()?, entry.path(), metadata.len()))
            })
            .collect();
        files.sort();
        let mut total: u64 = files.iter().map(|(_, _, size)| size).sum();
        for (_, path, size) in files {
            if total <= self.cache_size {
                break;
            }
            match fs::remove_file(&path) {
                Ok(()) => total -= size,
                Err(error) => tracing::warn!("cannot remove {}: {error}", path.display()),
            }
        }
    }
}

fn is_part(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension == "part")
}

/// Copies ffmpeg's output and tells the readers how far it is.
async fn copy(
    child: &mut Child,
    output: &mut tokio::fs::File,
    progress: &watch::Sender<Progress>,
) -> io::Result<()> {
    let Some(input) = child.stdout.as_mut() else {
        return Ok(());
    };
    let mut buffer = vec![0; CHUNK];
    loop {
        let count = input.read(&mut buffer).await?;
        if count == 0 {
            return Ok(());
        }
        output.write_all(&buffer[..count]).await?;
        output.flush().await?;
        progress.send_modify(|progress| progress.written += count as u64);
    }
}

/// The start of the error output. The rest is read and dropped.
async fn error_output(stream: Option<impl AsyncRead + Unpin>) -> String {
    let mut kept = Vec::new();
    if let Some(mut stream) = stream {
        let mut buffer = vec![0; MAX_ERROR_OUTPUT];
        while let Ok(count @ 1..) = stream.read(&mut buffer).await {
            let room = MAX_ERROR_OUTPUT - kept.len();
            kept.extend_from_slice(&buffer[..count.min(room)]);
        }
    }
    String::from_utf8_lossy(&kept).into_owned()
}

impl Growing {
    fn new(file: fs::File, job: Arc<Job>) -> Self {
        Self {
            file: tokio::fs::File::from_std(file),
            progress: job.progress.clone(),
            _job: job,
        }
    }

    /// Waits for the first audio, so that a failure can still be answered with an error.
    pub async fn ready(&mut self) -> Result<(), Failed> {
        let progress = self
            .progress
            .wait_for(|progress| progress.written > 0 || progress.phase != Phase::Running)
            .await
            .map_err(|_| Failed)?;
        if progress.written == 0 || progress.phase == Phase::Failed {
            return Err(Failed);
        }
        Ok(())
    }

    /// Sends the file while it grows. With a `length`, exactly that many bytes are sent: zeros,
    /// which players skip, fill up what is missing.
    pub fn into_body(self, length: Option<u64>) -> Body {
        Body::from_stream(stream::try_unfold(
            (self, 0),
            move |(mut this, sent)| async move {
                let room = length.map_or(CHUNK as u64, |length| length - sent);
                let room = usize::try_from(room).unwrap_or(CHUNK).min(CHUNK);
                if room == 0 {
                    return Ok(None);
                }
                let mut chunk = this.read(sent, room).await?;
                if chunk.is_empty() {
                    if length.is_none() {
                        return Ok(None);
                    }
                    chunk = vec![0; room];
                }
                let sent = sent + chunk.len() as u64;
                Ok::<_, io::Error>(Some((Bytes::from(chunk), (this, sent))))
            },
        ))
    }

    /// The next bytes, or none at the end.
    async fn read(&mut self, position: u64, room: usize) -> io::Result<Vec<u8>> {
        loop {
            let progress = *self.progress.borrow_and_update();
            if position < progress.written {
                let mut chunk = vec![0; room];
                let count = self.file.read(&mut chunk).await?;
                chunk.truncate(count);
                return Ok(chunk);
            }
            match progress.phase {
                Phase::Finished => return Ok(Vec::new()),
                Phase::Running if self.progress.changed().await.is_ok() => {}
                // Ends the connection, so that the app does not take it for the whole song.
                _ => return Err(io::Error::other("the conversion failed")),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CD: Properties = Properties {
        bitrate: Some(900),
        sample_rate: Some(44_100),
        bit_depth: Some(16),
        channels: Some(2),
    };

    fn choose(codec: Codec, source: Properties, limit: Option<i64>) -> String {
        Target::choose(codec, source, limit, |_| true)
            .unwrap()
            .to_string()
    }

    #[test]
    fn targets_fit_the_source_and_the_limit() {
        assert_eq!(choose(Codec::Mp3, CD, None), "mp3-320-44100-2");
        assert_eq!(choose(Codec::Opus, CD, None), "opus-160-48000-2");
        assert_eq!(choose(Codec::Mp3, CD, Some(200)), "mp3-192-44100-2");
        assert_eq!(choose(Codec::Mp3, CD, Some(1)), "mp3-32-44100-2");
        let lossy = Properties {
            bitrate: Some(130),
            bit_depth: None,
            ..CD
        };
        assert_eq!(choose(Codec::Mp3, lossy, None), "mp3-160-44100-2");
        let surround = Properties {
            sample_rate: Some(96_000),
            channels: Some(6),
            ..CD
        };
        assert_eq!(choose(Codec::Mp3, surround, None), "mp3-320-48000-2");
        let mono = Properties {
            sample_rate: Some(22_050),
            channels: Some(1),
            ..CD
        };
        assert_eq!(choose(Codec::Mp3, mono, None), "mp3-320-44100-1");
        let unknown = Properties::default();
        assert_eq!(choose(Codec::Opus, unknown, None), "opus-160-48000-2");
        let picky = Target::choose(Codec::Mp3, CD, None, |target| {
            target.channels == 1 && target.sample_rate == 32_000 && target.bitrate <= 100
        });
        assert_eq!(picky.unwrap().to_string(), "mp3-96-32000-1");
        assert!(Target::choose(Codec::Mp3, CD, None, |_| false).is_none());
    }

    #[test]
    fn only_known_targets_are_parsed() {
        for text in ["mp3-320-44100-2", "opus-32-48000-1"] {
            assert_eq!(Target::parse(text).unwrap().to_string(), text);
        }
        for text in [
            "",
            "mp3",
            "mp3-320-44100",
            "mp3-320-44100-2-",
            "mp3-320-44100-2-1",
            "mp3-321-44100-2",
            "mp3-+320-44100-2",
            "mp3-0320-44100-2",
            "mp3-320-96000-2",
            "mp3-320-44100-6",
            "mp3-320-44100-0",
            "opus-320-48000-2",
            "opus-160-44100-2",
            "flac-320-44100-2",
            "mp3-320-44100-2 -i /etc/passwd",
            "../../data/rustonic.db",
        ] {
            assert_eq!(Target::parse(text), None, "{text}");
        }
    }

    #[test]
    fn keys_depend_on_everything_that_changes_the_result() {
        let request = |path: &str, version: u8, target: &str, offset| {
            Request {
                path: path.into(),
                version: vec![version],
                target: Target::parse(target).unwrap(),
                offset,
            }
            .key()
        };
        let keys = [
            request("a", 1, "mp3-320-44100-2", 0),
            request("b", 1, "mp3-320-44100-2", 0),
            request("a", 2, "mp3-320-44100-2", 0),
            request("a", 1, "mp3-256-44100-2", 0),
            request("a", 1, "mp3-320-44100-2", 1),
        ];
        let unique: std::collections::HashSet<_> = keys.iter().collect();
        assert_eq!(unique.len(), keys.len());
        assert_eq!(keys[0], request("a", 1, "mp3-320-44100-2", 0));
    }
}
