-- One row per 5 minute slot, written by the cron trigger (see src/status.rs). A missing row
-- means the Worker or the database was not reachable in that slot and counts as down.
CREATE TABLE health (
  ts  INTEGER PRIMARY KEY,   -- start of the slot, unix seconds (multiple of 300)
  ok  INTEGER NOT NULL,      -- 1 = the check worked
  ms  INTEGER NOT NULL       -- how long the database check took
);
