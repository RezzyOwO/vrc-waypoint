-- Admin stats and announcements.

-- When an account last synced (updated at most every 10 minutes): daily and monthly users.
ALTER TABLE accounts ADD COLUMN last_seen INTEGER NOT NULL DEFAULT 0;
UPDATE accounts SET last_seen = last_login;

CREATE TABLE announcements (
  id          TEXT PRIMARY KEY,
  level       TEXT NOT NULL CHECK (level IN ('info','warning','critical')),
  title       TEXT NOT NULL,
  body        TEXT NOT NULL,
  link        TEXT,
  starts_at   INTEGER NOT NULL,
  ends_at     INTEGER NOT NULL,
  created_at  INTEGER NOT NULL
);
CREATE INDEX announcements_ends ON announcements(ends_at);
