//! Developer-only stats and announcements, plus the public list that
//! every sync carries. Stats are counts only: no names, no ids.

use serde::Deserialize;
use vrcwaypoint_shared::wire::*;

use crate::auth::Me;
use crate::db::{self, n, s};
use crate::util::*;
use crate::Ctx;

/// Synced within this many seconds counts as online (a sync comes every minute or two).
const ONLINE_SECS: i64 = 300;
const MAX_RUNNING: i64 = 10;

#[derive(Deserialize)]
struct Row {
    id: String,
    level: String,
    title: String,
    body: String,
    link: Option<String>,
    starts_at: i64,
    ends_at: i64,
}

impl Row {
    fn into_wire(self) -> Announcement {
        Announcement {
            id: self.id,
            level: AnnounceLevel::parse(&self.level).unwrap_or_default(),
            title: self.title,
            body: self.body,
            link: self.link,
            starts_at: self.starts_at,
            ends_at: self.ends_at,
        }
    }
}

const COLS: &str = "id, level, title, body, link, starts_at, ends_at";

/// What every user sees right now.
pub async fn running(ctx: &Ctx) -> ApiResult<Vec<Announcement>> {
    let sql = format!(
        "SELECT {COLS} FROM announcements WHERE starts_at <= ?1 AND ends_at > ?1 \
         ORDER BY created_at DESC LIMIT {MAX_ANNOUNCEMENTS_SHOWN}"
    );
    Ok(db::all::<Row>(&ctx.db, &sql, &[n(ctx.now)])
        .await?
        .into_iter()
        .map(Row::into_wire)
        .collect())
}

fn require_developer(me: &Me) -> ApiResult<()> {
    if me.developer {
        Ok(())
    } else {
        Err(api_err(403, "forbidden", "Only developers can do that."))
    }
}

#[derive(Deserialize)]
struct Counts {
    online: i64,
    in_game: i64,
    home: i64,
    hidden: i64,
    day: i64,
    month: i64,
    new_day: i64,
    new_week: i64,
    accounts: i64,
    hubs: i64,
    hubs_global: i64,
    memberships: i64,
    invites_active: i64,
    sessions: i64,
}

#[derive(Deserialize)]
struct Bucket {
    b: f64,
    v: f64,
}

#[derive(Deserialize)]
struct Checks {
    ok: i64,
    max_ms: i64,
}

/// Turn `(bucket, value)` rows into a dense series of `len` entries (missing = 0).
fn dense(rows: Vec<Bucket>, len: usize) -> Vec<i64> {
    let mut out = vec![0; len];
    for r in rows {
        if let Some(slot) = (r.b >= 0.0)
            .then_some(r.b as usize)
            .and_then(|i| out.get_mut(i))
        {
            *slot = r.v.round() as i64;
        }
    }
    out
}

/// The charts are extras: if one query fails, log it and show an empty chart instead of
/// failing the whole page.
fn soft<T: Default>(what: &str, r: worker::Result<T>) -> T {
    r.unwrap_or_else(|e| {
        worker::console_error!("admin stats: {what} failed: {e}");
        T::default()
    })
}

pub async fn stats(ctx: &Ctx, me: &Me, maintenance: bool) -> ApiResult<AdminStats> {
    require_developer(me)?;
    let t = ctx.now;
    let hour0 = (t.div_euclid(3600) - 23) * 3600; // start of the oldest hour shown
    let day0 = (t.div_euclid(86_400) - 13) * 86_400; // start of the oldest day shown
    let args = [
        n(t - ONLINE_SECS),
        n(t - 86_400),
        n(t - 30 * 86_400),
        n(t - 7 * 86_400),
        n(t),
    ];
    let (day_arg, hour_arg, check_arg) = ([n(day0)], [n(hour0)], [n(t - 86_400)]);
    let (counts, list, signups, peaks, hourly, latency, checks, health) = futures_util::join!(
        db::first::<Counts>(
            &ctx.db,
            "SELECT \
               (SELECT COUNT(*) FROM presence WHERE seen_at > ?1) AS online, \
               (SELECT COUNT(*) FROM presence WHERE seen_at > ?1 AND state != 'launcher') AS in_game, \
               (SELECT COUNT(*) FROM presence WHERE seen_at > ?1 AND home_in != '[]') AS home, \
               (SELECT COUNT(*) FROM presence WHERE seen_at > ?1 AND appear_offline = 1) AS hidden, \
               (SELECT COUNT(*) FROM accounts WHERE last_seen > ?2) AS day, \
               (SELECT COUNT(*) FROM accounts WHERE last_seen > ?3) AS month, \
               (SELECT COUNT(*) FROM accounts WHERE created_at > ?2) AS new_day, \
               (SELECT COUNT(*) FROM accounts WHERE created_at > ?4) AS new_week, \
               (SELECT COUNT(*) FROM accounts) AS accounts, \
               (SELECT COUNT(*) FROM hubs) AS hubs, \
               (SELECT COUNT(*) FROM hubs WHERE kind = 'global') AS hubs_global, \
               (SELECT COUNT(*) FROM members) AS memberships, \
               (SELECT COUNT(*) FROM invites WHERE revoked = 0 AND expires_at > ?5 AND uses < max_uses) AS invites_active, \
               (SELECT COUNT(*) FROM sessions WHERE expires_at > ?5) AS sessions",
            &args,
        ),
        list_recent(ctx),
        db::all::<Bucket>(
            &ctx.db,
            "SELECT CAST((created_at - ?1) / 86400 AS INTEGER) AS b, COUNT(*) AS v FROM accounts \
             WHERE created_at >= ?1 GROUP BY b",
            &day_arg,
        ),
        db::all::<Bucket>(
            &ctx.db,
            "SELECT CAST((ts - ?1) / 86400 AS INTEGER) AS b, MAX(online) AS v FROM samples WHERE ts >= ?1 GROUP BY b",
            &day_arg,
        ),
        db::all::<Bucket>(
            &ctx.db,
            "SELECT CAST((ts - ?1) / 3600 AS INTEGER) AS b, MAX(online) AS v FROM samples WHERE ts >= ?1 GROUP BY b",
            &hour_arg,
        ),
        db::all::<Bucket>(
            &ctx.db,
            "SELECT CAST((ts - ?1) / 3600 AS INTEGER) AS b, AVG(ms) AS v FROM health WHERE ts >= ?1 GROUP BY b",
            &hour_arg,
        ),
        db::first::<Checks>(
            &ctx.db,
            "SELECT COALESCE(SUM(ok), 0) AS ok, COALESCE(MAX(ms), 0) AS max_ms FROM health WHERE ts > ?1",
            &check_arg,
        ),
        crate::status::summary(ctx, maintenance),
    );
    let c = counts?.ok_or_else(|| api_err(500, "internal", "No numbers."))?;
    let checks = soft("checks", checks).unwrap_or(Checks { ok: 0, max_ms: 0 });
    Ok(AdminStats {
        online: c.online,
        in_game: c.in_game,
        day: c.day,
        month: c.month,
        accounts: c.accounts,
        hubs: c.hubs,
        announcements: list?,
        new_day: c.new_day,
        new_week: c.new_week,
        home: c.home,
        hidden: c.hidden,
        hubs_global: c.hubs_global,
        memberships: c.memberships,
        invites_active: c.invites_active,
        sessions: c.sessions,
        signups_14d: dense(soft("signups", signups), 14),
        peak_14d: dense(soft("peaks", peaks), 14),
        online_24h: dense(soft("hourly", hourly), 24),
        latency_24h: dense(soft("latency", latency), 24),
        checks_ok_24h: checks.ok,
        checks_expected_24h: 86_400 / vrcwaypoint_shared::status::SLOT_SECS,
        ms_max_24h: checks.max_ms,
        server_version: env!("CARGO_PKG_VERSION").to_owned(),
        health: health.ok(),
    })
}

/// Running and recently ended announcements, for the admin list.
async fn list_recent(ctx: &Ctx) -> ApiResult<Vec<Announcement>> {
    let sql = format!(
        "SELECT {COLS} FROM announcements WHERE ends_at > ? ORDER BY created_at DESC LIMIT 20"
    );
    Ok(db::all::<Row>(&ctx.db, &sql, &[n(ctx.now)])
        .await?
        .into_iter()
        .map(Row::into_wire)
        .collect())
}

pub async fn create(ctx: &Ctx, me: &Me, req: AnnounceCreate) -> ApiResult<Announcement> {
    require_developer(me)?;
    req.check().map_err(|m| api_err(400, "bad_request", m))?;
    let running = db::count(
        &ctx.db,
        "SELECT COUNT(*) AS c FROM announcements WHERE ends_at > ?",
        &[n(ctx.now)],
    )
    .await?;
    if running >= MAX_RUNNING {
        return Err(api_err(
            409,
            "too_many",
            "Too many announcements are running. Remove one first.",
        ));
    }
    let a = Announcement {
        id: random_id(),
        level: req.level,
        title: req.title.trim().to_owned(),
        body: req.body.trim().to_owned(),
        link: req
            .link
            .map(|l| l.trim().to_owned())
            .filter(|l| !l.is_empty()),
        starts_at: ctx.now,
        ends_at: ctx.now + i64::from(req.hours) * 3600,
    };
    db::run(
        &ctx.db,
        "INSERT INTO announcements (id, level, title, body, link, starts_at, ends_at, created_at) \
         VALUES (?,?,?,?,?,?,?,?)",
        &[
            s(&a.id),
            s(a.level.as_str()),
            s(&a.title),
            s(&a.body),
            a.link
                .as_deref()
                .map(s)
                .unwrap_or(worker::wasm_bindgen::JsValue::NULL),
            n(a.starts_at),
            n(a.ends_at),
            n(ctx.now),
        ],
    )
    .await?;
    Ok(a)
}

pub async fn remove(ctx: &Ctx, me: &Me, id: &str) -> ApiResult<()> {
    require_developer(me)?;
    let changed = db::run(&ctx.db, "DELETE FROM announcements WHERE id = ?", &[s(id)]).await?;
    if changed == 0 {
        return Err(api_err(404, "not_found", "No such announcement."));
    }
    Ok(())
}
