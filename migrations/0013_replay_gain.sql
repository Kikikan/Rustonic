-- How loud a song and its album are, from the tags: the change in dB that makes them as loud as
-- others, and the highest sample, where 1 is full scale.
ALTER TABLE tracks ADD COLUMN track_gain REAL;
ALTER TABLE tracks ADD COLUMN album_gain REAL;
ALTER TABLE tracks ADD COLUMN track_peak REAL;
ALTER TABLE tracks ADD COLUMN album_peak REAL;

-- The next scan reads every file again.
UPDATE tracks SET mtime = 0;
