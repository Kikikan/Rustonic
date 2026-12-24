//! Shared songs. Users change only their own shares, and administrators can also delete others.

use rusqlite::{Connection, OptionalExtension, Row, params};

use super::users;
use super::viewer::Viewer;

pub const SELECTOR_LENGTH: usize = 16;
/// The random part of a link that finds its share.
pub type Selector = [u8; SELECTOR_LENGTH];

/// Expired shares are kept this long, in seconds, so that their owners can extend them.
const KEEP_EXPIRED: i64 = 30 * 24 * 60 * 60;

pub struct Share {
    pub id: i64,
    pub selector: Selector,
    pub public: bool,
    pub description: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub last_visited: Option<i64>,
    pub visit_count: i64,
}

const COLUMNS: &str = "shares.id, selector, public, description, shares.created_at, expires_at,
        last_visited, visit_count";

impl Share {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            selector: row.get(1)?,
            public: row.get(2)?,
            description: row.get(3)?,
            created_at: row.get(4)?,
            expires_at: row.get(5)?,
            last_visited: row.get(6)?,
            visit_count: row.get(7)?,
        })
    }
}

pub struct NewShare {
    pub selector: Selector,
    pub public: bool,
    pub description: String,
    pub expires_at: i64,
}

/// Also removes shares that expired long ago. Call it inside a transaction.
pub fn create(
    connection: &Connection,
    user: i64,
    share: &NewShare,
    tracks: &[i64],
    now: i64,
) -> rusqlite::Result<i64> {
    connection.execute(
        "DELETE FROM shares WHERE expires_at <= ?1",
        [now - KEEP_EXPIRED],
    )?;
    let id = connection.query_row(
        "INSERT INTO shares (user_id, selector, public, description, created_at, expires_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6) RETURNING id",
        params![
            user,
            share.selector,
            share.public,
            share.description,
            now,
            share.expires_at
        ],
        |row| row.get(0),
    )?;
    let mut statement = connection.prepare_cached(
        "INSERT INTO share_tracks (share_id, position, track_id) VALUES (?1, ?2, ?3)",
    )?;
    for (position, track) in (1_i64..).zip(tracks) {
        statement.execute(params![id, position, track])?;
    }
    Ok(id)
}

/// The user's shares, newest first, or only the one given.
pub fn list(connection: &Connection, user: i64, only: Option<i64>) -> rusqlite::Result<Vec<Share>> {
    let mut statement = connection.prepare_cached(&format!(
        "SELECT {COLUMNS} FROM shares WHERE user_id = ?1 AND (?2 IS NULL OR id = ?2)
         ORDER BY id DESC"
    ))?;
    statement
        .query_map(params![user, only], Share::from_row)?
        .collect()
}

/// The tracks of a share that its owner may still see, in order.
pub fn tracks(connection: &Connection, owner: &Viewer, share: i64) -> rusqlite::Result<Vec<i64>> {
    let mut statement = connection.prepare_cached(&owner.query(
        "SELECT track_id FROM share_tracks JOIN tracks ON tracks.id = track_id
         WHERE share_id = ?1 AND missing_since IS NULL ORDER BY position",
    ))?;
    statement.query_map([share], |row| row.get(0))?.collect()
}

/// Changes one of the user's own shares. Returns whether there was such a share.
pub fn update(
    connection: &Connection,
    user: i64,
    id: i64,
    description: Option<&str>,
    expires_at: Option<i64>,
) -> rusqlite::Result<bool> {
    let changed = connection.execute(
        "UPDATE shares SET description = coalesce(?3, description),
             expires_at = coalesce(?4, expires_at)
         WHERE id = ?1 AND user_id = ?2",
        params![id, user, description, expires_at],
    )?;
    Ok(changed > 0)
}

/// Deletes one of the user's own shares. Returns whether there was such a share.
pub fn delete(connection: &Connection, user: i64, id: i64) -> rusqlite::Result<bool> {
    let changed = connection.execute(
        "DELETE FROM shares WHERE id = ?1 AND user_id = ?2",
        [id, user],
    )?;
    Ok(changed > 0)
}

/// Deletes anyone's share, for administrators.
pub fn delete_any(connection: &Connection, id: i64) -> rusqlite::Result<bool> {
    Ok(connection.execute("DELETE FROM shares WHERE id = ?1", [id])? > 0)
}

pub fn delete_all_of(connection: &Connection, user: i64) -> rusqlite::Result<()> {
    connection.execute("DELETE FROM shares WHERE user_id = ?1", [user])?;
    Ok(())
}

/// Everyone's shares with their owners, newest first.
pub fn list_for_admin(connection: &Connection) -> rusqlite::Result<Vec<(Share, String)>> {
    let mut statement = connection.prepare_cached(&format!(
        "SELECT {COLUMNS}, username FROM shares JOIN users ON users.id = user_id
         ORDER BY shares.id DESC"
    ))?;
    statement
        .query_map([], |row| Ok((Share::from_row(row)?, row.get(8)?)))?
        .collect()
}

/// A share that someone opens, and what its owner may do.
pub struct Opened {
    pub share: Share,
    pub owner: i64,
    pub owner_is_admin: bool,
    pub owner_folder_groups: Vec<String>,
    pub owner_last_login: Option<i64>,
    pub owner_group: Option<String>,
}

/// Finds a share that has not expired and whose owner is not blocked.
pub fn open(
    connection: &Connection,
    selector: &Selector,
    now: i64,
) -> rusqlite::Result<Option<Opened>> {
    connection
        .query_row(
            &format!(
                "SELECT {COLUMNS}, last_login_at, share_group,
                     users.id, is_admin, folder_groups
                 FROM shares JOIN users ON users.id = user_id
                 WHERE selector = ?1 AND expires_at > ?2
                     AND active = 1 AND sign_in_refused = 0 AND deleted_at IS NULL"
            ),
            params![selector, now],
            |row| {
                Ok(Opened {
                    share: Share::from_row(row)?,
                    owner_last_login: row.get(8)?,
                    owner_group: row.get(9)?,
                    owner: row.get(10)?,
                    owner_is_admin: row.get(11)?,
                    owner_folder_groups: users::folder_groups(row, 12)?,
                })
            },
        )
        .optional()
}

/// A song as visitors see it.
pub struct Song {
    pub position: i64,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub artwork_id: Option<i64>,
}

/// The songs of a share that its owner may still see.
pub fn songs(connection: &Connection, owner: &Viewer, share: i64) -> rusqlite::Result<Vec<Song>> {
    let mut statement = connection.prepare_cached(&owner.query(
        "SELECT position, title, tracks.artist_name, albums.name,
             coalesce(directories.artwork_id, tracks.artwork_id, albums.artwork_id)
         FROM share_tracks JOIN tracks ON tracks.id = track_id
             JOIN albums ON albums.id = tracks.album_id
             JOIN directories ON directories.id = tracks.directory_id
         WHERE share_id = ?1 AND tracks.missing_since IS NULL ORDER BY position",
    ))?;
    statement
        .query_map([share], |row| {
            Ok(Song {
                position: row.get(0)?,
                title: row.get(1)?,
                artist: row.get(2)?,
                album: row.get(3)?,
                artwork_id: row.get(4)?,
            })
        })?
        .collect()
}

/// The track at a position of a share. This is the only way from a link to a file.
pub fn track_at(
    connection: &Connection,
    share: i64,
    position: i64,
) -> rusqlite::Result<Option<i64>> {
    connection
        .query_row(
            "SELECT track_id FROM share_tracks WHERE share_id = ?1 AND position = ?2",
            [share, position],
            |row| row.get(0),
        )
        .optional()
}

pub fn count_visit(connection: &Connection, id: i64, now: i64) -> rusqlite::Result<()> {
    connection.execute(
        "UPDATE shares SET visit_count = visit_count + 1, last_visited = ?2 WHERE id = ?1",
        [id, now],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::scim;
    use crate::db::users::{Profile, sign_in};

    const NOW: i64 = 100_000_000;

    fn share(selector: u8, expires_at: i64) -> NewShare {
        NewShare {
            selector: [selector; SELECTOR_LENGTH],
            public: true,
            description: String::new(),
            expires_at,
        }
    }

    #[test]
    fn shares_end_with_their_time_and_their_owner() {
        let connection = crate::db::in_memory();
        let profile = Profile {
            issuer: "https://id".to_owned(),
            subject: "1".to_owned(),
            username: None,
            is_admin: false,
            share_group: Some("sharers".to_owned()),
            folder_groups: Vec::new(),
            scim: true,
        };
        let user = sign_in(&connection, &profile, NOW).unwrap().unwrap();
        create(&connection, user, &share(1, NOW + 10), &[], NOW).unwrap();
        let is_open = |at| open(&connection, &[1; SELECTOR_LENGTH], at).unwrap();
        let opened = is_open(NOW + 9).unwrap();
        assert_eq!(opened.owner_group.as_deref(), Some("sharers"));
        assert_eq!(opened.owner_last_login, Some(NOW));
        assert!(is_open(NOW + 10).is_none());

        // An expired share can be extended for a while, and then it is removed.
        let count = || list(&connection, user, None).unwrap().len();
        let late = NOW + 10 + KEEP_EXPIRED;
        create(&connection, user, &share(2, late + 9), &[], late - 1).unwrap();
        assert_eq!(count(), 2);
        create(&connection, user, &share(3, late + 9), &[], late).unwrap();
        assert_eq!(count(), 2);

        // The provider's deletion cannot be undone for shares, like for keys.
        assert!(scim::delete_user(&connection, "https://id", user, late).unwrap());
        assert_eq!(count(), 0);
    }
}
