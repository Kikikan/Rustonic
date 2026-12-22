//! Sends plays to ListenBrainz, for users who connected their account on the account page.
//!
//! Plays wait in the database until ListenBrainz has confirmed them, so that they survive a
//! restart or an outage. What plays right now is only useful at that moment and is not kept.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use reqwest::header::{AUTHORIZATION, HeaderValue};
use reqwest::redirect::Policy;
use reqwest::{Client, RequestBuilder, Response, StatusCode};
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio::time::{Instant, sleep, sleep_until};

use crate::config::Config;
use crate::db::listenbrainz::{self as stored, Batch, Listen};
use crate::db::{Db, DbError};
use crate::online::USER_AGENT;

const HOST: &str = "api.listenbrainz.org";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// ListenBrainz asks clients for at most one request per second. Counted from the end of the one
/// before.
const PAUSE: Duration = Duration::from_secs(1);
/// After a failure, twice as long after each further one.
const FIRST_RETRY: Duration = Duration::from_secs(60);
const LAST_RETRY: Duration = Duration::from_secs(60 * 60);
/// ListenBrainz takes up to 1000 in one request.
const BATCH: usize = 100;
/// What started longer ago is not reported as playing.
const PLAYING_NOW_AGE: Duration = Duration::from_secs(60);
/// Real tokens have 36 characters.
pub const MAX_TOKEN_LENGTH: usize = 200;
const MAX_ANSWER: usize = 64 * 1024;

pub struct ListenBrainz {
    http: Client,
    /// The address before `/1/submit-listens`.
    api: String,
    db: Db,
    /// When the next request may be sent. Locked during a request.
    next: tokio::sync::Mutex<Option<Instant>>,
    wake: Notify,
    /// What each user has just started. Only the latest counts.
    started: Mutex<HashMap<i64, Started>>,
}

struct Started {
    track: i64,
    player: String,
    at: Instant,
}

/// ListenBrainz could not answer. Asking again later may help.
#[derive(Debug)]
pub enum Problem {
    Http(reqwest::Error),
    Status(StatusCode),
    /// The answer makes no sense.
    Answer,
    Database(DbError),
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Http(error) => {
                write!(f, "{error}")?;
                // The cause, such as a failed connection, is not part of reqwest's own message.
                match std::error::Error::source(error) {
                    Some(cause) => write!(f, ": {cause}"),
                    None => Ok(()),
                }
            }
            Self::Status(status) => write!(f, "it answered {status}"),
            Self::Answer => f.write_str("its answer cannot be understood"),
            Self::Database(error) => write!(f, "{error}"),
        }
    }
}

impl From<reqwest::Error> for Problem {
    fn from(error: reqwest::Error) -> Self {
        Self::Http(error)
    }
}

impl From<DbError> for Problem {
    fn from(error: DbError) -> Self {
        Self::Database(error)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Accepted,
    /// Something in the request is not acceptable. Sending it again does not help.
    Invalid,
    /// The token does not work, or no longer.
    Refused,
}

impl ListenBrainz {
    /// Does nothing until `run`, and sends nothing unless a user has connected an account.
    pub fn open(config: &Config, db: &Db) -> Result<Arc<Self>, reqwest::Error> {
        let http = Client::builder()
            .user_agent(USER_AGENT)
            .timeout(REQUEST_TIMEOUT)
            .referer(false)
            // The requests carry tokens, which nobody else may get.
            .redirect(Policy::none())
            .build()?;
        let api = match &config.online.test_url {
            Some(test) => format!("{}/{HOST}", test.trim_end_matches('/')),
            None => format!("https://{HOST}"),
        };
        Ok(Arc::new(Self {
            http,
            api,
            db: db.clone(),
            next: tokio::sync::Mutex::default(),
            wake: Notify::new(),
            started: Mutex::default(),
        }))
    }

    /// The name of the account that the token belongs to, or `None` if the token is wrong.
    pub async fn account_name(&self, token: &str) -> Result<Option<String>, Problem> {
        let Some(token) = authorization(token) else {
            return Ok(None);
        };
        let url = format!("{}/1/validate-token", self.api);
        let mut response = self
            .send(self.http.get(url).header(AUTHORIZATION, token))
            .await?;
        match response.status() {
            StatusCode::OK => {}
            StatusCode::UNAUTHORIZED => return Ok(None),
            status => return Err(Problem::Status(status)),
        }
        let mut data = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            if data.len() + chunk.len() > MAX_ANSWER {
                return Err(Problem::Answer);
            }
            data.extend_from_slice(&chunk);
        }
        let answer: Value = serde_json::from_slice(&data).map_err(|_| Problem::Answer)?;
        match (answer["valid"].as_bool(), answer["user_name"].as_str()) {
            (Some(true), Some(name)) => Ok(Some(name.to_owned())),
            (Some(false), _) => Ok(None),
            _ => Err(Problem::Answer),
        }
    }

    /// There may be plays to send.
    pub fn wake(&self) {
        self.wake.notify_one();
    }

    /// Reports that a user has started a song, if they connected an account.
    pub fn started(&self, user: i64, track: i64, player: String) {
        let started = Started {
            track,
            player,
            at: Instant::now(),
        };
        self.started
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(user, started);
        self.wake();
    }

    /// Sends what there is to send, for as long as the server runs.
    pub async fn run(self: Arc<Self>) {
        let mut retry = FIRST_RETRY;
        loop {
            match self.send_all().await {
                Ok(()) => {
                    retry = FIRST_RETRY;
                    self.wake.notified().await;
                }
                Err(problem) => {
                    tracing::warn!(
                        "cannot send plays to ListenBrainz, trying again in {retry:?}: {problem}"
                    );
                    sleep(retry).await;
                    retry = (retry * 2).min(LAST_RETRY);
                }
            }
        }
    }

    async fn send_all(&self) -> Result<(), Problem> {
        loop {
            // Also between two batches, so that a long queue does not hold these up.
            self.send_started().await?;
            let batch = self
                .db
                .read(|connection| stored::next_batch(connection, BATCH))
                .await?;
            match batch {
                Some(batch) => self.send_batch(batch).await?,
                None => return Ok(()),
            }
        }
    }

    async fn send_started(&self) -> Result<(), Problem> {
        let started =
            std::mem::take(&mut *self.started.lock().unwrap_or_else(PoisonError::into_inner));
        for (user, started) in started {
            if started.at.elapsed() > PLAYING_NOW_AGE {
                continue;
            }
            let found = self
                .db
                .read(move |connection| {
                    let Some(token) = stored::token(connection, user)? else {
                        return Ok(None);
                    };
                    let song = stored::metadata(connection, started.track, &started.player)?;
                    Ok(song.map(|song| (token, song)))
                })
                .await?;
            let Some((token, song)) = found else {
                continue;
            };
            let listen = json!({ "track_metadata": song });
            if self.submit(&token, "playing_now", vec![listen]).await? == Verdict::Refused {
                self.refuse(token).await?;
            }
        }
        Ok(())
    }

    async fn send_batch(&self, batch: Batch) -> Result<(), Problem> {
        let Batch { token, listens } = batch;
        match self.submit_listens(&token, &listens).await? {
            Verdict::Refused => return self.refuse(token).await,
            Verdict::Invalid if listens.len() > 1 => {
                // One bad play spoils the whole request. Alone, the others get through.
                for listen in listens {
                    let verdict = self
                        .submit_listens(&token, std::slice::from_ref(&listen))
                        .await?;
                    if verdict == Verdict::Refused {
                        return self.refuse(token).await;
                    }
                    self.finish(vec![listen.id], verdict).await?;
                }
                Ok(())
            }
            verdict => {
                let ids = listens.iter().map(|listen| listen.id).collect();
                self.finish(ids, verdict).await
            }
        }
    }

    async fn finish(&self, listens: Vec<i64>, verdict: Verdict) -> Result<(), Problem> {
        if verdict == Verdict::Invalid {
            tracing::warn!("ListenBrainz does not accept a play, so it is not sent again");
        }
        self.db
            .write(move |connection| stored::remove(connection, &listens))
            .await?;
        Ok(())
    }

    async fn refuse(&self, token: String) -> Result<(), Problem> {
        tracing::warn!("ListenBrainz refuses the token of a user, who has to enter a new one");
        self.db
            .write(move |connection| stored::refuse(connection, &token))
            .await?;
        Ok(())
    }

    async fn submit_listens(&self, token: &str, listens: &[Listen]) -> Result<Verdict, Problem> {
        let kind = if listens.len() == 1 {
            "single"
        } else {
            "import"
        };
        let payload = listens
            .iter()
            .map(|listen| {
                json!({
                    "listened_at": listen.listened_at,
                    "track_metadata": listen.metadata,
                })
            })
            .collect();
        self.submit(token, kind, payload).await
    }

    async fn submit(
        &self,
        token: &str,
        kind: &str,
        payload: Vec<Value>,
    ) -> Result<Verdict, Problem> {
        let Some(token) = authorization(token) else {
            return Ok(Verdict::Refused);
        };
        let request = self
            .http
            .post(format!("{}/1/submit-listens", self.api))
            .header(AUTHORIZATION, token)
            .json(&json!({ "listen_type": kind, "payload": payload }));
        match self.send(request).await?.status() {
            status if status.is_success() => Ok(Verdict::Accepted),
            StatusCode::BAD_REQUEST | StatusCode::PAYLOAD_TOO_LARGE => Ok(Verdict::Invalid),
            StatusCode::UNAUTHORIZED => Ok(Verdict::Refused),
            status => Err(Problem::Status(status)),
        }
    }

    /// Sends one request at a time, and not too soon after the one before.
    async fn send(&self, request: RequestBuilder) -> Result<Response, reqwest::Error> {
        let mut next = self.next.lock().await;
        if let Some(next) = *next {
            sleep_until(next).await;
        }
        // Counts even if this request is given up.
        *next = Some(Instant::now() + PAUSE);
        let response = request.send().await;
        *next = Some(Instant::now() + PAUSE);
        response
    }
}

/// The header with the token, hidden from debug output. `None` if this cannot be a token.
fn authorization(token: &str) -> Option<HeaderValue> {
    let possible = !token.is_empty()
        && token.len() <= MAX_TOKEN_LENGTH
        && token.bytes().all(|byte| byte.is_ascii_graphic());
    let mut value = HeaderValue::from_str(&format!("Token {token}"))
        .ok()
        .filter(|_| possible)?;
    value.set_sensitive(true);
    Some(value)
}
