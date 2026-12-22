//! Health checks and the public status summary.
//!
//! A cron trigger runs every 5 minutes: it times a small database round trip and writes one
//! row to `health`. `GET /v1/status` turns those rows into an uptime summary (the maths is in
//! the shared crate). No user data is involved.
//!
//! Every open app asks for the status once a minute, so a call has to stay cheap: the days are
//! added up when a check is written (`health_days`), and an answer is reused for a minute.

use std::cell::RefCell;

use serde::Deserialize;
use vrcwaypoint_shared::status::{summarize, DayRow, ServerStatus, DAYS, SLOT_SECS};
use worker::*;

use crate::db;
use crate::util::*;

/// Record one check for the current slot (called from the cron trigger).
pub async fn record(d1: &D1Database) {
    // the first query after a quiet period pays for waking the database; users never see that
    // (their calls follow a sync), so time the second one
    let _ = db::count(d1, "SELECT 1 AS c", &[]).await;
    let t0 = Date::now().as_millis();
    let ok = db::count(d1, "SELECT 1 AS c", &[])
        .await
        .is_ok_and(|c| c == 1);
    let ms = Date::now().as_millis().saturating_sub(t0) as i64;
    let slot = now().div_euclid(SLOT_SECS) * SLOT_SECS;
    if let Err(e) = db::run(
        d1,
        "INSERT OR REPLACE INTO health (ts, ok, ms) VALUES (?, ?, ?)",
        &[db::n(slot), db::n(i64::from(ok)), db::n(ms)],
    )
    .await
    {
        console_error!("health write failed: {e}");
    }
    let day = slot.div_euclid(86_400);
    if let Err(e) = db::run(
        d1,
        "INSERT OR REPLACE INTO health_days (day, ok) \
         SELECT ?1, COALESCE(SUM(ok), 0) FROM health WHERE ts >= ?2 AND ts < ?3",
        &[db::n(day), db::n(day * 86_400), db::n((day + 1) * 86_400)],
    )
    .await
    {
        console_error!("health day write failed: {e}");
    }
    // how many people were around in this slot (counts only), for the admin charts
    if let Err(e) = db::run(
        d1,
        "INSERT OR REPLACE INTO samples (ts, online, in_game) \
         SELECT ?1, COUNT(*), COALESCE(SUM(state != 'launcher'), 0) FROM presence WHERE seen_at > ?2",
        &[db::n(slot), db::n(now() - 300)],
    )
    .await
    {
        console_error!("sample write failed: {e}");
    }
    // keep the window plus a day
    let cutoff = now() - (DAYS as i64 + 1) * 86_400;
    let _ = db::run(d1, "DELETE FROM health WHERE ts < ?", &[db::n(cutoff)]).await;
    let _ = db::run(d1, "DELETE FROM samples WHERE ts < ?", &[db::n(cutoff)]).await;
    let _ = db::run(
        d1,
        "DELETE FROM health_days WHERE day < ?",
        &[db::n(cutoff.div_euclid(86_400))],
    )
    .await;
}

#[derive(Deserialize)]
struct Latest {
    ts: i64,
    ok: i64,
    ms: i64,
}

#[derive(Deserialize)]
struct Day {
    day: i64,
    ok: i64,
}

#[derive(Deserialize)]
struct First {
    first: Option<i64>,
}

/// How long an answer is reused, seconds. New numbers come every 5 minutes.
const CACHE_SECS: i64 = 60;

/// What the summary is made of, as read at `at`.
#[derive(Clone)]
struct Raw {
    at: i64,
    first: i64,
    latest: Option<(i64, bool, i64)>,
    days: Vec<DayRow>,
}

thread_local! {
    static CACHE: RefCell<Option<Raw>> = const { RefCell::new(None) };
}

pub async fn summary(ctx: &crate::Ctx, maintenance: bool) -> ApiResult<ServerStatus> {
    let cached = CACHE.with_borrow(|c| c.clone().filter(|c| ctx.now - c.at < CACHE_SECS));
    let raw = match cached {
        Some(r) => r,
        None => {
            let r = read(ctx).await?;
            CACHE.set(Some(r.clone()));
            r
        }
    };
    Ok(summarize(
        ctx.now,
        raw.first,
        raw.latest,
        &raw.days,
        maintenance,
    ))
}

async fn read(ctx: &crate::Ctx) -> ApiResult<Raw> {
    let from = ctx.now.div_euclid(86_400) - DAYS as i64;
    let first = db::first::<First>(&ctx.db, "SELECT MIN(ts) AS first FROM health", &[])
        .await?
        .and_then(|f| f.first)
        .unwrap_or(0);
    let latest = db::first::<Latest>(
        &ctx.db,
        "SELECT ts, ok, ms FROM health ORDER BY ts DESC LIMIT 1",
        &[],
    )
    .await?
    .map(|l| (l.ts, l.ok == 1, l.ms));
    let days = db::all::<Day>(
        &ctx.db,
        "SELECT day, ok FROM health_days WHERE day >= ?",
        &[db::n(from)],
    )
    .await?;
    let days = days
        .into_iter()
        .map(|d| DayRow {
            day: d.day,
            ok: d.ok,
        })
        .collect();
    Ok(Raw {
        at: ctx.now,
        first,
        latest,
        days,
    })
}
