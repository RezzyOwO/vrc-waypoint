-- One row per UTC day with the number of working health checks, kept up to date by the cron trigger.
-- The status page needs 30 days at once: this is 30 rows to read instead of 8,640.
CREATE TABLE health_days (
  day  INTEGER PRIMARY KEY,   -- ts / 86400
  ok   INTEGER NOT NULL
);

INSERT INTO health_days (day, ok) SELECT ts / 86400, SUM(ok) FROM health GROUP BY ts / 86400;
