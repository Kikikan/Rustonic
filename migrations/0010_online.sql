-- What the internet services know about an artist or album, by MusicBrainz ID. A row without a text
-- and a picture means that nothing was found. The pictures themselves are in the cache.
CREATE TABLE online_info (
    kind            TEXT    NOT NULL CHECK (kind IN ('artist', 'album')),
    -- In lower case.
    musicbrainz_id  TEXT    NOT NULL,
    text            TEXT,
    -- The article the text is from.
    text_page       TEXT,
    -- Where to load the picture again if the cache no longer has it.
    picture_url     TEXT,
    picture_hash    BLOB,
    -- The page that names the author, and the licence.
    picture_page    TEXT,
    picture_licence TEXT,
    -- When the services are asked again.
    expires_at      INTEGER NOT NULL,
    PRIMARY KEY (kind, musicbrainz_id)
) STRICT, WITHOUT ROWID;
