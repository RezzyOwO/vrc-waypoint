//! One call that does the periodic work: report my presence, get changed hubs and who is around.

use std::collections::{BTreeMap, HashSet};

use serde::Deserialize;
use vrcwaypoint_shared::rules::MAX_INSTANCES;
use vrcwaypoint_shared::wire::*;
use worker::console_error;

use crate::auth::Me;
use crate::db::{self, n, s};
use crate::hubs;
use crate::live::{self, Note, Push};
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

/// The state others see in one hub: being in its home instance only shows there.
fn state_in(state: PresenceState, home_in: &[String], hub: &str) -> PresenceState {
    if state != PresenceState::Launcher && home_in.iter().any(|h| h == hub) {
        PresenceState::Home
    } else if state == PresenceState::Home {
        PresenceState::InGame
    } else {
        state
    }
}

/// My presence row from before this sync.
#[derive(Deserialize)]
struct Before {
    state: String,
    home_in: String,
    appear_offline: i64,
    seen_at: i64,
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
    let home_in: Vec<String> = req
        .home_in
        .iter()
        .filter(|h| is_random_id(h))
        .cloned()
        .collect();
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
    let (before, rows, live, notes, seat, my_seats, _) = futures_util::join!(
        db::batch_reading_first::<Before>(
            &ctx.db,
            vec![
                (
                    "SELECT state, home_in, appear_offline, seen_at FROM presence WHERE account_id = ?",
                    vec![s(&me.id)],
                ),
                (
                    "INSERT INTO presence (account_id, state, home_in, appear_offline, seen_at) VALUES (?,?,?,?,?) \
                     ON CONFLICT(account_id) DO UPDATE SET state = excluded.state, home_in = excluded.home_in, \
                     appear_offline = excluded.appear_offline, seen_at = excluded.seen_at",
                    presence_args.to_vec(),
                ),
            ],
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
    let before = before?.pop();
    let rows = rows?;
    let was_inside = seat?;
    let live = live?;
    let online = live.online;
    let counted_at = live.at;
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
            let state = state_in(parse_state(&r.state), &home, &r.hub_id);
            roster.entry(r.hub_id).or_default().push(RosterEntry {
                account_id: r.account_id,
                state,
            });
        }
    }

    let mut inside = req.inside.clone();
    inside.retain(|h, n| {
        !req.appear_offline && at.contains_key(h) && (1..=MAX_INSTANCES).contains(n)
    });
    // what the others saw of me until now; an old row had already faded out
    let before = before
        .filter(|b| b.appear_offline == 0 && b.seen_at > ctx.now - crate::presence_ttl(ctx))
        .map(|b| {
            let home: Vec<String> = serde_json::from_str(&b.home_in).unwrap_or_default();
            (parse_state(&b.state), home)
        });
    let after = (!req.appear_offline).then_some((req.state, home_in));
    let mut push = Push {
        count: before.is_some() != after.is_some() || was_inside != inside,
        ..Push::default()
    };
    let seen_in = |p: &Option<(PresenceState, Vec<String>)>, hub: &str| {
        p.as_ref().map(|(state, home)| state_in(*state, home, hub))
    };
    let differs: Vec<String> = normal_ids
        .iter()
        .filter(|h| seen_in(&before, h) != seen_in(&after, h))
        .cloned()
        .collect();
    if live::available(ctx) {
        match live::members_of(ctx, &differs).await {
            Ok(members) => push
                .notes
                .extend(members.into_iter().map(|(hub_id, to)| Note {
                    to: Some(to),
                    msg: LiveMsg::Presence {
                        state: seen_in(&after, &hub_id),
                        account_id: me.id.clone(),
                        hub_id,
                    },
                })),
            Err(e) => console_error!("live members: {e}"),
        }
        live::send(ctx, push).await;
    }

    Ok(SyncResp {
        server_time: ctx.now,
        hubs: changed,
        removed,
        roster,
        global_online,
        places: at,
        counted_at,
        live: live::available(ctx),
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
