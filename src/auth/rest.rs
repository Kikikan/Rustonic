//! Signs in `/rest` requests. Only this module can create a `RestUser`, so a handler that takes
//! one cannot run for a request that was not signed in.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::http::HeaderMap;

use crate::AppState;
use crate::config::Network;
use crate::db::api_keys as stored_keys;
use crate::db::viewer::Viewer;
use crate::subsonic::{ApiError, Params};

use super::api_keys::{self, Check};
use super::now;

/// Failed attempts allowed per client address and window.
const MAX_FAILURES: u32 = 10;
pub const FAILURE_WINDOW: Duration = Duration::from_secs(60);
/// Above this many tracked addresses, the expired ones are forgotten.
const TRACKED_ADDRESSES: usize = 10_000;

/// The user a music app signed in as.
#[derive(Debug)]
pub struct RestUser {
    viewer: Viewer,
    key_id: i64,
    username: String,
    is_admin: bool,
    access_since: i64,
}

impl RestUser {
    pub fn id(&self) -> i64 {
        self.viewer.user()
    }

    /// What of the library this user may see.
    pub fn viewer(&self) -> &Viewer {
        &self.viewer
    }

    /// The API key this request came with.
    pub fn key_id(&self) -> i64 {
        self.key_id
    }

    pub fn username(&self) -> &str {
        &self.username
    }

    pub fn is_admin(&self) -> bool {
        self.is_admin
    }

    /// When a sign-in or the user sync last decided what this user may use, in Unix seconds.
    pub fn access_since(&self) -> i64 {
        self.access_since
    }
}

/// Why a request was not signed in.
#[derive(Debug)]
pub enum Refusal {
    /// A Subsonic error, answered with HTTP 200.
    Api(ApiError),
    /// Too many failed attempts from this address: HTTP 429.
    TooMany,
}

impl From<ApiError> for Refusal {
    fn from(error: ApiError) -> Self {
        Self::Api(error)
    }
}

/// Signs in with the API key in the parameters.
pub async fn authenticate(
    state: &AppState,
    params: &Params,
    client: IpAddr,
) -> Result<RestUser, Refusal> {
    let help = || format!("{}/account", state.config.public_url);
    let key = choose_mechanism(params, help)?.to_owned();
    if state.failures.is_blocked(client, Instant::now()) {
        return Err(Refusal::TooMany);
    }
    let max_login_age = state.config.oidc.max_login_age;
    let checked = state
        .db
        .read(move |connection| api_keys::check(connection, &key, now(), max_login_age))
        .await
        .map_err(|error| {
            tracing::error!("cannot check an API key: {error}");
            ApiError::generic("The server cannot check API keys right now.")
        })?;
    let owner = match checked {
        Check::Valid { owner, mark_used } => {
            if mark_used {
                let id = owner.key_id;
                let written = state
                    .db
                    .write(move |connection| stored_keys::mark_used(connection, id, now()))
                    .await;
                if let Err(error) = written {
                    tracing::warn!("cannot note the use of an API key: {error}");
                }
            }
            owner
        }
        Check::Unknown => {
            state.failures.record(client, Instant::now());
            return Err(ApiError::new(44, "Invalid API key").into());
        }
        Check::Blocked => {
            return Err(ApiError::new(44, "Invalid API key: the account is disabled").into());
        }
        Check::Paused => {
            let message = "This API key is paused, because you have not signed in on the web \
                           page for too long. Sign in there to resume it.";
            return Err(ApiError::new(44, message).with_help(help()).into());
        }
    };
    Ok(RestUser {
        viewer: state
            .library
            .viewer(owner.user_id, owner.is_admin, &owner.folder_groups),
        key_id: owner.key_id,
        username: owner.username,
        is_admin: owner.is_admin,
        access_since: owner
            .last_login_at
            .max(owner.access_changed_at)
            .unwrap_or(0),
    })
}

/// Returns the API key, or the error that the other parameters call for.
fn choose_mechanism(params: &Params, help: impl Fn() -> String) -> Result<&str, ApiError> {
    let legacy = ["u", "p", "t", "s"].iter().any(|name| params.has(name));
    match params.get("apiKey") {
        Some(_) if legacy => Err(ApiError::new(
            43,
            "Multiple conflicting authentication mechanisms provided: send apiKey without u, \
             p, t or s",
        )),
        Some(key) => Ok(key),
        None if params.has("t") || params.has("s") => Err(ApiError::new(
            41,
            "Token authentication is not supported. Create an API key on your account page and \
             sign in with it.",
        )
        .with_help(help())),
        None if params.has("p") => Err(ApiError::new(
            42,
            "Password authentication is not supported. Create an API key on your account page \
             and sign in with it.",
        )
        .with_help(help())),
        None => Err(ApiError::missing("apiKey")),
    }
}

/// The address of the client: the connection's, or the one a trusted proxy reports.
pub fn client_address(peer: SocketAddr, headers: &HeaderMap, trusted: &[Network]) -> IpAddr {
    let is_trusted = |address: IpAddr| trusted.iter().any(|network| network.contains(address));
    let mut client = peer.ip().to_canonical();
    if !is_trusted(client) {
        return client;
    }
    // Each proxy appends the address it received the request from, so the first untrusted
    // address from the right is the client. Everything left of it could be made up.
    let forwarded: Vec<&str> = headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .collect();
    for entry in forwarded.iter().rev() {
        let Ok(address) = entry.parse::<IpAddr>() else {
            break;
        };
        client = address.to_canonical();
        if !is_trusted(client) {
            break;
        }
    }
    client
}

/// Counts failed attempts per client address in fixed windows.
#[derive(Default)]
pub struct FailureLimit {
    windows: Mutex<HashMap<IpAddr, Window>>,
}

struct Window {
    started: Instant,
    failures: u32,
}

impl Window {
    fn is_current(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.started) < FAILURE_WINDOW
    }
}

impl FailureLimit {
    pub fn is_blocked(&self, client: IpAddr, now: Instant) -> bool {
        let windows = self.windows.lock().unwrap_or_else(PoisonError::into_inner);
        windows
            .get(&client)
            .is_some_and(|window| window.is_current(now) && window.failures >= MAX_FAILURES)
    }

    pub fn record(&self, client: IpAddr, now: Instant) {
        let mut windows = self.windows.lock().unwrap_or_else(PoisonError::into_inner);
        if windows.len() >= TRACKED_ADDRESSES {
            windows.retain(|_, window| window.is_current(now));
        }
        let window = windows.entry(client).or_insert(Window {
            started: now,
            failures: 0,
        });
        if !window.is_current(now) {
            *window = Window {
                started: now,
                failures: 0,
            };
        }
        window.failures += 1;
    }

    #[cfg(test)]
    fn tracked(&self) -> usize {
        self.windows.lock().unwrap().len()
    }
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    fn params(query: &str) -> Params {
        Params::parse(Some(query), None)
    }

    fn code(query: &str) -> i64 {
        let params = params(query);
        let result = choose_mechanism(&params, || "help".to_owned());
        let error = result.unwrap_err();
        let has_help = error.help_url.as_deref() == Some("help");
        assert_eq!(has_help, matches!(error.code, 41 | 42), "{query}");
        error.code
    }

    #[test]
    fn mechanisms_are_chosen_like_the_spec_says() {
        let params = params("apiKey=k&c=app");
        assert_eq!(choose_mechanism(&params, String::new).unwrap(), "k");
        assert_eq!(code("apiKey=k&u=ann"), 43);
        assert_eq!(code("apiKey=k&p=x"), 43);
        assert_eq!(code("apiKey=k&t=x"), 43);
        assert_eq!(code("apiKey=k&s=x"), 43);
        assert_eq!(code("u=ann&t=x&s=y"), 41);
        assert_eq!(code("u=ann&t=x"), 41);
        assert_eq!(code("u=ann&s=y"), 41);
        assert_eq!(code("u=ann&p=x&t=x"), 41);
        assert_eq!(code("u=ann&p=x"), 42);
        assert_eq!(code("p=x"), 42);
        assert_eq!(code("u=ann"), 10);
        assert_eq!(code("c=app"), 10);
    }

    fn network(text: &str) -> Network {
        let (address, prefix) = text.split_once('/').unwrap();
        Network {
            address: address.parse().unwrap(),
            prefix: prefix.parse().unwrap(),
        }
    }

    fn client(peer: &str, forwarded: &[&str]) -> String {
        let mut headers = HeaderMap::new();
        for value in forwarded {
            headers.append("x-forwarded-for", HeaderValue::from_str(value).unwrap());
        }
        let trusted = [network("10.0.0.0/8"), network("fd00::/8")];
        client_address(peer.parse().unwrap(), &headers, &trusted).to_string()
    }

    #[test]
    fn forwarded_addresses_count_only_from_trusted_proxies() {
        assert_eq!(client("1.2.3.4:5", &["9.9.9.9"]), "1.2.3.4");
        assert_eq!(client("10.0.0.1:5", &[]), "10.0.0.1");
        assert_eq!(client("10.0.0.1:5", &["9.9.9.9"]), "9.9.9.9");
        assert_eq!(client("10.0.0.1:5", &["6.6.6.6, 9.9.9.9"]), "9.9.9.9");
        assert_eq!(
            client("10.0.0.1:5", &["6.6.6.6", "9.9.9.9, 10.0.0.2"]),
            "9.9.9.9"
        );
        assert_eq!(client("10.0.0.1:5", &["10.0.0.3, 10.0.0.2"]), "10.0.0.3");
        assert_eq!(
            client("10.0.0.1:5", &["6.6.6.6, junk, 10.0.0.2"]),
            "10.0.0.2"
        );
        assert_eq!(client("[::ffff:10.0.0.1]:5", &["9.9.9.9"]), "9.9.9.9");
        assert_eq!(client("[::ffff:1.2.3.4]:5", &[]), "1.2.3.4");
        assert_eq!(client("[fd00::1]:5", &["2001:db8::1"]), "2001:db8::1");
        assert_eq!(client("10.0.0.1:5", &["::ffff:9.9.9.9"]), "9.9.9.9");
    }

    #[test]
    fn failures_block_an_address_for_the_rest_of_the_window() {
        let limit = FailureLimit::default();
        let start = Instant::now();
        let ann: IpAddr = "1.1.1.1".parse().unwrap();
        let bob: IpAddr = "2.2.2.2".parse().unwrap();
        for _ in 0..MAX_FAILURES - 1 {
            limit.record(ann, start);
        }
        assert!(!limit.is_blocked(ann, start));
        limit.record(ann, start);
        assert!(limit.is_blocked(ann, start));
        assert!(!limit.is_blocked(bob, start));
        let almost = start + FAILURE_WINDOW - Duration::from_millis(1);
        assert!(limit.is_blocked(ann, almost));
        let later = start + FAILURE_WINDOW;
        assert!(!limit.is_blocked(ann, later));

        // A new window starts counting from zero.
        limit.record(ann, later);
        assert!(!limit.is_blocked(ann, later));
        for _ in 0..MAX_FAILURES - 1 {
            limit.record(ann, later);
        }
        assert!(limit.is_blocked(ann, later));
    }

    #[test]
    fn expired_addresses_are_forgotten_when_there_are_many() {
        let limit = FailureLimit::default();
        let start = Instant::now();
        let address = |n: usize| IpAddr::from([10, 0, (n / 256) as u8, (n % 256) as u8]);
        for n in 0..TRACKED_ADDRESSES {
            limit.record(address(n), start);
        }
        assert_eq!(limit.tracked(), TRACKED_ADDRESSES);
        let later = start + FAILURE_WINDOW;
        limit.record(address(TRACKED_ADDRESSES), later);
        assert_eq!(limit.tracked(), 1);
    }

    #[test]
    fn current_addresses_are_kept_when_there_are_many() {
        let limit = FailureLimit::default();
        let start = Instant::now();
        let address = |n: usize| IpAddr::from([10, 0, (n / 256) as u8, (n % 256) as u8]);
        for n in 0..TRACKED_ADDRESSES {
            limit.record(address(n), start);
        }
        limit.record(address(TRACKED_ADDRESSES), start);
        assert_eq!(limit.tracked(), TRACKED_ADDRESSES + 1);
    }
}
