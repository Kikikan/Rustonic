//! Web sessions and sign-ins that are still under way.

use rusqlite::{Connection, OptionalExtension, params};

use super::users::User;

pub type Hash = [u8; 32];

pub struct PendingLogin {
    pub nonce: String,
    pub pkce_verifier: String,
}

/// Also removes sign-ins that were never finished.
pub fn add_pending(
    connection: &Connection,
    state: &Hash,
    login: &PendingLogin,
    now: i64,
    expires_at: i64,
) -> rusqlite::Result<()> {
    connection.execute("DELETE FROM pending_logins WHERE expires_at <= ?1", [now])?;
    connection.execute(
        "INSERT INTO pending_logins (state_hash, nonce, pkce_verifier, expires_at)
         VALUES (?1, ?2, ?3, ?4)",
        params![state, login.nonce, login.pkce_verifier, expires_at],
    )?;
    Ok(())
}

/// Returns the sign-in once and forgets it.
pub fn take_pending(
    connection: &Connection,
    state: &Hash,
    now: i64,
) -> rusqlite::Result<Option<PendingLogin>> {
    let login = connection
        .query_row(
            "DELETE FROM pending_logins WHERE state_hash = ?1
             RETURNING nonce, pkce_verifier, expires_at > ?2",
            params![state, now],
            |row| {
                let login = PendingLogin {
                    nonce: row.get(0)?,
                    pkce_verifier: row.get(1)?,
                };
                Ok((login, row.get::<_, bool>(2)?))
            },
        )
        .optional()?;
    Ok(login.and_then(|(login, valid)| valid.then_some(login)))
}

/// Also removes sessions that have expired.
pub fn create(
    connection: &Connection,
    token: &Hash,
    user_id: i64,
    now: i64,
    expires_at: i64,
) -> rusqlite::Result<()> {
    connection.execute("DELETE FROM sessions WHERE expires_at <= ?1", [now])?;
    connection.execute(
        "INSERT INTO sessions (token_hash, user_id, created_at, expires_at)
         VALUES (?1, ?2, ?3, ?4)",
        params![token, user_id, now, expires_at],
    )?;
    Ok(())
}

/// The user of a valid session, unless the account has been blocked in the meantime.
pub fn find_user(
    connection: &Connection,
    token: &Hash,
    now: i64,
) -> rusqlite::Result<Option<User>> {
    connection
        .query_row(
            &format!(
                "SELECT {} FROM sessions JOIN users ON users.id = sessions.user_id
                 WHERE token_hash = ?1 AND expires_at > ?2
                     AND active = 1 AND sign_in_refused = 0 AND deleted_at IS NULL",
                User::COLUMNS
            ),
            params![token, now],
            User::from_row,
        )
        .optional()
}

pub fn delete(connection: &Connection, token: &Hash) -> rusqlite::Result<()> {
    connection.execute("DELETE FROM sessions WHERE token_hash = ?1", [token])?;
    Ok(())
}
