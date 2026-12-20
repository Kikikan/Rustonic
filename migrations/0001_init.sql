-- Times are Unix seconds in UTC.
CREATE TABLE users (
    id              INTEGER PRIMARY KEY,
    issuer          TEXT    NOT NULL,
    subject         TEXT    NOT NULL,
    username        TEXT    NOT NULL UNIQUE,
    display_name    TEXT    NOT NULL,
    is_admin        INTEGER NOT NULL DEFAULT 0 CHECK (is_admin IN (0, 1)),
    active          INTEGER NOT NULL DEFAULT 1 CHECK (active IN (0, 1)),
    sign_in_refused INTEGER NOT NULL DEFAULT 0 CHECK (sign_in_refused IN (0, 1)),
    created_at      INTEGER NOT NULL,
    last_login_at   INTEGER,
    deleted_at      INTEGER,
    UNIQUE (issuer, subject)
) STRICT;
