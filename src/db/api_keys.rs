//! API keys of music apps. Only their hashes are stored.

use rusqlite::{Connection, OptionalExtension, params};

use super::sessions::Hash;
use super::users;

/// A key as the account page lists it.
pub struct ApiKey {
    pub id: i64,
    pub name: String,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
}

/// The owner of a key that is not revoked.
pub struct Owner {
    pub key_id: i64,
    pub user_id: i64,
    pub username: String,
    pub is_admin: bool,
    /// The account is active, not deleted and not refused by the provider.
    pub allowed: bool,
    pub last_login_at: Option<i64>,
    pub last_used_at: Option<i64>,
    pub folder_groups: Vec<String>,
    /// When the user sync last changed what the user may use.
    pub access_changed_at: Option<i64>,
}

pub fn create(
    connection: &Connection,
    user_id: i64,
    name: &str,
    key: &Hash,
    now: i64,
) -> rusqlite::Result<()> {
    connection.execute(
        "INSERT INTO api_keys (user_id, name, key_hash, created_at) VALUES (?1, ?2, ?3, ?4)",
        params![user_id, name, key, now],
    )?;
    Ok(())
}

/// The keys that still work, newest first.
pub fn list(connection: &Connection, user_id: i64) -> rusqlite::Result<Vec<ApiKey>> {
    let mut statement = connection.prepare(
        "SELECT id, name, created_at, last_used_at FROM api_keys
         WHERE user_id = ?1 AND revoked_at IS NULL
         ORDER BY created_at DESC, id DESC",
    )?;
    let keys = statement.query_map([user_id], |row| {
        Ok(ApiKey {
            id: row.get(0)?,
            name: row.get(1)?,
            created_at: row.get(2)?,
            last_used_at: row.get(3)?,
        })
    })?;
    keys.collect()
}

/// Revokes one of the user's own keys. Returns whether there was such a key.
pub fn revoke(connection: &Connection, user_id: i64, id: i64, now: i64) -> rusqlite::Result<bool> {
    let changed = connection.execute(
        "UPDATE api_keys SET revoked_at = ?3
         WHERE id = ?1 AND user_id = ?2 AND revoked_at IS NULL",
        params![id, user_id, now],
    )?;
    Ok(changed > 0)
}

/// Finds the owner through the unique index on the hash.
pub fn find_owner(connection: &Connection, key: &Hash) -> rusqlite::Result<Option<Owner>> {
    connection
        .query_row(
            "SELECT api_keys.id, username, is_admin,
                 active = 1 AND sign_in_refused = 0 AND deleted_at IS NULL,
                 last_login_at, last_used_at, users.id, folder_groups, access_changed_at
             FROM api_keys JOIN users ON users.id = api_keys.user_id
             WHERE key_hash = ?1 AND revoked_at IS NULL",
            [key],
            |row| {
                Ok(Owner {
                    key_id: row.get(0)?,
                    user_id: row.get(6)?,
                    username: row.get(1)?,
                    is_admin: row.get(2)?,
                    allowed: row.get(3)?,
                    last_login_at: row.get(4)?,
                    last_used_at: row.get(5)?,
                    folder_groups: users::folder_groups(row, 7)?,
                    access_changed_at: row.get(8)?,
                })
            },
        )
        .optional()
}

pub fn mark_used(connection: &Connection, id: i64, now: i64) -> rusqlite::Result<()> {
    connection.execute(
        "UPDATE api_keys SET last_used_at = ?2 WHERE id = ?1",
        params![id, now],
    )?;
    Ok(())
}
