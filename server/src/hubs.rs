//! Hubs, members and invites.

use std::collections::BTreeSet;

use serde::Deserialize;
use vrcwaypoint_shared::instance::{Instance, UserId};
use vrcwaypoint_shared::rules::*;
use vrcwaypoint_shared::wire::*;
use worker::wasm_bindgen::JsValue;

use crate::auth::Me;
use crate::db::{self, n, s};
use crate::live;
use crate::util::*;
use crate::Ctx;

#[derive(Deserialize)]
pub struct HubRow {
    id: String,
    name: String,
    kind: String,
    owner_id: String,
    location: String,
    rev: i64,
    updated_at: i64,
    per_instance: i64,
    role: String,
    mc: i64,
}

pub const HUB_COLS: &str =
    "h.id, h.name, h.kind, h.owner_id, h.location, h.rev, h.updated_at, h.per_instance";
const MEMBER_COUNT: &str = "(SELECT COUNT(*) FROM members x WHERE x.hub_id = h.id)";

impl HubRow {
    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn is_global(&self) -> bool {
        self.kind == "global"
    }
    /// People per instance of a global hub.
    pub fn per_instance(&self) -> u32 {
        u32::try_from(self.per_instance)
            .ok()
            .and_then(clean_per_instance)
            .unwrap_or(DEFAULT_PER_INSTANCE)
    }
    pub fn into_view(self, global_online: i64) -> HubView {
        let per_instance = if self.is_global() {
            self.per_instance()
        } else {
            0
        };
        let kind = if self.kind == "global" {
            HubKind::Global
        } else {
            HubKind::Hub
        };
        HubView {
            id: self.id,
            name: self.name,
            kind,
            location: self.location,
            rev: self.rev,
            owner_id: self.owner_id,
            role: Role::parse(&self.role).unwrap_or(Role::Member),
            member_count: if kind == HubKind::Global {
                global_online as u32
            } else {
                self.mc as u32
            },
            updated_at: self.updated_at,
            per_instance,
        }
    }
}

/// The VRChat account every global hub runs through (`GLOBAL_HUB_OWNER`, a `usr_` id). `None`
/// when it is missing or not a user id.
fn global_owner(ctx: &Ctx) -> Option<UserId> {
    let set = ctx
        .env
        .secret("GLOBAL_HUB_OWNER")
        .map(|v| v.to_string())
        .or_else(|_| ctx.env.var("GLOBAL_HUB_OWNER").map(|v| v.to_string()))
        .ok()?;
    UserId::parse(set.trim()).ok()
}

/// Global hubs always go out with the shared owner, also those stored before it was set.
fn with_global_owner(ctx: &Ctx, mut rows: Vec<HubRow>) -> Vec<HubRow> {
    if rows.iter().any(HubRow::is_global) {
        if let Some(owner) = global_owner(ctx) {
            for r in rows.iter_mut().filter(|r| r.is_global()) {
                if let Ok(i) = Instance::parse_location(&r.location) {
                    r.location = i.hosted_by(&owner).location();
                }
            }
        }
    }
    rows
}

/// The place a developer picked for a global hub, with the shared owner. Refused without one:
/// it must never fall back to the developer's own account.
fn global_location(ctx: &Ctx, raw: &str) -> ApiResult<String> {
    let place = parse_location(raw)?;
    let owner = global_owner(ctx).ok_or_else(|| {
        api_err(
            503,
            "no_global_owner",
            "The VRChat account for global hubs is not set on the server (GLOBAL_HUB_OWNER).",
        )
    })?;
    Ok(place.hosted_by(&owner).location())
}

/// Online accounts right now, for global hubs (0 without looking when there are none).
pub async fn global_online(ctx: &Ctx) -> ApiResult<i64> {
    Ok(db::count(
        &ctx.db,
        "SELECT COUNT(*) AS c FROM presence WHERE EXISTS (SELECT 1 FROM hubs WHERE kind = 'global') \
         AND seen_at > ? AND appear_offline = 0",
        &[n(ctx.now - crate::presence_ttl(ctx))],
    )
    .await?)
}

/// Let the apps of everyone in this hub know that it changed.
async fn tell_hub(ctx: &Ctx, hub: &HubRow) {
    live::ask_to_sync(ctx, audience(ctx, hub).await).await;
}

/// Who sees this hub now (`None` = everyone).
async fn audience(ctx: &Ctx, hub: &HubRow) -> Option<BTreeSet<String>> {
    if hub.is_global() {
        None
    } else {
        Some(live::members(ctx, &hub.id).await)
    }
}

/// Every hub I belong to (global ones for everyone).
pub async fn my_hub_rows(ctx: &Ctx, me: &Me) -> ApiResult<Vec<HubRow>> {
    let global_role = if me.developer { "owner" } else { "member" };
    let sql = format!(
        "SELECT {HUB_COLS}, m.role AS role, {MEMBER_COUNT} AS mc FROM members m JOIN hubs h ON h.id = m.hub_id \
         WHERE m.account_id = ?1 \
         UNION ALL \
         SELECT {HUB_COLS}, ?2 AS role, 0 AS mc FROM hubs h WHERE h.kind = 'global' \
         ORDER BY 3, 2"
    );
    // column 3 is `kind`, column 2 `name`
    let rows = db::all::<HubRow>(&ctx.db, &sql, &[s(&me.id), s(global_role)]).await?;
    Ok(with_global_owner(ctx, rows))
}

#[derive(Deserialize)]
struct MemberRow {
    account_id: String,
    role: String,
    usr_id: String,
    display_name: String,
}

pub async fn members_of(ctx: &Ctx, hub_id: &str) -> ApiResult<Vec<MemberView>> {
    let rows = db::all::<MemberRow>(
        &ctx.db,
        "SELECT m.account_id, m.role, a.usr_id, a.display_name FROM members m JOIN accounts a ON a.id = m.account_id \
         WHERE m.hub_id = ? ORDER BY m.joined_at, m.account_id",
        &[s(hub_id)],
    )
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| MemberView {
            account_id: r.account_id,
            usr_id: r.usr_id,
            display_name: r.display_name,
            role: Role::parse(&r.role).unwrap_or(Role::Member),
            verified: false,
        })
        .collect())
}

/// My view of one hub, or 404 when I am not in it (existence is not revealed).
pub async fn load_for(ctx: &Ctx, me: &Me, hub_id: &str) -> ApiResult<HubRow> {
    let global_role = if me.developer { "owner" } else { "member" };
    let sql = format!(
        "SELECT {HUB_COLS}, m.role AS role, {MEMBER_COUNT} AS mc FROM hubs h JOIN members m ON m.hub_id = h.id \
         WHERE h.id = ?1 AND m.account_id = ?2 \
         UNION ALL \
         SELECT {HUB_COLS}, ?3 AS role, 0 AS mc FROM hubs h WHERE h.id = ?1 AND h.kind = 'global'"
    );
    let row = db::first::<HubRow>(&ctx.db, &sql, &[s(hub_id), s(&me.id), s(global_role)]).await?;
    with_global_owner(ctx, row.into_iter().collect())
        .pop()
        .ok_or_else(|| api_err(404, "not_found", "No such hub."))
}

fn role_of(h: &HubRow) -> Role {
    Role::parse(&h.role).unwrap_or(Role::Member)
}

pub async fn full(ctx: &Ctx, row: HubRow) -> ApiResult<HubFull> {
    let is_global = row.kind == "global";
    let members = if is_global {
        Vec::new()
    } else {
        members_of(ctx, &row.id).await?
    };
    let online = if is_global {
        global_online(ctx).await?
    } else {
        0
    };
    Ok(HubFull {
        hub: row.into_view(online),
        members,
    })
}

fn parse_location(raw: &str) -> ApiResult<Instance> {
    Instance::parse_location(raw).map_err(|e| {
        api_err(
            400,
            "bad_location",
            format!("Not a valid VRChat location: {e}"),
        )
    })
}

fn canonical_location(raw: &str) -> ApiResult<String> {
    parse_location(raw).map(|i| i.location())
}

fn bad_name() -> ApiError {
    api_err(
        400,
        "bad_name",
        "Hub names are 1 to 40 characters, no control characters.",
    )
}

/// The people-per-instance setting of a request. Only global hubs have one.
fn wanted_per_instance(req: Option<u32>, global: bool) -> ApiResult<Option<i64>> {
    let bad = || {
        api_err(
            400,
            "bad_per_instance",
            "People per instance: 1 to 80, for global hubs only.",
        )
    };
    match req {
        None => Ok(None),
        Some(_) if !global => Err(bad()),
        Some(v) => clean_per_instance(v)
            .map(|v| Some(i64::from(v)))
            .ok_or_else(bad),
    }
}

pub async fn create(ctx: &Ctx, me: &Me, req: HubCreate) -> ApiResult<HubFull> {
    let name = clean_hub_name(&req.name).ok_or_else(bad_name)?;
    let mut location = canonical_location(&req.location)?;
    let per_instance = wanted_per_instance(req.per_instance, req.kind == HubKind::Global)?;
    if req.kind == HubKind::Global && !me.developer {
        return Err(api_err(
            403,
            "developers_only",
            "Only developers can create global hubs.",
        ));
    }
    if req.kind == HubKind::Global {
        location = global_location(ctx, &location)?;
        let there = db::count(
            &ctx.db,
            "SELECT COUNT(*) AS c FROM hubs WHERE kind = 'global'",
            &[],
        )
        .await?;
        if there >= MAX_GLOBAL_HUBS as i64 {
            return Err(api_err(
                409,
                "hub_limit",
                format!("There can be up to {MAX_GLOBAL_HUBS} global hubs."),
            ));
        }
    }
    if req.kind == HubKind::Hub {
        let owned = db::count(
            &ctx.db,
            "SELECT COUNT(*) AS c FROM hubs WHERE owner_id = ? AND kind = 'hub'",
            &[s(&me.id)],
        )
        .await?;
        if owned >= MAX_OWNED_HUBS as i64 {
            return Err(api_err(
                409,
                "hub_limit",
                format!("You can create up to {MAX_OWNED_HUBS} hubs."),
            ));
        }
        check_joined_limit(ctx, me).await?;
    }
    let id = random_id();
    let kind = if req.kind == HubKind::Global {
        "global"
    } else {
        "hub"
    };
    let mut stmts: Vec<(&str, Vec<JsValue>)> = vec![(
        "INSERT INTO hubs (id, name, kind, owner_id, location, rev, created_at, updated_at, per_instance) VALUES (?,?,?,?,?,1,?,?,?)",
        vec![
            s(&id),
            s(&name),
            s(kind),
            s(&me.id),
            s(&location),
            n(ctx.now),
            n(ctx.now),
            n(per_instance.unwrap_or(0)),
        ],
    )];
    if req.kind == HubKind::Hub {
        stmts.push((
            "INSERT INTO members (hub_id, account_id, role, joined_at) VALUES (?,?,'owner',?)",
            vec![s(&id), s(&me.id), n(ctx.now)],
        ));
    }
    db::batch(&ctx.db, stmts).await?;
    if req.kind == HubKind::Global {
        live::ask_to_sync(ctx, None).await;
    }
    full(ctx, load_for(ctx, me, &id).await?).await
}

async fn check_joined_limit(ctx: &Ctx, me: &Me) -> ApiResult<()> {
    let joined = db::count(
        &ctx.db,
        "SELECT COUNT(*) AS c FROM members WHERE account_id = ?",
        &[s(&me.id)],
    )
    .await?;
    if joined >= MAX_JOINED_HUBS as i64 {
        return Err(api_err(
            409,
            "joined_limit",
            format!("You can be in up to {MAX_JOINED_HUBS} hubs."),
        ));
    }
    Ok(())
}

pub async fn update(ctx: &Ctx, me: &Me, hub_id: &str, req: HubUpdate) -> ApiResult<HubFull> {
    let row = load_for(ctx, me, hub_id).await?;
    if !role_of(&row).can_edit() {
        return Err(api_err(
            403,
            "forbidden",
            "Only the owner and admins can edit this hub.",
        ));
    }
    let name = match &req.name {
        Some(v) => clean_hub_name(v).ok_or_else(bad_name)?,
        None => row.name.clone(),
    };
    let location = match &req.location {
        Some(v) if row.is_global() => global_location(ctx, v)?,
        Some(v) => canonical_location(v)?,
        None => row.location.clone(),
    };
    let per_instance =
        wanted_per_instance(req.per_instance, row.is_global())?.unwrap_or(row.per_instance);
    let changed = db::run(
        &ctx.db,
        "UPDATE hubs SET name = ?, location = ?, per_instance = ?, rev = rev + 1, updated_at = ? \
         WHERE id = ? AND rev = ?",
        &[
            s(&name),
            s(&location),
            n(per_instance),
            n(ctx.now),
            s(hub_id),
            n(req.rev),
        ],
    )
    .await?;
    if changed == 0 {
        return Err(api_err(
            409,
            "rev_conflict",
            "The hub changed since you loaded it. Sync and try again.",
        ));
    }
    if row.is_global() && location != row.location {
        // a new place starts empty: who is where, and what was closed, was about the old one
        db::batch(
            &ctx.db,
            vec![
                ("DELETE FROM seats WHERE hub_id = ?", vec![s(hub_id)]),
                (
                    "DELETE FROM closed_instances WHERE hub_id = ?",
                    vec![s(hub_id)],
                ),
            ],
        )
        .await?;
    }
    tell_hub(ctx, &row).await;
    full(ctx, load_for(ctx, me, hub_id).await?).await
}

pub async fn delete(ctx: &Ctx, me: &Me, hub_id: &str) -> ApiResult<()> {
    let row = load_for(ctx, me, hub_id).await?;
    if !role_of(&row).can_delete_hub() {
        return Err(api_err(
            403,
            "forbidden",
            "Only the owner can delete this hub.",
        ));
    }
    let to = audience(ctx, &row).await;
    db::run(&ctx.db, "DELETE FROM hubs WHERE id = ?", &[s(hub_id)]).await?;
    live::ask_to_sync(ctx, to).await;
    Ok(())
}

pub async fn leave(ctx: &Ctx, me: &Me, hub_id: &str) -> ApiResult<()> {
    let row = load_for(ctx, me, hub_id).await?;
    if row.kind == "global" {
        return Err(api_err(409, "global_hub", "Everyone is in a global hub."));
    }
    if role_of(&row) == Role::Owner {
        return Err(api_err(
            409,
            "owner_cannot_leave",
            "Delete the hub instead (owners cannot leave).",
        ));
    }
    db::batch(
        &ctx.db,
        vec![
            (
                "DELETE FROM members WHERE hub_id = ? AND account_id = ?",
                vec![s(hub_id), s(&me.id)],
            ),
            bump(hub_id, ctx.now),
        ],
    )
    .await?;
    tell_hub(ctx, &row).await;
    Ok(())
}

fn bump(hub_id: &str, now: i64) -> (&'static str, Vec<JsValue>) {
    (
        "UPDATE hubs SET rev = rev + 1, updated_at = ? WHERE id = ?",
        vec![n(now), s(hub_id)],
    )
}

fn revoke_invites_of(hub_id: &str, account: &str) -> (&'static str, Vec<JsValue>) {
    (
        "UPDATE invites SET revoked = 1 WHERE hub_id = ? AND created_by = ?",
        vec![s(hub_id), s(account)],
    )
}

async fn target_role(ctx: &Ctx, hub_id: &str, account: &str) -> ApiResult<Role> {
    #[derive(Deserialize)]
    struct R {
        role: String,
    }
    let r = db::first::<R>(
        &ctx.db,
        "SELECT role FROM members WHERE hub_id = ? AND account_id = ?",
        &[s(hub_id), s(account)],
    )
    .await?
    .ok_or_else(|| api_err(404, "not_found", "That person is not in this hub."))?;
    Ok(Role::parse(&r.role).unwrap_or(Role::Member))
}

pub async fn kick(ctx: &Ctx, me: &Me, hub_id: &str, account: &str) -> ApiResult<()> {
    let row = load_for(ctx, me, hub_id).await?;
    if row.kind == "global" {
        return Err(api_err(
            409,
            "global_hub",
            "Global hubs have no member list.",
        ));
    }
    let target = target_role(ctx, hub_id, account).await?;
    if !role_of(&row).can_kick(target) {
        return Err(api_err(403, "forbidden", "You cannot remove that member."));
    }
    db::batch(
        &ctx.db,
        vec![
            // codes they already know must not let them back in: neither their own invites nor
            // older ones from others (`join` compares the times)
            (
                "INSERT INTO hub_bans (hub_id, account_id, created_at) VALUES (?1,?2,?3) \
                 ON CONFLICT(hub_id, account_id) DO UPDATE SET created_at = excluded.created_at",
                vec![s(hub_id), s(account), n(ctx.now)],
            ),
            revoke_invites_of(hub_id, account),
            (
                "DELETE FROM members WHERE hub_id = ? AND account_id = ?",
                vec![s(hub_id), s(account)],
            ),
            bump(hub_id, ctx.now),
        ],
    )
    .await?;
    let mut to = live::members(ctx, hub_id).await;
    to.insert(account.to_owned());
    live::ask_to_sync(ctx, Some(to)).await;
    Ok(())
}

pub async fn set_role(
    ctx: &Ctx,
    me: &Me,
    hub_id: &str,
    account: &str,
    role: Role,
) -> ApiResult<()> {
    let row = load_for(ctx, me, hub_id).await?;
    if row.kind == "global" {
        return Err(api_err(
            409,
            "global_hub",
            "Global hubs have no member list.",
        ));
    }
    if !role_of(&row).can_set_role(role) {
        return Err(api_err(
            403,
            "forbidden",
            "Only the owner can change roles (member or admin).",
        ));
    }
    if target_role(ctx, hub_id, account).await? == Role::Owner {
        return Err(api_err(
            409,
            "owner_role",
            "The owner's role cannot be changed.",
        ));
    }
    let mut stmts = vec![
        (
            "UPDATE members SET role = ? WHERE hub_id = ? AND account_id = ?",
            vec![s(role.as_str()), s(hub_id), s(account)],
        ),
        bump(hub_id, ctx.now),
    ];
    if !role.can_invite() {
        // who may not invite any more has no working invites either
        stmts.push(revoke_invites_of(hub_id, account));
    }
    db::batch(&ctx.db, stmts).await?;
    tell_hub(ctx, &row).await;
    Ok(())
}

// ---------------- invites ----------------

fn code_hash(code: &str) -> String {
    sha256_hex(&[b"invite-v1:", code.as_bytes()])
}

#[derive(Deserialize)]
pub struct InviteRow {
    id: String,
    expires_at: i64,
    max_uses: i64,
    uses: i64,
    revoked: i64,
}

impl InviteRow {
    fn view(self, code: Option<String>) -> InviteView {
        InviteView {
            id: self.id,
            code,
            expires_at: self.expires_at,
            max_uses: self.max_uses as u32,
            uses: self.uses as u32,
            revoked: self.revoked != 0,
        }
    }
}

pub async fn create_invite(
    ctx: &Ctx,
    me: &Me,
    hub_id: &str,
    req: InviteCreate,
) -> ApiResult<InviteView> {
    let row = load_for(ctx, me, hub_id).await?;
    if row.kind == "global" {
        return Err(api_err(
            409,
            "global_hub",
            "Global hubs are open to everyone, no invites.",
        ));
    }
    if !role_of(&row).can_invite() {
        return Err(api_err(
            403,
            "forbidden",
            "Only the owner and admins can make invites.",
        ));
    }
    let ttl = req.ttl_secs.unwrap_or(INVITE_DEFAULT_TTL_SECS);
    let uses = req.max_uses.unwrap_or(INVITE_DEFAULT_USES);
    if ttl == 0 || ttl > INVITE_MAX_TTL_SECS || uses == 0 || uses > INVITE_MAX_USES {
        return Err(api_err(
            400,
            "bad_invite",
            "Invite lifetime or use count is out of range.",
        ));
    }
    // both counts in one round trip to D1
    #[derive(serde::Deserialize)]
    struct Counts {
        active: i64,
        today: i64,
    }
    let counts = db::first::<Counts>(
        &ctx.db,
        "SELECT \
           COALESCE(SUM(CASE WHEN revoked = 0 AND expires_at > ? AND uses < max_uses THEN 1 ELSE 0 END), 0) AS active, \
           COALESCE(SUM(CASE WHEN created_at > ? THEN 1 ELSE 0 END), 0) AS today \
         FROM invites WHERE hub_id = ?",
        &[n(ctx.now), n(ctx.now - 86400), s(hub_id)],
    )
    .await?
    .unwrap_or(Counts {
        active: 0,
        today: 0,
    });
    let (active, today) = (counts.active, counts.today);
    if active >= MAX_ACTIVE_INVITES_PER_HUB as i64 || today >= MAX_INVITES_PER_HUB_PER_DAY as i64 {
        return Err(api_err(
            429,
            "invite_limit",
            "Too many invites. Revoke old ones or try tomorrow.",
        ));
    }
    let code = invite_code_from_bytes(&random_bytes::<INVITE_CODE_LEN>());
    let id = random_id();
    let expires_at = ctx.now + ttl as i64;
    db::run(
        &ctx.db,
        "INSERT INTO invites (id, hub_id, code_hash, created_by, created_at, expires_at, max_uses) VALUES (?,?,?,?,?,?,?)",
        &[
            s(&id),
            s(hub_id),
            s(&code_hash(&code)),
            s(&me.id),
            n(ctx.now),
            n(expires_at),
            n(uses as i64),
        ],
    )
    .await?;
    Ok(InviteView {
        id,
        code: Some(format_invite_code(&code)),
        expires_at,
        max_uses: uses,
        uses: 0,
        revoked: false,
    })
}

pub async fn list_invites(ctx: &Ctx, me: &Me, hub_id: &str) -> ApiResult<Vec<InviteView>> {
    let row = load_for(ctx, me, hub_id).await?;
    if !role_of(&row).can_invite() {
        return Err(api_err(
            403,
            "forbidden",
            "Only the owner and admins can see invites.",
        ));
    }
    let rows = db::all::<InviteRow>(
        &ctx.db,
        "SELECT id, expires_at, max_uses, uses, revoked FROM invites WHERE hub_id = ? AND expires_at > ? \
         ORDER BY created_at DESC LIMIT 50",
        &[s(hub_id), n(ctx.now - 86400)],
    )
    .await?;
    Ok(rows.into_iter().map(|r| r.view(None)).collect())
}

pub async fn revoke_invite(ctx: &Ctx, me: &Me, hub_id: &str, invite_id: &str) -> ApiResult<()> {
    let row = load_for(ctx, me, hub_id).await?;
    if !role_of(&row).can_invite() {
        return Err(api_err(
            403,
            "forbidden",
            "Only the owner and admins can revoke invites.",
        ));
    }
    let changed = db::run(
        &ctx.db,
        "UPDATE invites SET revoked = 1 WHERE id = ? AND hub_id = ?",
        &[s(invite_id), s(hub_id)],
    )
    .await?;
    if changed == 0 {
        return Err(api_err(404, "not_found", "No such invite."));
    }
    Ok(())
}

#[derive(Deserialize)]
struct InviteLookup {
    id: String,
    hub_id: String,
    created_at: i64,
    expires_at: i64,
    max_uses: i64,
    uses: i64,
    revoked: i64,
    hub_name: String,
    owner_name: String,
    mc: i64,
}

async fn lookup(ctx: &Ctx, raw_code: &str) -> ApiResult<InviteLookup> {
    let bad = || api_err(404, "bad_code", "That invite code is not valid.");
    let code = normalize_invite_code(raw_code).ok_or_else(bad)?;
    let found = db::first::<InviteLookup>(
        &ctx.db,
        "SELECT i.id, i.hub_id, i.created_at, i.expires_at, i.max_uses, i.uses, i.revoked, h.name AS hub_name, \
                COALESCE(a.display_name, '') AS owner_name, \
                (SELECT COUNT(*) FROM members x WHERE x.hub_id = h.id) AS mc \
         FROM invites i JOIN hubs h ON h.id = i.hub_id LEFT JOIN accounts a ON a.id = h.owner_id \
         WHERE i.code_hash = ? AND h.kind = 'hub'",
        &[s(&code_hash(&code))],
    )
    .await?
    .ok_or_else(bad)?;
    // Same answer for unknown, revoked, expired and used-up codes.
    if found.revoked != 0 || found.expires_at <= ctx.now || found.uses >= found.max_uses {
        return Err(bad());
    }
    Ok(found)
}

pub async fn preview(ctx: &Ctx, raw_code: &str) -> ApiResult<InvitePreview> {
    let f = lookup(ctx, raw_code).await?;
    Ok(InvitePreview {
        hub_name: f.hub_name,
        member_count: f.mc as u32,
        owner_name: f.owner_name,
    })
}

pub async fn join(ctx: &Ctx, me: &Me, raw_code: &str) -> ApiResult<HubFull> {
    let f = lookup(ctx, raw_code).await?;
    let already = db::count(
        &ctx.db,
        "SELECT COUNT(*) AS c FROM members WHERE hub_id = ? AND account_id = ?",
        &[s(&f.hub_id), s(&me.id)],
    )
    .await?;
    if already == 0 {
        if f.mc >= MAX_MEMBERS_PER_HUB as i64 {
            return Err(api_err(409, "hub_full", "This hub is full."));
        }
        let banned = db::count(
            &ctx.db,
            "SELECT COUNT(*) AS c FROM hub_bans WHERE hub_id = ? AND account_id = ? AND created_at >= ?",
            &[s(&f.hub_id), s(&me.id), n(f.created_at)],
        )
        .await?;
        if banned != 0 {
            return Err(api_err(
                403,
                "removed",
                "You were removed from this hub. Ask for a new invite.",
            ));
        }
        // VRChat ids are claims. Two members with the same one would look like one person, and
        // whoever copied it could pass for the other.
        let taken = db::count(
            &ctx.db,
            "SELECT COUNT(*) AS c FROM members m JOIN accounts a ON a.id = m.account_id \
             WHERE m.hub_id = ? AND a.usr_id = ? AND a.id != ?",
            &[s(&f.hub_id), s(&me.usr_id), s(&me.id)],
        )
        .await?;
        if taken != 0 {
            return Err(api_err(
                409,
                "usr_taken",
                "Someone in this hub already uses your VRChat account. Ask the owner to remove them.",
            ));
        }
        check_joined_limit(ctx, me).await?;
        // Use up one invite use first; if someone else took the last one, this changes nothing.
        let took = db::run(
            &ctx.db,
            "UPDATE invites SET uses = uses + 1 WHERE id = ? AND uses < max_uses AND revoked = 0 AND expires_at > ?",
            &[s(&f.id), n(ctx.now)],
        )
        .await?;
        if took == 0 {
            return Err(api_err(404, "bad_code", "That invite code is not valid."));
        }
        db::batch(
            &ctx.db,
            vec![
                (
                    "INSERT OR IGNORE INTO members (hub_id, account_id, role, joined_at) VALUES (?,?,'member',?)",
                    vec![s(&f.hub_id), s(&me.id), n(ctx.now)],
                ),
                (
                    "DELETE FROM hub_bans WHERE hub_id = ? AND account_id = ?",
                    vec![s(&f.hub_id), s(&me.id)],
                ),
                bump(&f.hub_id, ctx.now),
            ],
        )
        .await?;
        live::ask_to_sync(ctx, Some(live::members(ctx, &f.hub_id).await)).await;
    }
    full(ctx, load_for(ctx, me, &f.hub_id).await?).await
}

// ---------------- account deletion ----------------

/// Delete my account. Hubs I own pass to the longest-standing admin, else the oldest member,
/// else are deleted with me.
pub async fn delete_account(ctx: &Ctx, me: &Me) -> ApiResult<()> {
    #[derive(Deserialize)]
    struct Owned {
        id: String,
    }
    #[derive(Deserialize)]
    struct Next {
        account_id: String,
    }
    let owned = db::all::<Owned>(
        &ctx.db,
        "SELECT hub_id AS id FROM members WHERE account_id = ? AND role = 'owner'",
        &[s(&me.id)],
    )
    .await?;
    for h in owned {
        let next = db::first::<Next>(
            &ctx.db,
            "SELECT account_id FROM members WHERE hub_id = ? AND account_id != ? \
             ORDER BY (role = 'admin') DESC, joined_at, account_id LIMIT 1",
            &[s(&h.id), s(&me.id)],
        )
        .await?;
        match next {
            Some(nx) => {
                db::batch(
                    &ctx.db,
                    vec![
                        (
                            "UPDATE members SET role = 'owner' WHERE hub_id = ? AND account_id = ?",
                            vec![s(&h.id), s(&nx.account_id)],
                        ),
                        (
                            "UPDATE hubs SET owner_id = ? WHERE id = ?",
                            vec![s(&nx.account_id), s(&h.id)],
                        ),
                        bump(&h.id, ctx.now),
                    ],
                )
                .await?;
            }
            None => {
                db::run(&ctx.db, "DELETE FROM hubs WHERE id = ?", &[s(&h.id)]).await?;
            }
        }
    }
    let hubs: Vec<String> = db::all::<Owned>(
        &ctx.db,
        "SELECT hub_id AS id FROM members WHERE account_id = ?",
        &[s(&me.id)],
    )
    .await?
    .into_iter()
    .map(|h| h.id)
    .collect();
    let mut others: BTreeSet<String> = live::members_of(ctx, &hubs)
        .await?
        .into_values()
        .flatten()
        .collect();
    others.remove(&me.id);
    // Memberships in other hubs change their member lists.
    db::run(
        &ctx.db,
        "UPDATE hubs SET rev = rev + 1, updated_at = ? WHERE id IN (SELECT hub_id FROM members WHERE account_id = ?)",
        &[n(ctx.now), s(&me.id)],
    )
    .await?;
    db::batch(
        &ctx.db,
        vec![
            // The record of a removal goes with the account. So that a new account can't come
            // back with an old code, the codes from before the removal stop working.
            (
                "UPDATE invites SET revoked = 1 WHERE EXISTS (SELECT 1 FROM hub_bans b \
                 WHERE b.account_id = ? AND b.hub_id = invites.hub_id AND b.created_at >= invites.created_at)",
                vec![s(&me.id)],
            ),
            ("DELETE FROM invites WHERE created_by = ?", vec![s(&me.id)]),
            ("DELETE FROM accounts WHERE id = ?", vec![s(&me.id)]),
        ],
    )
    .await?;
    live::close(ctx, &me.id).await;
    live::ask_to_sync(ctx, Some(others)).await;
    Ok(())
}
