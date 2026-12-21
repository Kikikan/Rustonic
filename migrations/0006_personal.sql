CREATE TABLE annotations (
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    track_id INTEGER REFERENCES tracks(id) ON DELETE CASCADE,
    album_id INTEGER REFERENCES albums(id) ON DELETE CASCADE,
    artist_id INTEGER REFERENCES artists(id) ON DELETE CASCADE,
    starred_at INTEGER,
    rating INTEGER CHECK (rating BETWEEN 1 AND 5),
    play_count INTEGER NOT NULL DEFAULT 0 CHECK (play_count >= 0),
    last_played INTEGER,
    CHECK ((track_id IS NOT NULL) + (album_id IS NOT NULL) + (artist_id IS NOT NULL) = 1),
    UNIQUE (track_id, user_id),
    UNIQUE (album_id, user_id),
    UNIQUE (artist_id, user_id)
) STRICT;

CREATE INDEX annotations_by_user ON annotations(user_id);

CREATE TABLE playlists (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    comment TEXT NOT NULL DEFAULT '',
    public INTEGER NOT NULL DEFAULT 0 CHECK (public IN (0, 1)),
    created_at INTEGER NOT NULL,
    changed_at INTEGER NOT NULL
) STRICT;

CREATE INDEX playlists_by_user ON playlists(user_id);

CREATE TABLE playlist_tracks (
    playlist_id INTEGER NOT NULL REFERENCES playlists(id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    track_id INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
    PRIMARY KEY (playlist_id, position)
) STRICT, WITHOUT ROWID;

CREATE INDEX playlist_tracks_by_track ON playlist_tracks(track_id);

CREATE TABLE play_queues (
    user_id INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    current_index INTEGER,
    position_ms INTEGER NOT NULL,
    changed_at INTEGER NOT NULL,
    changed_by TEXT NOT NULL
) STRICT;

CREATE TABLE play_queue_tracks (
    user_id INTEGER NOT NULL REFERENCES play_queues(user_id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    track_id INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
    PRIMARY KEY (user_id, position)
) STRICT, WITHOUT ROWID;

CREATE INDEX play_queue_tracks_by_track ON play_queue_tracks(track_id);

CREATE TABLE bookmarks (
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    track_id INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
    position_ms INTEGER NOT NULL,
    comment TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    changed_at INTEGER NOT NULL,
    PRIMARY KEY (user_id, track_id)
) STRICT, WITHOUT ROWID;

CREATE INDEX bookmarks_by_track ON bookmarks(track_id);

-- One timeline per player, which is an API key and the app's name. A completed report removes it
-- in the same transaction as the play count update.
CREATE TABLE now_playing (
    id INTEGER PRIMARY KEY,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    api_key_id INTEGER NOT NULL REFERENCES api_keys(id) ON DELETE CASCADE,
    track_id INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
    player TEXT NOT NULL,
    updated_ms INTEGER NOT NULL,
    position_ms INTEGER NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('starting', 'playing', 'paused')),
    rate REAL NOT NULL,
    listened_ms INTEGER NOT NULL,
    timeline INTEGER NOT NULL CHECK (timeline IN (0, 1)),
    ignore_scrobble INTEGER NOT NULL CHECK (ignore_scrobble IN (0, 1)),
    UNIQUE (api_key_id, player)
) STRICT;

CREATE INDEX now_playing_by_user ON now_playing(user_id);

CREATE INDEX now_playing_by_track ON now_playing(track_id);
