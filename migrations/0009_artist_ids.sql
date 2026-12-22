-- The scanner now reads the MusicBrainz IDs of artists. The next scan reads every file again.
UPDATE tracks SET mtime = 0;
