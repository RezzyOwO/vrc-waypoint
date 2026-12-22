//! Discord login (mandatory). The app opens the browser at `/v1/auth/discord/start`, Discord
//! sends the browser back to `/v1/auth/discord/callback`, the server (which alone holds the
//! client secret) reads the Discord id and name (scope `identify`), then redirects the
//! browser to the app's loopback listener with a one-time code. The app trades that code,
//! with its PKCE verifier, for the account in `POST /v1/auth/login`.

use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use vrcwaypoint_shared::wire::DiscordProof;
use worker::wasm_bindgen::JsValue;
use worker::*;

use crate::db::{self, n, s};
use crate::util::*;
use crate::Ctx;

type HmacSha256 = Hmac<Sha256>;

const STATE_TTL: i64 = 600;
const CODE_TTL: i64 = 120;

pub struct Identity {
    pub id: String,
    pub name: String,
}

#[derive(Serialize, Deserialize, Debug, PartialEq, Eq)]
struct State {
    /// loopback port of the app
    p: u16,
    /// the app's own state, echoed back
    s: String,
    /// PKCE challenge from the app
    c: String,
    /// expiry
    e: i64,
}

fn mac(key: &[u8], payload: &[u8]) -> Vec<u8> {
    let mut m = HmacSha256::new_from_slice(key).expect("hmac accepts any key length");
    m.update(b"discord-state-v1");
    m.update(payload);
    m.finalize().into_bytes().to_vec()
}

fn seal(key: &[u8], st: &State) -> String {
    let payload = serde_json::to_vec(st).expect("serialises");
    format!("{}.{}", b64(&payload), b64(&mac(key, &payload)))
}

fn open(key: &[u8], token: &str, now: i64) -> Option<State> {
    let (p, m) = token.split_once('.')?;
    let payload = unb64(p)?;
    let given = unb64(m)?;
    let mut hm = HmacSha256::new_from_slice(key).ok()?;
    hm.update(b"discord-state-v1");
    hm.update(&payload);
    hm.verify_slice(&given).ok()?;
    let st: State = serde_json::from_slice(&payload).ok()?;
    (st.e >= now).then_some(st)
}

/// What a request to `start` must look like: only a loopback port and two random strings.
pub fn valid_start(port: &str, state: &str, challenge: &str) -> Option<(u16, String, String)> {
    let port: u16 = port.parse().ok().filter(|p| *p >= 1024)?;
    let url_safe = |x: &str| {
        x.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    };
    (url_safe(state)
        && (16..=64).contains(&state.len())
        && url_safe(challenge)
        && challenge.len() == 43)
        .then(|| (port, state.to_owned(), challenge.to_owned()))
}

/// `base64url(sha256(verifier))`, the PKCE S256 challenge.
pub fn pkce_challenge(verifier: &str) -> String {
    b64(&Sha256::digest(verifier.as_bytes()))
}

fn var(ctx: &Ctx, name: &str) -> String {
    ctx.env.var(name).map(|v| v.to_string()).unwrap_or_default()
}

fn api_base(ctx: &Ctx) -> String {
    let b = var(ctx, "DISCORD_API");
    if b.is_empty() {
        "https://discord.com/api/v10".into()
    } else {
        b
    }
}

fn redirect_uri(ctx: &Ctx) -> String {
    format!(
        "{}/v1/auth/discord/callback",
        var(ctx, "PUBLIC_URL").trim_end_matches('/')
    )
}

fn key(ctx: &Ctx) -> ApiResult<Vec<u8>> {
    crate::auth::challenge_key(ctx)
}

fn configured(ctx: &Ctx) -> ApiResult<String> {
    let id = var(ctx, "DISCORD_CLIENT_ID");
    if id.is_empty() || ctx.env.secret("DISCORD_CLIENT_SECRET").is_err() {
        return Err(api_err(
            503,
            "discord_not_configured",
            "Discord login is not set up on the server yet.",
        ));
    }
    Ok(id)
}

fn redirect(url: &str) -> ApiResult<Response> {
    let u = Url::parse(url).map_err(|_| api_err(500, "internal", "bad redirect"))?;
    Ok(Response::redirect_with_status(u, 302)?)
}

fn encode(v: &str) -> String {
    url::form_urlencoded::byte_serialize(v.as_bytes()).collect()
}

/// `GET /v1/auth/discord/start?port=&state=&challenge=` : send the browser to Discord.
pub fn start(ctx: &Ctx, query: &Url) -> ApiResult<Response> {
    let client_id = configured(ctx)?;
    let get = |k: &str| {
        query
            .query_pairs()
            .find(|(a, _)| a == k)
            .map(|(_, v)| v.into_owned())
            .unwrap_or_default()
    };
    let (p, st, c) = valid_start(&get("port"), &get("state"), &get("challenge"))
        .ok_or_else(|| api_err(400, "bad_request", "Bad login request."))?;
    let token = seal(
        &key(ctx)?,
        &State {
            p,
            s: st,
            c,
            e: ctx.now + STATE_TTL,
        },
    );
    let base = api_base(ctx);
    // authorize lives next to the API, without the /api/vN part
    let authorize = base
        .rsplit_once("/api")
        .map(|(h, _)| format!("{h}/oauth2/authorize"))
        .unwrap_or_else(|| format!("{base}/oauth2/authorize"));
    redirect(&format!(
        "{authorize}?client_id={}&response_type=code&scope=identify&redirect_uri={}&state={}",
        encode(&client_id),
        encode(&redirect_uri(ctx)),
        encode(&token)
    ))
}

async fn discord_json(
    url: &str,
    method: Method,
    headers: &[(&str, String)],
    body: Option<String>,
) -> Result<serde_json::Value> {
    let h = Headers::new();
    for (k, v) in headers {
        h.set(k, v)?;
    }
    let mut init = RequestInit::new();
    init.with_method(method).with_headers(h);
    if let Some(b) = body {
        init.with_body(Some(JsValue::from_str(&b)));
    }
    let mut resp = Fetch::Request(Request::new_with_init(url, &init)?)
        .send()
        .await?;
    if !(200..300).contains(&resp.status_code()) {
        // Discord's error answer names the problem (invalid_client, invalid_grant, ...) and
        // never contains our secret, so it is safe to log
        let status = resp.status_code();
        let what = resp.text().await.unwrap_or_default();
        let what: String = what.chars().take(200).collect();
        return Err(Error::RustError(format!(
            "discord answered {status} for {url}: {what}"
        )));
    }
    resp.json().await
}

fn page_error(msg: &str) -> ApiResult<Response> {
    Ok(crate::page::message("Discord login", msg)?.with_status(400))
}

/// `GET /v1/auth/discord/callback?code=&state=` : read who logged in, hand the app a code.
pub async fn callback(ctx: &Ctx, query: &Url) -> ApiResult<Response> {
    let client_id = configured(ctx)?;
    let get = |k: &str| {
        query
            .query_pairs()
            .find(|(a, _)| a == k)
            .map(|(_, v)| v.into_owned())
            .unwrap_or_default()
    };
    let Some(st) = open(&key(ctx)?, &get("state"), ctx.now) else {
        return page_error(
            "This login link is invalid or expired. Go back to VRC Waypoint and try again.",
        );
    };
    let back = |q: &str| {
        redirect(&format!(
            "http://127.0.0.1:{}/?state={}&{q}",
            st.p,
            encode(&st.s)
        ))
    };
    let code = get("code");
    if code.is_empty() || code.len() > 256 {
        // the user said no (or Discord refused): tell the app so it stops waiting
        return back("error=denied");
    }
    let secret = ctx
        .env
        .secret("DISCORD_CLIENT_SECRET")
        .map_err(|_| {
            api_err(
                503,
                "discord_not_configured",
                "Discord login is not set up on the server yet.",
            )
        })?
        .to_string();
    // a stray space or newline from pasting the secret would make Discord answer 401
    let secret = secret.trim().to_owned();
    let client_id = client_id.trim().to_owned();
    let base = api_base(ctx);
    let form = format!(
        "client_id={}&client_secret={}&grant_type=authorization_code&code={}&redirect_uri={}",
        encode(&client_id),
        encode(&secret),
        encode(&code),
        encode(&redirect_uri(ctx))
    );
    let who = async {
        let tok = discord_json(
            &format!("{base}/oauth2/token"),
            Method::Post,
            &[(
                "Content-Type",
                "application/x-www-form-urlencoded".to_owned(),
            )],
            Some(form),
        )
        .await?;
        let access = tok
            .get("access_token")
            .and_then(|v| v.as_str())
            .ok_or_else(|| Error::RustError("no access token".into()))?
            .to_owned();
        discord_json(
            &format!("{base}/users/@me"),
            Method::Get,
            &[("Authorization", format!("Bearer {access}"))],
            None,
        )
        .await
    }
    .await;
    let me = match who {
        Ok(v) => v,
        Err(e) => {
            console_error!("discord exchange failed: {e}");
            return back("error=failed");
        }
    };
    let id = me.get("id").and_then(|v| v.as_str()).unwrap_or("");
    if id.is_empty() || id.len() > 25 || !id.bytes().all(|b| b.is_ascii_digit()) {
        return back("error=failed");
    }
    // the @username (unique, what people know), not the changeable display name
    let name = me
        .get("username")
        .and_then(|v| v.as_str())
        .filter(|v| !v.trim().is_empty())
        .or_else(|| me.get("global_name").and_then(|v| v.as_str()))
        .unwrap_or("Discord user");
    let name: String = name.chars().filter(|c| !c.is_control()).take(64).collect();

    let one_time = b64(&random_bytes::<24>());
    db::run(
        &ctx.db,
        "INSERT INTO discord_codes (code_hash, discord_id, name, challenge, expires_at) VALUES (?,?,?,?,?)",
        &[s(&hash_code(&one_time)), s(id), s(&name), s(&st.c), n(ctx.now + CODE_TTL)],
    )
    .await?;
    back(&format!("code={}", encode(&one_time)))
}

fn hash_code(code: &str) -> String {
    sha256_hex(&[b"discord-code-v1:", code.as_bytes()])
}

#[derive(Deserialize)]
struct CodeRow {
    discord_id: String,
    name: String,
    challenge: String,
    expires_at: i64,
}

/// Trade the app's code and verifier for the Discord identity. Single use.
pub async fn consume(ctx: &Ctx, proof: &DiscordProof) -> ApiResult<Identity> {
    let bad = || {
        api_err(
            401,
            "bad_discord_code",
            "The Discord login did not work. Try linking again.",
        )
    };
    if proof.code.len() > 128 || proof.verifier.len() < 43 || proof.verifier.len() > 128 {
        return Err(bad());
    }
    let h = hash_code(&proof.code);
    let row = db::first::<CodeRow>(
        &ctx.db,
        "SELECT discord_id, name, challenge, expires_at FROM discord_codes WHERE code_hash = ?",
        &[s(&h)],
    )
    .await?
    .ok_or_else(bad)?;
    // used up whatever the outcome: a guess gets one try
    let took = db::run(
        &ctx.db,
        "DELETE FROM discord_codes WHERE code_hash = ?",
        &[s(&h)],
    )
    .await?;
    if took == 0 || row.expires_at < ctx.now || pkce_challenge(&proof.verifier) != row.challenge {
        return Err(bad());
    }
    Ok(Identity {
        id: row.discord_id,
        name: row.name,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_round_trips_and_rejects_tampering() {
        let key = b"k".repeat(32);
        let st = State {
            p: 50000,
            s: "abcdefghijklmnop".into(),
            c: "c".repeat(43),
            e: 100,
        };
        let t = seal(&key, &st);
        assert_eq!(
            open(&key, &t, 99),
            Some(State {
                p: 50000,
                s: "abcdefghijklmnop".into(),
                c: "c".repeat(43),
                e: 100
            })
        );
        assert!(open(&key, &t, 101).is_none(), "expired");
        assert!(open(&b"x".repeat(32), &t, 99).is_none(), "other key");
        let (p, m) = t.split_once('.').unwrap();
        let mut raw = unb64(p).unwrap();
        raw[5] ^= 1;
        assert!(
            open(&key, &format!("{}.{m}", b64(&raw)), 99).is_none(),
            "payload changed"
        );
        assert!(open(&key, "nodot", 99).is_none());
    }

    #[test]
    fn start_parameters_are_strict() {
        let c = "A".repeat(43);
        assert!(valid_start("50000", "abcdefghijklmnop", &c).is_some());
        assert!(
            valid_start("80", "abcdefghijklmnop", &c).is_none(),
            "privileged port"
        );
        assert!(valid_start("x", "abcdefghijklmnop", &c).is_none());
        assert!(valid_start("50000", "short", &c).is_none());
        assert!(valid_start("50000", "abcdefghijklmnop&x=1", &c).is_none());
        assert!(valid_start("50000", "abcdefghijklmnop", "tooshort").is_none());
        assert!(valid_start("70000", "abcdefghijklmnop", &c).is_none());
    }

    #[test]
    fn pkce_matches_the_rfc_example() {
        // RFC 7636 appendix B
        assert_eq!(
            pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }
}
