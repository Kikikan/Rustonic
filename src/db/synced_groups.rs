//! What the groups of the user sync allow. The roles are stored with each user, so a request only
//! reads them. They follow whatever the provider said last, in a sync or at a sign-in.

use rusqlite::{Connection, params};

use super::library::id_list;
use super::users;
use crate::config::NamedGroups;

/// Whether the user `u` is in a synced group with the name `?2` of the issuer `?1`.
const IS_MEMBER: &str = "EXISTS (SELECT 1 FROM scim_group_members AS m
         JOIN scim_groups AS g ON g.id = m.group_id
         WHERE m.user_id = u.id AND g.issuer = ?1 AND g.display_name = ?2)";

/// The synced groups with this name. The sync allows more than one.
fn ids(connection: &Connection, issuer: &str, name: &str) -> rusqlite::Result<Vec<i64>> {
    let mut statement = connection.prepare_cached(
        "SELECT id FROM scim_groups WHERE issuer = ?1 AND display_name = ?2 ORDER BY id",
    )?;
    statement
        .query_map([issuer, name], |row| row.get(0))?
        .collect()
}

/// The groups from the configuration that the sync does not have, such as misspelled ones.
pub fn missing(
    connection: &Connection,
    issuer: &str,
    named: &NamedGroups,
) -> rusqlite::Result<Vec<String>> {
    let mut missing = Vec::new();
    for name in named.names() {
        if ids(connection, issuer, name)?.is_empty() {
            missing.push(name.to_owned());
        }
    }
    Ok(missing)
}

/// Gives the members of the group its roles and takes them from everyone else whom the sync
/// knows. `former` are the members before a change. A group that is gone has no members.
/// Call it inside a transaction.
pub fn apply(
    connection: &Connection,
    issuer: &str,
    named: &NamedGroups,
    name: &str,
    former: &[i64],
    now: i64,
) -> rusqlite::Result<()> {
    if !named.names().contains(name) {
        return Ok(());
    }
    // People whom the sync has never mentioned keep what their sign-in gave them.
    let mut statement = connection.prepare(&format!(
        "SELECT u.id, {IS_MEMBER} AS member FROM users AS u
         WHERE u.issuer = ?1 AND u.deleted_at IS NULL
             AND (member OR u.id IN ({}) OR u.id IN (SELECT user_id FROM scim_profiles))",
        id_list(former)
    ))?;
    let known: Vec<(i64, bool)> = statement
        .query_map([issuer, name], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut changed = 0;
    for (user, member) in known {
        changed += usize::from(set_roles(connection, named, name, user, member, now)?);
    }
    if changed > 0 {
        tracing::info!("the user sync changed the access of {changed} user(s)");
    }
    Ok(())
}

/// For the start of the server. The provider does not send unchanged groups again, but the
/// configuration may name others than before.
pub fn apply_all(
    connection: &Connection,
    issuer: &str,
    named: &NamedGroups,
    now: i64,
) -> rusqlite::Result<()> {
    for name in named.names() {
        if !ids(connection, issuer, name)?.is_empty() {
            apply(connection, issuer, named, name, &[], now)?;
        }
    }
    Ok(())
}

/// Brings a sign-in and the synced groups together. `claims` are the groups that the provider named
/// just now, which is newer than the last sync, so the synced groups are corrected. Providers that
/// compare their groups with ours then notice what they have to send. Without claims, the synced
/// groups count. Call it inside a transaction.
pub fn signed_in(
    connection: &Connection,
    issuer: &str,
    named: &NamedGroups,
    subject: &str,
    claims: Option<&[String]>,
    now: i64,
) -> rusqlite::Result<()> {
    let user: Option<i64> = connection.query_row(
        "SELECT max(id) FROM users WHERE issuer = ?1 AND subject = ?2 AND deleted_at IS NULL
             AND id IN (SELECT user_id FROM scim_profiles UNION
                 SELECT user_id FROM scim_group_members)",
        [issuer, subject],
        |row| row.get(0),
    )?;
    let Some(user) = user else {
        return Ok(());
    };
    for name in named.names() {
        let groups = ids(connection, issuer, name)?;
        let Some(first) = groups.first() else {
            continue;
        };
        let mut member: bool = connection.query_row(
            &format!("SELECT {IS_MEMBER} FROM users AS u WHERE u.id = ?3"),
            params![issuer, name, user],
            |row| row.get(0),
        )?;
        if let Some(claims) = claims {
            let claimed = claims.iter().any(|group| group == name);
            if claimed && !member {
                connection.execute(
                    "INSERT INTO scim_group_members (group_id, user_id) VALUES (?1, ?2)",
                    [*first, user],
                )?;
            } else if !claimed && member {
                connection.execute(
                    &format!(
                        "DELETE FROM scim_group_members WHERE user_id = ?1 AND group_id IN ({})",
                        id_list(&groups)
                    ),
                    [user],
                )?;
            }
            member = claimed;
        }
        set_roles(connection, named, name, user, member, now)?;
    }
    Ok(())
}

/// Gives or takes everything that one group stands for. Returns whether that changed anything.
fn set_roles(
    connection: &Connection,
    named: &NamedGroups,
    name: &str,
    user: i64,
    member: bool,
    now: i64,
) -> rusqlite::Result<bool> {
    let is = |group: &Option<String>| group.as_deref() == Some(name);
    let (old_admin, old_share, old_folders, old_refused) = connection.query_row(
        "SELECT is_admin, share_group, folder_groups, sign_in_refused FROM users WHERE id = ?1",
        [user],
        |row| {
            Ok((
                row.get::<_, bool>(0)?,
                row.get::<_, Option<String>>(1)?,
                users::folder_groups(row, 2)?,
                row.get::<_, bool>(3)?,
            ))
        },
    )?;
    let admin = if is(&named.admin) { member } else { old_admin };
    let share = if is(&named.share) {
        member.then(|| name.to_owned())
    } else {
        old_share.clone()
    };
    let mut folders = old_folders.clone();
    if named.folders.iter().any(|group| group == name) {
        if !member {
            folders.retain(|group| group != name);
        } else if !folders.iter().any(|group| group == name) {
            folders.push(name.to_owned());
        }
    }
    let refused = if is(&named.allowed) {
        !member
    } else {
        old_refused
    };
    let library_changed = admin != old_admin || folders != old_folders;
    if !library_changed && share == old_share && refused == old_refused {
        return Ok(false);
    }
    connection.execute(
        "UPDATE users SET is_admin = ?2, share_group = ?3, folder_groups = ?4,
             sign_in_refused = ?5,
             access_changed_at = CASE WHEN ?6 THEN ?7 ELSE access_changed_at END
         WHERE id = ?1",
        params![
            user,
            admin,
            share,
            serde_json::json!(folders).to_string(),
            refused,
            library_changed,
            now
        ],
    )?;
    if refused {
        connection.execute("DELETE FROM sessions WHERE user_id = ?1", [user])?;
    }
    Ok(true)
}
