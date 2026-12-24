-- The groups named by music folders that the user was in at the last sign-in, as a JSON list.
ALTER TABLE users ADD COLUMN folder_groups TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(folder_groups));

-- To check that a user may see an image.
CREATE INDEX tracks_by_artwork ON tracks (artwork_id);
CREATE INDEX directories_by_artwork ON directories (artwork_id);
