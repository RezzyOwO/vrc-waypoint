//! VRC Waypoint server: a Cloudflare Worker written in Rust, with D1 for storage.
//! Routes are under `/v1` plus the public invite landing page `/i/<code>`.
#![forbid(unsafe_code)]

mod admin;
mod auth;
mod backup;
mod card;
mod db;
mod discord;
mod export;
mod hubs;
mod live;
mod page;
mod places;
mod status;
mod sync;
mod util;

use vrcwaypoint_shared::rules::code_from_link_or_text;
use vrcwaypoint_shared::wire::*;
use worker::*;

use util::*;

/// Must match the daily entry in `wrangler.toml`.
const DAILY_CRON: &str = "17 3 * * *";

pub struct Ctx {
    pub env: Env,
    pub db: D1Database,
    pub now: i64,
    /// Who the per-address limits count (see `limit_key`); never stored.
    pub ip: String,
}

pub fn poll_secs(ctx: &Ctx, idle: bool) -> u32 {
    let name = if idle { "POLL_SECS_IDLE" } else { "POLL_SECS" };
    ctx.env
        .var(name)
        .ok()
        .and_then(|v| v.to_string().parse().ok())
        .unwrap_or(if idle { 180 } else { 60 })
}

/// How long after its last sync somebody still counts as online: long enough that an app in the
/// tray, which syncs at the idle interval, does not flicker to offline between two syncs.
pub fn presence_ttl(ctx: &Ctx) -> i64 {
    (i64::from(poll_secs(ctx, true)) + 60).max(150)
}

fn var(ctx: &Ctx, name: &str, default: &str) -> String {
    ctx.env
        .var(name)
        .map(|v| v.to_string())
        .unwrap_or_else(|_| default.to_owned())
}

/// Per-key rate limit with a Workers Rate Limiting binding. A missing binding (local tests)
/// means no limit.
async fn limit(ctx: &Ctx, binding: &str, key: &str) -> ApiResult<()> {
    if let Ok(rl) = ctx.env.get_binding::<RateLimiter>(binding) {
        if !rl.limit(key.to_owned()).await?.success {
            return Err(api_err(
                429,
                "rate_limited",
                "Slow down a little and try again.",
            ));
        }
    }
    Ok(())
}

fn finish(mut res: Response) -> Response {
    let h = res.headers_mut();
    if h.get("Cache-Control").ok().flatten().is_none() {
        let _ = h.set("Cache-Control", "no-store");
    }
    let _ = h.set("X-Content-Type-Options", "nosniff");
    let _ = h.set("Referrer-Policy", "no-referrer");
    let _ = h.set("Strict-Transport-Security", "max-age=31536000");
    res
}

#[event(fetch)]
async fn fetch(req: Request, env: Env, _ctx: Context) -> Result<Response> {
    let ctx = Ctx {
        db: env.d1("DB")?,
        now: now(),
        ip: limit_key(&req.headers().get("CF-Connecting-IP")?.unwrap_or_default()),
        env,
    };
    let res = match route(req, &ctx).await {
        Ok(r) => r,
        Err(e) => error_response(&e),
    };
    Ok(finish(res))
}

fn no_content() -> ApiResult<Response> {
    Ok(Response::empty()?.with_status(204))
}

async fn route(mut req: Request, ctx: &Ctx) -> ApiResult<Response> {
    let method = req.method();
    let path = req.path();
    let parts: Vec<&str> = path.trim_matches('/').split('/').collect();

    // the public landing page
    if let ("GET", ["i", code]) = (method.to_string().as_str(), parts.as_slice()) {
        limit(ctx, "RL_PUBLIC", &ctx.ip).await?;
        return page::invite_page(ctx, code).await;
    }
    if method == Method::Get && parts.len() == 1 && page::is_legal(parts[0]) {
        limit(ctx, "RL_PUBLIC", &ctx.ip).await?;
        return page::legal(parts[0]);
    }
    if let ("GET", ["card", name]) = (method.to_string().as_str(), parts.as_slice()) {
        limit(ctx, "RL_PUBLIC", &ctx.ip).await?;
        return page::card_image(name);
    }
    if let ("GET", ["assets", name]) = (method.to_string().as_str(), parts.as_slice()) {
        if let Some(r) = page::asset(name) {
            return r;
        }
    }
    if parts.first() != Some(&"v1") {
        return Err(api_err(404, "not_found", "Not found."));
    }
    let rest = &parts[1..];
    let m = method.to_string();

    // ----- no login needed -----
    match (m.as_str(), rest) {
        ("GET", ["bootstrap"]) => {
            return json(&Bootstrap {
                server_version: env!("CARGO_PKG_VERSION").to_owned(),
                api: 1,
                min_app_version: var(ctx, "MIN_APP_VERSION", "2026.0.1"),
                maintenance: var(ctx, "MAINTENANCE", "false") == "true",
                poll_secs: poll_secs(ctx, false),
                poll_secs_idle: poll_secs(ctx, true),
            });
        }
        ("GET", ["status"]) => {
            limit(ctx, "RL_PUBLIC", &ctx.ip).await?;
            let maintenance = var(ctx, "MAINTENANCE", "false") == "true";
            return json(&status::summary(ctx, maintenance).await?);
        }
        ("POST", ["auth", "challenge"]) => {
            limit(ctx, "RL_AUTH", &ctx.ip).await?;
            return json(&auth::challenge(ctx)?);
        }
        ("POST", ["auth", "login"]) => {
            limit(ctx, "RL_AUTH", &ctx.ip).await?;
            let body: LoginReq = read_json(&mut req).await?;
            return json(&auth::login(ctx, body).await?);
        }
        ("GET", ["auth", "discord", "start"]) => {
            limit(ctx, "RL_AUTH", &ctx.ip).await?;
            return discord::start(ctx, &req.url()?);
        }
        ("GET", ["auth", "discord", "callback"]) => {
            limit(ctx, "RL_AUTH", &ctx.ip).await?;
            return discord::callback(ctx, &req.url()?).await;
        }
        ("GET", ["invites", code, "preview"]) => {
            limit(ctx, "RL_PUBLIC", &ctx.ip).await?;
            return json(&hubs::preview(ctx, code).await?);
        }
        _ => {}
    }

    if var(ctx, "MAINTENANCE", "false") == "true" {
        return Err(api_err(
            503,
            "maintenance",
            "Waypoint is down for maintenance.",
        ));
    }

    // ----- logged in -----
    // before the first database lookup, so guessed or stale tokens can't be sent without end
    limit(ctx, "RL_API", &ctx.ip).await?;
    let me = auth::authenticate(ctx, &req).await?;
    match (m.as_str(), rest) {
        ("GET", ["me"]) => {
            limit(ctx, "RL_READ", &me.id).await?;
            json(&me.view())
        }
        ("GET", ["me", "export"]) => {
            limit(ctx, "RL_WRITE", &me.id).await?;
            let mut res = json(&export::export(ctx, &me).await?)?;
            res.headers_mut().set(
                "Content-Disposition",
                "attachment; filename=\"vrc-waypoint-export.json\"",
            )?;
            Ok(res)
        }
        ("DELETE", ["me"]) => {
            limit(ctx, "RL_WRITE", &me.id).await?;
            hubs::delete_account(ctx, &me).await?;
            no_content()
        }
        ("POST", ["auth", "logout"]) => {
            limit(ctx, "RL_WRITE", &me.id).await?;
            auth::logout(ctx, &me).await?;
            live::close(ctx, &me.id).await;
            no_content()
        }
        ("GET", ["admin", "stats"]) => {
            limit(ctx, "RL_READ", &me.id).await?;
            json(&admin::stats(ctx, &me, var(ctx, "MAINTENANCE", "false") == "true").await?)
        }
        ("POST", ["admin", "announcements"]) => {
            limit(ctx, "RL_WRITE", &me.id).await?;
            let body: AnnounceCreate = read_json(&mut req).await?;
            let made = admin::create(ctx, &me, body).await?;
            live::ask_to_sync(ctx, None).await;
            Ok(json(&made)?.with_status(201))
        }
        ("DELETE", ["admin", "announcements", id]) => {
            limit(ctx, "RL_WRITE", &me.id).await?;
            admin::remove(ctx, &me, id).await?;
            live::ask_to_sync(ctx, None).await;
            no_content()
        }
        ("POST", ["sync"]) => {
            limit(ctx, "RL_READ", &me.id).await?;
            let body: SyncReq = read_json(&mut req).await?;
            json(&sync::sync(ctx, &me, body).await?)
        }
        ("GET", ["live"]) => {
            limit(ctx, "RL_READ", &me.id).await?;
            live::connect(ctx, &me, &req).await
        }
        ("POST", ["hubs"]) => {
            limit(ctx, "RL_WRITE", &me.id).await?;
            let body: HubCreate = read_json(&mut req).await?;
            Ok(json(&hubs::create(ctx, &me, body).await?)?.with_status(201))
        }
        ("GET", ["hubs", id]) => {
            limit(ctx, "RL_READ", &me.id).await?;
            let row = hubs::load_for(ctx, &me, id).await?;
            json(&hubs::full(ctx, row).await?)
        }
        ("PUT", ["hubs", id]) => {
            limit(ctx, "RL_WRITE", &me.id).await?;
            let body: HubUpdate = read_json(&mut req).await?;
            json(&hubs::update(ctx, &me, id, body).await?)
        }
        ("DELETE", ["hubs", id]) => {
            limit(ctx, "RL_WRITE", &me.id).await?;
            hubs::delete(ctx, &me, id).await?;
            no_content()
        }
        ("POST", ["hubs", id, "place"]) => {
            limit(ctx, "RL_WRITE", &me.id).await?;
            let body: PlaceReq = read_json(&mut req).await?;
            json(&places::take(ctx, &me, id, body).await?)
        }
        ("POST", ["hubs", id, "leave"]) => {
            limit(ctx, "RL_WRITE", &me.id).await?;
            hubs::leave(ctx, &me, id).await?;
            no_content()
        }
        ("DELETE", ["hubs", id, "members", account]) => {
            limit(ctx, "RL_WRITE", &me.id).await?;
            hubs::kick(ctx, &me, id, account).await?;
            no_content()
        }
        ("PUT", ["hubs", id, "members", account, "role"]) => {
            limit(ctx, "RL_WRITE", &me.id).await?;
            let body: RoleReq = read_json(&mut req).await?;
            hubs::set_role(ctx, &me, id, account, body.role).await?;
            no_content()
        }
        ("GET", ["hubs", id, "invites"]) => {
            limit(ctx, "RL_READ", &me.id).await?;
            json(&hubs::list_invites(ctx, &me, id).await?)
        }
        ("POST", ["hubs", id, "invites"]) => {
            limit(ctx, "RL_WRITE", &me.id).await?;
            // an empty body means "use the defaults"
            let text = read_body(&mut req).await?;
            let body: InviteCreate = if text.trim_ascii().is_empty() {
                InviteCreate::default()
            } else {
                serde_json::from_slice(&text)?
            };
            Ok(json(&hubs::create_invite(ctx, &me, id, body).await?)?.with_status(201))
        }
        ("DELETE", ["hubs", id, "invites", invite]) => {
            limit(ctx, "RL_WRITE", &me.id).await?;
            hubs::revoke_invite(ctx, &me, id, invite).await?;
            no_content()
        }
        ("POST", ["invites", "join"]) => {
            // wrong guesses are the thing to slow down: per account and per address
            limit(ctx, "RL_JOIN", &me.id).await?;
            limit(ctx, "RL_JOIN", &ctx.ip).await?;
            let body: JoinReq = read_json(&mut req).await?;
            // accept a pasted link as well as a bare code
            let code = code_from_link_or_text(&body.code)
                .ok_or_else(|| api_err(404, "bad_code", "That invite code is not valid."))?;
            Ok(json(&hubs::join(ctx, &me, &code).await?)?.with_status(200))
        }
        _ => Err(api_err(404, "not_found", "Not found.")),
    }
}

/// Cron triggers. Every 5 minutes: record a health check. Daily: cleanup of expired
/// sessions, old invites and stale presence, then a backup.
#[event(scheduled)]
async fn scheduled(event: ScheduledEvent, env: Env, _ctx: ScheduleContext) {
    let Ok(d1) = env.d1("DB") else { return };
    if event.cron() != DAILY_CRON {
        status::record(&d1).await;
        return;
    }
    let t = now();
    for (sql, cutoff) in [
        ("DELETE FROM sessions WHERE expires_at < ?", t),
        (
            "DELETE FROM invites WHERE expires_at < ? OR revoked = 1",
            t - 7 * 86400,
        ),
        ("DELETE FROM presence WHERE seen_at < ?", t - 3600),
        ("DELETE FROM seats WHERE seen_at < ?", t - 3600),
        (
            "DELETE FROM closed_instances WHERE seen_at < ?",
            t - places::CLOSED_SECS,
        ),
        ("DELETE FROM discord_codes WHERE expires_at < ?", t),
        (
            "DELETE FROM announcements WHERE ends_at < ?",
            t - 30 * 86400,
        ),
    ] {
        if let Err(e) = db::run(&d1, sql, &[db::n(cutoff)]).await {
            console_error!("cleanup failed: {e}");
        }
    }
    backup::run(&env, &d1).await;
}
