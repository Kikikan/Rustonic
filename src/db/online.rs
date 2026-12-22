//! What the internet services answered about artists and albums, including that they know nothing.

use rusqlite::{Connection, OptionalExtension, Row, params};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Artist,
    Album,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Artist => "artist",
            Self::Album => "album",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Text {
    pub text: String,
    /// The article it is from.
    pub page: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Picture {
    pub url: String,
    /// Of the content, which is also its name in the cache.
    pub hash: Vec<u8>,
    /// Names the author.
    pub page: Option<String>,
    pub licence: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub text: Option<Text>,
    pub picture: Option<Picture>,
    pub expires_at: i64,
}

const COLUMNS: &str =
    "text, text_page, picture_url, picture_hash, picture_page, picture_licence, expires_at";

fn entry(row: &Row) -> rusqlite::Result<Entry> {
    let text: Option<String> = row.get(0)?;
    let page: Option<String> = row.get(1)?;
    let url: Option<String> = row.get(2)?;
    let hash: Option<Vec<u8>> = row.get(3)?;
    let picture_page = row.get(4)?;
    let licence = row.get(5)?;
    Ok(Entry {
        text: text.zip(page).map(|(text, page)| Text { text, page }),
        picture: url.zip(hash).map(|(url, hash)| Picture {
            url,
            hash,
            page: picture_page,
            licence,
        }),
        expires_at: row.get(6)?,
    })
}

pub fn find(
    connection: &Connection,
    kind: Kind,
    musicbrainz_id: &str,
) -> rusqlite::Result<Option<Entry>> {
    connection
        .query_row(
            &format!("SELECT {COLUMNS} FROM online_info WHERE kind = ?1 AND musicbrainz_id = ?2"),
            [kind.name(), musicbrainz_id],
            entry,
        )
        .optional()
}

/// The MusicBrainz ID and picture of an artist or album in the library, if one was found before.
pub fn picture_of(
    connection: &Connection,
    kind: Kind,
    id: i64,
) -> rusqlite::Result<Option<(String, Picture)>> {
    let table = match kind {
        Kind::Artist => "artists",
        Kind::Album => "albums",
    };
    let musicbrainz_id: Option<Option<String>> = connection
        .query_row(
            &format!("SELECT lower(musicbrainz_id) FROM {table} WHERE id = ?1"),
            [id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(musicbrainz_id) = musicbrainz_id.flatten() else {
        return Ok(None);
    };
    let found = find(connection, kind, &musicbrainz_id)?;
    Ok(found
        .and_then(|entry| entry.picture)
        .map(|picture| (musicbrainz_id, picture)))
}

/// Stores the answer, and removes answers that nobody asked for since `forgotten`.
pub fn store(
    connection: &mut Connection,
    kind: Kind,
    musicbrainz_id: &str,
    entry: &Entry,
    forgotten: i64,
) -> rusqlite::Result<()> {
    let (text, text_page) = entry
        .text
        .as_ref()
        .map(|text| (&text.text, &text.page))
        .unzip();
    let picture = entry.picture.as_ref();
    let transaction = connection.transaction()?;
    transaction.execute(
        &format!(
            "INSERT OR REPLACE INTO online_info (kind, musicbrainz_id, {COLUMNS})
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)"
        ),
        params![
            kind.name(),
            musicbrainz_id,
            text,
            text_page,
            picture.map(|picture| &picture.url),
            picture.map(|picture| &picture.hash),
            picture.and_then(|picture| picture.page.as_ref()),
            picture.and_then(|picture| picture.licence.as_ref()),
            entry.expires_at,
        ],
    )?;
    transaction.execute("DELETE FROM online_info WHERE expires_at < ?1", [forgotten])?;
    transaction.commit()
}

/// After loading a picture again: its new content, or `None` if it is gone.
pub fn change_picture(
    connection: &Connection,
    kind: Kind,
    musicbrainz_id: &str,
    hash: Option<&[u8]>,
) -> rusqlite::Result<()> {
    connection.execute(
        "UPDATE online_info SET picture_hash = ?3 WHERE kind = ?1 AND musicbrainz_id = ?2",
        params![kind.name(), musicbrainz_id, hash],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_are_replaced_and_forgotten() {
        let mut connection = crate::db::in_memory();
        let full = Entry {
            text: Some(Text {
                text: "Ann sings.".to_owned(),
                page: "https://en.wikipedia.org/wiki/Ann".to_owned(),
            }),
            picture: Some(Picture {
                url: "https://upload.wikimedia.org/ann.jpg".to_owned(),
                hash: vec![1, 2],
                page: None,
                licence: Some("CC0".to_owned()),
            }),
            expires_at: 100,
        };
        let nothing = Entry {
            text: None,
            picture: None,
            expires_at: 200,
        };
        store(&mut connection, Kind::Artist, "a", &full, 0).unwrap();
        assert_eq!(find(&connection, Kind::Artist, "a").unwrap(), Some(full));
        assert_eq!(find(&connection, Kind::Album, "a").unwrap(), None);

        change_picture(&connection, Kind::Artist, "a", None).unwrap();
        let entry = find(&connection, Kind::Artist, "a").unwrap().unwrap();
        assert!(entry.text.is_some() && entry.picture.is_none());

        store(&mut connection, Kind::Album, "a", &nothing, 101).unwrap();
        assert_eq!(find(&connection, Kind::Album, "a").unwrap(), Some(nothing));
        assert_eq!(find(&connection, Kind::Artist, "a").unwrap(), None);
    }
}
