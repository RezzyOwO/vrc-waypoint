-- One row per 5 minute slot, written by the cron trigger next to the health check: how many
-- people were online. Powers the admin charts. Counts only; kept for 30 days.
CREATE TABLE samples (
  ts        INTEGER PRIMARY KEY,   -- start of the slot, unix seconds (multiple of 300)
  online    INTEGER NOT NULL,
  in_game   INTEGER NOT NULL
);
