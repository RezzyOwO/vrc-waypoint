//! Which instance of a global hub people go to. The server only counts places; whether an instance
//! is really full or closed is checked by each app with its own VRChat login (a report can be made
//! up, so it moves only the reporter, and a "closed" needs several accounts to count for others).

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use vrcwaypoint_shared::rules::*;
use vrcwaypoint_shared::wire::*;

use crate::auth::Me;
use crate::db::{self, n, s};
use crate::hubs;
use crate::util::*;
use crate::Ctx;

/// A closed instance is tried again after this long.
pub const CLOSED_SECS: i64 = 86_400;

/// How long a place counts without news: long enough to start VRChat, and to get from one sync of
/// an app in the tray to the next.
fn seat_ttl(ctx: &Ctx) -> i64 {
    crate::presence_ttl(ctx).max(300)
}

#[derive(Deserialize, Clone)]
struct Filled {
    hub_id: String,
    number: u32,
    people: u32,
    inside: u32,
}

#[derive(Deserialize, Clone)]
struct Shut {
    hub_id: String,
    number: u32,
}

/// The counts every sync needs, the same for everyone.
#[derive(Clone, Default)]
pub struct Live {
    /// When it was counted.
    pub at: i64,
    /// Waypoint users around, for the global hubs.
    pub online: i64,
    filled: Vec<Filled>,
    shut: Vec<Shut>,
}

thread_local! {
    static LIVE: RefCell<Option<Live>> = const { RefCell::new(None) };
}

/// Counting reads a row per person who is online, and every app asks every minute: without this
/// short memory the reads would grow with the square of the number of users.
pub async fn live(ctx: &Ctx) -> ApiResult<Live> {
    let keep: i64 = crate::var(ctx, "LIVE_CACHE_SECS", "15")
        .parse()
        .unwrap_or(15);
    let cached = LIVE.with_borrow(|l| l.clone().filter(|l| ctx.now - l.at < keep));
    if let Some(l) = cached {
        return Ok(l);
    }
    let l = count(ctx).await?;
    LIVE.set(Some(l.clone()));
    Ok(l)
}

/// Count now, without the short memory.
pub async fn count(ctx: &Ctx) -> ApiResult<Live> {
    let seats_after = [n(ctx.now - seat_ttl(ctx))];
    let shut_after = [n(ctx.now - CLOSED_SECS), n(i64::from(CLOSED_REPORTS))];
    let (online, filled, shut) = futures_util::join!(
        hubs::global_online(ctx),
        db::all::<Filled>(
            &ctx.db,
            "SELECT hub_id, number, COUNT(*) AS people, SUM(inside) AS inside FROM seats \
             WHERE seen_at > ? GROUP BY hub_id, number",
            &seats_after,
        ),
        db::all::<Shut>(
            &ctx.db,
            "SELECT hub_id, number FROM closed_instances WHERE seen_at > ? \
             GROUP BY hub_id, number HAVING COUNT(*) >= ?",
            &shut_after,
        ),
    );
    Ok(Live {
        at: ctx.now,
        online: online?,
        filled: filled?,
        shut: shut?,
    })
}

impl Live {
    /// People and instances per global hub that has somebody in it.
    pub fn totals(&self) -> BTreeMap<String, GlobalCount> {
        let mut out: BTreeMap<String, GlobalCount> = BTreeMap::new();
        for f in self.filled.iter().filter(|f| f.inside > 0) {
            let c = out.entry(f.hub_id.clone()).or_default();
            c.here += f.inside;
            c.instances += 1;
        }
        out
    }

    pub fn place(&self, hub: &str, per_instance: u32, mine: Option<u32>) -> GlobalPlace {
        let rows = || self.filled.iter().filter(|f| f.hub_id == hub);
        let taken: BTreeMap<u32, u32> = rows().map(|f| (f.number, f.people)).collect();
        let shut: Vec<u32> = self
            .shut
            .iter()
            .filter(|c| c.hub_id == hub)
            .map(|c| c.number)
            .collect();
        GlobalPlace {
            number: pick_instance(per_instance, &taken, &shut, mine, &[]).unwrap_or(1),
            here: rows().map(|f| f.inside).sum(),
            instances: rows().filter(|f| f.inside > 0).count() as u32,
        }
    }
}

#[derive(Deserialize)]
struct Seat {
    hub_id: String,
    number: u32,
}

/// The places I hold: hub id -> instance number.
pub async fn mine(ctx: &Ctx, me: &Me) -> ApiResult<BTreeMap<String, u32>> {
    Ok(db::all::<Seat>(
        &ctx.db,
        "SELECT hub_id, number FROM seats WHERE account_id = ? AND seen_at > ?",
        &[s(&me.id), n(ctx.now - seat_ttl(ctx))],
    )
    .await?
    .into_iter()
    .map(|r| (r.hub_id, r.number))
    .collect())
}

/// What a sync says about where I am. Somebody who hides is not counted anywhere. Returns where I
/// was counted before: hub id -> instance number.
pub async fn report(ctx: &Ctx, me: &Me, req: &SyncReq) -> ApiResult<BTreeMap<String, u32>> {
    let inside: Vec<(&String, u32)> = req
        .inside
        .iter()
        .filter(|(_, n)| !req.appear_offline && (1..=MAX_INSTANCES).contains(*n))
        .map(|(h, n)| (h, *n))
        .take(MAX_GLOBAL_HUBS as usize)
        .collect();
    let mut left = String::from("DELETE FROM seats WHERE account_id = ? AND inside = 1");
    let mut args = vec![s(&me.id)];
    if !inside.is_empty() {
        let marks = vec!["?"; inside.len()].join(",");
        left.push_str(&format!(" AND hub_id NOT IN ({marks})"));
        args.extend(inside.iter().map(|(h, _)| s(h)));
    }
    let was_sql =
        "SELECT hub_id, number FROM seats WHERE account_id = ? AND inside = 1 AND seen_at > ?";
    let was_args = vec![s(&me.id), n(ctx.now - seat_ttl(ctx))];
    let mut stmts = vec![(was_sql, was_args), (left.as_str(), args)];
    for (hub, number) in &inside {
        stmts.push((
            "INSERT INTO seats (account_id, hub_id, number, inside, seen_at) \
             SELECT ?1, id, ?3, 1, ?4 FROM hubs WHERE id = ?2 AND kind = 'global' \
             ON CONFLICT(account_id, hub_id) DO UPDATE SET \
             number = excluded.number, inside = 1, seen_at = excluded.seen_at",
            vec![s(&me.id), s(hub), n(i64::from(*number)), n(ctx.now)],
        ));
    }
    let was = db::batch_reading_first::<Seat>(&ctx.db, stmts).await?;
    Ok(was.into_iter().map(|r| (r.hub_id, r.number)).collect())
}

/// Keep a place for me in the instance I should go to.
pub async fn take(ctx: &Ctx, me: &Me, hub_id: &str, req: PlaceReq) -> ApiResult<PlaceResp> {
    let most = MAX_INSTANCES as usize;
    if req.full.len() > most || req.closed.len() > most {
        return Err(api_err(400, "bad_request", "Too many instances."));
    }
    let hub = hubs::load_for(ctx, me, hub_id).await?;
    if !hub.is_global() {
        return Err(api_err(
            409,
            "not_global",
            "Only global hubs have several instances.",
        ));
    }
    let closed: BTreeSet<u32> = req
        .closed
        .iter()
        .copied()
        .filter(|n| (1..=MAX_INSTANCES).contains(n))
        .collect();
    if !closed.is_empty() {
        let stmts = closed
            .iter()
            .map(|c| {
                (
                    "INSERT INTO closed_instances (hub_id, number, account_id, seen_at) VALUES (?,?,?,?) \
                     ON CONFLICT(hub_id, number, account_id) DO UPDATE SET seen_at = excluded.seen_at",
                    vec![s(hub_id), n(i64::from(*c)), s(&me.id), n(ctx.now)],
                )
            })
            .collect();
        db::batch(&ctx.db, stmts).await?;
    }
    #[derive(Deserialize)]
    struct Row {
        number: u32,
        people: u32,
        mine: u32,
    }
    let filled_args = [s(hub_id), s(&me.id), n(ctx.now - seat_ttl(ctx))];
    let shut_args = [
        s(hub_id),
        n(ctx.now - CLOSED_SECS),
        n(i64::from(CLOSED_REPORTS)),
    ];
    // counted fresh, not from `live`: many people arrive at once after an announcement
    let (rows, shut) = futures_util::join!(
        db::all::<Row>(
            &ctx.db,
            "SELECT number, SUM(account_id != ?2) AS people, SUM(account_id = ?2) AS mine \
             FROM seats WHERE hub_id = ?1 AND seen_at > ?3 GROUP BY number",
            &filled_args,
        ),
        db::all::<Shut>(
            &ctx.db,
            "SELECT hub_id, number FROM closed_instances WHERE hub_id = ? AND seen_at > ? \
             GROUP BY number HAVING COUNT(*) >= ?",
            &shut_args,
        ),
    );
    let rows = rows?;
    let taken = rows.iter().map(|r| (r.number, r.people)).collect();
    let mine = rows.iter().find(|r| r.mine > 0).map(|r| r.number);
    let shut: Vec<u32> = shut?.into_iter().map(|c| c.number).collect();
    let avoid: Vec<u32> = req.full.iter().copied().chain(closed).collect();
    let number =
        pick_instance(hub.per_instance(), &taken, &shut, mine, &avoid).ok_or_else(|| {
            api_err(
                409,
                "all_full",
                "Every instance of this hub is full right now. Try again in a few minutes.",
            )
        })?;
    db::run(
        &ctx.db,
        "INSERT INTO seats (account_id, hub_id, number, inside, seen_at) VALUES (?,?,?,0,?) \
         ON CONFLICT(account_id, hub_id) DO UPDATE SET \
         inside = CASE WHEN number = excluded.number THEN inside ELSE 0 END, \
         number = excluded.number, seen_at = excluded.seen_at",
        &[s(&me.id), s(hub_id), n(i64::from(number)), n(ctx.now)],
    )
    .await?;
    Ok(PlaceResp {
        number,
        per_instance: hub.per_instance(),
        location: hub.into_view(0).location,
    })
}
