-- Waypoint server schema. Times are Unix seconds. IDs are random hex.

CREATE TABLE accounts (
  id            TEXT PRIMARY KEY,
  pubkey        TEXT NOT NULL UNIQUE,          -- Ed25519, base64url
  usr_id        TEXT NOT NULL,                 -- claimed VRChat id, unverified
  display_name  TEXT NOT NULL,                 -- claimed, unverified
  created_at    INTEGER NOT NULL,
  last_login    INTEGER NOT NULL
);

CREATE TABLE sessions (
  token_hash  TEXT PRIMARY KEY,                -- sha256 of the token, hex
  account_id  TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  created_at  INTEGER NOT NULL,
  expires_at  INTEGER NOT NULL
);
CREATE INDEX sessions_account ON sessions(account_id);
CREATE INDEX sessions_expiry ON sessions(expires_at);

CREATE TABLE hubs (
  id          TEXT PRIMARY KEY,
  name        TEXT NOT NULL,
  kind        TEXT NOT NULL CHECK (kind IN ('hub','global')),
  owner_id    TEXT NOT NULL,                   -- account that made it (developer for global)
  location    TEXT NOT NULL,                   -- canonical VRChat location
  rev         INTEGER NOT NULL DEFAULT 1,      -- bumps on any change to the hub or its members
  created_at  INTEGER NOT NULL,
  updated_at  INTEGER NOT NULL
);
CREATE INDEX hubs_owner ON hubs(owner_id, kind);

CREATE TABLE members (
  hub_id      TEXT NOT NULL REFERENCES hubs(id) ON DELETE CASCADE,
  account_id  TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  role        TEXT NOT NULL CHECK (role IN ('owner','admin','member')),
  joined_at   INTEGER NOT NULL,
  PRIMARY KEY (hub_id, account_id)
);
CREATE INDEX members_account ON members(account_id);

CREATE TABLE invites (
  id          TEXT PRIMARY KEY,
  hub_id      TEXT NOT NULL REFERENCES hubs(id) ON DELETE CASCADE,
  code_hash   TEXT NOT NULL UNIQUE,            -- sha256 of the normalised code, hex
  created_by  TEXT NOT NULL,
  created_at  INTEGER NOT NULL,
  expires_at  INTEGER NOT NULL,
  max_uses    INTEGER NOT NULL,
  uses        INTEGER NOT NULL DEFAULT 0,
  revoked     INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX invites_hub ON invites(hub_id);

-- Who is around right now: one row per account, coarse state only, no world or player data.
CREATE TABLE presence (
  account_id      TEXT PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
  state           TEXT NOT NULL,               -- launcher | in_game | home
  home_in         TEXT NOT NULL DEFAULT '[]',  -- hub ids whose home instance I am in
  appear_offline  INTEGER NOT NULL DEFAULT 0,
  seen_at         INTEGER NOT NULL
);
CREATE INDEX presence_seen ON presence(seen_at);
