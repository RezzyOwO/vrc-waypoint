//! Client for the Waypoint server: device-key login, hub sync, invites.
//!
//! The VRChat cookie never goes here. The account is an Ed25519 key made on this
//! PC and kept in Credential Manager together with the session token. Everything the server
//! sends is untrusted: locations are validated again before they are saved.

use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use ed25519_dalek::{Signer, SigningKey};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use vrcwaypoint_shared::instance::{Instance, InstanceName};
use vrcwaypoint_shared::rules::{Role, MAX_INSTANCES};
use vrcwaypoint_shared::wire::*;

use crate::config::{Config, GlobalMain, Homeworld, Member, Remote};
use crate::vrcapi::USER_AGENT;

pub const KEYRING_USER: &str = "waypoint-account";

// ---------- credentials ----------

/// Account key and session token, kept together in Credential Manager.
#[derive(Clone, Serialize, Deserialize)]
pub struct Creds {
    /// Ed25519 seed, base64url. The private part of the account.
    pub seed: String,
    #[serde(default)]
    pub token: Option<String>,
    /// Unix seconds.
    #[serde(default)]
    pub token_expires: i64,
}

impl std::fmt::Debug for Creds {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Creds(..)")
    }
}

impl Creds {
    pub fn generate() -> Result<Creds> {
        let mut seed = [0u8; 32];
        getrandom::fill(&mut seed).map_err(|e| anyhow!("no random numbers available: {e}"))?;
        Ok(Creds {
            seed: B64.encode(seed),
            token: None,
            token_expires: 0,
        })
    }

    fn key(&self) -> Result<SigningKey> {
        let raw = B64
            .decode(&self.seed)
            .context("stored account key is damaged")?;
        let seed: [u8; 32] = raw
            .try_into()
            .map_err(|_| anyhow!("stored account key is damaged"))?;
        Ok(SigningKey::from_bytes(&seed))
    }

    pub fn pubkey(&self) -> Result<String> {
        Ok(B64.encode(self.key()?.verifying_key().to_bytes()))
    }

    /// The same short fingerprint the server shows for this key (for the developer list).
    pub fn fingerprint(&self) -> Result<String> {
        use sha2::{Digest, Sha256};
        let pk = self.key()?.verifying_key().to_bytes();
        let mut h = Sha256::new();
        h.update(b"fp-v1");
        h.update(pk);
        let hex: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
        Ok(hex.as_bytes()[..16]
            .chunks(4)
            .map(|c| std::str::from_utf8(c).unwrap_or(""))
            .collect::<Vec<_>>()
            .join("-"))
    }

    fn sign_login(&self, challenge: &str) -> Result<String> {
        let sig = self
            .key()?
            .sign(format!("{LOGIN_CONTEXT}{challenge}").as_bytes());
        Ok(B64.encode(sig.to_bytes()))
    }
}

/// Where the credentials live. Windows: Credential Manager. Tests: memory.
pub trait CredStore {
    fn load(&self) -> Result<Option<Creds>>;
    fn save(&self, c: &Creds) -> Result<()>;
    fn delete(&self) -> Result<()>;
}

pub struct KeyringStore;

/// The account key and session token, kept in memory after the first read: every action builds
/// a new `Server`, and the Credential Manager is slow compared to a memory read.
static CREDS_CACHE: std::sync::Mutex<Option<Option<Creds>>> = std::sync::Mutex::new(None);

fn cache_set(v: Option<Creds>) {
    if let Ok(mut g) = CREDS_CACHE.lock() {
        *g = Some(v);
    }
}

impl CredStore for KeyringStore {
    fn load(&self) -> Result<Option<Creds>> {
        if let Some(Some(c)) = CREDS_CACHE.lock().ok().and_then(|g| g.clone()) {
            return Ok(Some(c));
        }
        let r = self.load_uncached()?;
        if r.is_some() {
            cache_set(r.clone());
        }
        Ok(r)
    }
    fn save(&self, c: &Creds) -> Result<()> {
        self.save_uncached(c)?;
        cache_set(Some(c.clone()));
        Ok(())
    }
    fn delete(&self) -> Result<()> {
        self.delete_uncached()?;
        cache_set(None);
        Ok(())
    }
}

impl KeyringStore {
    fn load_uncached(&self) -> Result<Option<Creds>> {
        match crate::vrcapi::store::entry_for(KEYRING_USER)?.get_password() {
            Ok(s) => Ok(Some(
                serde_json::from_str(&s).context("stored Waypoint account is damaged")?,
            )),
            Err(keyring_core::Error::NoEntry) => Ok(None),
            Err(e) => Err(anyhow!("Credential Manager: {e}")),
        }
    }
    fn save_uncached(&self, c: &Creds) -> Result<()> {
        crate::vrcapi::store::entry_for(KEYRING_USER)?
            .set_password(&serde_json::to_string(c)?)
            .map_err(|e| anyhow!("Credential Manager: {e}"))
    }
    fn delete_uncached(&self) -> Result<()> {
        match crate::vrcapi::store::entry_for(KEYRING_USER)?.delete_credential() {
            Ok(()) | Err(keyring_core::Error::NoEntry) => Ok(()),
            Err(e) => Err(anyhow!("Credential Manager: {e}")),
        }
    }
}

// ---------- the server ----------

/// An error answer from the server (`{error, message}`), or a network failure.
#[derive(Debug)]
pub struct ServerError {
    pub status: u16,
    pub code: String,
    pub message: String,
}

impl std::fmt::Display for ServerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for ServerError {}

/// Only https, or plain http to this PC for local testing.
pub fn check_server_url(url: &str) -> Result<String> {
    let u = url.trim().trim_end_matches('/');
    let ok = match u.split_once("://") {
        Some(("https", rest)) => host_of(rest).is_some(),
        // the whole host name counts: "localhost.example.com" is not this PC
        Some(("http", rest)) => matches!(host_of(rest), Some("127.0.0.1" | "localhost")),
        _ => false,
    };
    if !ok || u.len() > 200 {
        bail!("the server address must start with https://");
    }
    Ok(u.to_owned())
}

/// The host in `host[:port][/path]`. `None` for anything unusual: a login part (`user@`), odd
/// characters, a bad port.
fn host_of(rest: &str) -> Option<&str> {
    if rest
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '?' | '#' | '@' | '\\'))
    {
        return None;
    }
    let authority = rest.split('/').next()?;
    let (host, port) = authority.split_once(':').unwrap_or((authority, "443"));
    let good = !host.is_empty()
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.'))
        && port.parse::<u16>().is_ok_and(|p| p > 0);
    good.then_some(host)
}

/// One HTTP client for the whole app. Connections stay open between calls, so an action that
/// follows the status check or a sync skips DNS, TCP and the TLS handshake (about three round
/// trips). Idle connections are kept for two minutes.
fn shared_agent() -> ureq::Agent {
    static AGENT: std::sync::OnceLock<ureq::Agent> = std::sync::OnceLock::new();
    AGENT
        .get_or_init(|| {
            ureq::Agent::config_builder()
                .http_status_as_error(false)
                .user_agent(USER_AGENT)
                .timeout_global(Some(Duration::from_secs(15)))
                .max_redirects(0)
                .max_idle_age(Duration::from_secs(120))
                .max_idle_connections(4)
                .max_idle_connections_per_host(4)
                .build()
                .into()
        })
        .clone()
}

pub struct Server<S: CredStore = KeyringStore> {
    agent: ureq::Agent,
    base: String,
    store: S,
    creds: Option<Creds>,
    /// The VRChat account this app is logged in to (sent as an unverified claim).
    claim: (String, String),
    pub account: Option<AccountView>,
}

impl Server<KeyringStore> {
    pub fn new(base_url: &str, usr_id: &str, display_name: &str) -> Result<Self> {
        Server::with_store(base_url, usr_id, display_name, KeyringStore)
    }
}

/// Main launcher only, once at startup: leave the dev server it used before production existed
/// (see [`Config::move_to_production`]).
pub fn leave_dev_server() -> Result<()> {
    if crate::sys::is_dev() || crate::sys::is_cargo_build() {
        return Ok(());
    }
    if !Config::load()?.move_to_production() {
        return Ok(());
    }
    // the session belongs to the dev server; the account key stays
    if let Some(mut c) = KeyringStore.load()? {
        c.token = None;
        c.token_expires = 0;
        KeyringStore.save(&c)?;
    }
    Config::update(|c| {
        c.move_to_production();
        Ok(())
    })?;
    Ok(())
}

/// The oldest app version the server still accepts. Needs no login and touches no credentials.
pub fn min_app_version(base_url: &str) -> Result<String> {
    let s = Server {
        agent: shared_agent(),
        base: check_server_url(base_url)?,
        store: KeyringStore,
        creds: None,
        claim: (String::new(), String::new()),
        account: None,
    };
    Ok(s.bootstrap()?.min_app_version)
}

impl<S: CredStore> Server<S> {
    pub fn with_store(base_url: &str, usr_id: &str, display_name: &str, store: S) -> Result<Self> {
        Ok(Server {
            agent: shared_agent(),
            base: check_server_url(base_url)?,
            creds: store.load()?,
            store,
            claim: (usr_id.to_owned(), display_name.to_owned()),
            account: None,
        })
    }

    /// Finish a Discord login (see [`DiscordFlow`]): links this PC's key to the Discord account,
    /// or, for a Discord that is already known, moves that account to this PC's key.
    pub fn link_discord(&mut self, proof: DiscordProof) -> Result<AccountView> {
        self.login_with(Some(proof))?;
        self.account
            .clone()
            .ok_or_else(|| anyhow!("the server sent no account"))
    }

    /// Key fingerprint, creating the key on first use.
    pub fn fingerprint(&mut self) -> Result<String> {
        self.creds()?.fingerprint()
    }

    fn creds(&mut self) -> Result<&mut Creds> {
        if self.creds.is_none() {
            let c = Creds::generate()?;
            self.store.save(&c)?;
            self.creds = Some(c);
        }
        Ok(self.creds.as_mut().expect("just set"))
    }

    fn raw<T: DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: Option<&impl Serialize>,
    ) -> std::result::Result<Option<T>, ServerError> {
        let net = |e: String| ServerError {
            status: 0,
            code: "network".into(),
            message: format!("Cannot reach the Waypoint server: {e}"),
        };
        let mut b = ureq::http::Request::builder()
            .method(method)
            .uri(format!("{}{}", self.base, path));
        if let Some(t) = token {
            b = b.header("Authorization", format!("Bearer {t}"));
        }
        let req = match body {
            Some(v) => b
                .header("Content-Type", "application/json")
                .body(serde_json::to_string(v).map_err(|e| net(e.to_string()))?),
            None => b.body(String::new()),
        }
        .map_err(|e| net(e.to_string()))?;
        let mut resp = self.agent.run(req).map_err(|e| net(e.to_string()))?;
        let status = resp.status().as_u16();
        let text = resp
            .body_mut()
            .with_config()
            .limit(2 * 1024 * 1024)
            .read_to_string()
            .map_err(|e| net(e.to_string()))?;
        if (200..300).contains(&status) {
            if text.is_empty() || status == 204 {
                return Ok(None);
            }
            return serde_json::from_str(&text)
                .map(Some)
                .map_err(|e| ServerError {
                    status,
                    code: "bad_reply".into(),
                    message: format!("Unexpected answer from the server: {e}"),
                });
        }
        let e: ErrorBody = serde_json::from_str(&text).unwrap_or(ErrorBody {
            error: "http".into(),
            message: format!("The server answered {status}."),
        });
        Err(ServerError {
            status,
            code: e.error,
            message: e.message,
        })
    }

    fn login(&mut self) -> Result<()> {
        self.login_with(None)
    }

    fn login_with(&mut self, discord: Option<DiscordProof>) -> Result<()> {
        let ch: ChallengeResp = self
            .raw::<ChallengeResp>("POST", "/v1/auth/challenge", None, None::<&()>)?
            .ok_or_else(|| anyhow!("empty challenge"))?;
        let (usr, name) = self.claim.clone();
        let c = self.creds()?.clone();
        let req = LoginReq {
            pubkey: c.pubkey()?,
            signature: c.sign_login(&ch.challenge)?,
            challenge: ch.challenge,
            usr_id: usr,
            display_name: name,
            discord,
        };
        let s: SessionResp = self
            .raw("POST", "/v1/auth/login", None, Some(&req))?
            .ok_or_else(|| anyhow!("empty login answer"))?;
        let c = self.creds()?;
        c.token = Some(s.token);
        c.token_expires = s.expires_at;
        let c = c.clone();
        self.store.save(&c)?;
        self.account = Some(s.account);
        Ok(())
    }

    /// Call an authenticated endpoint; log in first (or again once on a 401).
    fn call<T: DeserializeOwned>(
        &mut self,
        method: &str,
        path: &str,
        body: Option<&impl Serialize>,
    ) -> Result<Option<T>> {
        let fresh = |c: &Creds| {
            c.token.is_some() && c.token_expires > crate::config::now_unix() as i64 + 3600
        };
        if !fresh(self.creds()?) {
            self.login()?;
        }
        for attempt in 0..2 {
            let token = self.creds()?.token.clone();
            match self.raw::<T>(method, path, token.as_deref(), body) {
                Err(e) if e.status == 401 && attempt == 0 => self.login()?,
                r => return Ok(r?),
            }
        }
        unreachable!("the loop returns on its second pass")
    }

    fn get<T: DeserializeOwned>(&mut self, path: &str) -> Result<T> {
        self.call::<T>("GET", path, None::<&()>)?
            .ok_or_else(|| anyhow!("empty answer from the server"))
    }
    fn post<T: DeserializeOwned>(&mut self, path: &str, body: &impl Serialize) -> Result<T> {
        self.call::<T>("POST", path, Some(body))?
            .ok_or_else(|| anyhow!("empty answer from the server"))
    }
    fn none(&mut self, method: &str, path: &str, body: Option<&impl Serialize>) -> Result<()> {
        self.call::<serde_json::Value>(method, path, body)
            .map(|_| ())
    }

    /// No login needed.
    pub fn bootstrap(&self) -> Result<Bootstrap> {
        self.raw::<Bootstrap>("GET", "/v1/bootstrap", None, None::<&()>)?
            .ok_or_else(|| anyhow!("empty answer"))
    }

    pub fn me(&mut self) -> Result<AccountView> {
        let a: AccountView = self.get("/v1/me")?;
        self.account = Some(a.clone());
        Ok(a)
    }

    pub fn sync(&mut self, req: &SyncReq) -> Result<SyncResp> {
        self.post("/v1/sync", req)
    }

    /// Open the push connection (see [`crate::live`]). Right after a good sync, so the saved login
    /// is a valid one.
    pub fn listen<T: Send + 'static>(
        &mut self,
        tx: std::sync::mpsc::Sender<T>,
        wrap: impl Fn(crate::live::Event) -> T + Send + 'static,
    ) -> Result<crate::live::Live> {
        let base = self.base.clone();
        let token = self.creds()?.token.clone();
        crate::live::start(base, token.context("not logged in")?, tx, wrap)
    }

    /// Developers only: user counts and the announcements that are still running.
    pub fn admin_stats(&mut self) -> Result<AdminStats> {
        self.get("/v1/admin/stats")
    }

    /// Developers only: show a message to every user.
    pub fn announce(&mut self, req: &AnnounceCreate) -> Result<Announcement> {
        self.post("/v1/admin/announcements", req)
    }

    pub fn remove_announcement(&mut self, id: &str) -> Result<()> {
        self.none(
            "DELETE",
            &format!("/v1/admin/announcements/{id}"),
            None::<&()>,
        )
    }

    /// Developers only: a hub every Waypoint user gets.
    pub fn create_global_hub(
        &mut self,
        name: &str,
        location: &str,
        per_instance: Option<u32>,
    ) -> Result<HubFull> {
        self.post(
            "/v1/hubs",
            &HubCreate {
                name: name.to_owned(),
                location: location.to_owned(),
                kind: HubKind::Global,
                per_instance,
            },
        )
    }

    /// Developers only: change a global hub for everyone.
    pub fn update_global_hub(
        &mut self,
        id: &str,
        rev: i64,
        name: &str,
        location: &str,
        per_instance: Option<u32>,
    ) -> Result<HubFull> {
        let body = HubUpdate {
            rev,
            name: Some(name.to_owned()),
            location: Some(location.to_owned()),
            per_instance,
        };
        self.call("PUT", &format!("/v1/hubs/{id}"), Some(&body))?
            .ok_or_else(|| anyhow!("empty answer from the server"))
    }

    /// Keep a place for me in a global hub.
    pub fn place(&mut self, hub: &str, req: &PlaceReq) -> Result<PlaceResp> {
        self.post(&format!("/v1/hubs/{hub}/place"), req)
    }

    pub fn create_hub(&mut self, name: &str, location: &str) -> Result<HubFull> {
        self.post(
            "/v1/hubs",
            &HubCreate {
                name: name.to_owned(),
                location: location.to_owned(),
                kind: HubKind::Hub,
                per_instance: None,
            },
        )
    }

    pub fn update_hub(
        &mut self,
        id: &str,
        rev: i64,
        name: Option<&str>,
        location: Option<&str>,
    ) -> Result<HubFull> {
        let body = HubUpdate {
            rev,
            name: name.map(str::to_owned),
            location: location.map(str::to_owned),
            per_instance: None,
        };
        self.call("PUT", &format!("/v1/hubs/{id}"), Some(&body))?
            .ok_or_else(|| anyhow!("empty answer from the server"))
    }

    /// One hub as it is now.
    pub fn hub(&mut self, id: &str) -> Result<HubFull> {
        self.get(&format!("/v1/hubs/{id}"))
    }

    pub fn delete_hub(&mut self, id: &str) -> Result<()> {
        self.none("DELETE", &format!("/v1/hubs/{id}"), None::<&()>)
    }
    pub fn leave_hub(&mut self, id: &str) -> Result<()> {
        self.none("POST", &format!("/v1/hubs/{id}/leave"), None::<&()>)
    }
    pub fn kick(&mut self, hub: &str, account: &str) -> Result<()> {
        self.none(
            "DELETE",
            &format!("/v1/hubs/{hub}/members/{account}"),
            None::<&()>,
        )
    }
    pub fn set_role(&mut self, hub: &str, account: &str, role: Role) -> Result<()> {
        self.none(
            "PUT",
            &format!("/v1/hubs/{hub}/members/{account}/role"),
            Some(&RoleReq { role }),
        )
    }

    pub fn create_invite(
        &mut self,
        hub: &str,
        ttl_secs: Option<u32>,
        max_uses: Option<u32>,
    ) -> Result<InviteView> {
        self.post(
            &format!("/v1/hubs/{hub}/invites"),
            &InviteCreate { ttl_secs, max_uses },
        )
    }
    pub fn list_invites(&mut self, hub: &str) -> Result<Vec<InviteView>> {
        self.get(&format!("/v1/hubs/{hub}/invites"))
    }
    pub fn revoke_invite(&mut self, hub: &str, invite: &str) -> Result<()> {
        self.none(
            "DELETE",
            &format!("/v1/hubs/{hub}/invites/{invite}"),
            None::<&()>,
        )
    }

    /// What the join dialog shows before joining. Public on the server.
    pub fn preview(&self, code: &str) -> Result<InvitePreview> {
        let code = vrcwaypoint_shared::rules::code_from_link_or_text(code)
            .ok_or_else(|| anyhow!("That is not an invite code."))?;
        self.raw::<InvitePreview>(
            "GET",
            &format!("/v1/invites/{code}/preview"),
            None,
            None::<&()>,
        )?
        .ok_or_else(|| anyhow!("empty answer"))
    }

    pub fn join(&mut self, code: &str) -> Result<HubFull> {
        let code = vrcwaypoint_shared::rules::code_from_link_or_text(code)
            .ok_or_else(|| anyhow!("That is not an invite code."))?;
        self.post("/v1/invites/join", &JoinReq { code })
    }

    /// End my session on the server and forget it here (the key stays).
    pub fn logout(&mut self) -> Result<()> {
        if self.creds.as_ref().and_then(|c| c.token.as_ref()).is_some() {
            let _ = self.none("POST", "/v1/auth/logout", None::<&()>);
        }
        if let Some(c) = self.creds.as_mut() {
            c.token = None;
            c.token_expires = 0;
            let c = c.clone();
            self.store.save(&c)?;
        }
        Ok(())
    }

    /// Everything the server holds about me, as the JSON document it sends (`GET /v1/me/export`).
    pub fn export_data(&mut self) -> Result<serde_json::Value> {
        self.get("/v1/me/export")
    }

    /// Delete my account on the server. An error means that the account may still be there.
    /// The caller then removes what is saved on this PC, the key too ([`KeyringStore`]).
    pub fn delete_account(&mut self) -> Result<()> {
        self.none("DELETE", "/v1/me", None::<&()>)
    }
}

/// Did the server refuse because no Discord account is linked yet?
/// `GET /v1/status`: no login, no account, nothing about the user. Returns the summary and
/// how long the round trip took in milliseconds (what the user's connection to Waypoint feels like).
pub fn fetch_status(base_url: &str) -> Result<(vrcwaypoint_shared::status::ServerStatus, u32)> {
    let base = check_server_url(base_url)?;
    let agent = shared_agent();
    let t0 = std::time::Instant::now();
    let mut resp = agent
        .get(format!("{base}/v1/status"))
        .config()
        .timeout_global(Some(Duration::from_secs(8)))
        .build()
        .call()
        .map_err(|e| anyhow!("Cannot reach the Waypoint server: {e}"))?;
    let ms = t0.elapsed().as_millis().min(u128::from(u32::MAX)) as u32;
    let code = resp.status().as_u16();
    if code != 200 {
        bail!("The server answered {code}.");
    }
    let text = resp
        .body_mut()
        .with_config()
        .limit(64 * 1024)
        .read_to_string()
        .map_err(|e| anyhow!("Cannot read the answer: {e}"))?;
    let st = serde_json::from_str(&text).context("Unexpected answer from the server")?;
    Ok((st, ms))
}

pub fn is_discord_required(e: &anyhow::Error) -> bool {
    e.downcast_ref::<ServerError>()
        .is_some_and(|s| s.code == ERR_DISCORD_REQUIRED)
}

// ---------- Discord login in the browser ----------

/// One Discord login: a loopback listener on this PC, the URL to open in the browser, and
/// the secrets that tie the answer to this attempt (state, PKCE verifier).
pub struct DiscordFlow {
    listener: std::net::TcpListener,
    pub url: String,
    state: String,
    verifier: String,
}

/// What one request to the loopback listener means.
#[derive(Debug, PartialEq, Eq)]
pub enum Callback {
    Code(String),
    Denied,
    /// the server could not finish the Discord exchange (secret or redirect not set up right)
    Failed,
    /// not ours (favicon, a probe, wrong state): answer 404 and keep waiting
    Ignore,
}

/// Read the first line of an HTTP request (`GET /?state=..&code=.. HTTP/1.1`).
pub fn parse_callback(request_line: &str, state: &str) -> Callback {
    let Some(target) = request_line.split_whitespace().nth(1) else {
        return Callback::Ignore;
    };
    let Some(query) = target.strip_prefix("/?") else {
        return Callback::Ignore;
    };
    let (mut st, mut code, mut err) = (None, None, None);
    for kv in query.split('&') {
        match kv.split_once('=') {
            Some(("state", v)) => st = Some(v),
            Some(("code", v)) => code = Some(v),
            Some(("error", v)) => err = Some(v),
            _ => {}
        }
    }
    if st != Some(state) {
        return Callback::Ignore;
    }
    match (code, err) {
        (Some(c), _) if !c.is_empty() && c.len() <= 128 => Callback::Code(c.to_owned()),
        (_, Some("failed")) => Callback::Failed,
        (_, Some(_)) => Callback::Denied,
        _ => Callback::Ignore,
    }
}

fn random_b64(n: usize) -> Result<String> {
    let mut b = vec![0u8; n];
    getrandom::fill(&mut b).map_err(|e| anyhow!("no random numbers available: {e}"))?;
    Ok(B64.encode(b))
}

impl DiscordFlow {
    pub fn begin(server_url: &str) -> Result<DiscordFlow> {
        use sha2::{Digest, Sha256};
        let base = check_server_url(server_url)?;
        let listener =
            std::net::TcpListener::bind(("127.0.0.1", 0)).context("cannot listen on this PC")?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let state = random_b64(18)?;
        let verifier = random_b64(32)?;
        let challenge = B64.encode(Sha256::digest(verifier.as_bytes()));
        let url =
            format!("{base}/v1/auth/discord/start?port={port}&state={state}&challenge={challenge}");
        Ok(DiscordFlow {
            listener,
            url,
            state,
            verifier,
        })
    }

    /// Wait for the browser to come back. `cancel` stops it early.
    pub fn wait(
        self,
        timeout: Duration,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<DiscordProof> {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::sync::atomic::Ordering;
        let end = std::time::Instant::now() + timeout;
        loop {
            if cancel.load(Ordering::SeqCst) {
                bail!("Discord login cancelled.");
            }
            if std::time::Instant::now() > end {
                bail!("Discord login timed out. Try again.");
            }
            let (mut s, _) = match self.listener.accept() {
                Ok(x) => x,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(150));
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            let _ = s.set_nonblocking(false);
            let _ = s.set_read_timeout(Some(Duration::from_secs(3)));
            let mut line = String::new();
            // at most 2 KB of the request line: a hostile local client cannot make us buffer more
            let _ = BufReader::new((&s).take(2048)).read_line(&mut line);
            let r = parse_callback(&line, &self.state);
            let (status, text) = match &r {
                Callback::Code(_) => (
                    "200 OK",
                    "You are linked. You can close this tab and go back to VRC Waypoint.",
                ),
                Callback::Denied => (
                    "200 OK",
                    "Discord login was cancelled. You can close this tab.",
                ),
                Callback::Failed => (
                    "200 OK",
                    "Discord login failed on the Waypoint server. You can close this tab.",
                ),
                Callback::Ignore => ("404 Not Found", "Not found."),
            };
            let body = format!(
                "<!doctype html><meta charset=utf-8><title>VRC Waypoint</title><body style=\"background:#000;color:#e8eaef;font:16px system-ui;display:grid;place-items:center;height:100vh\"><p>{text}</p>"
            );
            let _ = write!(
                s,
                "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            match r {
                Callback::Code(code) => {
                    return Ok(DiscordProof {
                        code,
                        verifier: self.verifier,
                    })
                }
                Callback::Denied => bail!("Discord login was cancelled."),
                Callback::Failed => bail!(
                    "Discord login failed on the Waypoint server (its Discord secret or redirect address is probably wrong)."
                ),
                Callback::Ignore => {}
            }
        }
    }
}

// ---------- merging server data into the local config ----------

fn local_id(server_id: &str) -> String {
    format!("srv-{server_id}")
}

fn members_of(h: &HubFull) -> (Vec<Member>, BTreeMap<String, String>) {
    let mut members = Vec::new();
    let mut accounts = BTreeMap::new();
    for m in &h.members {
        accounts.insert(m.account_id.clone(), m.usr_id.clone());
        members.push(Member {
            id: m.usr_id.clone(),
            name: m.display_name.clone(),
        });
    }
    (members, accounts)
}

/// Put one server hub into the config. A hub with an invalid location is ignored (a server
/// must never get a string onto VRChat's command line that the local rules refuse).
/// Returns false when nothing was applied.
pub fn apply_hub(cfg: &mut Config, h: &HubFull) -> bool {
    if h.hub.kind == HubKind::Global {
        return false;
    }
    let Ok(inst) = Instance::parse_location(&h.hub.location) else {
        return false;
    };
    let location = inst.location();
    let (members, accounts) = members_of(h);
    let remote = Remote {
        id: h.hub.id.clone(),
        rev: h.hub.rev,
        role: h.hub.role,
        accounts,
    };
    let label = h.hub.name.clone();
    if let Some(hw) = cfg
        .homeworlds
        .iter_mut()
        .find(|w| w.remote.as_ref().is_some_and(|r| r.id == h.hub.id))
    {
        hw.label = label;
        // A hub I don't own moved to another world: ask before Launch goes there. A new instance
        // of the same world (name, region, access) is the normal way to move a hub.
        let other_world = Instance::parse_location(&hw.location)
            .is_ok_and(|old| old.world != inst.world)
            && remote.role != Role::Owner;
        if other_world {
            hw.pending_location = Some(location);
        } else {
            hw.location = location;
            hw.pending_location = None;
        }
        hw.members = members;
        hw.remote = Some(remote);
    } else {
        cfg.homeworlds.push(Homeworld {
            id: local_id(&h.hub.id),
            label,
            location,
            pending_location: None,
            members,
            remote: Some(remote),
        });
    }
    true
}

/// The same place under a new instance name, so people who know the old one can't walk in.
/// `Home` becomes `Home-4kq7tz`; doing it again replaces that ending.
pub fn new_instance(location: &str) -> Result<String> {
    const LETTERS: &[u8; 32] = b"23456789abcdefghjkmnpqrstuvwxyz2";
    let mut inst = Instance::parse_location(location)?;
    let mut r = [0u8; 6];
    getrandom::fill(&mut r).map_err(|e| anyhow!("no random numbers available: {e}"))?;
    r[0] &= 7; // starts with a digit: how an ending of ours is recognised
    let tail: String = r
        .iter()
        .map(|b| char::from(LETTERS[usize::from(*b & 31)]))
        .collect();
    let name = inst.name.to_string();
    let base = match name.rsplit_once('-') {
        Some((b, t)) if !b.is_empty() && t.len() == 6 && t.as_bytes()[0].is_ascii_digit() => b,
        _ => &name,
    };
    let base: String = base.chars().take(20).collect();
    inst.name = InstanceName::parse(&format!("{base}-{tail}"))?;
    Ok(inst.location())
}

/// Use the new world of a hub (the user accepted it, or made the change). False: nothing waits.
pub fn accept_pending(cfg: &mut Config, local_id: &str) -> bool {
    let Some(hw) = cfg.homeworlds.iter_mut().find(|w| w.id == local_id) else {
        return false;
    };
    match hw.pending_location.take() {
        Some(l) => {
            hw.location = l;
            true
        }
        None => false,
    }
}

/// A local hub that was just shared: keep its local id, take the server's name, members and rev.
pub fn attach(cfg: &mut Config, local_id: &str, h: &HubFull) -> bool {
    let (members, accounts) = members_of(h);
    let Some(hw) = cfg.homeworlds.iter_mut().find(|w| w.id == local_id) else {
        return false;
    };
    hw.label = h.hub.name.clone();
    hw.members = members;
    hw.remote = Some(Remote {
        id: h.hub.id.clone(),
        rev: h.hub.rev,
        role: h.hub.role,
        accounts,
    });
    true
}

/// Apply a whole sync answer. Returns true when the config changed (so it should be saved).
pub fn apply_sync(cfg: &mut Config, resp: &SyncResp) -> bool {
    let before = cfg.clone();
    for h in &resp.hubs {
        apply_hub(cfg, h);
    }
    for gone in &resp.removed {
        let lid = cfg
            .homeworlds
            .iter()
            .find(|w| w.remote.as_ref().is_some_and(|r| &r.id == gone))
            .map(|w| w.id.clone());
        if let Some(lid) = lid {
            cfg.homeworlds.retain(|w| w.id != lid);
            if cfg.active.as_deref() == Some(lid.as_str()) {
                cfg.active = None;
            }
        }
    }
    // a changed hub whose location we refused keeps its old rev, so it is sent again next time
    cfg.homeworlds != before.homeworlds || cfg.active != before.active
}

/// A hub open to everyone, as shown on Home. Not saved in the config: the server owns it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlobalHub {
    pub id: String,
    pub name: String,
    /// Canonical, validated location.
    pub location: String,
    /// Waypoint users around right now.
    pub online: u32,
    pub rev: i64,
    pub per_instance: u32,
    /// How full it is and where I would go. `None`: an older server.
    pub place: Option<GlobalPlace>,
}

impl GlobalHub {
    /// The instance people go to now.
    pub fn number(&self) -> u32 {
        self.place.as_ref().map_or(1, |p| p.number)
    }
    pub fn instance(&self) -> Option<Instance> {
        let base = Instance::parse_location(&self.location).ok()?;
        Some(base.numbered(self.number()))
    }
}

/// The global hubs of a sync answer (those with a location we accept).
pub fn globals(resp: &SyncResp) -> Vec<GlobalHub> {
    resp.hubs
        .iter()
        .filter(|h| h.hub.kind == HubKind::Global)
        .filter_map(|h| {
            let inst = Instance::parse_location(&h.hub.location).ok()?;
            Some(GlobalHub {
                id: h.hub.id.clone(),
                name: h.hub.name.clone(),
                location: inst.location(),
                online: resp.global_online.get(&h.hub.id).copied().unwrap_or(0),
                rev: h.hub.rev,
                per_instance: h.hub.per_instance,
                place: resp.places.get(&h.hub.id).cloned().map(|mut p| {
                    p.number = p.number.clamp(1, MAX_INSTANCES);
                    p
                }),
            })
        })
        .collect()
}

/// What happened to the global hub that is the main hub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GlobalNews {
    /// It has another place now (its name).
    Moved(String),
    /// It is no longer there (its name): the main hub is the player's own one again.
    Gone(String),
}

/// Keep the main global hub as the server has it now: name, place and which instance to go to.
/// `resp` has to be an answer from the server, never a cached one: a hub it does not list is gone.
pub fn follow_global(cfg: &mut Config, resp: &SyncResp) -> Option<GlobalNews> {
    let main = cfg.global_main.as_mut()?;
    let list = globals(resp);
    let hub = match &main.id {
        Some(id) => list.iter().find(|g| &g.id == id),
        None => None,
    };
    if hub.is_none() {
        // still there, but with a place we refuse: stay with the last good one
        if (resp.hubs.iter()).any(|h| Some(&h.hub.id) == main.id.as_ref()) {
            return None;
        }
    }
    // made again under a new id (or a config from before the id was kept)
    let hub = hub
        .or_else(|| list.iter().find(|g| g.location == main.location))
        .or_else(|| list.iter().find(|g| g.name == main.label))
        .or_else(|| list.first().filter(|_| main.id.is_none()));
    let Some(g) = hub else {
        let label = main.label.clone();
        cfg.global_main = None;
        return Some(GlobalNews::Gone(label));
    };
    let moved = main.location != g.location;
    *main = GlobalMain {
        id: Some(g.id.clone()),
        label: g.name.clone(),
        location: g.location.clone(),
        number: g.number(),
    };
    moved.then(|| GlobalNews::Moved(g.name.clone()))
}

/// What VRChat says about one instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Room {
    Open,
    Full,
    Closed,
}

/// Read VRChat's answer about an instance. One that nobody has opened yet is fine: it opens when
/// the first person arrives.
pub fn room(status: u16, body: &serde_json::Value, per_instance: u32) -> Room {
    let num = |k: &str| body.get(k).and_then(serde_json::Value::as_u64);
    let flag = |k: &str| body.get(k).and_then(serde_json::Value::as_bool);
    if status == 404 {
        return Room::Open;
    }
    if body.get("closedAt").is_some_and(|v| !v.is_null()) {
        return Room::Closed;
    }
    let people = num("n_users").or_else(|| num("userCount")).unwrap_or(0);
    let over = |max: u64| max > 0 && people >= max;
    if flag("full") == Some(true)
        || flag("hasCapacityForYou") == Some(false)
        || over(num("capacity").unwrap_or(0))
        || over(per_instance.into())
    {
        return Room::Full;
    }
    Room::Open
}

/// Instances that are looked at before going to the next one unseen.
const MAX_LOOKS: usize = 6;

/// Find the instance of a global hub to go to. The server names one (`ask`), VRChat is asked
/// about it (`look`; `None` = can't tell, go there), and if it is full or closed the server names
/// the next. Everyone gets the same order, so people end up together.
pub fn find_place(
    mut ask: impl FnMut(&PlaceReq) -> Result<PlaceResp>,
    mut look: impl FnMut(&Instance, u32, u32) -> Option<Room>,
) -> Result<(Instance, u32)> {
    let mut req = PlaceReq::default();
    loop {
        let r = ask(&req)?;
        let base = Instance::parse_location(&r.location)?;
        if !(1..=MAX_INSTANCES).contains(&r.number) {
            bail!("The server named an instance that can't be.");
        }
        let inst = base.numbered(r.number);
        if req.full.len() + req.closed.len() >= MAX_LOOKS {
            return Ok((base, r.number));
        }
        match look(&inst, r.number, r.per_instance) {
            Some(Room::Full) => req.full.push(r.number),
            Some(Room::Closed) => req.closed.push(r.number),
            Some(Room::Open) | None => return Ok((base, r.number)),
        }
    }
}

/// The `known` map for the next sync: server hub id -> rev.
pub fn known_revs(cfg: &Config) -> BTreeMap<String, i64> {
    cfg.homeworlds
        .iter()
        .filter_map(|w| w.remote.as_ref().map(|r| (r.id.clone(), r.rev)))
        .collect()
}

/// Who is around, by VRChat id, from the roster of one sync.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Around {
    /// the Waypoint app is open (any state counts, being in the game implies it)
    pub launcher: HashSet<String>,
    pub in_game: HashSet<String>,
    /// (server hub id, usr id): being in a hub's home instance is per hub
    pub home: HashSet<(String, String)>,
}

pub fn around(cfg: &Config, resp: &SyncResp) -> Around {
    let mut a = Around::default();
    for (hub, entries) in &resp.roster {
        let Some(remote) = cfg
            .homeworlds
            .iter()
            .filter_map(|w| w.remote.as_ref())
            .find(|r| &r.id == hub)
        else {
            continue;
        };
        for e in entries {
            let Some(usr) = remote.accounts.get(&e.account_id) else {
                continue;
            };
            a.launcher.insert(usr.clone());
            match e.state {
                PresenceState::Launcher => {}
                PresenceState::InGame => {
                    a.in_game.insert(usr.clone());
                }
                PresenceState::Home => {
                    a.in_game.insert(usr.clone());
                    a.home.insert((hub.clone(), usr.clone()));
                }
            }
        }
    }
    a
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const LOC: &str = "wrld_c1644b5b-3ca4-45b4-97c6-a2a0de70d469:Home~hidden(usr_c1644b5b-3ca4-45b4-97c6-a2a0de70d469)~region(eu)";
    const USR: &str = "usr_11111111-2222-3333-4444-555555555555";

    #[derive(Default)]
    struct Mem(RefCell<Option<Creds>>);
    impl CredStore for Mem {
        fn load(&self) -> Result<Option<Creds>> {
            Ok(self.0.borrow().clone())
        }
        fn save(&self, c: &Creds) -> Result<()> {
            *self.0.borrow_mut() = Some(c.clone());
            Ok(())
        }
        fn delete(&self) -> Result<()> {
            *self.0.borrow_mut() = None;
            Ok(())
        }
    }

    fn hub(id: &str, rev: i64, loc: &str, kind: HubKind) -> HubFull {
        HubFull {
            hub: HubView {
                id: id.into(),
                name: "Crew".into(),
                kind,
                location: loc.into(),
                rev,
                owner_id: "acc1".into(),
                role: Role::Admin,
                member_count: 2,
                updated_at: 0,
                per_instance: 0,
            },
            members: vec![
                MemberView {
                    account_id: "acc1".into(),
                    usr_id: USR.into(),
                    display_name: "Owner".into(),
                    role: Role::Owner,
                    verified: false,
                },
                MemberView {
                    account_id: "acc2".into(),
                    usr_id: "usr_aaaaaaaa-2222-3333-4444-555555555555".into(),
                    display_name: "Friend".into(),
                    role: Role::Member,
                    verified: false,
                },
            ],
        }
    }

    fn sync_of(hubs: Vec<HubFull>, removed: Vec<String>) -> SyncResp {
        SyncResp {
            server_time: 0,
            hubs,
            removed,
            roster: BTreeMap::new(),
            global_online: BTreeMap::new(),
            places: BTreeMap::new(),
            counted_at: 0,
            live: false,
            poll_secs: 60,
            poll_secs_idle: None,
            announcements: Vec::new(),
        }
    }

    #[test]
    fn callback_parsing() {
        let st = "abcDEF-_123";
        let l = |q: &str| format!("GET /?{q} HTTP/1.1");
        assert_eq!(
            parse_callback(&l(&format!("state={st}&code=xyz")), st),
            Callback::Code("xyz".into())
        );
        assert_eq!(
            parse_callback(&l(&format!("code=xyz&state={st}")), st),
            Callback::Code("xyz".into())
        );
        assert_eq!(
            parse_callback(&l(&format!("state={st}&error=denied")), st),
            Callback::Denied
        );
        // wrong or missing state, no code, other paths: not ours
        assert_eq!(
            parse_callback(&l("state=other&code=xyz"), st),
            Callback::Ignore
        );
        assert_eq!(parse_callback(&l("code=xyz"), st), Callback::Ignore);
        assert_eq!(
            parse_callback(&l(&format!("state={st}")), st),
            Callback::Ignore
        );
        assert_eq!(
            parse_callback("GET /favicon.ico HTTP/1.1", st),
            Callback::Ignore
        );
        assert_eq!(parse_callback("", st), Callback::Ignore);
        assert_eq!(
            parse_callback(&l(&format!("state={st}&code={}", "a".repeat(200))), st),
            Callback::Ignore
        );
    }

    #[test]
    fn discord_flow_builds_the_start_url_and_listens() {
        let f = DiscordFlow::begin("https://x.example").unwrap();
        assert!(f
            .url
            .starts_with("https://x.example/v1/auth/discord/start?port="));
        let port: u16 = f
            .url
            .split("port=")
            .nth(1)
            .unwrap()
            .split('&')
            .next()
            .unwrap()
            .parse()
            .unwrap();
        assert!(port >= 1024);
        let challenge = f.url.split("challenge=").nth(1).unwrap();
        assert_eq!(challenge.len(), 43);
        // a browser coming back with the right state delivers the code
        let state = f.state.clone();
        let t = std::thread::spawn(move || {
            use std::io::{Read, Write};
            let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            write!(s, "GET /favicon.ico HTTP/1.1\r\n\r\n").unwrap();
            let mut x = String::new();
            let _ = s.read_to_string(&mut x);
            let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            write!(s, "GET /?state={state}&code=thecode HTTP/1.1\r\n\r\n").unwrap();
            let mut y = String::new();
            let _ = s.read_to_string(&mut y);
            (x, y)
        });
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let p = f.wait(Duration::from_secs(5), &cancel).unwrap();
        assert_eq!(p.code, "thecode");
        assert_eq!(p.verifier.len(), 43);
        let (x, y) = t.join().unwrap();
        assert!(x.starts_with("HTTP/1.1 404") && y.starts_with("HTTP/1.1 200"));
    }

    #[test]
    fn cancel_stops_the_wait() {
        let f = DiscordFlow::begin("https://x.example").unwrap();
        let cancel = std::sync::atomic::AtomicBool::new(true);
        assert!(f.wait(Duration::from_secs(5), &cancel).is_err());
    }

    #[test]
    fn server_url_rules() {
        assert_eq!(
            check_server_url("https://a.example/").unwrap(),
            "https://a.example"
        );
        assert!(check_server_url("http://a.example").is_err());
        assert!(check_server_url("http://127.0.0.1:8787").is_ok());
        assert!(check_server_url("ftp://x").is_err());
        assert!(check_server_url("https://a b").is_err());
        assert!(check_server_url("http://localhost:8787/x").is_ok());
        // only looks like this PC
        for bad in [
            "http://localhost.evil.example",
            "http://127.0.0.1.evil.example",
            "http://127.0.0.1@evil.example",
            "http://localhost:80@evil.example",
            "http://localhost\\@evil.example",
            "https://good.example@evil.example",
            "https://",
            "https://:443",
            "https://a.example:99999",
            "https://a.example?x",
        ] {
            assert!(check_server_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn key_is_made_once_and_fingerprint_is_stable() {
        let mut s = Server::with_store("https://x.example", USR, "Me", Mem::default()).unwrap();
        let f1 = s.fingerprint().unwrap();
        let f2 = s.fingerprint().unwrap();
        assert_eq!(f1, f2);
        assert_eq!(f1.len(), 19);
        // reopening with the same store keeps the key
        let again = Server::with_store(
            "https://x.example",
            USR,
            "Me",
            Mem(RefCell::new(s.store.load().unwrap())),
        )
        .unwrap();
        assert_eq!(again.creds.unwrap().fingerprint().unwrap(), f1);
        assert!(!format!("{:?}", Creds::generate().unwrap()).contains("seed"));
    }

    #[test]
    fn apply_adds_updates_and_removes() {
        let mut cfg = Config::default();
        let r = sync_of(vec![hub("h1", 1, LOC, HubKind::Hub)], vec![]);
        assert!(apply_sync(&mut cfg, &r));
        assert_eq!(cfg.homeworlds.len(), 1);
        assert_eq!(cfg.homeworlds[0].id, "srv-h1");
        assert_eq!(cfg.homeworlds[0].members.len(), 2);
        assert_eq!(known_revs(&cfg)["h1"], 1);
        // same data again changes nothing
        assert!(!apply_sync(&mut cfg, &r));
        // an update replaces the entry instead of adding one
        let mut h = hub("h1", 2, LOC, HubKind::Hub);
        h.hub.name = "Renamed".into();
        assert!(apply_sync(&mut cfg, &sync_of(vec![h], vec![])));
        assert_eq!(cfg.homeworlds.len(), 1);
        assert_eq!(cfg.homeworlds[0].label, "Renamed");
        assert_eq!(known_revs(&cfg)["h1"], 2);
        // removal also clears the active hub
        cfg.active = Some("srv-h1".into());
        assert!(apply_sync(&mut cfg, &sync_of(vec![], vec!["h1".into()])));
        assert!(cfg.homeworlds.is_empty());
        assert!(cfg.active.is_none());
    }

    #[test]
    fn a_new_instance_only_changes_the_name() {
        let old = Instance::parse_location(LOC).unwrap();
        let one = Instance::parse_location(&new_instance(LOC).unwrap()).unwrap();
        assert!(one.name.to_string().starts_with("Home-"));
        assert_eq!(one.name.to_string().len(), 11);
        assert_eq!(
            (one.world.clone(), one.access.clone(), one.region),
            (old.world, old.access, old.region)
        );
        let two = Instance::parse_location(&new_instance(&one.location()).unwrap()).unwrap();
        assert_ne!(two.name.to_string(), one.name.to_string());
        assert_eq!(two.name.to_string().len(), 11, "{}", two.name);
        // the longest name still fits
        let long = LOC.replace(":Home~", &format!(":{}~", "x".repeat(32)));
        assert!(new_instance(&long).is_ok());
    }

    #[test]
    fn another_world_waits_for_a_yes() {
        let night = LOC.replace(":Home~", ":Night~");
        let other = LOC.replace("wrld_c", "wrld_d");
        let mut cfg = Config::default();
        apply_hub(&mut cfg, &hub("h1", 1, LOC, HubKind::Hub));
        // a new instance of the same world is taken over at once
        apply_hub(&mut cfg, &hub("h1", 2, &night, HubKind::Hub));
        assert_eq!(cfg.homeworlds[0].location, night);
        assert_eq!(cfg.homeworlds[0].pending_location, None);
        // another world is not: Launch keeps the old one, and the rev is still taken
        apply_hub(&mut cfg, &hub("h1", 3, &other, HubKind::Hub));
        assert_eq!(cfg.homeworlds[0].location, night);
        assert_eq!(
            cfg.homeworlds[0].pending_location.as_deref(),
            Some(other.as_str())
        );
        assert_eq!(known_revs(&cfg)["h1"], 3);
        // changed back before anyone answered: nothing left to ask
        let mut back = cfg.clone();
        apply_hub(&mut back, &hub("h1", 4, LOC, HubKind::Hub));
        assert_eq!(back.homeworlds[0].location, LOC);
        assert_eq!(back.homeworlds[0].pending_location, None);
        // yes
        assert!(accept_pending(&mut cfg, "srv-h1"));
        assert_eq!(cfg.homeworlds[0].location, other);
        assert!(!accept_pending(&mut cfg, "srv-h1"));
        // my own hub: I made the change (maybe on another PC)
        let mut mine = hub("h2", 1, LOC, HubKind::Hub);
        mine.hub.role = Role::Owner;
        apply_hub(&mut cfg, &mine);
        mine.hub.location = other.clone();
        apply_hub(&mut cfg, &mine);
        assert_eq!(cfg.homeworlds[1].location, other);
    }

    #[test]
    fn sharing_keeps_the_local_id() {
        let mut cfg = Config::default();
        cfg.homeworlds.push(Homeworld {
            id: "mine".into(),
            label: "Local".into(),
            location: LOC.into(),
            members: vec![],
            pending_location: None,
            remote: None,
        });
        assert!(attach(&mut cfg, "mine", &hub("h9", 4, LOC, HubKind::Hub)));
        assert!(!attach(&mut cfg, "nope", &hub("h9", 4, LOC, HubKind::Hub)));
        assert_eq!(cfg.homeworlds[0].id, "mine");
        assert_eq!(cfg.homeworlds[0].remote.as_ref().unwrap().id, "h9");
        // the next sync updates that same entry instead of adding another
        apply_sync(
            &mut cfg,
            &sync_of(vec![hub("h9", 5, LOC, HubKind::Hub)], vec![]),
        );
        assert_eq!(cfg.homeworlds.len(), 1);
        assert_eq!(known_revs(&cfg)["h9"], 5);
    }

    #[test]
    fn global_hubs_are_listed_not_saved() {
        let mut g = hub("g1", 1, LOC, HubKind::Global);
        g.members.clear();
        let bad = hub("g2", 1, "wrld_x;calc", HubKind::Global);
        let mut r = sync_of(vec![g, bad, hub("h1", 1, LOC, HubKind::Hub)], vec![]);
        r.global_online.insert("g1".into(), 7);
        let l = globals(&r);
        assert_eq!(l.len(), 1);
        assert_eq!((l[0].id.as_str(), l[0].online), ("g1", 7));
        let mut cfg = Config::default();
        apply_sync(&mut cfg, &r);
        assert_eq!(cfg.homeworlds.len(), 1, "only the normal hub is saved");
    }

    #[test]
    fn the_main_global_hub_follows_the_server() {
        let global = |id: &str, name: &str, loc: &str, number: u32| {
            let mut g = hub(id, 1, loc, HubKind::Global);
            g.hub.name = name.into();
            let mut r = sync_of(vec![g], vec![]);
            let place = GlobalPlace {
                number,
                here: 3,
                instances: 1,
            };
            r.places.insert(id.into(), place);
            r
        };
        let moved = LOC.replace(":Home~", ":Party~");
        let mut cfg = Config::default();
        assert_eq!(
            follow_global(&mut cfg, &global("g1", "Lobby", LOC, 1)),
            None
        );
        assert_eq!(cfg.global_main, None);

        // from before the id was kept
        cfg.global_main =
            serde_json::from_str(&format!(r#"{{"label":"Old","location":"{LOC}"}}"#)).unwrap();
        assert_eq!(
            follow_global(&mut cfg, &global("g1", "Lobby", LOC, 2)),
            None
        );
        let m = cfg.global_main.clone().unwrap();
        assert_eq!((m.id.as_deref(), m.label.as_str()), (Some("g1"), "Lobby"));
        assert!(m.instance().unwrap().location().contains(":Home-2~"));

        let news = follow_global(&mut cfg, &global("g1", "Lobby", &moved, 1));
        assert_eq!(news, Some(GlobalNews::Moved("Lobby".into())));
        assert_eq!(cfg.global_main.as_ref().unwrap().location, moved);

        // a place we refuse, and a number that can't be: keep the good one
        let bad = global("g1", "Lobby", "wrld_x;calc", 1);
        assert_eq!(follow_global(&mut cfg, &bad), None);
        assert_eq!(cfg.global_main.as_ref().unwrap().location, moved);
        follow_global(&mut cfg, &global("g1", "Lobby", &moved, 4_000_000));
        assert_eq!(cfg.global_main.as_ref().unwrap().number, MAX_INSTANCES);

        // made again on a new server: same name, other id
        assert_eq!(
            follow_global(&mut cfg, &global("g9", "Lobby", &moved, 1)),
            None
        );
        assert_eq!(cfg.global_main.as_ref().unwrap().id.as_deref(), Some("g9"));
        // another hub is not a replacement
        let news = follow_global(&mut cfg, &global("g2", "Other", LOC, 1));
        assert_eq!(news, Some(GlobalNews::Gone("Lobby".into())));
        assert_eq!(cfg.global_main, None);
    }

    #[test]
    fn vrchat_answers_about_an_instance() {
        let r = |s: &str, per: u32| room(200, &serde_json::from_str(s).unwrap(), per);
        assert_eq!(room(404, &serde_json::Value::Null, 40), Room::Open);
        assert_eq!(r("{}", 40), Room::Open);
        let some =
            r#"{"n_users":10,"capacity":40,"full":false,"closedAt":null,"hasCapacityForYou":true}"#;
        assert_eq!(r(some, 40), Room::Open);
        assert_eq!(r(some, 10), Room::Full);
        assert_eq!(r(r#"{"userCount":40,"capacity":40}"#, 80), Room::Full);
        assert_eq!(r(r#"{"n_users":3,"full":true}"#, 40), Room::Full);
        assert_eq!(
            r(r#"{"n_users":3,"hasCapacityForYou":false}"#, 40),
            Room::Full
        );
        let closed = r#"{"n_users":40,"capacity":40,"closedAt":"2026-12-21T10:00:00Z"}"#;
        assert_eq!(r(closed, 40), Room::Closed);
    }

    #[test]
    fn full_and_closed_instances_lead_to_the_next() {
        // a server that names the lowest number not ruled out
        let server = |req: &PlaceReq| {
            let out = |n: &u32| req.full.contains(n) || req.closed.contains(n);
            Ok(PlaceResp {
                number: (1..).find(|n| !out(n)).unwrap(),
                location: LOC.into(),
                per_instance: 40,
            })
        };
        let went = |rooms: &[Option<Room>]| {
            let mut asked = 0;
            let (base, n) = find_place(server, |_, n, _| {
                asked += 1;
                rooms
                    .get(n as usize - 1)
                    .copied()
                    .unwrap_or(Some(Room::Open))
            })
            .unwrap();
            assert_eq!(base.location(), LOC);
            (n, asked)
        };
        assert_eq!(went(&[]), (1, 1));
        assert_eq!(went(&[None]), (1, 1));
        assert_eq!(went(&[Some(Room::Full), Some(Room::Closed)]), (3, 3));
        // it ends, even if everything is full
        assert_eq!(went(&[Some(Room::Full); 50]), (7, 6));

        let evil = |_: &PlaceReq| {
            Ok(PlaceResp {
                number: 1,
                location: "wrld_x;calc".into(),
                per_instance: 40,
            })
        };
        assert!(find_place(evil, |_, _, _| None).is_err());
        let all_full = |_: &PlaceReq| Err(anyhow!("full"));
        assert!(find_place(all_full, |_, _, _| None).is_err());
    }

    #[test]
    fn local_hubs_are_left_alone() {
        let mut cfg = Config::default();
        cfg.homeworlds.push(Homeworld {
            id: "mine".into(),
            label: "Local".into(),
            location: LOC.into(),
            members: vec![],
            pending_location: None,
            remote: None,
        });
        apply_sync(&mut cfg, &sync_of(vec![], vec!["whatever".into()]));
        assert_eq!(cfg.homeworlds.len(), 1);
    }

    #[test]
    fn bad_locations_and_global_hubs_are_not_saved() {
        let mut cfg = Config::default();
        let bad = hub("h1", 1, "wrld_x;calc.exe", HubKind::Hub);
        assert!(!apply_hub(&mut cfg, &bad));
        let mut g = hub("g1", 1, LOC, HubKind::Global);
        g.members.clear();
        assert!(!apply_hub(&mut cfg, &g));
        assert!(cfg.homeworlds.is_empty());
    }

    #[test]
    fn roster_maps_accounts_to_vrchat_ids() {
        let mut cfg = Config::default();
        apply_hub(&mut cfg, &hub("h1", 1, LOC, HubKind::Hub));
        let mut r = sync_of(vec![], vec![]);
        r.roster.insert(
            "h1".into(),
            vec![
                RosterEntry {
                    account_id: "acc1".into(),
                    state: PresenceState::Launcher,
                },
                RosterEntry {
                    account_id: "acc2".into(),
                    state: PresenceState::Home,
                },
                RosterEntry {
                    account_id: "unknown".into(),
                    state: PresenceState::Home,
                },
            ],
        );
        r.roster.insert(
            "other".into(),
            vec![RosterEntry {
                account_id: "acc1".into(),
                state: PresenceState::InGame,
            }],
        );
        let a = around(&cfg, &r);
        assert_eq!(a.launcher.len(), 2);
        assert!(a.launcher.contains(USR));
        assert_eq!(a.in_game.len(), 1);
        assert_eq!(a.home.len(), 1);
        assert!(a.home.contains(&(
            "h1".to_owned(),
            "usr_aaaaaaaa-2222-3333-4444-555555555555".to_owned()
        )));
    }
}
