//! Creating, checking and revoking API keys.

use std::time::Duration;

use rusqlite::Connection;

use crate::db::api_keys::{self, Owner};

use super::{hash, random_token};

/// Makes keys recognizable, for example by secret scanners.
pub const PREFIX: &str = "rustonic_";

/// The last-used date is written at most this often per key, in seconds, so that a busy music
/// app does not write to the database with every request.
pub const USE_PRECISION: i64 = 60 * 60;

/// The longest name a key may have, in characters.
pub const MAX_NAME_LENGTH: usize = 100;

/// What checking a key found.
pub enum Check {
    /// Unknown or revoked.
    Unknown,
    /// The account is disabled, deleted or refused by the provider.
    Blocked,
    /// The owner has not signed in on the web for longer than `max_login_age`.
    Paused,
    Valid {
        owner: Owner,
        /// The last-used date is out of date and should be written.
        mark_used: bool,
    },
}

/// Creates a key and stores its hash. Returns the key, which is never shown again.
/// `name` must already be checked with `clean_name`.
pub fn create(
    connection: &Connection,
    user_id: i64,
    name: &str,
    now: i64,
) -> Result<String, CreateError> {
    let key = format!("{PREFIX}{}", random_token()?);
    api_keys::create(connection, user_id, name, &hash(&key), now)?;
    Ok(key)
}

pub enum CreateError {
    Random(getrandom::Error),
    Database(rusqlite::Error),
}

impl From<getrandom::Error> for CreateError {
    fn from(error: getrandom::Error) -> Self {
        Self::Random(error)
    }
}

impl From<rusqlite::Error> for CreateError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Database(error)
    }
}

impl std::fmt::Display for CreateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Random(error) => write!(f, "cannot create a random key: {error}"),
            Self::Database(error) => write!(f, "database error: {error}"),
        }
    }
}

/// The name without surrounding space, if it is neither empty nor too long.
pub fn clean_name(name: &str) -> Option<&str> {
    let name = name.trim();
    let length = name.chars().count();
    (1..=MAX_NAME_LENGTH).contains(&length).then_some(name)
}

/// Finds the owner of a key and decides whether it may be used now.
pub fn check(
    connection: &Connection,
    key: &str,
    now: i64,
    max_login_age: Option<Duration>,
) -> rusqlite::Result<Check> {
    let Some(owner) = api_keys::find_owner(connection, &hash(key))? else {
        return Ok(Check::Unknown);
    };
    if !owner.allowed {
        return Ok(Check::Blocked);
    }
    if paused_at(owner.last_login_at, max_login_age).is_some_and(|at| now >= at) {
        return Ok(Check::Paused);
    }
    let mark_used = owner
        .last_used_at
        .is_none_or(|used| now - used >= USE_PRECISION);
    Ok(Check::Valid { owner, mark_used })
}

/// When the user's keys pause, if `max_login_age` is set: Unix seconds.
pub fn paused_at(last_login_at: Option<i64>, max_login_age: Option<Duration>) -> Option<i64> {
    let age = i64::try_from(max_login_age?.as_secs()).unwrap_or(i64::MAX);
    Some(last_login_at.map_or(i64::MIN, |login| login.saturating_add(age)))
}

#[cfg(test)]
mod tests {
    use rusqlite::params;

    use super::*;
    use crate::db::users::{Profile, sign_in};

    const NOW: i64 = 1_000_000;
    const DAY: u64 = 24 * 60 * 60;

    fn database() -> (Connection, i64) {
        let connection = crate::db::in_memory();
        let profile = Profile {
            issuer: "https://id".to_owned(),
            subject: "1".to_owned(),
            username: Some("ann".to_owned()),
            is_admin: false,
            share_group: None,
            folder_groups: Vec::new(),
            scim: false,
        };
        let id = sign_in(&connection, &profile, NOW).unwrap().unwrap();
        (connection, id)
    }

    fn checked(connection: &Connection, key: &str, now: i64, age: Option<u64>) -> Check {
        check(connection, key, now, age.map(Duration::from_secs)).unwrap()
    }

    #[test]
    fn keys_are_random_prefixed_and_stored_only_as_hashes() {
        let (connection, user) = database();
        let first = create(&connection, user, "phone", NOW).ok().unwrap();
        let second = create(&connection, user, "phone", NOW).ok().unwrap();
        assert_ne!(first, second);
        assert!(first.starts_with(PREFIX));
        assert_eq!(first.len(), PREFIX.len() + 43);
        let stored: Vec<u8> = connection
            .query_row("SELECT key_hash FROM api_keys LIMIT 1", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(stored.len(), 32);
        assert!(matches!(
            checked(&connection, &first, NOW, None),
            Check::Valid { .. }
        ));
    }

    #[test]
    fn unknown_revoked_and_blocked_keys_do_not_work() {
        let (connection, user) = database();
        let key = create(&connection, user, "phone", NOW).ok().unwrap();
        assert!(matches!(
            checked(&connection, "rustonic_x", NOW, None),
            Check::Unknown
        ));

        connection
            .execute("UPDATE users SET sign_in_refused = 1", [])
            .unwrap();
        assert!(matches!(
            checked(&connection, &key, NOW, None),
            Check::Blocked
        ));
        connection
            .execute("UPDATE users SET sign_in_refused = 0, active = 0", [])
            .unwrap();
        assert!(matches!(
            checked(&connection, &key, NOW, None),
            Check::Blocked
        ));
        connection
            .execute("UPDATE users SET active = 1, deleted_at = 1", [])
            .unwrap();
        assert!(matches!(
            checked(&connection, &key, NOW, None),
            Check::Blocked
        ));
        connection
            .execute("UPDATE users SET deleted_at = NULL", [])
            .unwrap();
        assert!(matches!(
            checked(&connection, &key, NOW, None),
            Check::Valid { .. }
        ));

        let id: i64 = connection
            .query_row("SELECT id FROM api_keys", [], |row| row.get(0))
            .unwrap();
        assert!(!api_keys::revoke(&connection, user + 1, id, NOW).unwrap());
        assert!(matches!(
            checked(&connection, &key, NOW, None),
            Check::Valid { .. }
        ));
        assert!(api_keys::revoke(&connection, user, id, NOW).unwrap());
        assert!(!api_keys::revoke(&connection, user, id, NOW).unwrap());
        assert!(matches!(
            checked(&connection, &key, NOW, None),
            Check::Unknown
        ));
    }

    #[test]
    fn keys_pause_exactly_at_the_login_age() {
        let (connection, user) = database();
        let key = create(&connection, user, "phone", NOW).ok().unwrap();
        let age = 90 * DAY;
        let limit = NOW + i64::try_from(age).unwrap();
        assert!(matches!(
            checked(&connection, &key, limit - 1, Some(age)),
            Check::Valid { .. }
        ));
        assert!(matches!(
            checked(&connection, &key, limit, Some(age)),
            Check::Paused
        ));
        assert!(matches!(
            checked(&connection, &key, limit * 10, None),
            Check::Valid { .. }
        ));
        assert_eq!(
            paused_at(Some(NOW), Some(Duration::from_secs(age))),
            Some(limit)
        );
        assert_eq!(paused_at(Some(NOW), None), None);

        connection
            .execute("UPDATE users SET last_login_at = NULL", [])
            .unwrap();
        assert!(matches!(
            checked(&connection, &key, NOW, Some(age)),
            Check::Paused
        ));
        assert_eq!(
            paused_at(None, Some(Duration::from_secs(age))),
            Some(i64::MIN)
        );

        let huge = Some(u64::MAX);
        connection
            .execute("UPDATE users SET last_login_at = ?1", [NOW])
            .unwrap();
        assert!(matches!(
            checked(&connection, &key, i64::MAX - 1, huge),
            Check::Valid { .. }
        ));
    }

    #[test]
    fn last_use_is_written_at_most_once_an_hour() {
        let (connection, user) = database();
        let key = create(&connection, user, "phone", NOW).ok().unwrap();
        let mark = |now| match checked(&connection, &key, now, None) {
            Check::Valid { mark_used, owner } => {
                assert_eq!(owner.username, "ann");
                mark_used
            }
            _ => panic!("the key should work"),
        };
        assert!(mark(NOW));
        connection
            .execute("UPDATE api_keys SET last_used_at = ?1", params![NOW])
            .unwrap();
        assert!(!mark(NOW + 59 * 60));
        assert!(!mark(NOW + USE_PRECISION - 1));
        assert!(mark(NOW + USE_PRECISION));
        assert_eq!(USE_PRECISION, 60 * 60);
    }

    #[test]
    fn creation_errors_say_what_failed() {
        let random = CreateError::Random(getrandom::Error::UNSUPPORTED).to_string();
        assert!(
            random.starts_with("cannot create a random key: "),
            "{random}"
        );
        let database = CreateError::Database(rusqlite::Error::QueryReturnedNoRows).to_string();
        assert!(database.starts_with("database error: "), "{database}");
    }

    #[test]
    fn names_are_trimmed_and_limited() {
        assert_eq!(clean_name("  phone "), Some("phone"));
        assert_eq!(clean_name("   "), None);
        assert_eq!(clean_name(""), None);
        let longest = "é".repeat(MAX_NAME_LENGTH);
        assert_eq!(clean_name(&longest), Some(longest.as_str()));
        assert_eq!(clean_name(&format!("{longest}x")), None);
    }
}
