-- Totals kept by the scanner, so that lists do not count tracks with every request, and
-- text for searching without regard to accents and case.

ALTER TABLE albums ADD COLUMN song_count INTEGER NOT NULL DEFAULT 0;
ALTER TABLE albums ADD COLUMN duration_ms INTEGER NOT NULL DEFAULT 0;
-- The first genre of the first track, for lists that show one genre.
ALTER TABLE albums ADD COLUMN genre TEXT;
-- Name and album artists, without accents, in lower case.
ALTER TABLE albums ADD COLUMN search_text TEXT NOT NULL DEFAULT '';

-- Albums with visible tracks on which the artist is an album artist.
ALTER TABLE artists ADD COLUMN album_count INTEGER NOT NULL DEFAULT 0;
ALTER TABLE artists ADD COLUMN search_text TEXT NOT NULL DEFAULT '';

-- Title, artists and album, without accents, in lower case.
ALTER TABLE tracks ADD COLUMN search_text TEXT NOT NULL DEFAULT '';

-- The next scan reads every file again, which fills the new columns.
UPDATE tracks SET mtime = 0;
