//! One call that does the periodic work: report my presence, get changed hubs and who is around.

use std::collections::{BTreeMap, HashSet};

use serde::Deserialize;
use vrcwaypoint_shared::wire::*;

use crate::auth::Me;
use crate::db::{self, n, s};
use crate::hubs;
use crate::places;
use crate::util::*;
use crate::Ctx;

fn state_str(p: PresenceState) -> &'static str {
    match p {
        PresenceState::Launcher => "launcher",
        PresenceState::InGame => "in_game",
        PresenceState::Home => "home",
    }
}

fn parse_state(x: &str) -> PresenceState {
    match x {
        "in_game" => PresenceState::InGame,
        "home" => PresenceState::Home,
        _ => PresenceState::Launcher,
    }
}

#[derive(Deserialize)]
struct RosterRow {
    hub_id: String,
    account_id: String,
    state: String,
    home_in: String,
}

pub async fn sync(ctx: &Ctx, me: &Me, req: SyncReq) -> ApiResult<SyncResp> {
    if req.known.len() > 64 || req.home_in.len() > 64 || req.inside.len() > 64 {
        return Err(api_err(400, "bad_request", "Too many hubs in one sync."));
    }
    // only real hub ids are stored, not whatever text a client sends
    let home_in: Vec<&String> = req.home_in.iter().filter(|h| is_random_id(h)).collect();
    let home_json = serde_json::to_string(&home_in)?;
    // the presence write and the two reads do not depend on each other: one wait, not three
    let presence_args = [
        s(&me.id),
        s(state_str(req.state)),
        s(&home_json),
        n(req.appear_offline as i64),
        n(ctx.now),
    ];
    let seen_args = [n(ctx.now), s(&me.id), n(ctx.now - 600)];
    let (saved, rows, live, notes, seat, my_seats, _) = futures_util::join!(
        db::run(
            &ctx.db,
            "INSERT INTO presence (account_id, state, home_in, appear_offline, seen_at) VALUES (?,?,?,?,?) \
             ON CONFLICT(account_id) DO UPDATE SET state = excluded.state, home_in = excluded.home_in, \
             appear_offline = excluded.appear_offline, seen_at = excluded.seen_at",
            &presence_args,
        ),
        hubs::my_hub_rows(ctx, me),
        places::live(ctx),
        crate::admin::running(ctx),
        places::report(ctx, me, &req),
        places::mine(ctx, me),
        // daily and monthly users: only write when the last mark is older than 10 minutes
        db::run(
            &ctx.db,
            "UPDATE accounts SET last_seen = ?1 WHERE id = ?2 AND last_seen < ?3",
            &seen_args,
        ),
    );
    saved?;
    let rows = rows?;
    seat?;
    let live = live?;
    let online = live.online;
    // where I am now beats a place I took earlier
    let mut my_seats = my_seats?;
    if !req.appear_offline {
        my_seats.extend(req.inside.iter().map(|(h, n)| (h.clone(), *n)));
    }
    let announcements = notes?;
    let mine: HashSet<String> = rows.iter().map(hub_id_of).collect();
    let removed: Vec<String> = req
        .known
        .keys()
        .filter(|k| !mine.contains(*k))
        .cloned()
        .collect();

    let mut changed = Vec::new();
    let mut global_online = BTreeMap::new();
    let mut at = BTreeMap::new();
    let mut normal_ids = Vec::new();
    for r in rows {
        let id = hub_id_of(&r);
        let is_global = kind_is_global(&r);
        if is_global {
            let mine = my_seats.get(&id).copied();
            at.insert(id.clone(), live.place(&id, r.per_instance(), mine));
        }
        let view = r.into_view(online);
        if is_global {
            global_online.insert(id.clone(), online as u32);
        } else {
            normal_ids.push(id.clone());
        }
        // Global hubs have a live count in `member_count`, so always send them (tiny, no members).
        if is_global || req.known.get(&id) != Some(&view.rev) {
            let members = if is_global {
                Vec::new()
            } else {
                hubs::members_of(ctx, &id).await?
            };
            changed.push(HubFull { hub: view, members });
        }
    }

    // roster: online members of my normal hubs
    let mut roster: BTreeMap<String, Vec<RosterEntry>> = BTreeMap::new();
    if !normal_ids.is_empty() {
        let marks = vec!["?"; normal_ids.len()].join(",");
        let sql = format!(
            "SELECT m.hub_id, p.account_id, p.state, p.home_in FROM members m JOIN presence p ON p.account_id = m.account_id \
             WHERE m.hub_id IN ({marks}) AND p.seen_at > ? AND p.appear_offline = 0"
        );
        let mut args: Vec<_> = normal_ids.iter().map(|i| s(i)).collect();
        args.push(n(ctx.now - crate::presence_ttl(ctx)));
        for r in db::all::<RosterRow>(&ctx.db, &sql, &args).await? {
            let home: Vec<String> = serde_json::from_str(&r.home_in).unwrap_or_default();
            let mut state = parse_state(&r.state);
            if state != PresenceState::Launcher && home.contains(&r.hub_id) {
                state = PresenceState::Home;
            }
            roster.entry(r.hub_id).or_default().push(RosterEntry {
                account_id: r.account_id,
                state,
            });
        }
    }

    Ok(SyncResp {
        server_time: ctx.now,
        hubs: changed,
        removed,
        roster,
        global_online,
        places: at,
        poll_secs: crate::poll_secs(ctx, false),
        poll_secs_idle: Some(crate::poll_secs(ctx, true)),
        announcements,
    })
}

fn hub_id_of(r: &hubs::HubRow) -> String {
    r.id().to_owned()
}
fn kind_is_global(r: &hubs::HubRow) -> bool {
    r.is_global()
}
