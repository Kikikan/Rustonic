-- Upstream attributes are separate from the stable username used by music apps.
CREATE TABLE scim_profiles (
    user_id INTEGER PRIMARY KEY REFERENCES users (id) ON DELETE CASCADE,
    user_name TEXT NOT NULL,
    display_name TEXT NOT NULL,
    attributes TEXT NOT NULL CHECK (json_valid(attributes)),
    active INTEGER NOT NULL CHECK (active IN (0, 1)),
    changed_at INTEGER NOT NULL
) STRICT;

CREATE INDEX scim_profiles_by_name ON scim_profiles(user_name COLLATE NOCASE);

-- A local administrator's disable survives a provider's next sync.
CREATE TABLE admin_disabled_users (
    user_id INTEGER PRIMARY KEY REFERENCES users (id) ON DELETE CASCADE
) STRICT;

CREATE TABLE scim_groups (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    issuer TEXT NOT NULL,
    external_id TEXT,
    display_name TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    changed_at INTEGER NOT NULL,
    UNIQUE (issuer, external_id)
) STRICT;

CREATE TABLE scim_group_members (
    group_id INTEGER NOT NULL REFERENCES scim_groups (id) ON DELETE CASCADE,
    user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    PRIMARY KEY (group_id, user_id)
) STRICT, WITHOUT ROWID;

CREATE INDEX scim_members_by_user ON scim_group_members(user_id);

CREATE TABLE scim_activity (
    issuer TEXT PRIMARY KEY,
    last_request INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
