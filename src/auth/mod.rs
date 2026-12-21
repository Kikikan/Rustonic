//! Signing in through the OpenID Connect provider, and web sessions.

pub mod api_keys;
mod oidc;
pub mod rest;
mod routes;
mod session;

pub use oidc::Oidc;
pub use routes::router;
pub use session::{CurrentUser, require_same_origin};

use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};

use crate::db::sessions::Hash;

/// 32 random bytes from the operating system, as text.
fn random_token() -> Result<String, getrandom::Error> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes)?;
    Ok(BASE64_URL_SAFE_NO_PAD.encode(bytes))
}

/// The form in which tokens are stored. A fast hash is enough, because they are random.
fn hash(token: &str) -> Hash {
    Sha256::digest(token).into()
}

/// Unix time in seconds.
pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| elapsed.as_secs().try_into().ok())
        .unwrap_or_default()
}

/// Unix time in milliseconds for playback reports and scrobbles.
pub fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| elapsed.as_millis().try_into().ok())
        .unwrap_or_default()
}
