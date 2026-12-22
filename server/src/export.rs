//! `GET /v1/me/export`: everything the server holds about the signed-in account, as one JSON
//! document (the data export promised in the privacy policy). Only my own rows: other people in
//! my hubs appear as a count, never by name.

use serde::{Deserialize, Serialize};

use crate::auth::Me;
use crate::db::{self, n, s};
use crate::util::*;
use crate::Ctx;

#[derive(Deserialize, Serialize)]
struct AccountRow {
    id: String,
    pubkey: String,
    usr_id: String,
    display_name: String,
    discord_id: Option<String>,
    discord_name: String,
    created_at: i64,
    last_login: i64,
    last_seen: i64,
}

#[derive(Deserialize, Serialize)]
struct PresenceRow {
    state: String,
    home_in: String,
    appear_offline: i64,
    seen_at: i64,
}

#[derive(Deserialize, Serialize)]
struct HubRow {
    id: String,
    name: String,
    kind: String,
    location: String,
    role: String,
    joined_at: i64,
    created_at: i64,
    member_count: i64,
}

#[derive(Deserialize, Serialize)]
struct InviteRow {
    id: String,
    hub_id: String,
    created_at: i64,
    expires_at: i64,
    max_uses: i64,
    uses: i64,
    revoked: i64,
}

/// The instance of a global hub I am in or took a place in.
#[derive(Deserialize, Serialize)]
struct SeatRow {
    hub_id: String,
    number: i64,
    inside: i64,
    seen_at: i64,
}

/// An instance of a global hub my app reported as closed.
#[derive(Deserialize, Serialize)]
struct ClosedRow {
    hub_id: String,
    number: i64,
    seen_at: i64,
}

/// A hub that removed me. The hub's name is not mine to know any more.
#[derive(Deserialize, Serialize)]
struct RemovalRow {
    hub_id: String,
    created_at: i64,
}

#[derive(Serialize)]
pub struct Export {
    format: u32,
    exported_at: i64,
    note: &'static str,
    account: AccountRow,
    presence: Option<PresenceRow>,
    active_sessions: i64,
    hubs: Vec<HubRow>,
    invites_created: Vec<InviteRow>,
    removed_from: Vec<RemovalRow>,
    global_hub_places: Vec<SeatRow>,
    closed_instances_reported: Vec<ClosedRow>,
}

pub async fn export(ctx: &Ctx, me: &Me) -> ApiResult<Export> {
    let account = db::first::<AccountRow>(
        &ctx.db,
        "SELECT id, pubkey, usr_id, display_name, discord_id, discord_name, created_at, last_login, last_seen \
         FROM accounts WHERE id = ?",
        &[s(&me.id)],
    )
    .await?
    .ok_or_else(|| api_err(404, "not_found", "Account not found."))?;
    let presence = db::first::<PresenceRow>(
        &ctx.db,
        "SELECT state, home_in, appear_offline, seen_at FROM presence WHERE account_id = ?",
        &[s(&me.id)],
    )
    .await?;
    let active_sessions = db::count(
        &ctx.db,
        "SELECT COUNT(*) AS c FROM sessions WHERE account_id = ? AND expires_at > ?",
        &[s(&me.id), n(ctx.now)],
    )
    .await?;
    let hubs = db::all::<HubRow>(
        &ctx.db,
        "SELECT h.id, h.name, h.kind, h.location, m.role, m.joined_at, h.created_at, \
         (SELECT COUNT(*) FROM members x WHERE x.hub_id = h.id) AS member_count \
         FROM members m JOIN hubs h ON h.id = m.hub_id WHERE m.account_id = ? \
         ORDER BY m.joined_at",
        &[s(&me.id)],
    )
    .await?;
    let invites_created = db::all::<InviteRow>(
        &ctx.db,
        "SELECT id, hub_id, created_at, expires_at, max_uses, uses, revoked \
         FROM invites WHERE created_by = ? ORDER BY created_at",
        &[s(&me.id)],
    )
    .await?;
    let removed_from = db::all::<RemovalRow>(
        &ctx.db,
        "SELECT hub_id, created_at FROM hub_bans WHERE account_id = ? ORDER BY created_at",
        &[s(&me.id)],
    )
    .await?;
    let global_hub_places = db::all::<SeatRow>(
        &ctx.db,
        "SELECT hub_id, number, inside, seen_at FROM seats WHERE account_id = ?",
        &[s(&me.id)],
    )
    .await?;
    let closed_instances_reported = db::all::<ClosedRow>(
        &ctx.db,
        "SELECT hub_id, number, seen_at FROM closed_instances WHERE account_id = ?",
        &[s(&me.id)],
    )
    .await?;
    Ok(Export {
        format: 1,
        exported_at: ctx.now,
        note: "Times are Unix seconds. Invite codes are stored only as hashes and cannot be \
               exported. Hubs from the shared Global hub list are not tied to your account.",
        account,
        presence,
        active_sessions,
        hubs,
        invites_created,
        removed_from,
        global_hub_places,
        closed_instances_reported,
    })
}
