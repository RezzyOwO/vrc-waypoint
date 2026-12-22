-- Who was removed from a hub, and when. An invite made before that moment no longer lets them back
-- in; a newer one does. Goes away with the hub or the account.
CREATE TABLE hub_bans (
  hub_id      TEXT NOT NULL REFERENCES hubs(id) ON DELETE CASCADE,
  account_id  TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  created_at  INTEGER NOT NULL,
  PRIMARY KEY (hub_id, account_id)
);
CREATE INDEX hub_bans_account ON hub_bans(account_id);

-- Every sync looks for global hubs; this keeps that from reading the whole table.
CREATE INDEX hubs_global ON hubs(id) WHERE kind = 'global';
-- Account deletion and the data export look up invites by their maker.
CREATE INDEX invites_creator ON invites(created_by);
