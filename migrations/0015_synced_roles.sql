-- When the user sync last changed what the user may use, so that apps load their lists again.
ALTER TABLE users ADD COLUMN access_changed_at INTEGER;
