//! SCIM provisioned accounts are matched to the configured issuer and exact subject.

use rusqlite::{Connection, OptionalExtension, Row, params};

use super::users::{apply_active, free_username};

pub struct User {
    pub id: i64,
    pub external_id: String,
    pub user_name: String,
    pub display_name: String,
    pub attributes: String,
    pub active: bool,
    pub created: i64,
    pub changed: i64,
}

const USER_SELECT: &str = "SELECT u.id, u.subject, coalesce(p.user_name, u.username),
            coalesce(p.display_name, u.display_name), coalesce(p.attributes, '{}'),
            coalesce(p.active, u.active OR d.user_id IS NOT NULL),
            u.created_at, coalesce(p.changed_at, u.created_at)
     FROM users AS u LEFT JOIN scim_profiles AS p ON p.user_id = u.id
     LEFT JOIN admin_disabled_users AS d ON d.user_id = u.id
     WHERE u.issuer = ?1 AND u.deleted_at IS NULL";

fn user_row(row: &Row<'_>) -> rusqlite::Result<User> {
    Ok(User {
        id: row.get(0)?,
        external_id: row.get(1)?,
        user_name: row.get(2)?,
        display_name: row.get(3)?,
        attributes: row.get(4)?,
        active: row.get(5)?,
        created: row.get(6)?,
        changed: row.get(7)?,
    })
}

pub fn user(connection: &Connection, issuer: &str, id: i64) -> rusqlite::Result<Option<User>> {
    connection
        .query_row(
            &format!("{USER_SELECT} AND u.id = ?2"),
            params![issuer, id],
            user_row,
        )
        .optional()
}

pub fn users(
    connection: &Connection,
    issuer: &str,
    offset: i64,
    count: i64,
) -> rusqlite::Result<(i64, Vec<User>)> {
    let total = connection.query_row(
        "SELECT count(*) FROM users WHERE issuer = ?1 AND deleted_at IS NULL",
        [issuer],
        |row| row.get(0),
    )?;
    let mut statement =
        connection.prepare_cached(&format!("{USER_SELECT} ORDER BY u.id LIMIT ?2 OFFSET ?3"))?;
    let rows = statement
        .query_map(params![issuer, count, offset], user_row)?
        .collect::<rusqlite::Result<_>>()?;
    Ok((total, rows))
}

pub enum Provision {
    New,
    Link(i64),
    Duplicate,
}

pub fn provision(
    connection: &Connection,
    issuer: &str,
    subject: &str,
) -> rusqlite::Result<Provision> {
    let result = connection
        .query_row(
            "SELECT u.id, u.deleted_at IS NULL AND p.user_id IS NOT NULL
         FROM users AS u LEFT JOIN scim_profiles AS p ON p.user_id = u.id
         WHERE u.issuer = ?1 AND u.subject = ?2",
            params![issuer, subject],
            |row| Ok((row.get(0)?, row.get::<_, bool>(1)?)),
        )
        .optional()?;
    Ok(match result {
        Some((_, true)) => Provision::Duplicate,
        Some((id, false)) => Provision::Link(id),
        None => Provision::New,
    })
}

pub fn user_name_taken(
    connection: &Connection,
    issuer: &str,
    subject: &str,
    name: &str,
) -> rusqlite::Result<bool> {
    connection.query_row(
        "SELECT EXISTS (SELECT 1 FROM scim_profiles AS p JOIN users AS u ON u.id = p.user_id
         WHERE u.issuer = ?1 AND u.subject <> ?2 AND u.deleted_at IS NULL
             AND p.user_name = ?3 COLLATE NOCASE)",
        params![issuer, subject, name],
        |row| row.get(0),
    )
}

pub fn create_user(
    connection: &Connection,
    issuer: &str,
    subject: &str,
    name: &str,
    now: i64,
) -> rusqlite::Result<i64> {
    connection.query_row(
        "INSERT INTO users (issuer, subject, username, display_name, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5) RETURNING id",
        params![issuer, subject, free_username(connection, name)?, name, now],
        |row| row.get(0),
    )
}

pub struct Profile<'a> {
    pub user_name: &'a str,
    pub display_name: &'a str,
    pub attributes: &'a str,
    pub active: bool,
    pub changed: i64,
}

pub fn save_user(connection: &Connection, id: i64, profile: &Profile<'_>) -> rusqlite::Result<()> {
    connection.execute(
        "INSERT INTO scim_profiles (user_id, user_name, display_name, attributes, active, changed_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT (user_id) DO UPDATE SET
           user_name = excluded.user_name, display_name = excluded.display_name, attributes = excluded.attributes,
           active = excluded.active, changed_at = excluded.changed_at",
        params![id, profile.user_name, profile.display_name, profile.attributes, profile.active, profile.changed],
    )?;
    connection.execute(
        "UPDATE users SET display_name = ?2, deleted_at = NULL WHERE id = ?1",
        params![id, profile.display_name],
    )?;
    apply_active(connection, id, profile.active)
}

pub fn delete_user(
    connection: &Connection,
    issuer: &str,
    id: i64,
    now: i64,
) -> rusqlite::Result<bool> {
    let count = connection.execute(
        "UPDATE users SET deleted_at = ?3, is_admin = 0
         WHERE id = ?1 AND issuer = ?2 AND deleted_at IS NULL",
        params![id, issuer, now],
    )?;
    if count == 0 {
        return Ok(false);
    }
    apply_active(connection, id, false)?;
    connection.execute(
        "UPDATE api_keys SET revoked_at = ?2 WHERE user_id = ?1 AND revoked_at IS NULL",
        params![id, now],
    )?;
    connection.execute("DELETE FROM scim_group_members WHERE user_id = ?1", [id])?;
    connection.execute("DELETE FROM now_playing WHERE user_id = ?1", [id])?;
    super::listenbrainz::disconnect(connection, id)?;
    super::shares::delete_all_of(connection, id)?;
    Ok(true)
}

pub struct Group {
    pub id: i64,
    pub external_id: Option<String>,
    pub display_name: String,
    pub created: i64,
    pub changed: i64,
    pub members: Vec<i64>,
}

fn group_row(row: &Row<'_>) -> rusqlite::Result<Group> {
    Ok(Group {
        id: row.get(0)?,
        external_id: row.get(1)?,
        display_name: row.get(2)?,
        created: row.get(3)?,
        changed: row.get(4)?,
        members: Vec::new(),
    })
}

fn members(connection: &Connection, group: i64) -> rusqlite::Result<Vec<i64>> {
    let mut statement = connection.prepare_cached(
        "SELECT user_id FROM scim_group_members WHERE group_id = ?1 ORDER BY user_id",
    )?;
    statement.query_map([group], |row| row.get(0))?.collect()
}

pub fn group(connection: &Connection, issuer: &str, id: i64) -> rusqlite::Result<Option<Group>> {
    let row = connection
        .query_row(
            "SELECT id, external_id, display_name, created_at, changed_at
         FROM scim_groups WHERE issuer = ?1 AND id = ?2",
            params![issuer, id],
            group_row,
        )
        .optional()?;
    row.map(|mut group| {
        group.members = members(connection, group.id)?;
        Ok(group)
    })
    .transpose()
}

pub fn groups(
    connection: &Connection,
    issuer: &str,
    offset: i64,
    count: i64,
) -> rusqlite::Result<(i64, Vec<Group>)> {
    let total = connection.query_row(
        "SELECT count(*) FROM scim_groups WHERE issuer = ?1",
        [issuer],
        |row| row.get(0),
    )?;
    let mut statement = connection.prepare_cached(
        "SELECT id, external_id, display_name, created_at, changed_at
         FROM scim_groups WHERE issuer = ?1 ORDER BY id LIMIT ?2 OFFSET ?3",
    )?;
    let mut rows = statement
        .query_map(params![issuer, count, offset], group_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for group in &mut rows {
        group.members = members(connection, group.id)?;
    }
    Ok((total, rows))
}

pub fn group_by_external(
    connection: &Connection,
    issuer: &str,
    external_id: &str,
) -> rusqlite::Result<Option<i64>> {
    connection
        .query_row(
            "SELECT id FROM scim_groups WHERE issuer = ?1 AND external_id = ?2",
            params![issuer, external_id],
            |row| row.get(0),
        )
        .optional()
}

pub fn save_group(
    connection: &Connection,
    issuer: &str,
    id: Option<i64>,
    data: &Group,
) -> rusqlite::Result<Group> {
    let id = match id {
        Some(id) => connection.query_row(
            "UPDATE scim_groups SET external_id = ?3, display_name = ?4, changed_at = ?5
             WHERE issuer = ?1 AND id = ?2 RETURNING id",
            params![
                issuer,
                id,
                data.external_id,
                data.display_name,
                data.changed
            ],
            |row| row.get(0),
        )?,
        None => connection.query_row(
            "INSERT INTO scim_groups (issuer, external_id, display_name, created_at, changed_at)
             VALUES (?1, ?2, ?3, ?4, ?4) RETURNING id",
            params![issuer, data.external_id, data.display_name, data.changed],
            |row| row.get(0),
        )?,
    };
    connection.execute("DELETE FROM scim_group_members WHERE group_id = ?1", [id])?;
    let mut insert = connection.prepare_cached("INSERT INTO scim_group_members VALUES (?1, ?2)")?;
    for member in &data.members {
        insert.execute(params![id, member])?;
    }
    group(connection, issuer, id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)
}

pub fn delete_group(connection: &Connection, issuer: &str, id: i64) -> rusqlite::Result<bool> {
    Ok(connection.execute(
        "DELETE FROM scim_groups WHERE issuer = ?1 AND id = ?2",
        params![issuer, id],
    )? > 0)
}

pub fn record_activity(connection: &Connection, issuer: &str, now: i64) -> rusqlite::Result<()> {
    connection.execute(
        "INSERT INTO scim_activity VALUES (?1, ?2)
         ON CONFLICT (issuer) DO UPDATE SET last_request = max(last_request, excluded.last_request)
         WHERE excluded.last_request > last_request",
        params![issuer, now],
    )?;
    Ok(())
}

pub fn last_activity(connection: &Connection, issuer: &str) -> rusqlite::Result<Option<i64>> {
    connection
        .query_row(
            "SELECT last_request FROM scim_activity WHERE issuer = ?1",
            [issuer],
            |row| row.get(0),
        )
        .optional()
}
