//! User accounts. A user is identified by issuer and subject, never by name.

use rusqlite::types::Type;
use rusqlite::{Connection, OptionalExtension, Row, params};

/// The name given to a user whose provider sends none.
const FALLBACK_USERNAME: &str = "user";

pub struct User {
    pub id: i64,
    pub username: String,
    pub display_name: String,
    pub is_admin: bool,
    pub last_login_at: Option<i64>,
    /// The group for sharing, if the provider last said that the user is in it.
    pub share_group: Option<String>,
    /// The groups named by music folders that the provider last said the user is in.
    pub folder_groups: Vec<String>,
}

impl User {
    /// The columns that `from_row` expects, from the `users` table.
    pub const COLUMNS: &str = "users.id, users.username, users.display_name, users.is_admin,
        users.last_login_at, users.share_group, users.folder_groups";

    pub fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            username: row.get(1)?,
            display_name: row.get(2)?,
            is_admin: row.get(3)?,
            last_login_at: row.get(4)?,
            share_group: row.get(5)?,
            folder_groups: folder_groups(row, 6)?,
        })
    }
}

/// Reads the column `folder_groups`.
pub fn folder_groups(row: &Row<'_>, column: usize) -> rusqlite::Result<Vec<String>> {
    let text: String = row.get(column)?;
    serde_json::from_str(&text).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(column, Type::Text, Box::new(error))
    })
}

/// A user who has not been deleted, found by name without regard to ASCII case.
pub fn find_by_name(connection: &Connection, username: &str) -> rusqlite::Result<Option<User>> {
    connection
        .query_row(
            &format!(
                "SELECT {} FROM users
                 WHERE username = ?1 COLLATE NOCASE AND deleted_at IS NULL",
                User::COLUMNS
            ),
            [username],
            User::from_row,
        )
        .optional()
}

/// Every user who has not been deleted, by name.
pub fn list(connection: &Connection) -> rusqlite::Result<Vec<User>> {
    let mut statement = connection.prepare(&format!(
        "SELECT {} FROM users WHERE deleted_at IS NULL ORDER BY username COLLATE NOCASE",
        User::COLUMNS
    ))?;
    let users = statement.query_map([], User::from_row)?;
    users.collect()
}

/// The group for sharing, if the provider last said that the user is in it.
pub fn share_group(connection: &Connection, id: i64) -> rusqlite::Result<Option<String>> {
    connection.query_row("SELECT share_group FROM users WHERE id = ?1", [id], |row| {
        row.get(0)
    })
}

/// What the provider said about the person who signed in.
pub struct Profile {
    pub issuer: String,
    pub subject: String,
    pub username: Option<String>,
    pub is_admin: bool,
    /// The configured group for sharing, if the user is in it.
    pub share_group: Option<String>,
    /// The groups named by music folders that the user is in.
    pub folder_groups: Vec<String>,
    /// SCIM is on, so the display name of a provisioned user comes from there.
    pub scim: bool,
}

/// Creates or updates the user and returns the ID, or `None` if the account is disabled.
/// Call it inside a transaction.
pub fn sign_in(
    connection: &Connection,
    profile: &Profile,
    now: i64,
) -> rusqlite::Result<Option<i64>> {
    let folder_groups = serde_json::json!(profile.folder_groups).to_string();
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
                "UPDATE users SET is_admin = ?3, sign_in_refused = 0, last_login_at = ?4,
                     share_group = ?6, folder_groups = ?7,
                     display_name = CASE
                         WHEN ?5 AND EXISTS (SELECT 1 FROM scim_profiles WHERE user_id = ?1)
                         THEN display_name ELSE coalesce(?2, display_name) END
                 WHERE id = ?1",
                params![
                    id,
                    profile.username,
                    profile.is_admin,
                    now,
                    profile.scim,
                    profile.share_group,
                    folder_groups
                ],
            )?;
            Ok(Some(id))
        }
        None => {
            let wanted = profile.username.as_deref().unwrap_or(FALLBACK_USERNAME);
            connection.execute(
                "INSERT INTO users (issuer, subject, username, display_name, is_admin,
                     created_at, last_login_at, share_group, folder_groups)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, ?7, ?8)",
                params![
                    profile.issuer,
                    profile.subject,
                    free_username(connection, wanted)?,
                    wanted,
                    profile.is_admin,
                    now,
                    profile.share_group,
                    folder_groups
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

/// Changes effective access inside the caller's transaction.
pub fn apply_active(connection: &Connection, id: i64, active: bool) -> rusqlite::Result<()> {
    let active = connection.query_row(
        "UPDATE users SET active = ?2 AND NOT EXISTS
            (SELECT 1 FROM admin_disabled_users WHERE user_id = ?1)
         WHERE id = ?1 RETURNING active",
        params![id, active],
        |row| row.get::<_, bool>(0),
    )?;
    if !active {
        connection.execute("DELETE FROM sessions WHERE user_id = ?1", [id])?;
    }
    Ok(())
}

pub struct AdminUser {
    pub user: User,
    pub active: bool,
    pub manually_disabled: bool,
    pub sign_in_refused: bool,
    pub deleted: bool,
}

/// Users the provider deleted are listed only on request.
pub fn list_for_admin(
    connection: &Connection,
    with_deleted: bool,
) -> rusqlite::Result<Vec<AdminUser>> {
    let mut statement = connection.prepare_cached(&format!(
        "SELECT {}, active, d.user_id IS NOT NULL, sign_in_refused, deleted_at IS NOT NULL
         FROM users LEFT JOIN admin_disabled_users AS d ON d.user_id = users.id
         WHERE deleted_at IS NULL OR ?1 ORDER BY username COLLATE NOCASE",
        User::COLUMNS,
    ))?;
    statement
        .query_map([with_deleted], |row| {
            Ok(AdminUser {
                user: User::from_row(row)?,
                active: row.get(7)?,
                manually_disabled: row.get(8)?,
                sign_in_refused: row.get(9)?,
                deleted: row.get(10)?,
            })
        })?
        .collect()
}

pub enum AccessChange {
    Applied,
    Forbidden,
    Missing,
}

/// A local disable wins over SCIM while both keep using the existing effective active flag.
/// With SCIM off, the provider can no longer take back its own disable or deletion, so enabling
/// a user undoes those as well.
/// The caller must hold a write transaction.
pub fn set_admin_disabled(
    connection: &Connection,
    actor: i64,
    target: i64,
    disable: bool,
    scim: bool,
) -> rusqlite::Result<AccessChange> {
    let actor_allowed: bool = connection.query_row(
        "SELECT EXISTS (SELECT 1 FROM users WHERE id = ?1
            AND is_admin = 1 AND active = 1 AND sign_in_refused = 0 AND deleted_at IS NULL)",
        [actor],
        |row| row.get(0),
    )?;
    if actor == target || !actor_allowed {
        return Ok(AccessChange::Forbidden);
    }
    let exists: bool = connection.query_row(
        "SELECT EXISTS (SELECT 1 FROM users WHERE id = ?1 AND (deleted_at IS NULL OR ?2))",
        params![target, !scim && !disable],
        |row| row.get(0),
    )?;
    if !exists {
        return Ok(AccessChange::Missing);
    }
    if disable {
        connection.execute(
            "INSERT OR IGNORE INTO admin_disabled_users (user_id) VALUES (?1)",
            [target],
        )?;
        apply_active(connection, target, false)?;
    } else if !scim {
        for change in [
            "DELETE FROM admin_disabled_users WHERE user_id = ?1",
            "UPDATE scim_profiles SET active = 1 WHERE user_id = ?1",
            "UPDATE users SET deleted_at = NULL WHERE id = ?1",
        ] {
            connection.execute(change, [target])?;
        }
        apply_active(connection, target, true)?;
    } else if connection.execute(
        "DELETE FROM admin_disabled_users WHERE user_id = ?1",
        [target],
    )? > 0
    {
        let provider_active = connection.query_row(
            "SELECT coalesce((SELECT active FROM scim_profiles WHERE user_id = ?1), 1)",
            [target],
            |row| row.get(0),
        )?;
        apply_active(connection, target, provider_active)?;
    }
    Ok(AccessChange::Applied)
}

/// Adds the first free number if the name is taken. `Ann` and `ann` count as the same name.
pub(super) fn free_username(connection: &Connection, wanted: &str) -> rusqlite::Result<String> {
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
