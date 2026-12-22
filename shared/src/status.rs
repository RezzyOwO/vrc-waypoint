//! Server status: the answer of `GET /v1/status` and the uptime maths behind it.
//!
//! The Worker's cron trigger writes one row per 5 minute slot into D1. A slot with no row
//! counts as down (if the Worker or D1 is unreachable nothing can be written), so the
//! percentage cannot hide an outage. The maths lives here, not in the Worker, so it is
//! tested on a normal machine.

use serde::{Deserialize, Serialize};

/// Seconds per check slot.
pub const SLOT_SECS: i64 = 300;
/// Slots per UTC day.
pub const SLOTS_PER_DAY: i64 = 86_400 / SLOT_SECS;
/// How many days the summary covers (and how long rows are kept).
pub const DAYS: usize = 30;
/// A check slower than this (milliseconds) makes the state "slow".
pub const SLOW_MS: i64 = 1_000;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Ok,
    Slow,
    Maintenance,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ServerStatus {
    pub level: Level,
    /// Unix seconds of the newest recorded check (0 if none yet).
    pub checked_at: i64,
    /// How long that check took (database round trip), milliseconds.
    pub check_ms: i64,
    /// Percent of the covered slots that were up; `None` before the first full slot.
    pub uptime_pct: Option<f32>,
    /// Percent up per UTC day, oldest first, last entry is today. `None` = no data that day.
    pub days: Vec<Option<f32>>,
    /// Unix seconds of the first check ever recorded (0 if none).
    pub since: i64,
}

/// One day's raw numbers from the database: `day = ts / 86400`, how many checks were
/// recorded as working.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DayRow {
    pub day: i64,
    pub ok: i64,
}

/// Build the summary. `first` is the timestamp of the oldest row (0 = none), `latest` the
/// newest `(ts, ok, ms)`.
pub fn summarize(
    now: i64,
    first: i64,
    latest: Option<(i64, bool, i64)>,
    rows: &[DayRow],
    maintenance: bool,
) -> ServerStatus {
    // The slot in progress may not have its row yet: only count finished slots.
    let last_slot = now.div_euclid(SLOT_SECS) - 1;
    let window_start = last_slot - (DAYS as i64) * SLOTS_PER_DAY + 1;
    let first_slot = if first > 0 {
        first.div_euclid(SLOT_SECS).max(window_start)
    } else {
        i64::MAX / 2
    };
    let today = now.div_euclid(86_400);
    let mut days = Vec::with_capacity(DAYS);
    let (mut ok_all, mut exp_all) = (0i64, 0i64);
    for d in (today - DAYS as i64 + 1)..=today {
        let lo = (d * SLOTS_PER_DAY).max(first_slot);
        let hi = ((d + 1) * SLOTS_PER_DAY - 1).min(last_slot);
        let expected = hi - lo + 1;
        if expected <= 0 {
            days.push(None);
            continue;
        }
        let ok = rows
            .iter()
            .find(|r| r.day == d)
            .map_or(0, |r| r.ok)
            .min(expected);
        ok_all += ok;
        exp_all += expected;
        days.push(Some(pct(ok, expected)));
    }
    let (checked_at, last_ok, check_ms) = latest.unwrap_or((0, false, 0));
    let level = if maintenance {
        Level::Maintenance
    } else if latest.is_none() || !last_ok || check_ms > SLOW_MS || now - checked_at > 15 * 60 {
        // no check for 15 minutes means the cron trigger is not running either
        Level::Slow
    } else {
        Level::Ok
    };
    ServerStatus {
        level,
        checked_at,
        check_ms,
        uptime_pct: (exp_all > 0).then(|| pct(ok_all, exp_all)),
        days,
        since: first.max(0),
    }
}

fn pct(ok: i64, expected: i64) -> f32 {
    ((ok as f64 / expected as f64) * 1000.0).round() as f32 / 10.0
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = 86_400;

    #[test]
    fn no_data_yet() {
        let s = summarize(10 * DAY, 0, None, &[], false);
        assert_eq!(s.days.len(), DAYS);
        assert!(s.days.iter().all(Option::is_none));
        assert_eq!(s.uptime_pct, None);
        assert_eq!(s.level, Level::Slow);
    }

    #[test]
    fn missing_slots_count_as_down() {
        // monitoring started at the beginning of day 9; now is the end of day 9
        let now = 10 * DAY - 1;
        let first = 9 * DAY;
        let rows = [DayRow { day: 9, ok: 144 }];
        let s = summarize(now, first, Some((now - 100, true, 40)), &rows, false);
        // the unfinished last slot is not counted: 287 expected, 144 up
        assert_eq!(s.days.last().unwrap().unwrap(), pct(144, 287));
        assert!(s.days[..DAYS - 1].iter().all(Option::is_none));
        assert_eq!(s.uptime_pct, Some(pct(144, 287)));
        assert_eq!(s.level, Level::Ok);
    }

    #[test]
    fn perfect_month_is_100() {
        let now = 40 * DAY + 3 * 3600;
        let first = 5 * DAY;
        let rows: Vec<_> = (11..=40)
            .map(|d| DayRow {
                day: d,
                ok: SLOTS_PER_DAY,
            })
            .collect();
        let s = summarize(now, first, Some((now - 60, true, 12)), &rows, false);
        // today is only partly over, but every finished slot is up
        let rows: Vec<_> = rows
            .into_iter()
            .map(|r| {
                if r.day == 40 {
                    DayRow {
                        day: 40,
                        ok: 3 * 12,
                    }
                } else {
                    r
                }
            })
            .collect();
        let s2 = summarize(now, first, Some((now - 60, true, 12)), &rows, false);
        assert_eq!(s2.uptime_pct, Some(100.0));
        assert!(s2.days.iter().all(|d| *d == Some(100.0)));
        assert_eq!(s.days.len(), DAYS);
    }

    #[test]
    fn levels() {
        let now = 10 * DAY;
        let l = |m, latest| summarize(now, DAY, latest, &[], m).level;
        assert_eq!(l(true, Some((now, true, 10))), Level::Maintenance);
        assert_eq!(l(false, Some((now - 60, true, 2_000))), Level::Slow);
        assert_eq!(l(false, Some((now - 3_600, true, 10))), Level::Slow);
        assert_eq!(l(false, Some((now - 60, false, 10))), Level::Slow);
        assert_eq!(l(false, Some((now - 60, true, 10))), Level::Ok);
    }
}
