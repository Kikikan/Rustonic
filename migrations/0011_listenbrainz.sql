-- The ListenBrainz accounts that users connected. The token is needed for every request, so it
-- cannot be stored as a hash.
CREATE TABLE listenbrainz_accounts (
    user_id INTEGER PRIMARY KEY REFERENCES users (id) ON DELETE CASCADE,
    token   TEXT    NOT NULL,
    -- The account's name there.
    name    TEXT    NOT NULL,
    -- ListenBrainz no longer accepts the token.
    refused INTEGER NOT NULL DEFAULT 0 CHECK (refused IN (0, 1))
) STRICT;

-- Plays that ListenBrainz has not confirmed yet. IDs are never used again, so that a confirmed
-- play cannot be mistaken for a later one.
CREATE TABLE listens (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id     INTEGER NOT NULL REFERENCES listenbrainz_accounts (user_id) ON DELETE CASCADE,
    -- When the song started, in seconds since 1970.
    listened_at INTEGER NOT NULL,
    -- The song in the JSON form of ListenBrainz, as it was tagged when it was played.
    metadata    TEXT    NOT NULL
) STRICT;

CREATE INDEX listens_by_user ON listens (user_id);

-- When the song started. `updated_ms` is the time of the last report.
ALTER TABLE now_playing ADD COLUMN started_ms INTEGER NOT NULL DEFAULT 0;
UPDATE now_playing SET started_ms = updated_ms;
