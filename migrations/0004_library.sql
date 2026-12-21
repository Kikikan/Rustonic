-- The shared library. Paths are relative to their music folder, with `/` between parts, so that
-- moving the whole folder to another mount point keeps every ID.

-- Kept by name when a folder leaves the configuration, so that adding it back keeps its ID.
CREATE TABLE music_folders (
    id   INTEGER PRIMARY KEY,
    name TEXT    NOT NULL UNIQUE,
    path TEXT    NOT NULL
) STRICT;

-- Images, found next to the audio files or embedded in them. One row per distinct content.
CREATE TABLE artwork (
    id        INTEGER PRIMARY KEY,
    hash      BLOB    NOT NULL UNIQUE,
    folder_id INTEGER NOT NULL REFERENCES music_folders (id) ON DELETE CASCADE,
    -- An image file, or the audio file it is embedded in.
    path      TEXT    NOT NULL,
    embedded  INTEGER NOT NULL CHECK (embedded IN (0, 1)),
    mime_type TEXT    NOT NULL
) STRICT;

-- The real folders, for browsing by folder. The root of a music folder has the path ''.
CREATE TABLE directories (
    id            INTEGER PRIMARY KEY,
    folder_id     INTEGER NOT NULL REFERENCES music_folders (id) ON DELETE CASCADE,
    parent_id     INTEGER REFERENCES directories (id) ON DELETE CASCADE,
    path          TEXT    NOT NULL,
    name          TEXT    NOT NULL,
    -- The image file chosen as the folder's cover, and what it was when it was last read.
    cover_path    TEXT,
    cover_size    INTEGER,
    cover_mtime   INTEGER,
    artwork_id    INTEGER REFERENCES artwork (id) ON DELETE SET NULL,
    missing_since INTEGER,
    UNIQUE (folder_id, path)
) STRICT;

CREATE INDEX directories_by_parent ON directories (parent_id);

CREATE TABLE artists (
    id        INTEGER PRIMARY KEY,
    name      TEXT    NOT NULL UNIQUE,
    -- Without leading articles and accents, in lower case.
    sort_name TEXT    NOT NULL,
    musicbrainz_id TEXT
) STRICT;

CREATE TABLE albums (
    id             INTEGER PRIMARY KEY,
    -- `mb:` and the MusicBrainz release ID, or `tag:` and album artist, name and year.
    group_key      TEXT    NOT NULL UNIQUE,
    name           TEXT    NOT NULL,
    sort_name      TEXT    NOT NULL,
    -- The album artists as one line of text, for display.
    artist_name    TEXT    NOT NULL,
    year           INTEGER,
    compilation    INTEGER NOT NULL CHECK (compilation IN (0, 1)),
    musicbrainz_id TEXT,
    artwork_id     INTEGER REFERENCES artwork (id) ON DELETE SET NULL,
    created_at     INTEGER NOT NULL
) STRICT;

CREATE TABLE album_artists (
    album_id  INTEGER NOT NULL REFERENCES albums (id) ON DELETE CASCADE,
    artist_id INTEGER NOT NULL REFERENCES artists (id) ON DELETE CASCADE,
    role      TEXT    NOT NULL,
    position  INTEGER NOT NULL,
    PRIMARY KEY (album_id, role, position)
) STRICT, WITHOUT ROWID;

CREATE INDEX album_artists_by_artist ON album_artists (artist_id);

CREATE TABLE genres (
    id   INTEGER PRIMARY KEY,
    name TEXT    NOT NULL UNIQUE
) STRICT;

CREATE TABLE tracks (
    id             INTEGER PRIMARY KEY,
    folder_id      INTEGER NOT NULL REFERENCES music_folders (id) ON DELETE CASCADE,
    directory_id   INTEGER NOT NULL REFERENCES directories (id),
    path           TEXT    NOT NULL,
    size           INTEGER NOT NULL,
    -- Modification time in nanoseconds since 1970.
    mtime          INTEGER NOT NULL,
    -- A hash of the size and of samples of the content, to find moved files.
    fingerprint    BLOB    NOT NULL,
    missing_since  INTEGER,
    album_id       INTEGER NOT NULL REFERENCES albums (id),
    title          TEXT    NOT NULL,
    sort_title     TEXT    NOT NULL,
    -- The track artists as one line of text, for display.
    artist_name    TEXT    NOT NULL,
    track_number   INTEGER,
    disc_number    INTEGER,
    year           INTEGER,
    duration_ms    INTEGER NOT NULL,
    bitrate        INTEGER,
    sample_rate    INTEGER,
    bit_depth      INTEGER,
    channels       INTEGER,
    suffix         TEXT    NOT NULL,
    content_type   TEXT    NOT NULL,
    musicbrainz_id TEXT,
    artwork_id     INTEGER REFERENCES artwork (id) ON DELETE SET NULL,
    created_at     INTEGER NOT NULL,
    updated_at     INTEGER NOT NULL,
    UNIQUE (folder_id, path)
) STRICT;

CREATE INDEX tracks_by_album ON tracks (album_id);
CREATE INDEX tracks_by_directory ON tracks (directory_id);
CREATE INDEX tracks_by_fingerprint ON tracks (fingerprint);

CREATE TABLE track_artists (
    track_id  INTEGER NOT NULL REFERENCES tracks (id) ON DELETE CASCADE,
    artist_id INTEGER NOT NULL REFERENCES artists (id) ON DELETE CASCADE,
    role      TEXT    NOT NULL,
    position  INTEGER NOT NULL,
    PRIMARY KEY (track_id, role, position)
) STRICT, WITHOUT ROWID;

CREATE INDEX track_artists_by_artist ON track_artists (artist_id);

CREATE TABLE track_genres (
    track_id INTEGER NOT NULL REFERENCES tracks (id) ON DELETE CASCADE,
    genre_id INTEGER NOT NULL REFERENCES genres (id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    PRIMARY KEY (track_id, position)
) STRICT, WITHOUT ROWID;

CREATE INDEX track_genres_by_genre ON track_genres (genre_id);

-- Files that could not be read, so that they are tried again only when they change.
CREATE TABLE unreadable_files (
    folder_id INTEGER NOT NULL REFERENCES music_folders (id) ON DELETE CASCADE,
    path      TEXT    NOT NULL,
    size      INTEGER NOT NULL,
    mtime     INTEGER NOT NULL,
    PRIMARY KEY (folder_id, path)
) STRICT, WITHOUT ROWID;
