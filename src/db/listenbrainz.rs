//! The users' ListenBrainz accounts and the plays that still have to be sent there.

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};

use crate::library::tags::is_musicbrainz_id;
use crate::library::{UNKNOWN_ALBUM, UNKNOWN_ARTIST};

/// The oldest time that ListenBrainz accepts, in October 2002.
const OLDEST_LISTEN: i64 = 1_033_430_400;
/// Apps choose their name themselves, so it could be of any length.
const MAX_PLAYER_NAME: usize = 100;

/// The account and the user may be used right now.
const USABLE: &str = "refused = 0 AND active = 1 AND sign_in_refused = 0 AND deleted_at IS NULL";

/// An account as the account page shows it.
pub struct Account {
    pub name: String,
    pub refused: bool,
    /// How many plays still have to be sent.
    pub waiting: i64,
}

pub struct Listen {
    pub id: i64,
    pub listened_at: i64,
    pub metadata: Value,
}

/// Plays of one user.
pub struct Batch {
    pub token: String,
    pub listens: Vec<Listen>,
}

pub fn account(connection: &Connection, user: i64) -> rusqlite::Result<Option<Account>> {
    connection
        .query_row(
            "SELECT name, refused, (SELECT count(*) FROM listens WHERE user_id = ?1)
             FROM listenbrainz_accounts WHERE user_id = ?1",
            [user],
            |row| {
                Ok(Account {
                    name: row.get(0)?,
                    refused: row.get(1)?,
                    waiting: row.get(2)?,
                })
            },
        )
        .optional()
}

/// Waiting plays stay if it is the same account with a new token. Otherwise they are removed, so
/// that they do not end up in someone else's history.
pub fn connect(
    connection: &mut Connection,
    user: i64,
    token: &str,
    name: &str,
) -> rusqlite::Result<()> {
    let transaction = connection.transaction()?;
    transaction.execute(
        "DELETE FROM listenbrainz_accounts WHERE user_id = ?1 AND name <> ?2",
        params![user, name],
    )?;
    transaction.execute(
        "INSERT INTO listenbrainz_accounts (user_id, token, name) VALUES (?1, ?2, ?3)
         ON CONFLICT (user_id) DO UPDATE SET token = excluded.token, refused = 0",
        params![user, token, name],
    )?;
    transaction.commit()
}

/// Forgets the token and the plays that were not sent.
pub fn disconnect(connection: &Connection, user: i64) -> rusqlite::Result<()> {
    connection.execute(
        "DELETE FROM listenbrainz_accounts WHERE user_id = ?1",
        [user],
    )?;
    Ok(())
}

/// The user's token, if there is one that may be used.
pub fn token(connection: &Connection, user: i64) -> rusqlite::Result<Option<String>> {
    connection
        .query_row(
            &format!(
                "SELECT token FROM listenbrainz_accounts JOIN users ON users.id = user_id
                 WHERE user_id = ?1 AND {USABLE}"
            ),
            [user],
            |row| row.get(0),
        )
        .optional()
}

/// ListenBrainz does not accept the token. Does nothing if the user has a new one by now.
pub fn refuse(connection: &Connection, token: &str) -> rusqlite::Result<()> {
    connection.execute(
        "UPDATE listenbrainz_accounts SET refused = 1 WHERE token = ?1",
        [token],
    )?;
    Ok(())
}

/// Stores a play to be sent, if the user has connected an account. Call it in the transaction
/// that counts the play.
pub fn queue(
    connection: &Connection,
    user: i64,
    track: i64,
    listened_at: i64,
    player: &str,
) -> rusqlite::Result<()> {
    let connected = connection
        .prepare_cached("SELECT EXISTS (SELECT 1 FROM listenbrainz_accounts WHERE user_id = ?1)")?
        .query_row([user], |row| row.get::<_, bool>(0))?;
    if !connected || listened_at < OLDEST_LISTEN {
        return Ok(());
    }
    if let Some(metadata) = metadata(connection, track, player)? {
        connection.execute(
            "INSERT INTO listens (user_id, listened_at, metadata) VALUES (?1, ?2, ?3)",
            params![user, listened_at, metadata.to_string()],
        )?;
    }
    Ok(())
}

/// Describes a song as ListenBrainz wants it. `None` if the song is gone or has no artist, without
/// which ListenBrainz cannot tell what it is.
pub fn metadata(
    connection: &Connection,
    track: i64,
    player: &str,
) -> rusqlite::Result<Option<Value>> {
    let mut artists = connection.prepare_cached(
        "SELECT artists.musicbrainz_id FROM track_artists
         JOIN artists ON artists.id = artist_id
         WHERE track_id = ?1 AND role = 'artist' ORDER BY position",
    )?;
    // Some of the artists' IDs would look like all of them.
    let artists: Option<Vec<String>> = artists
        .query_map([track], |row| row.get::<_, Option<String>>(0))?
        .collect::<rusqlite::Result<_>>()?;
    let song = connection
        .query_row(
            "SELECT title, tracks.artist_name, albums.name, tracks.duration_ms, track_number,
                 tracks.musicbrainz_id, albums.musicbrainz_id
             FROM tracks JOIN albums ON albums.id = album_id WHERE tracks.id = ?1",
            [track],
            |row| {
                let id = |id: Option<String>| id.filter(|id| is_musicbrainz_id(id));
                let mut info = Map::new();
                info.insert("submission_client".into(), "Rustonic".into());
                info.insert(
                    "submission_client_version".into(),
                    env!("CARGO_PKG_VERSION").into(),
                );
                let player: String = player.chars().take(MAX_PLAYER_NAME).collect();
                if !player.is_empty() {
                    info.insert("media_player".into(), player.into());
                }
                let duration: i64 = row.get(3)?;
                if duration > 0 {
                    info.insert("duration_ms".into(), duration.into());
                }
                if let Some(number) = row.get::<_, Option<i64>>(4)? {
                    info.insert("tracknumber".into(), number.into());
                }
                if let Some(id) = id(row.get(5)?) {
                    info.insert("recording_mbid".into(), id.into());
                }
                if let Some(id) = id(row.get(6)?) {
                    info.insert("release_mbid".into(), id.into());
                }
                if let Some(artists) = artists.filter(|artists| !artists.is_empty()) {
                    info.insert("artist_mbids".into(), artists.into());
                }
                let artist: String = row.get(1)?;
                let album: String = row.get(2)?;
                let mut song = json!({
                    "artist_name": artist,
                    "track_name": row.get::<_, String>(0)?,
                    "additional_info": info,
                });
                if album != UNKNOWN_ALBUM {
                    song["release_name"] = album.into();
                }
                Ok((artist != UNKNOWN_ARTIST).then_some(song))
            },
        )
        .optional()?;
    Ok(song.flatten())
}

/// The plays that wait longest, all of the same user.
pub fn next_batch(connection: &Connection, limit: usize) -> rusqlite::Result<Option<Batch>> {
    // One statement, so that plays and token belong together even if the user changes them now.
    let mut statement = connection.prepare_cached(&format!(
        "SELECT listens.id, listened_at, metadata, token
         FROM listens JOIN listenbrainz_accounts USING (user_id)
         WHERE user_id = (
             SELECT user_id FROM listens JOIN listenbrainz_accounts USING (user_id)
             JOIN users ON users.id = user_id WHERE {USABLE} ORDER BY listens.id LIMIT 1)
         ORDER BY listens.id LIMIT ?1"
    ))?;
    let mut rows = statement.query([i64::try_from(limit).unwrap_or(i64::MAX)])?;
    let mut batch: Option<Batch> = None;
    while let Some(row) = rows.next()? {
        let listen = Listen {
            id: row.get(0)?,
            listened_at: row.get(1)?,
            metadata: serde_json::from_str(row.get_ref(2)?.as_str()?).unwrap_or_default(),
        };
        match &mut batch {
            Some(batch) => batch.listens.push(listen),
            None => {
                batch = Some(Batch {
                    token: row.get(3)?,
                    listens: vec![listen],
                });
            }
        }
    }
    Ok(batch)
}

/// Removes plays that were sent, or that ListenBrainz does not want.
pub fn remove(connection: &mut Connection, listens: &[i64]) -> rusqlite::Result<()> {
    let transaction = connection.transaction()?;
    for id in listens {
        transaction.execute("DELETE FROM listens WHERE id = ?1", [id])?;
    }
    transaction.commit()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn add_listen(connection: &Connection, user: i64, at: i64) {
        connection
            .execute(
                "INSERT INTO listens (user_id, listened_at, metadata) VALUES (?1, ?2, '{}')",
                [user, at],
            )
            .unwrap();
    }

    fn times(connection: &Connection) -> (String, Vec<i64>) {
        next_batch(connection, 2)
            .unwrap()
            .map(|batch| {
                let times = batch.listens.iter().map(|listen| listen.listened_at);
                (batch.token, times.collect())
            })
            .unwrap_or_default()
    }

    #[test]
    fn plays_wait_for_a_token_that_works() {
        let mut connection = crate::db::in_memory();
        connection
            .execute_batch(
                "INSERT INTO users (id, issuer, subject, username, display_name, is_admin, created_at)
                 VALUES (1, 'i', '1', 'ann', 'Ann', 0, 0), (2, 'i', '2', 'bob', 'Bob', 0, 0)",
            )
            .unwrap();
        connect(&mut connection, 1, "a", "ann").unwrap();
        connect(&mut connection, 2, "b", "bob").unwrap();
        for (user, at) in [(1, 10), (2, 20), (1, 30), (1, 40)] {
            add_listen(&connection, user, at);
        }
        assert_eq!(times(&connection), ("a".to_owned(), vec![10, 30]));

        refuse(&connection, "a").unwrap();
        assert_eq!(token(&connection, 1).unwrap(), None);
        assert!(account(&connection, 1).unwrap().unwrap().refused);
        assert_eq!(times(&connection), ("b".to_owned(), vec![20]));

        // Nothing is sent for a disabled user.
        connection
            .execute("UPDATE users SET active = 0 WHERE id = 2", [])
            .unwrap();
        assert_eq!(token(&connection, 2).unwrap(), None);
        assert_eq!(times(&connection), (String::new(), vec![]));

        // A new token of the same account sends what waited, another account must not get it.
        connect(&mut connection, 1, "c", "ann").unwrap();
        assert_eq!(times(&connection), ("c".to_owned(), vec![10, 30]));
        connect(&mut connection, 1, "d", "someone").unwrap();
        assert_eq!(account(&connection, 1).unwrap().unwrap().waiting, 0);
        assert_eq!(token(&connection, 1).unwrap().as_deref(), Some("d"));

        assert!(crate::db::scim::delete_user(&connection, "i", 1, 0).unwrap());
        assert!(account(&connection, 1).unwrap().is_none());
    }
}
