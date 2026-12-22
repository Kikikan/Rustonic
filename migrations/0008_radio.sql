-- Internet radio stations, shared by all users. Apps open the addresses, the server never does.
CREATE TABLE radio_stations (
    -- Never reused, so that an app cannot take a new station for one it remembers.
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    name         TEXT NOT NULL,
    stream_url   TEXT NOT NULL,
    homepage_url TEXT
) STRICT;
