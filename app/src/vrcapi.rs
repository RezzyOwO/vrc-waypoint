//! Local VRChat API client.
//!
//! Same model as VRCX: the app talks to `api.vrchat.cloud`
//! directly with the user's own login.
//! - The password is used once for the login request and never stored.
//! - Only the session cookies (`auth`, `twoFactorAuth`) are kept, in Windows
//!   Credential Manager. They are never printed, logged, or sent anywhere else.
//! - Unique User-Agent, at most one request per ~1.5 s, no retries on 429.

use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::instance::Instance;

const API: &str = "https://api.vrchat.cloud/api/1";
/// VRChat asks API users for a User-Agent that identifies the app and a contact.
/// Format `applicationName/Version contactInfo` as VRChat's creator guidelines ask.
pub const USER_AGENT: &str = concat!(
    "VRCWaypoint/",
    env!("CARGO_PKG_VERSION"),
    " (https://vrchat.rezzyowo.net)"
);
const MIN_GAP: Duration = Duration::from_millis(1500);

const KEYRING_USER: &str = "vrchat-session";

/// Session cookies. Debug output is redacted on purpose.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Session {
    pub auth: String,
    #[serde(default, rename = "twoFactorAuth")]
    pub two_factor_auth: Option<String>,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Session { <redacted> }")
    }
}

impl Session {
    fn cookie_header(&self) -> String {
        match &self.two_factor_auth {
            Some(t) => format!("auth={}; twoFactorAuth={t}", self.auth),
            None => format!("auth={}", self.auth),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TwoFactor {
    /// authenticator app
    Totp,
    /// code sent by e-mail
    EmailOtp,
    /// recovery code
    Otp,
}

impl TwoFactor {
    fn path(self) -> &'static str {
        match self {
            TwoFactor::Totp => "totp",
            TwoFactor::EmailOtp => "emailotp",
            TwoFactor::Otp => "otp",
        }
    }
}

#[derive(Debug)]
pub enum LoginResult {
    LoggedIn(Box<CurrentUser>),
    /// 2FA needed; the methods VRChat offers, in its order.
    Needs2fa(Vec<TwoFactor>),
}

#[derive(Debug, Clone)]
pub struct CurrentUser {
    pub id: String,
    pub display_name: String,
    /// Full profile as VRChat returned it (status, picture, presence).
    pub info: UserInfo,
}

/// What the app shows about a VRChat user. Built from `/auth/user`,
/// `/auth/user/friends` and `/users/{id}`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UserInfo {
    pub id: String,
    pub display_name: String,
    /// `join me`, `active`, `ask me`, `busy` or `offline`.
    pub status: String,
    pub status_description: String,
    /// `offline`, `private`, `traveling` or a `wrld_…:…` location.
    pub location: String,
    /// `online`, `active` (website/app only) or `offline`.
    pub state: String,
    /// Default picture as an image key (see [`image_key`]): VRC+ icon first.
    pub image: Option<String>,
    /// Round profile picture: `iconUrl`, else the older `userIcon`.
    pub icon: Option<String>,
    /// Wide profile banner: `bannerUrl`, else the older `profilePicOverride`.
    pub banner: Option<String>,
    /// Current avatar's thumbnail.
    pub avatar: Option<String>,
    /// Which JSON fields the picture and banner came from, for the diagnostic line
    /// (for example `iconUrl`, `userIcon`, `avatar`, `none`).
    pub icon_field: String,
    pub banner_field: String,
    /// When the user was last active (`last_activity`, else `last_login`), as VRChat's ISO time.
    /// Empty when unknown. ISO times sort as text.
    pub last_seen: String,
}

impl UserInfo {
    /// The round picture to show: the profile icon, else the avatar thumbnail.
    /// Never the banner.
    pub fn picture(&self) -> Option<String> {
        self.icon.clone().or_else(|| self.avatar.clone())
    }

    /// One line saying where the pictures came from.
    pub fn picture_diagnostic(&self) -> String {
        let used = if self.icon.is_some() {
            self.icon_field.as_str()
        } else if self.avatar.is_some() {
            "avatar thumbnail"
        } else {
            "none"
        };
        let banner = if self.banner.is_some() {
            self.banner_field.as_str()
        } else {
            "none"
        };
        format!("picture: {used}; banner: {banner}")
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorldInfo {
    pub id: String,
    pub name: String,
    pub author: String,
    pub capacity: u32,
    pub image: Option<String>,
}

fn text(v: &Value, key: &str, max: usize) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .map(|s| {
            s.chars()
                .filter(|c| {
                    !c.is_control()
                        && !('\u{202A}'..='\u{202E}').contains(c)
                        && !('\u{2066}'..='\u{2069}').contains(c)
                })
                .take(max)
                .collect()
        })
        .unwrap_or_default()
}

/// Image size used for profile pictures, banners and world pictures.
pub const USER_IMAGE: u16 = 128;
pub const BANNER_IMAGE: u16 = 1024;
/// 768 px is sharp across the Home hero and a fraction of the 1024 download.
pub const WORLD_IMAGE: u16 = 768;

/// Turn a VRChat file or image URL into a safe cache key
/// `file_<uuid>-<version>-<size>`. Anything else gives `None`; the app never
/// fetches a URL it was handed, only one it builds from a valid key.
pub fn image_key(url: &str, size: u16) -> Option<String> {
    let start = url.find("/file_")? + 1;
    let rest = &url[start..];
    let file: String = rest.chars().take(41).collect();
    crate::instance::is_uuid(file.strip_prefix("file_")?).then_some(())?;
    let after = rest.get(41..)?.strip_prefix('/')?;
    let ver: String = after.chars().take_while(char::is_ascii_digit).collect();
    if ver.is_empty() || ver.len() > 6 {
        return None;
    }
    Some(format!("{file}-{ver}-{size}"))
}

/// URL for an image key made by [`image_key`]; `None` if the key isn't one.
pub fn image_url(key: &str) -> Option<String> {
    let file = key.get(..41)?;
    if !file.starts_with("file_") || !crate::instance::is_uuid(&file[5..]) {
        return None;
    }
    let mut parts = key.get(41..)?.strip_prefix('-')?.split('-');
    let ver = parts.next()?;
    let size = parts.next()?;
    let ok = |s: &str, n| !s.is_empty() && s.len() <= n && s.bytes().all(|b| b.is_ascii_digit());
    if parts.next().is_some() || !ok(ver, 6) || !ok(size, 4) {
        return None;
    }
    Some(format!("{API}/image/{file}/{ver}/{size}"))
}

/// Parse a user object. Round picture: `iconUrl` (current API), then `userIcon` (older), then the
/// avatar thumbnail. Banner: `bannerUrl`, then `profilePicOverride`. The banner is never used as
/// the round picture.
pub fn parse_user_info(v: &Value) -> Option<UserInfo> {
    let id = text(v, "id", 64);
    if !id.starts_with("usr_") {
        return None;
    }
    let key = |keys: &[&'static str], size: u16| {
        keys.iter().find_map(|k| {
            v.get(*k)
                .and_then(Value::as_str)
                .and_then(|u| image_key(u, size))
                .map(|key| (key, *k))
        })
    };
    let icon = key(&["iconUrl", "userIcon"], USER_IMAGE);
    let banner = key(&["bannerUrl", "profilePicOverride"], BANNER_IMAGE);
    let avatar = key(
        &["currentAvatarThumbnailImageUrl", "currentAvatarImageUrl"],
        USER_IMAGE,
    );
    let mut u = UserInfo {
        id,
        display_name: text(v, "displayName", 64),
        status: text(v, "status", 16),
        status_description: text(v, "statusDescription", 64),
        location: text(v, "location", 300),
        state: text(v, "state", 16),
        image: None,
        icon: icon.as_ref().map(|i| i.0.clone()),
        banner: banner.as_ref().map(|b| b.0.clone()),
        avatar: avatar.map(|a| a.0),
        icon_field: icon.map(|i| i.1.to_owned()).unwrap_or_default(),
        banner_field: banner.map(|b| b.1.to_owned()).unwrap_or_default(),
        last_seen: {
            let a = text(v, "last_activity", 40);
            if a.is_empty() {
                text(v, "last_login", 40)
            } else {
                a
            }
        },
    };
    u.image = u.picture();
    Some(u)
}

/// `GET /health`: is VRChat's API up? Needs no login and sends nothing about the user.
pub fn health() -> bool {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .user_agent(USER_AGENT)
        .timeout_global(Some(Duration::from_secs(8)))
        .max_redirects(3)
        .build()
        .into();
    // Any answer below 500 means VRChat's servers are there (a strict `200` check
    // turned a redirect or a proxy page into "unreachable"). Try twice: the first
    // request right at start-up can fail while the network is still waking up.
    (0..2).any(|_| {
        agent
            .get(format!("{API}/health"))
            .call()
            .is_ok_and(|r| r.status().as_u16() < 500)
    })
}

/// Same as [`image_key`], but with another size: a world's 768 px key becomes
/// a 256 px one for small thumbnails. `None` if `key` isn't a valid key.
pub fn resize_key(key: &str, size: u16) -> Option<String> {
    image_url(key)?;
    Some(format!("{}-{size}", key.get(..key.rfind('-')?)?))
}

fn fetch_image(agent: &ureq::Agent, cookie: &str, key: &str) -> Result<Vec<u8>> {
    let url = image_url(key).ok_or_else(|| anyhow!("bad image key"))?;
    // the resized version first; some files (e.g. VRC+ icons) only exist full size
    match download(agent, cookie, &url) {
        Ok(b) => Ok(b),
        Err(_) => {
            let full = url
                .replacen("/image/", "/file/", 1)
                .rsplit_once('/')
                .map(|(base, _)| format!("{base}/file"))
                .ok_or_else(|| anyhow!("bad image key"))?;
            download(agent, cookie, &full)
        }
    }
}

fn download(agent: &ureq::Agent, cookie: &str, url: &str) -> Result<Vec<u8>> {
    let resp = agent
        .get(url)
        .header("Cookie", cookie)
        .call()
        .context("contacting VRChat")?;
    let mut resp = if resp.status().is_redirection() {
        let loc = resp
            .headers()
            .get("location")
            .and_then(|h| h.to_str().ok())
            .filter(|l| l.starts_with("https://"))
            .ok_or_else(|| anyhow!("bad image redirect"))?
            .to_owned();
        agent.get(&loc).call().context("downloading image")?
    } else {
        resp
    };
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        bail!("image HTTP {status}");
    }
    resp.body_mut()
        .with_config()
        .limit(4 << 20)
        .read_to_vec()
        .context("reading image")
}

/// Image downloader that can be shared between threads: one connection pool
/// and one session cookie, so many pictures can load at the same time.
#[derive(Clone)]
pub struct ImageFetcher {
    agent: ureq::Agent,
    cookie: String,
}

impl ImageFetcher {
    pub fn from_store() -> Result<ImageFetcher> {
        let c = Client::from_store()?;
        Ok(ImageFetcher {
            cookie: c.cookies()?,
            agent: c.agent,
        })
    }

    /// Same rules as [`Client::image`].
    pub fn fetch(&self, key: &str) -> Result<Vec<u8>> {
        fetch_image(&self.agent, &self.cookie, key)
    }
}

pub struct Client {
    agent: ureq::Agent,
    session: Option<Session>,
    last: Option<Instant>,
}

impl Default for Client {
    fn default() -> Self {
        Self::new()
    }
}

impl Client {
    pub fn new() -> Client {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .user_agent(USER_AGENT)
            .timeout_global(Some(Duration::from_secs(20)))
            .max_redirects(0)
            .build()
            .into();
        Client {
            agent,
            session: None,
            last: None,
        }
    }

    /// Client with the session stored in Credential Manager.
    pub fn from_store() -> Result<Client> {
        let mut c = Client::new();
        c.session = Some(
            store::load()?
                .ok_or_else(|| anyhow!("not logged in to VRChat; run `vrcwaypoint vrc login`"))?,
        );
        Ok(c)
    }

    pub fn session(&self) -> Option<&Session> {
        self.session.as_ref()
    }

    fn throttle(&mut self) {
        if let Some(t) = self.last {
            let gap = t.elapsed();
            if gap < MIN_GAP {
                std::thread::sleep(MIN_GAP - gap);
            }
        }
        self.last = Some(Instant::now());
    }

    fn cookies(&self) -> Result<String> {
        Ok(self
            .session
            .as_ref()
            .ok_or_else(|| anyhow!("not logged in"))?
            .cookie_header())
    }

    /// Step 1: username + password. The password is only borrowed for this call.
    pub fn login(&mut self, username: &str, password: &str) -> Result<LoginResult> {
        self.throttle();
        let basic = base64(format!("{}:{}", url_encode(username), url_encode(password)).as_bytes());
        let mut resp = self
            .agent
            .get(format!("{API}/auth/user"))
            .header("Authorization", format!("Basic {basic}"))
            .call()
            .context("contacting VRChat")?;
        let status = resp.status().as_u16();
        let auth = cookie_value(&resp, "auth");
        let body: Value = resp.body_mut().read_json().unwrap_or(Value::Null);
        if status == 401 {
            bail!(
                "VRChat did not accept that username/e-mail and password. Use the VRChat account login \
                 (not your Steam login; Steam-only accounts have no VRChat password)."
            );
        }
        check_status(status, &body)?;
        let auth = auth.ok_or_else(|| anyhow!("VRChat did not return a session cookie"))?;
        self.session = Some(Session {
            auth,
            two_factor_auth: None,
        });
        if let Some(methods) = body.get("requiresTwoFactorAuth").and_then(Value::as_array) {
            let m = methods
                .iter()
                .filter_map(Value::as_str)
                .filter_map(|m| match m {
                    "totp" => Some(TwoFactor::Totp),
                    "emailOtp" => Some(TwoFactor::EmailOtp),
                    "otp" => Some(TwoFactor::Otp),
                    _ => None,
                })
                .collect();
            return Ok(LoginResult::Needs2fa(m));
        }
        Ok(LoginResult::LoggedIn(Box::new(parse_user(&body)?)))
    }

    /// Step 2: the 2FA code.
    pub fn verify_2fa(&mut self, method: TwoFactor, code: &str) -> Result<()> {
        let code: String = code.chars().filter(|c| !c.is_whitespace()).collect();
        if code.is_empty()
            || code.len() > 16
            || !code.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        {
            bail!("that doesn't look like a 2FA code");
        }
        self.throttle();
        let mut resp = self
            .agent
            .post(format!("{API}/auth/twofactorauth/{}/verify", method.path()))
            .header("Cookie", self.cookies()?)
            .send_json(serde_json::json!({ "code": code }))
            .context("contacting VRChat")?;
        let status = resp.status().as_u16();
        let tfa = cookie_value(&resp, "twoFactorAuth");
        let body: Value = resp.body_mut().read_json().unwrap_or(Value::Null);
        check_status(status, &body)?;
        if body.get("verified").and_then(Value::as_bool) != Some(true) {
            bail!("VRChat did not accept the code");
        }
        let s = self
            .session
            .as_mut()
            .ok_or_else(|| anyhow!("not logged in"))?;
        s.two_factor_auth = tfa.or(s.two_factor_auth.take());
        Ok(())
    }

    /// `GET /auth/user`: who is logged in (also the session check on start).
    pub fn current_user(&mut self) -> Result<CurrentUser> {
        let body = self.get("/auth/user")?;
        if body.get("requiresTwoFactorAuth").is_some() {
            bail!("VRChat session needs 2FA again; run `vrcwaypoint vrc login`");
        }
        parse_user(&body)
    }

    /// Our own picture comes from `GET /users/{usr_id}`, like everyone else's, so the VRC+
    /// icon and profile picture are the ones other people see. Falls back to `/auth/user`'s.
    pub fn with_profile_pictures(&mut self, mut me: CurrentUser) -> CurrentUser {
        if let Ok(body) = self.get(&format!("/users/{}", me.id)) {
            if let Some(p) = parse_user_info(&body).filter(|p| p.id == me.id) {
                me.info.icon = p.icon;
                me.info.icon_field = p.icon_field;
                me.info.banner = p.banner;
                me.info.banner_field = p.banner_field;
                me.info.avatar = p.avatar.or(me.info.avatar.take());
                me.info.image = me.info.picture();
            }
        }
        me
    }

    /// `POST /invite/myself/to/{worldId}:{instanceId}`: self-invite, used by Join now.
    pub fn invite_self(&mut self, inst: &Instance) -> Result<Value> {
        self.throttle();
        let mut resp = self
            .agent
            .post(format!("{API}/invite/myself/to/{}", inst.location()))
            .header("Cookie", self.cookies()?)
            .send_empty()
            .context("contacting VRChat")?;
        let status = resp.status().as_u16();
        let body: Value = resp.body_mut().read_json().unwrap_or(Value::Null);
        check_status(status, &body)?;
        Ok(body)
    }

    /// `GET /instances/{worldId}:{instanceId}`. Returns status + body.
    pub fn instance_info(&mut self, inst: &Instance) -> Result<(u16, Value)> {
        self.throttle();
        let mut resp = self
            .agent
            .get(format!("{API}/instances/{}", inst.location()))
            .header("Cookie", self.cookies()?)
            .call()
            .context("contacting VRChat")?;
        let status = resp.status().as_u16();
        let body: Value = resp.body_mut().read_json().unwrap_or(Value::Null);
        if status == 404 {
            return Ok((status, body));
        }
        check_status(status, &body)?;
        Ok((status, body))
    }

    /// `PUT /logout`, best effort.
    pub fn logout(&mut self) -> Result<()> {
        self.throttle();
        let resp = self
            .agent
            .put(format!("{API}/logout"))
            .header("Cookie", self.cookies()?)
            .send_empty()
            .context("contacting VRChat")?;
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) && status != 401 {
            bail!("VRChat logout returned HTTP {status}");
        }
        Ok(())
    }

    /// Friends, online or offline, up to 1000 (100 per request).
    pub fn friends(&mut self, offline: bool) -> Result<Vec<UserInfo>> {
        let mut out = Vec::new();
        for page in 0..10 {
            let body = self.get(&format!(
                "/auth/user/friends?offline={offline}&n=100&offset={}",
                page * 100
            ))?;
            let list = body
                .as_array()
                .ok_or_else(|| anyhow!("unexpected reply from VRChat"))?;
            out.extend(list.iter().filter_map(parse_user_info));
            if list.len() < 100 {
                break;
            }
        }
        Ok(out)
    }

    /// `GET /users/{id}`.
    pub fn user(&mut self, id: &crate::instance::UserId) -> Result<UserInfo> {
        let body = self.get(&format!("/users/{id}"))?;
        parse_user_info(&body).ok_or_else(|| anyhow!("unexpected reply from VRChat"))
    }

    /// `GET /worlds/{id}`.
    pub fn world(&mut self, id: &crate::instance::WorldId) -> Result<WorldInfo> {
        let body = self.get(&format!("/worlds/{id}"))?;
        let image = ["imageUrl", "thumbnailImageUrl"].iter().find_map(|k| {
            body.get(*k)
                .and_then(Value::as_str)
                .and_then(|u| image_key(u, WORLD_IMAGE))
        });
        Ok(WorldInfo {
            id: id.to_string(),
            name: text(&body, "name", 80),
            author: text(&body, "authorName", 64),
            capacity: body
                .get("capacity")
                .and_then(Value::as_u64)
                .map_or(0, |c| c.min(1000) as u32),
            image,
        })
    }

    /// Download an image by key (see [`image_key`]). The session cookie goes
    /// only to `api.vrchat.cloud`; one redirect is followed, HTTPS only,
    /// without cookies. At most 4 MB.
    pub fn image(&mut self, key: &str) -> Result<Vec<u8>> {
        fetch_image(&self.agent, &self.cookies()?, key)
    }

    fn get(&mut self, path: &str) -> Result<Value> {
        self.throttle();
        let mut resp = self
            .agent
            .get(format!("{API}{path}"))
            .header("Cookie", self.cookies()?)
            .call()
            .context("contacting VRChat")?;
        let status = resp.status().as_u16();
        let body: Value = resp.body_mut().read_json().unwrap_or(Value::Null);
        check_status(status, &body)?;
        Ok(body)
    }
}

fn parse_user(body: &Value) -> Result<CurrentUser> {
    let mut info = parse_user_info(body).ok_or_else(|| anyhow!("unexpected reply from VRChat"))?;
    // our own location is in `presence`, not `location`
    if let (Some(w), Some(i)) = (
        body.pointer("/presence/world").and_then(Value::as_str),
        body.pointer("/presence/instance").and_then(Value::as_str),
    ) {
        if w.starts_with("wrld_") && !i.is_empty() {
            info.location = format!("{w}:{i}").chars().take(300).collect();
        }
    }
    Ok(CurrentUser {
        id: info.id.clone(),
        display_name: info.display_name.clone(),
        info,
    })
}

fn check_status(status: u16, body: &Value) -> Result<()> {
    if (200..300).contains(&status) {
        return Ok(());
    }
    let msg = body
        .pointer("/error/message")
        .and_then(Value::as_str)
        .map(|m| {
            m.chars()
                .filter(|c| !c.is_control())
                .take(200)
                .collect::<String>()
        })
        .unwrap_or_default();
    match status {
        401 => {
            bail!("VRChat says not authorised ({msg}). Log in again with `vrcwaypoint vrc login`.")
        }
        429 => bail!("VRChat rate limit hit; wait a few minutes before trying again."),
        _ => bail!("VRChat returned HTTP {status}: {msg}"),
    }
}

/// Value of one cookie from the `Set-Cookie` headers.
fn cookie_value(resp: &ureq::http::Response<ureq::Body>, name: &str) -> Option<String> {
    resp.headers().get_all("set-cookie").iter().find_map(|h| {
        let h = h.to_str().ok()?;
        let first = h.split(';').next()?.trim();
        let (k, v) = first.split_once('=')?;
        (k == name && !v.is_empty()).then(|| v.to_owned())
    })
}

/// Same as JavaScript's `encodeURIComponent` (what VRChat's own site and VRCX use
/// for Basic auth): keeps `A-Z a-z 0-9 - _ . ! ~ * ' ( )`, escapes the rest as UTF-8.
fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            )
        {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn base64(input: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let n = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// Session storage in Windows Credential Manager (DPAPI, current Windows user only).
pub mod store {
    use super::*;

    fn entry() -> Result<keyring_core::Entry> {
        entry_for(KEYRING_USER)
    }

    /// A Credential Manager entry of ours ("VRCWaypoint" / `user`).
    #[cfg(windows)]
    pub(crate) fn entry_for(user: &str) -> Result<keyring_core::Entry> {
        use std::collections::HashMap;
        use std::sync::Once;
        static INIT: Once = Once::new();
        let mut init_err = None;
        INIT.call_once(|| match windows_native_keyring_store::Store::new() {
            Ok(s) => keyring_core::set_default_store(s),
            Err(e) => init_err = Some(e),
        });
        if let Some(e) = init_err {
            bail!("Windows Credential Manager unavailable: {e}");
        }
        // "Local" = this PC only (not roamed with the user profile)
        let mods = HashMap::from([("persistence", "Local")]);
        keyring_core::Entry::new_with_modifiers(crate::sys::data_name(), user, &mods)
            .map_err(|e| anyhow!("Credential Manager: {e}"))
    }

    #[cfg(not(windows))]
    pub(crate) fn entry_for(user: &str) -> Result<keyring_core::Entry> {
        let _ = user;
        bail!("Credential Manager is only available on Windows")
    }

    pub fn load() -> Result<Option<Session>> {
        match entry()?.get_password() {
            Ok(s) => Ok(Some(
                serde_json::from_str(&s)
                    .context("stored VRChat session is damaged; log in again")?,
            )),
            Err(keyring_core::Error::NoEntry) => Ok(None),
            Err(e) => Err(anyhow!("Credential Manager: {e}")),
        }
    }

    pub fn save(s: &Session) -> Result<()> {
        entry()?
            .set_password(&serde_json::to_string(s)?)
            .map_err(|e| anyhow!("Credential Manager: {e}"))
    }

    pub fn delete() -> Result<()> {
        match entry()?.delete_credential() {
            Ok(()) | Err(keyring_core::Error::NoEntry) => Ok(()),
            Err(e) => Err(anyhow!("Credential Manager: {e}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_basic_auth_like_vrchat_expects() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"user:p%40ss"), "dXNlcjpwJTQwc3M=");
        assert_eq!(url_encode("a b:@é"), "a%20b%3A%40%C3%A9");
        assert_eq!(url_encode("!~*'()+&"), "!~*'()%2B%26");
    }

    #[test]
    fn image_keys_are_strict() {
        let f = "file_0e3c3c10-3e3b-4b6a-9a8e-0123456789ab";
        let k = image_key(
            &format!("https://api.vrchat.cloud/api/1/file/{f}/12/file"),
            128,
        )
        .unwrap();
        assert_eq!(k, format!("{f}-12-128"));
        assert_eq!(image_url(&k).unwrap(), format!("{API}/image/{f}/12/128"));
        assert_eq!(
            image_key(
                &format!("https://api.vrchat.cloud/api/1/image/{f}/3/256"),
                1024
            )
            .unwrap(),
            format!("{f}-3-1024")
        );
        assert!(image_key("https://evil.example/file_nope/1/file", 128).is_none());
        assert!(image_url(&format!("{f}-1-128/../x")).is_none());
        assert!(image_url("../../etc").is_none());
        assert_eq!(resize_key(&k, 256).unwrap(), format!("{f}-12-256"));
        assert!(resize_key("../../etc", 256).is_none());
        assert!(image_url(&format!("{f}-1-128-9")).is_none());
    }

    #[test]
    fn user_info_prefers_icon_url_and_never_uses_banner() {
        let f = "file_0e3c3c10-3e3b-4b6a-9a8e-0123456789ab";
        let g = "file_11111111-3e3b-4b6a-9a8e-0123456789ab";
        let h = "file_22222222-3e3b-4b6a-9a8e-0123456789ab";
        let v = serde_json::json!({
            "id": "usr_x",
            "iconUrl": format!("https://api.vrchat.cloud/api/1/file/{g}/1/file"),
            "userIcon": format!("https://api.vrchat.cloud/api/1/file/{h}/1/file"),
            "bannerUrl": format!("https://api.vrchat.cloud/api/1/file/{f}/2/file"),
        });
        let u = parse_user_info(&v).unwrap();
        assert_eq!(u.image.clone().unwrap(), format!("{g}-1-128"));
        assert_eq!(u.banner.clone().unwrap(), format!("{f}-2-1024"));
        assert_eq!(
            u.picture_diagnostic(),
            "picture: iconUrl; banner: bannerUrl"
        );
        // only a banner: no round picture from it
        let only = serde_json::json!({ "id": "usr_y", "profilePicOverride": v["bannerUrl"] });
        let u = parse_user_info(&only).unwrap();
        assert!(u.picture().is_none());
        assert_eq!(u.banner_field, "profilePicOverride");
    }

    #[test]
    fn user_info_picks_icon_first() {
        let f = "file_0e3c3c10-3e3b-4b6a-9a8e-0123456789ab";
        let v = serde_json::json!({
            "id": "usr_x", "displayName": "A\u{202E}b", "status": "join me", "location": "private",
            "userIcon": "", "currentAvatarThumbnailImageUrl": format!("https://api.vrchat.cloud/api/1/image/{f}/1/256"),
        });
        let u = parse_user_info(&v).unwrap();
        assert_eq!(u.display_name, "Ab");
        assert_eq!(u.image.unwrap(), format!("{f}-1-128"));
        let v = serde_json::json!({ "id": "usr_x", "last_login": "2026-12-01T10:00:00.000Z" });
        assert_eq!(
            parse_user_info(&v).unwrap().last_seen,
            "2026-12-01T10:00:00.000Z"
        );
        let v = serde_json::json!({ "id": "usr_x", "last_login": "2026-12-01T10:00:00Z", "last_activity": "2026-12-02T08:00:00Z" });
        assert_eq!(
            parse_user_info(&v).unwrap().last_seen,
            "2026-12-02T08:00:00Z"
        );
    }

    #[test]
    fn session_debug_is_redacted() {
        let s = Session {
            auth: "authcookie_secret".into(),
            two_factor_auth: Some("tfa_secret".into()),
        };
        assert!(!format!("{s:?}").contains("secret"));
        assert_eq!(
            s.cookie_header(),
            "auth=authcookie_secret; twoFactorAuth=tfa_secret"
        );
    }

    #[test]
    fn user_agent_names_the_app() {
        assert!(USER_AGENT.starts_with("VRCWaypoint/2026."));
    }
}
