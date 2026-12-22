-- Global hubs spread over several instances (`Home`, `Home-2`, ...).

-- People per instance before the next one opens. 0 = the default (rules.rs).
ALTER TABLE hubs ADD COLUMN per_instance INTEGER NOT NULL DEFAULT 0;

-- Who is in, or on the way to, which instance of a global hub. One row per account and hub, so
-- nobody can take up more than one place. Rows older than a few minutes don't count; the daily
-- cleanup deletes them.
CREATE TABLE seats (
  account_id  TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  hub_id      TEXT NOT NULL REFERENCES hubs(id) ON DELETE CASCADE,
  number      INTEGER NOT NULL,
  inside      INTEGER NOT NULL DEFAULT 0,      -- 0 = on the way, 1 = the app saw them there
  seen_at     INTEGER NOT NULL,
  PRIMARY KEY (account_id, hub_id)
);
CREATE INDEX seats_hub ON seats(hub_id, seen_at);
CREATE INDEX seats_seen ON seats(seen_at);

-- Instances that VRChat reports as closed, by the account whose app saw it.
CREATE TABLE closed_instances (
  hub_id      TEXT NOT NULL REFERENCES hubs(id) ON DELETE CASCADE,
  number      INTEGER NOT NULL,
  account_id  TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  seen_at     INTEGER NOT NULL,
  PRIMARY KEY (hub_id, number, account_id)
);
CREATE INDEX closed_instances_account ON closed_instances(account_id);
