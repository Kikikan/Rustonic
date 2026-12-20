//! User accounts. A user is identified by issuer and subject, never by name.

use rusqlite::{Connection, OptionalExtension, Row, params};

/// The name given to a user whose provider sends none.
const FALLBACK_USERNAME: &str = "user";

pub struct User {
    pub username: String,
    pub display_name: String,
    pub is_admin: bool,
}

impl User {
    /// Expects the columns `username`, `display_name` and `is_admin`.
    pub fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            username: row.get("username")?,
            display_name: row.get("display_name")?,
            is_admin: row.get("is_admin")?,
        })
    }
}

/// What the provider said about the person who signed in.
pub struct Profile {
    pub issuer: String,
    pub subject: String,
    pub username: Option<String>,
    pub is_admin: bool,
}

/// Creates or updates the user and returns the ID, or `None` if the account is disabled.
/// Call it inside a transaction.
pub fn sign_in(
    connection: &Connection,
    profile: &Profile,
    now: i64,
) -> rusqlite::Result<Option<i64>> {
    let known = connection
        .query_row(
            "SELECT id, active = 1 AND deleted_at IS NULL FROM users
             WHERE issuer = ?1 AND subject = ?2",
            [&profile.issuer, &profile.subject],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, bool>(1)?)),
        )
        .optional()?;
    match known {
        Some((_, false)) => Ok(None),
        Some((id, true)) => {
            // The username stays, so that music apps keep working after a rename.
            connection.execute(
                "UPDATE users SET display_name = coalesce(?2, display_name), is_admin = ?3,
                     sign_in_refused = 0, last_login_at = ?4
                 WHERE id = ?1",
                params![id, profile.username, profile.is_admin, now],
            )?;
            Ok(Some(id))
        }
        None => {
            let wanted = profile.username.as_deref().unwrap_or(FALLBACK_USERNAME);
            connection.execute(
                "INSERT INTO users (issuer, subject, username, display_name, is_admin,
                     created_at, last_login_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
                params![
                    profile.issuer,
                    profile.subject,
                    free_username(connection, wanted)?,
                    wanted,
                    profile.is_admin,
                    now
                ],
            )?;
            Ok(Some(connection.last_insert_rowid()))
        }
    }
}

/// Blocks a known user whom the provider's groups no longer let in, until a sign-in succeeds.
/// Call it inside a transaction.
pub fn refuse(connection: &Connection, issuer: &str, subject: &str) -> rusqlite::Result<()> {
    connection.execute(
        "DELETE FROM sessions WHERE user_id IN
             (SELECT id FROM users WHERE issuer = ?1 AND subject = ?2)",
        [issuer, subject],
    )?;
    connection.execute(
        "UPDATE users SET sign_in_refused = 1 WHERE issuer = ?1 AND subject = ?2",
        [issuer, subject],
    )?;
    Ok(())
}

/// Adds the first free number if the name is taken. `Ann` and `ann` count as the same name.
fn free_username(connection: &Connection, wanted: &str) -> rusqlite::Result<String> {
    let mut taken = connection
        .prepare("SELECT EXISTS (SELECT 1 FROM users WHERE username = ?1 COLLATE NOCASE)")?;
    let mut name = wanted.to_owned();
    let mut number = 2;
    while taken.query_row([&name], |row| row.get(0))? {
        name = format!("{wanted}{number}");
        number += 1;
    }
    Ok(name)
}
