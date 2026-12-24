//! Whose eyes the library is seen through. Every query for a user takes a `Viewer`, so that music
//! folders the user may not use cannot be forgotten.

use super::library::{
    ALBUM_ARTWORK, ALBUM_DURATION, ALBUM_GENRE, ALBUM_SONG_COUNT, ARTIST_ALBUM_COUNT, id_list,
};

#[derive(Clone, Debug)]
pub struct Viewer {
    user: i64,
    /// The music folders this user may use, or `None` for all of them.
    folders: Option<Vec<i64>>,
}

impl Viewer {
    pub fn new(user: i64, folders: Option<Vec<i64>>) -> Self {
        Self { user, folders }
    }

    pub fn user(&self) -> i64 {
        self.user
    }

    pub fn may_use(&self, folder: i64) -> bool {
        self.folders
            .as_ref()
            .is_none_or(|folders| folders.contains(&folder))
    }

    /// The query, seeing only what this user may see. It must not start with `WITH`.
    pub fn query(&self, sql: &str) -> String {
        match self.tables() {
            Some(tables) => format!("WITH {tables} {sql}"),
            None => sql.to_owned(),
        }
    }

    /// Replacements for the tables of the library, for a `WITH` clause. They have the same names, so
    /// they apply to the whole query with its subqueries, and albums and artists count only what
    /// is shown. SQLite works them into the query, so the indexes are still used. Whoever may use
    /// every folder needs none of this and gets the stored totals.
    pub fn tables(&self) -> Option<String> {
        let folders = id_list(self.folders.as_ref()?);
        Some(format!(
            "tracks AS NOT MATERIALIZED
                 (SELECT * FROM main.tracks WHERE folder_id IN ({folders})),
             directories AS NOT MATERIALIZED
                 (SELECT * FROM main.directories WHERE folder_id IN ({folders})),
             albums AS NOT MATERIALIZED
                 (SELECT id, group_key, name, sort_name, artist_name, year, compilation,
                      musicbrainz_id, created_at, search_text,
                      {ALBUM_ARTWORK} AS artwork_id, {ALBUM_SONG_COUNT} AS song_count,
                      {ALBUM_DURATION} AS duration_ms, {ALBUM_GENRE} AS genre
                  FROM main.albums),
             artists AS NOT MATERIALIZED
                 (SELECT id, name, sort_name, musicbrainz_id, search_text,
                      {ARTIST_ALBUM_COUNT} AS album_count
                  FROM main.artists)"
        ))
    }
}
