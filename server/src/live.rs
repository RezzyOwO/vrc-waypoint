//! Push to the open apps, so a change shows within a second or two instead of at the next sync.
//!
//! Every app keeps one WebSocket (`GET /v1/live`) to a single Durable Object. A request that
//! changes something hands it a [`Push`]; the object passes that on. Nothing here is the truth:
//! that is D1, and an app that misses a message gets the same facts with its next sync. So a
//! failure in here is logged and never fails the request that caused it.
//!
//! The sockets are hibernatable: while nothing happens the object sleeps and costs nothing.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use vrcwaypoint_shared::wire::LiveMsg;
use worker::js_sys::{Function, Reflect};
use worker::wasm_bindgen::{JsCast, JsValue};
use worker::*;

use crate::auth::Me;
use crate::db::{self, s};
use crate::places;
use crate::util::{api_err, now, ApiResult};
use crate::Ctx;

const BINDING: &str = "LIVE";
const ACCOUNT_HEADER: &str = "X-Waypoint-Account";
/// Open sockets per account (one per PC); the oldest ones make room.
const MAX_SOCKETS: usize = 4;

/// What a request asks the object to do.
#[derive(Default, Serialize, Deserialize)]
pub struct Push {
    pub notes: Vec<Note>,
    /// Count the global hubs again and tell everyone.
    pub count: bool,
    /// Accounts that are logged out or gone: close their sockets.
    pub close: Vec<String>,
}

#[derive(Serialize, Deserialize)]
pub struct Note {
    /// Account ids; `None` = everyone.
    pub to: Option<BTreeSet<String>>,
    pub msg: LiveMsg,
}

impl Push {
    fn is_empty(&self) -> bool {
        self.notes.is_empty() && self.close.is_empty() && !self.count
    }
}

/// Can apps connect? Not on a Worker without the binding.
pub fn available(ctx: &Ctx) -> bool {
    ctx.env.durable_object(BINDING).is_ok()
}

/// The one object. Production keeps it in the EU, like the database (`LIVE_JURISDICTION`).
fn stub(ctx: &Ctx) -> Result<Stub> {
    let mut ns = ctx.env.durable_object(BINDING)?;
    let area = crate::var(ctx, "LIVE_JURISDICTION", "");
    if !area.is_empty() {
        // not in workers-rs yet: `namespace.jurisdiction("eu")`
        let raw: &JsValue = ns.as_ref();
        let f: Function = Reflect::get(raw, &"jurisdiction".into())?.dyn_into()?;
        ns = ObjectNamespace::unchecked_from_js(f.call1(raw, &JsValue::from_str(&area))?);
    }
    ns.get_by_name("all")
}

/// `GET /v1/live`: hand the caller's WebSocket to the object.
pub async fn connect(ctx: &Ctx, me: &Me, req: &Request) -> ApiResult<Response> {
    let upgrade = req.headers().get("Upgrade")?.unwrap_or_default();
    if !upgrade.eq_ignore_ascii_case("websocket") {
        return Err(api_err(
            426,
            "websocket_only",
            "This address is for WebSockets.",
        ));
    }
    if !available(ctx) {
        return Err(api_err(404, "not_found", "Not found."));
    }
    // a request of our own: nothing the client sent (its token above all) goes further
    let headers = Headers::new();
    headers.set("Upgrade", "websocket")?;
    headers.set(ACCOUNT_HEADER, &me.id)?;
    let mut init = RequestInit::new();
    init.with_headers(headers);
    let inner = Request::new_with_init("https://live/connect", &init)?;
    Ok(stub(ctx)?.fetch_with_request(inner).await?)
}

pub async fn send(ctx: &Ctx, push: Push) {
    if push.is_empty() || !available(ctx) {
        return;
    }
    if let Err(e) = try_send(ctx, &push).await {
        console_error!("live push failed: {e}");
    }
}

async fn try_send(ctx: &Ctx, push: &Push) -> Result<()> {
    let mut init = RequestInit::new();
    init.with_method(Method::Post)
        .with_body(Some(JsValue::from_str(&serde_json::to_string(push)?)));
    let req = Request::new_with_init("https://live/push", &init)?;
    let res = stub(ctx)?.fetch_with_request(req).await?;
    if res.status_code() != 204 {
        return Err(Error::RustError(format!("status {}", res.status_code())));
    }
    Ok(())
}

/// Ask these apps (`None` = all) to sync: a hub, its members or an announcement changed.
pub async fn ask_to_sync(ctx: &Ctx, to: Option<BTreeSet<String>>) {
    if to.as_ref().is_some_and(BTreeSet::is_empty) {
        return;
    }
    let note = Note {
        to,
        msg: LiveMsg::Sync,
    };
    let push = Push {
        // for everyone: a global hub may have moved, which empties it
        count: note.to.is_none(),
        notes: vec![note],
        ..Push::default()
    };
    send(ctx, push).await;
}

/// Close the sockets of an account that logged out or was deleted.
pub async fn close(ctx: &Ctx, account: &str) {
    let push = Push {
        close: vec![account.to_owned()],
        count: true,
        ..Push::default()
    };
    send(ctx, push).await;
}

/// Who is in a hub.
pub async fn members(ctx: &Ctx, hub_id: &str) -> BTreeSet<String> {
    let hubs = [hub_id.to_owned()];
    match members_of(ctx, &hubs).await {
        Ok(mut m) => m.remove(hub_id).unwrap_or_default(),
        Err(e) => {
            console_error!("live members: {e}");
            BTreeSet::new()
        }
    }
}

/// Hub id -> account ids.
pub async fn members_of(ctx: &Ctx, hubs: &[String]) -> Result<BTreeMap<String, BTreeSet<String>>> {
    #[derive(Deserialize)]
    struct R {
        hub_id: String,
        account_id: String,
    }
    if hubs.is_empty() {
        return Ok(BTreeMap::new());
    }
    let marks = vec!["?"; hubs.len()].join(",");
    let sql = format!("SELECT hub_id, account_id FROM members WHERE hub_id IN ({marks})");
    let args: Vec<_> = hubs.iter().map(|h| s(h)).collect();
    let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for r in db::all::<R>(&ctx.db, &sql, &args).await? {
        out.entry(r.hub_id).or_default().insert(r.account_id);
    }
    Ok(out)
}

/// How long to collect changes before counting again. Counting reads a row per person online, so
/// the busier it is, the more changes share one count.
fn count_delay_ms(sockets: usize) -> i64 {
    (1_000 + sockets as i64 * 20).min(15_000)
}

#[durable_object]
pub struct Live {
    state: State,
    env: Env,
}

impl Live {
    fn accept(&self, account: &str) -> Result<Response> {
        let old = self.state.get_websockets_with_tag(account);
        for ws in old.iter().take((old.len() + 1).saturating_sub(MAX_SOCKETS)) {
            let _ = ws.close(Some(1008), Some("too many connections"));
        }
        let pair = WebSocketPair::new()?;
        self.state
            .accept_websocket_with_tags(&pair.server, &[account]);
        Response::from_websocket(pair.client)
    }

    async fn pass_on(&self, push: Push) -> Result<Response> {
        for note in &push.notes {
            let text = serde_json::to_string(&note.msg)?;
            match &note.to {
                None => self.tell(&self.state.get_websockets(), &text),
                Some(to) => {
                    for account in to {
                        self.tell(&self.state.get_websockets_with_tag(account), &text);
                    }
                }
            }
        }
        for account in &push.close {
            for ws in self.state.get_websockets_with_tag(account) {
                let _ = ws.close(Some(1008), Some("signed out"));
            }
        }
        // changes that come while an alarm is set are part of its count
        if push.count && self.state.storage().get_alarm().await?.is_none() {
            let wait = count_delay_ms(self.state.get_websockets().len());
            self.state.storage().set_alarm(wait).await?;
        }
        Ok(Response::empty()?.with_status(204))
    }

    /// A socket that is already gone just fails; its close event cleans up.
    fn tell(&self, sockets: &[WebSocket], text: &str) {
        for ws in sockets {
            let _ = ws.send_with_str(text);
        }
    }
}

impl DurableObject for Live {
    fn new(state: State, env: Env) -> Self {
        Self { state, env }
    }

    async fn fetch(&self, mut req: Request) -> Result<Response> {
        if req.path() == "/connect" {
            return match req.headers().get(ACCOUNT_HEADER)? {
                Some(a) => self.accept(&a),
                None => Response::error("no account", 400),
            };
        }
        let push: Push = req.json().await?;
        self.pass_on(push).await
    }

    async fn alarm(&self) -> Result<Response> {
        let sockets = self.state.get_websockets();
        if !sockets.is_empty() {
            let ctx = Ctx {
                db: self.env.d1("DB")?,
                now: now(),
                ip: String::new(),
                env: self.env.clone(),
            };
            let live = places::count(&ctx)
                .await
                .map_err(|e| Error::RustError(e.message))?;
            let msg = LiveMsg::Counts {
                at: ctx.now,
                online: live.online as u32,
                hubs: live.totals(),
            };
            self.tell(&sockets, &serde_json::to_string(&msg)?);
        }
        Response::empty()
    }

    /// Apps only listen; whatever one sends is ignored.
    async fn websocket_message(&self, _: WebSocket, _: WebSocketIncomingMessage) -> Result<()> {
        Ok(())
    }

    async fn websocket_close(&self, ws: WebSocket, _: usize, _: String, _: bool) -> Result<()> {
        let _ = ws.close(Some(1000), Some(""));
        Ok(())
    }

    async fn websocket_error(&self, _: WebSocket, _: Error) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::count_delay_ms;

    #[test]
    fn counting_slows_down_with_many_apps() {
        assert!(count_delay_ms(3) < 1_500);
        assert_eq!(count_delay_ms(100_000), 15_000);
    }
}
