//! Device-key login: the account is an Ed25519 public key; a login signs a
//! short-lived server challenge. The VRChat id and name are claims, shown as unverified.

use ed25519_dalek::{Signature, VerifyingKey};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use vrcwaypoint_shared::rules::{clean_display_name, is_user_id};
use vrcwaypoint_shared::wire::*;
use worker::*;

use crate::db::{self, n, s};
use crate::util::*;
use crate::Ctx;

type HmacSha256 = Hmac<Sha256>;

pub const CHALLENGE_TTL: i64 = 60;
pub const SESSION_TTL: i64 = 30 * 24 * 3600;
const MAX_SESSIONS_PER_ACCOUNT: i64 = 5;

/// `nonce(16) | expires(8, big endian) | mac(32)`, base64url. Stateless: nothing is stored.
/// A challenge can be used again within its minute, which only helps someone who already
/// holds the signature (TLS protects it) and would at most repeat the same login.
pub fn make_challenge(key: &[u8], now: i64) -> String {
    let nonce = random_bytes::<16>();
    let exp = (now + CHALLENGE_TTL) as u64;
    let mut buf = Vec::with_capacity(56);
    buf.extend_from_slice(&nonce);
    buf.extend_from_slice(&exp.to_be_bytes());
    let mac = mac_of(key, &buf);
    buf.extend_from_slice(&mac);
    b64(&buf)
}

fn mac_of(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut m = HmacSha256::new_from_slice(key).expect("hmac accepts any key length");
    m.update(b"challenge-v1");
    m.update(data);
    m.finalize().into_bytes().to_vec()
}

pub fn check_challenge(key: &[u8], challenge: &str, now: i64) -> bool {
    let Some(buf) = unb64(challenge) else {
        return false;
    };
    if buf.len() != 56 {
        return false;
    }
    let (data, mac) = buf.split_at(24);
    let mut m = HmacSha256::new_from_slice(key).expect("hmac accepts any key length");
    m.update(b"challenge-v1");
    m.update(data);
    if m.verify_slice(mac).is_err() {
        return false;
    }
    let exp = u64::from_be_bytes(data[16..24].try_into().unwrap()) as i64;
    now <= exp
}

pub fn verify_signature(pubkey: &[u8], challenge: &str, signature: &[u8]) -> bool {
    let Ok(pk): std::result::Result<[u8; 32], _> = pubkey.try_into() else {
        return false;
    };
    let Ok(vk) = VerifyingKey::from_bytes(&pk) else {
        return false;
    };
    let Ok(sig) = Signature::from_slice(signature) else {
        return false;
    };
    let msg = format!("{LOGIN_CONTEXT}{challenge}");
    vk.verify_strict(msg.as_bytes(), &sig).is_ok()
}

/// Short fingerprint of a public key, shown in the app so a developer can be allow-listed.
pub fn fingerprint(pubkey: &[u8]) -> String {
    let h = sha256_hex(&[b"fp-v1", pubkey]);
    h.as_bytes()[..16]
        .chunks(4)
        .map(|c| std::str::from_utf8(c).unwrap())
        .collect::<Vec<_>>()
        .join("-")
}

pub struct Me {
    pub id: String,
    pub usr_id: String,
    pub display_name: String,
    pub pubkey: String,
    pub developer: bool,
    pub token_hash: String,
    pub discord_name: String,
}

impl Me {
    pub fn view(&self) -> AccountView {
        AccountView {
            id: self.id.clone(),
            usr_id: self.usr_id.clone(),
            display_name: self.display_name.clone(),
            verified: false,
            discord_name: self.discord_name.clone(),
            key_fingerprint: fingerprint(&unb64(&self.pubkey).unwrap_or_default()),
            developer: self.developer,
        }
    }
}

/// Developers are Discord accounts, listed by Discord id in the secret `DEVELOPER_DISCORD_IDS`
/// (comma separated). They stay developers on a new PC.
fn is_developer(ctx: &Ctx, discord_id: &str) -> bool {
    if discord_id.is_empty() {
        return false;
    }
    ctx.env
        .secret("DEVELOPER_DISCORD_IDS")
        .map(|v| v.to_string())
        .or_else(|_| ctx.env.var("DEVELOPER_DISCORD_IDS").map(|v| v.to_string()))
        .map(|list| list.split(',').any(|x| x.trim() == discord_id))
        .unwrap_or(false)
}

pub fn challenge_key(ctx: &Ctx) -> ApiResult<Vec<u8>> {
    let k = ctx
        .env
        .secret("CHALLENGE_KEY")
        .map_err(|_| api_err(500, "internal", "Server is not configured."))?
        .to_string();
    if k.len() < 32 {
        return Err(api_err(500, "internal", "Server is not configured."));
    }
    Ok(k.into_bytes())
}

pub fn challenge(ctx: &Ctx) -> ApiResult<ChallengeResp> {
    Ok(ChallengeResp {
        challenge: make_challenge(&challenge_key(ctx)?, ctx.now),
        expires_in: CHALLENGE_TTL as u32,
    })
}

#[derive(serde::Deserialize)]
struct AccountRow {
    id: String,
    discord_id: Option<String>,
}

#[derive(serde::Deserialize)]
struct NameRow {
    n: String,
}

/// A login may bring another VRChat id. Not one that another member of a shared hub already
/// uses: that would let anyone pass for a hub mate after joining under their own id.
async fn check_usr_id(ctx: &Ctx, account: &str, usr_id: &str) -> ApiResult<()> {
    let taken = db::count(
        &ctx.db,
        "SELECT COUNT(*) AS c FROM accounts me JOIN members mine ON mine.account_id = me.id \
         JOIN members other ON other.hub_id = mine.hub_id AND other.account_id != me.id \
         JOIN accounts a ON a.id = other.account_id \
         WHERE me.id = ?1 AND me.usr_id != ?2 AND a.usr_id = ?2",
        &[s(account), s(usr_id)],
    )
    .await?;
    if taken != 0 {
        return Err(api_err(
            409,
            "usr_taken",
            "Someone in one of your hubs already uses this VRChat account.",
        ));
    }
    Ok(())
}

pub async fn login(ctx: &Ctx, req: LoginReq) -> ApiResult<SessionResp> {
    if !check_challenge(&challenge_key(ctx)?, &req.challenge, ctx.now) {
        return Err(api_err(
            401,
            "bad_challenge",
            "The challenge is wrong or expired. Try again.",
        ));
    }
    let pubkey = unb64(&req.pubkey).filter(|k| k.len() == 32);
    let sig = unb64(&req.signature);
    let (Some(pubkey), Some(sig)) = (pubkey, sig) else {
        return Err(api_err(
            400,
            "bad_request",
            "Key or signature is malformed.",
        ));
    };
    if !verify_signature(&pubkey, &req.challenge, &sig) {
        return Err(api_err(
            401,
            "bad_signature",
            "The signature does not match the key.",
        ));
    }
    if !is_user_id(&req.usr_id) {
        return Err(api_err(400, "bad_usr_id", "That is not a VRChat user id."));
    }
    let Some(name) = clean_display_name(&req.display_name) else {
        return Err(api_err(
            400,
            "bad_name",
            "That display name is not allowed.",
        ));
    };

    let key = b64(&pubkey);
    let discord_required = || {
        api_err(
            403,
            ERR_DISCORD_REQUIRED,
            "Link your Discord account to use Waypoint.",
        )
    };
    let identity = match &req.discord {
        Some(p) => Some(crate::discord::consume(ctx, p).await?),
        None => None,
    };
    let by_key = db::first::<AccountRow>(
        &ctx.db,
        "SELECT id, discord_id FROM accounts WHERE pubkey = ?",
        &[s(&key)],
    )
    .await?;
    let (id, discord_name, discord_id) = match identity {
        Some(d) => {
            let by_discord = db::first::<AccountRow>(
                &ctx.db,
                "SELECT id, discord_id FROM accounts WHERE discord_id = ?",
                &[s(&d.id)],
            )
            .await?;
            let id = match (by_discord, by_key) {
                // The same Discord on a new PC: the account (and its hubs) moves to the new key.
                (Some(a), other) => {
                    check_usr_id(ctx, &a.id, &req.usr_id).await?;
                    if let Some(o) = other.filter(|o| o.id != a.id) {
                        if o.discord_id.is_some() {
                            return Err(api_err(
                                409,
                                "key_linked_elsewhere",
                                "This PC is linked to another Discord account.",
                            ));
                        }
                        // an old unlinked account that held this key: it is replaced
                        db::run(&ctx.db, "DELETE FROM accounts WHERE id = ?", &[s(&o.id)]).await?;
                    }
                    db::run(
                        &ctx.db,
                        "UPDATE accounts SET pubkey = ?, usr_id = ?, display_name = ?, discord_name = ?, last_login = ? WHERE id = ?",
                        &[s(&key), s(&req.usr_id), s(&name), s(&d.name), n(ctx.now), s(&a.id)],
                    )
                    .await?;
                    a.id
                }
                // This key had an account before Discord became mandatory: link it.
                (None, Some(k)) if k.discord_id.is_none() => {
                    check_usr_id(ctx, &k.id, &req.usr_id).await?;
                    db::run(
                        &ctx.db,
                        "UPDATE accounts SET discord_id = ?, discord_name = ?, usr_id = ?, display_name = ?, last_login = ? WHERE id = ?",
                        &[s(&d.id), s(&d.name), s(&req.usr_id), s(&name), n(ctx.now), s(&k.id)],
                    )
                    .await?;
                    k.id
                }
                (None, Some(_)) => {
                    return Err(api_err(
                        409,
                        "key_linked_elsewhere",
                        "This PC is linked to another Discord account.",
                    ));
                }
                (None, None) => {
                    let id = random_id();
                    db::run(
                        &ctx.db,
                        "INSERT INTO accounts (id, pubkey, usr_id, display_name, discord_id, discord_name, created_at, last_login) VALUES (?,?,?,?,?,?,?,?)",
                        &[s(&id), s(&key), s(&req.usr_id), s(&name), s(&d.id), s(&d.name), n(ctx.now), n(ctx.now)],
                    )
                    .await?;
                    id
                }
            };
            (id, d.name, d.id)
        }
        None => match by_key {
            Some(a) if a.discord_id.is_some() => {
                check_usr_id(ctx, &a.id, &req.usr_id).await?;
                db::run(
                    &ctx.db,
                    "UPDATE accounts SET usr_id = ?, display_name = ?, last_login = ? WHERE id = ?",
                    &[s(&req.usr_id), s(&name), n(ctx.now), s(&a.id)],
                )
                .await?;
                let dn = db::first::<NameRow>(
                    &ctx.db,
                    "SELECT discord_name AS n FROM accounts WHERE id = ?",
                    &[s(&a.id)],
                )
                .await?
                .map(|r| r.n)
                .unwrap_or_default();
                (a.id, dn, a.discord_id.clone().unwrap_or_default())
            }
            _ => return Err(discord_required()),
        },
    };

    let token = b64(&random_bytes::<32>());
    let token_hash = sha256_hex(&[b"session-v1", token.as_bytes()]);
    let expires_at = ctx.now + SESSION_TTL;
    db::batch(
        &ctx.db,
        vec![
            (
                "INSERT INTO sessions (token_hash, account_id, created_at, expires_at) VALUES (?,?,?,?)",
                vec![s(&token_hash), s(&id), n(ctx.now), n(expires_at)],
            ),
            // keep the newest few sessions, drop the rest
            (
                "DELETE FROM sessions WHERE account_id = ? AND token_hash NOT IN \
                 (SELECT token_hash FROM sessions WHERE account_id = ? ORDER BY created_at DESC, rowid DESC LIMIT ?)",
                vec![s(&id), s(&id), n(MAX_SESSIONS_PER_ACCOUNT)],
            ),
        ],
    )
    .await?;

    let me = Me {
        id,
        usr_id: req.usr_id,
        display_name: name,
        developer: is_developer(ctx, &discord_id),
        pubkey: key,
        token_hash,
        discord_name,
    };
    Ok(SessionResp {
        token,
        expires_at,
        account: me.view(),
    })
}

#[derive(serde::Deserialize)]
struct MeRow {
    id: String,
    usr_id: String,
    display_name: String,
    pubkey: String,
    discord_name: String,
    discord_id: String,
}

/// Look up the account behind `Authorization: Bearer <token>`.
pub async fn authenticate(ctx: &Ctx, req: &Request) -> ApiResult<Me> {
    let unauth = || api_err(401, "unauthorized", "Log in again.");
    let header = req.headers().get("Authorization")?.ok_or_else(unauth)?;
    let token = header.strip_prefix("Bearer ").ok_or_else(unauth)?.trim();
    // ours are 32 random bytes; anything else is not worth a database lookup
    if unb64(token).is_none_or(|t| t.len() != 32) {
        return Err(unauth());
    }
    let token_hash = sha256_hex(&[b"session-v1", token.as_bytes()]);
    let row = db::first::<MeRow>(
        &ctx.db,
        "SELECT a.id, a.usr_id, a.display_name, a.pubkey, a.discord_name, a.discord_id FROM sessions s JOIN accounts a ON a.id = s.account_id \
         WHERE s.token_hash = ? AND s.expires_at > ? AND a.discord_id IS NOT NULL",
        &[s(&token_hash), n(ctx.now)],
    )
    .await?
    .ok_or_else(unauth)?;
    Ok(Me {
        developer: is_developer(ctx, &row.discord_id),
        id: row.id,
        usr_id: row.usr_id,
        display_name: row.display_name,
        pubkey: row.pubkey,
        token_hash,
        discord_name: row.discord_name,
    })
}

pub async fn logout(ctx: &Ctx, me: &Me) -> ApiResult<()> {
    db::batch(
        &ctx.db,
        vec![
            (
                "DELETE FROM sessions WHERE token_hash = ?",
                vec![s(&me.token_hash)],
            ),
            ("DELETE FROM presence WHERE account_id = ?", vec![s(&me.id)]),
        ],
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    // `make_challenge` needs the Workers runtime for randomness, so build one by hand here.
    fn manual_challenge(key: &[u8], exp: u64) -> String {
        let mut buf = vec![7u8; 16];
        buf.extend_from_slice(&exp.to_be_bytes());
        let mac = mac_of(key, &buf);
        buf.extend_from_slice(&mac);
        b64(&buf)
    }

    #[test]
    fn challenge_checks() {
        let key = b"k".repeat(32);
        let c = manual_challenge(&key, 1000);
        assert!(check_challenge(&key, &c, 999));
        assert!(check_challenge(&key, &c, 1000));
        assert!(!check_challenge(&key, &c, 1001));
        assert!(!check_challenge(&b"x".repeat(32), &c, 999));
        let mut raw = unb64(&c).unwrap();
        raw[3] ^= 1;
        assert!(!check_challenge(&key, &b64(&raw), 999));
        assert!(!check_challenge(&key, "short", 999));
        assert!(!check_challenge(&key, "", 999));
    }

    #[test]
    fn signature_checks() {
        let sk = SigningKey::from_bytes(&[9u8; 32]);
        let pk = sk.verifying_key().to_bytes();
        let ch = "abc";
        let sig = sk
            .sign(format!("{LOGIN_CONTEXT}{ch}").as_bytes())
            .to_bytes();
        assert!(verify_signature(&pk, ch, &sig));
        assert!(!verify_signature(&pk, "abd", &sig));
        let other = SigningKey::from_bytes(&[8u8; 32])
            .verifying_key()
            .to_bytes();
        assert!(!verify_signature(&other, ch, &sig));
        assert!(!verify_signature(&pk[..31], ch, &sig));
        assert!(!verify_signature(&pk, ch, &sig[..63]));
        // a signature for another purpose must not work
        let wrong = sk.sign(format!("other\n{ch}").as_bytes()).to_bytes();
        assert!(!verify_signature(&pk, ch, &wrong));
    }

    #[test]
    fn fingerprint_is_stable_and_short() {
        let f = fingerprint(&[1u8; 32]);
        assert_eq!(f.len(), 19);
        assert_eq!(f, fingerprint(&[1u8; 32]));
        assert_ne!(f, fingerprint(&[2u8; 32]));
    }
}
