-- Discord login is mandatory: an account is a Discord identity plus a device key.
ALTER TABLE accounts ADD COLUMN discord_id TEXT;
ALTER TABLE accounts ADD COLUMN discord_name TEXT NOT NULL DEFAULT '';
CREATE UNIQUE INDEX accounts_discord ON accounts(discord_id) WHERE discord_id IS NOT NULL;

-- One-time codes handed to the app through the loopback redirect (valid 2 minutes, used once).
CREATE TABLE discord_codes (
  code_hash   TEXT PRIMARY KEY,                -- sha256 of the code, hex
  discord_id  TEXT NOT NULL,
  name        TEXT NOT NULL,
  challenge   TEXT NOT NULL,                   -- PKCE: base64url(sha256(verifier)) from the app
  expires_at  INTEGER NOT NULL
);
CREATE INDEX discord_codes_expiry ON discord_codes(expires_at);
