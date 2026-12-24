-- Links to songs. The link is computed from the selector and a key that is not in the database, so
-- that a copy of the database opens no share.
CREATE TABLE shares (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id      INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    selector     BLOB    NOT NULL UNIQUE,
    -- Made while sharing was public. Others always need a sign-in.
    public       INTEGER NOT NULL CHECK (public IN (0, 1)),
    description  TEXT    NOT NULL,
    created_at   INTEGER NOT NULL,
    expires_at   INTEGER NOT NULL,
    last_visited INTEGER,
    visit_count  INTEGER NOT NULL DEFAULT 0
) STRICT;

CREATE INDEX shares_by_user ON shares (user_id);

-- The songs as they were when the share was made. An album that grows does not change its share.
CREATE TABLE share_tracks (
    share_id INTEGER NOT NULL REFERENCES shares (id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    track_id INTEGER NOT NULL REFERENCES tracks (id) ON DELETE CASCADE,
    PRIMARY KEY (share_id, position)
) STRICT, WITHOUT ROWID;

CREATE INDEX share_tracks_by_track ON share_tracks (track_id);

-- The configured group for sharing, if the user was in it at the last sign-in. The name is kept, so
-- that members of an earlier group may not share after the setting changes.
ALTER TABLE users ADD COLUMN share_group TEXT;
