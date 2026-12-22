//! End-to-end test against a running server (local `wrangler dev` or the dev Worker).
//!
//!   WAYPOINT_URL=http://127.0.0.1:8787 cargo test --test e2e -- --ignored --nocapture
//!
//! Needs a server whose DEVELOPER_DISCORD_IDS is empty or lists the Discord id used here
//! for the "dev" account (set `WAYPOINT_DEV_SEED` to a fixed number to get a fixed key).

use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{json, Value};
use std::time::{SystemTime, UNIX_EPOCH};

fn base() -> String {
    std::env::var("WAYPOINT_URL").unwrap_or_else(|_| "http://127.0.0.1:8787".into())
}

struct Reply {
    status: u16,
    body: Value,
}

fn call(method: &str, path: &str, token: Option<&str>, body: Option<Value>) -> Reply {
    let url = format!("{}{}", base(), path);
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    let mut b = ureq::http::Request::builder().method(method).uri(&url);
    if let Some(t) = token {
        b = b.header("Authorization", format!("Bearer {t}"));
    }
    let req = match body {
        Some(v) => b
            .header("Content-Type", "application/json")
            .body(v.to_string())
            .unwrap(),
        None => b.body(String::new()).unwrap(),
    };
    let mut resp = agent.run(req).expect("request failed");
    let status = resp.status().as_u16();
    let text = resp.body_mut().read_to_string().unwrap_or_default();
    Reply {
        status,
        body: serde_json::from_str(&text).unwrap_or(Value::String(text)),
    }
}

fn t(u: &User) -> Option<&str> {
    Some(u.token.as_str())
}

/// A fake Discord on 127.0.0.1:9911 (the local Worker is started with DISCORD_API pointing here).
/// A code "u<digits>" logs in as the Discord user with that id.
fn start_fake_discord() {
    use std::io::{BufRead, BufReader, Read, Write};
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let l = std::net::TcpListener::bind("127.0.0.1:9911").expect("port 9911 free");
        std::thread::spawn(move || {
            for stream in l.incoming().flatten() {
                std::thread::spawn(move || {
                    let mut r = BufReader::new(stream.try_clone().unwrap());
                    let mut line = String::new();
                    r.read_line(&mut line).unwrap();
                    let (mut len, mut auth) = (0usize, String::new());
                    loop {
                        let mut h = String::new();
                        r.read_line(&mut h).unwrap();
                        if h.trim().is_empty() {
                            break;
                        }
                        let l = h.to_ascii_lowercase();
                        if let Some(v) = l.strip_prefix("content-length:") {
                            len = v.trim().parse().unwrap_or(0);
                        }
                        if l.starts_with("authorization:") {
                            auth = h.split_once(':').unwrap().1.trim().to_owned();
                        }
                    }
                    let mut body = vec![0u8; len];
                    r.read_exact(&mut body).unwrap();
                    let body = String::from_utf8_lossy(&body).to_string();
                    let out = if line.contains("/oauth2/token") {
                        let code = body.split('&').find_map(|p| p.strip_prefix("code=")).unwrap_or("");
                        assert!(body.contains("client_secret="), "secret is sent by the server only");
                        format!(r#"{{"access_token":"t{code}","token_type":"Bearer"}}"#)
                    } else {
                        let id = auth.strip_prefix("Bearer tu").unwrap_or("0");
                        format!(r#"{{"id":"{id}","username":"user{id}","global_name":"Disc {id}"}}"#)
                    };
                    let mut w = stream;
                    let _ = write!(w, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}", out.len());
                });
            }
        });
    });
}

/// Walk the browser flow without a browser. Returns (code, verifier) as the app would hold them.
fn discord_proof(discord_id: u64, code_from_discord: &str) -> Value {
    start_fake_discord();
    use sha2::{Digest, Sha256};
    let verifier = format!("verifier-{discord_id}-{}", "x".repeat(40));
    let challenge = B64.encode(Sha256::digest(verifier.as_bytes()));
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .build()
        .into();
    let state = "appstate0123456789abcdef";
    let r = agent
        .get(format!(
            "{}/v1/auth/discord/start?port=51234&state={state}&challenge={challenge}",
            base()
        ))
        .call()
        .unwrap();
    assert_eq!(r.status().as_u16(), 302);
    let loc = r
        .headers()
        .get("location")
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    assert!(
        loc.contains("/oauth2/authorize?client_id=") && loc.contains("scope=identify"),
        "{loc}"
    );
    let sealed = loc
        .split("state=")
        .nth(1)
        .unwrap()
        .split('&')
        .next()
        .unwrap()
        .to_owned();
    // "Discord" sends the browser back to the callback
    let cb = agent
        .get(format!(
            "{}/v1/auth/discord/callback?code={code_from_discord}&state={sealed}",
            base()
        ))
        .call()
        .unwrap();
    assert_eq!(cb.status().as_u16(), 302);
    let back = cb
        .headers()
        .get("location")
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    assert!(back.starts_with("http://127.0.0.1:51234/?"), "{back}");
    assert!(back.contains(&format!("state={state}")));
    let code = back
        .split("code=")
        .nth(1)
        .unwrap()
        .split('&')
        .next()
        .unwrap()
        .to_owned();
    json!({"code": code, "verifier": verifier})
}

struct User {
    key: SigningKey,
    token: String,
    id: String,
}

fn uuid_from(n: u128) -> String {
    let h = format!("{n:032x}");
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

fn login(seed: u8, name: &str, salt: u128) -> User {
    let did = 100_000_000_000_000_000u64 + (salt % 1_000_000_000_000_000) as u64 + seed as u64;
    login_as(seed, name, salt, did)
}

fn login_as(seed: u8, name: &str, salt: u128, did: u64) -> User {
    let usr = format!("usr_{}", uuid_from(salt + seed as u128));
    let (key, r) = try_login(seed, name, salt, did, &usr);
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_eq!(r.body["account"]["discord_name"], format!("user{did}"));
    assert_eq!(r.body["account"]["verified"], false);
    User {
        key,
        token: r.body["token"].as_str().unwrap().to_owned(),
        id: r.body["account"]["id"].as_str().unwrap().to_owned(),
    }
}

fn try_login(seed: u8, name: &str, salt: u128, did: u64, usr_id: &str) -> (SigningKey, Reply) {
    let mut bytes = [seed; 32];
    bytes[..16].copy_from_slice(&salt.to_be_bytes());
    let key = SigningKey::from_bytes(&bytes);
    let ch = call("POST", "/v1/auth/challenge", None, None);
    assert_eq!(ch.status, 200, "{:?}", ch.body);
    let challenge = ch.body["challenge"].as_str().unwrap().to_owned();
    let sig = key.sign(format!("vrcwaypoint-login-v1\n{challenge}").as_bytes());
    let r = call(
        "POST",
        "/v1/auth/login",
        None,
        Some(json!({
            "pubkey": B64.encode(key.verifying_key().to_bytes()),
            "challenge": challenge,
            "signature": B64.encode(sig.to_bytes()),
            "usr_id": usr_id,
            "display_name": name,
            "discord": discord_proof(did, &format!("u{did}")),
        })),
    );
    (key, r)
}

const LOC: &str = "wrld_c1644b5b-3ca4-45b4-97c6-a2a0de70d469:Home~hidden(usr_c1644b5b-3ca4-45b4-97c6-a2a0de70d469)~region(eu)";
const LOC2: &str = "wrld_c1644b5b-3ca4-45b4-97c6-a2a0de70d469:Night~private(usr_c1644b5b-3ca4-45b4-97c6-a2a0de70d469)~region(us)";

#[test]
#[ignore = "needs a running server"]
fn full_flow() {
    let salt = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let owner = login(1, "Owner", salt);
    let alice = login(2, "Alice", salt);
    let bob = login(3, "Bob", salt);

    // bootstrap is public
    let b = call("GET", "/v1/bootstrap", None, None);
    assert_eq!(b.status, 200);
    assert_eq!(b.body["api"], 1);

    // status is public too: 30 day ticks (the cron trigger only fills them on a deployed Worker)
    let st = call("GET", "/v1/status", None, None);
    assert_eq!(st.status, 200);
    assert_eq!(st.body["days"].as_array().map(Vec::len), Some(30));

    // protected routes need a login
    assert_eq!(
        call("POST", "/v1/sync", None, Some(json!({"state":"launcher"}))).status,
        401
    );
    assert_eq!(call("GET", "/v1/me", Some("nope"), None).status, 401);

    // admin routes: not for logged-out users, and not for anyone who is not a developer
    // (the test accounts are developers only when the server lists their Discord ids)
    assert_eq!(call("GET", "/v1/admin/stats", None, None).status, 401);
    let admin = call("GET", "/v1/admin/stats", t(&alice), None);
    if admin.status == 200 {
        let made = call(
            "POST",
            "/v1/admin/announcements",
            t(&alice),
            Some(json!({"level":"info","title":"Hello","hours":1})),
        );
        assert_eq!(made.status, 201);
        let id = made.body["id"].as_str().unwrap().to_owned();
        let sync = call(
            "POST",
            "/v1/sync",
            t(&alice),
            Some(json!({"known":{},"state":"launcher","home_in":[],"appear_offline":false})),
        );
        assert_eq!(sync.body["announcements"][0]["title"], "Hello");
        assert_eq!(
            call(
                "DELETE",
                &format!("/v1/admin/announcements/{id}"),
                t(&alice),
                None
            )
            .status,
            204
        );
    } else {
        assert_eq!(admin.status, 403);
        let made = call(
            "POST",
            "/v1/admin/announcements",
            t(&alice),
            Some(json!({"level":"info","title":"Hello","hours":1})),
        );
        assert_eq!(made.status, 403);
    }

    // Discord is mandatory: no proof, no account; a proof works once and only with its verifier
    let k = SigningKey::from_bytes(&[77u8; 32]);
    let try_login = |proof: Option<Value>| {
        let ch = call("POST", "/v1/auth/challenge", None, None).body["challenge"]
            .as_str()
            .unwrap()
            .to_owned();
        let sig = k.sign(format!("vrcwaypoint-login-v1\n{ch}").as_bytes());
        let mut body = json!({"pubkey": B64.encode(k.verifying_key().to_bytes()), "challenge": ch,
            "signature": B64.encode(sig.to_bytes()), "usr_id": format!("usr_{}", uuid_from(salt + 500)),
            "display_name": "Nodisc"});
        if let Some(p) = proof {
            body["discord"] = p;
        }
        call("POST", "/v1/auth/login", None, Some(body))
    };
    let r = try_login(None);
    assert_eq!(
        (r.status, r.body["error"].as_str()),
        (403, Some("discord_required"))
    );
    let mut p = discord_proof(222222222222222222, "u222222222222222222");
    p["verifier"] = json!(format!("{}{}", "wrong", "y".repeat(45)));
    assert_eq!(try_login(Some(p)).status, 401, "wrong verifier");
    let good = discord_proof(222222222222222222, "u222222222222222222");
    assert_eq!(try_login(Some(good.clone())).status, 200);
    assert_eq!(try_login(Some(good)).status, 401, "a code works once");
    assert_eq!(
        try_login(None).status,
        200,
        "a linked key logs in without a proof"
    );
    // the same Discord on a new key (new PC) gets the same account back
    let first = login_as(60, "Moved", salt, 333333333333333333);
    let again = login_as(61, "Moved", salt, 333333333333333333);
    assert_eq!(first.id, again.id);
    assert_eq!(call("GET", "/v1/me", t(&again), None).status, 200);
    let _ = first.key;

    // a bad signature is refused
    let ch = call("POST", "/v1/auth/challenge", None, None).body["challenge"]
        .as_str()
        .unwrap()
        .to_owned();
    let bad = owner.key.sign(b"something else");
    let r = call(
        "POST",
        "/v1/auth/login",
        None,
        Some(
            json!({"pubkey": B64.encode(owner.key.verifying_key().to_bytes()), "challenge": ch,
                    "signature": B64.encode(bad.to_bytes()), "usr_id": format!("usr_{}", uuid_from(salt)),
                    "display_name": "x"}),
        ),
    );
    assert_eq!(r.status, 401);

    // create a hub; bad input is refused
    let bad_loc = call(
        "POST",
        "/v1/hubs",
        t(&owner),
        Some(json!({"name":"x","location":"wrld_1;rm -rf"})),
    );
    assert_eq!(bad_loc.status, 400);
    let unk = call(
        "POST",
        "/v1/hubs",
        t(&owner),
        Some(json!({"name":"x","location":LOC,"admin":true})),
    );
    assert_eq!(unk.status, 400);
    let made = call(
        "POST",
        "/v1/hubs",
        t(&owner),
        Some(json!({"name":"  Chill Crew ","location":LOC})),
    );
    assert_eq!(made.status, 201, "{:?}", made.body);
    assert_eq!(made.body["name"], "Chill Crew");
    assert_eq!(made.body["role"], "owner");
    let hub = made.body["id"].as_str().unwrap().to_owned();
    let rev0 = made.body["rev"].as_i64().unwrap();

    // hub limit: 3 owned
    for i in 0..2 {
        let r = call(
            "POST",
            "/v1/hubs",
            t(&owner),
            Some(json!({"name":format!("h{i}"),"location":LOC})),
        );
        assert_eq!(r.status, 201);
    }
    let r = call(
        "POST",
        "/v1/hubs",
        t(&owner),
        Some(json!({"name":"fourth","location":LOC})),
    );
    assert_eq!(r.status, 409);
    assert_eq!(r.body["error"], "hub_limit");

    // normal players cannot make global hubs
    let r = call(
        "POST",
        "/v1/hubs",
        t(&alice),
        Some(json!({"name":"G","location":LOC,"kind":"global"})),
    );
    assert_eq!(r.status, 403);

    // outsiders cannot see it
    assert_eq!(
        call("GET", &format!("/v1/hubs/{hub}"), t(&alice), None).status,
        404
    );

    // invites: only owner/admin, code shown once
    assert_eq!(
        call("POST", &format!("/v1/hubs/{hub}/invites"), t(&alice), None).status,
        404
    );
    let inv = call(
        "POST",
        &format!("/v1/hubs/{hub}/invites"),
        t(&owner),
        Some(json!({"max_uses": 2})),
    );
    assert_eq!(inv.status, 201, "{:?}", inv.body);
    let code = inv.body["code"].as_str().unwrap().to_owned();
    let inv_id = inv.body["id"].as_str().unwrap().to_owned();
    let list = call("GET", &format!("/v1/hubs/{hub}/invites"), t(&owner), None);
    assert!(list.body[0].get("code").is_none());

    // preview + landing page are public and reveal nothing secret
    let p = call("GET", &format!("/v1/invites/{code}/preview"), None, None);
    assert_eq!(p.status, 200);
    assert_eq!(p.body["hub_name"], "Chill Crew");
    assert_eq!(
        call("GET", "/v1/invites/AAAAAAAAAA/preview", None, None).status,
        404
    );
    let page = ureq::get(format!("{}/i/{}", base(), code))
        .call()
        .unwrap()
        .body_mut()
        .read_to_string()
        .unwrap();
    assert!(page.contains("Chill Crew") && page.contains("vrcwaypoint://join/"));
    assert!(!page.contains(LOC));

    // join: bad code, then good code (a pasted link works too); joining twice uses one use
    assert_eq!(
        call(
            "POST",
            "/v1/invites/join",
            t(&alice),
            Some(json!({"code":"ZZZZZZZZZZ"}))
        )
        .status,
        404
    );
    let j = call(
        "POST",
        "/v1/invites/join",
        t(&alice),
        Some(json!({"code": format!("https://example.test/i/{code}")})),
    );
    assert_eq!(j.status, 200, "{:?}", j.body);
    assert_eq!(j.body["role"], "member");
    assert_eq!(j.body["member_count"], 2);
    assert_eq!(
        call(
            "POST",
            "/v1/invites/join",
            t(&alice),
            Some(json!({"code":code}))
        )
        .status,
        200
    );
    let j2 = call(
        "POST",
        "/v1/invites/join",
        t(&bob),
        Some(json!({"code":code})),
    );
    assert_eq!(j2.status, 200);
    // used up (2 uses): a third person is refused
    let carol = login(4, "Carol", salt);
    assert_eq!(
        call(
            "POST",
            "/v1/invites/join",
            t(&carol),
            Some(json!({"code":code}))
        )
        .status,
        404
    );

    // roles: members cannot edit; owner promotes alice; admin edits with rev check
    let upd = |u: &User, rev: i64, name: &str| {
        call(
            "PUT",
            &format!("/v1/hubs/{hub}"),
            t(u),
            Some(json!({"rev":rev,"name":name})),
        )
    };
    let cur = call("GET", &format!("/v1/hubs/{hub}"), t(&owner), None).body;
    let rev = cur["rev"].as_i64().unwrap();
    assert!(rev > rev0);
    assert_eq!(upd(&alice, rev, "Hacked").status, 403);
    assert_eq!(
        call(
            "PUT",
            &format!("/v1/hubs/{hub}/members/{}/role", alice.id),
            t(&alice),
            Some(json!({"role":"admin"}))
        )
        .status,
        403
    );
    assert_eq!(
        call(
            "PUT",
            &format!("/v1/hubs/{hub}/members/{}/role", alice.id),
            t(&owner),
            Some(json!({"role":"admin"}))
        )
        .status,
        204
    );
    let rev = call("GET", &format!("/v1/hubs/{hub}"), t(&owner), None).body["rev"]
        .as_i64()
        .unwrap();
    let ok = upd(&alice, rev, "Chill Crew 2");
    assert_eq!(ok.status, 200, "{:?}", ok.body);
    // stale rev conflicts
    let stale = upd(&owner, rev, "Late");
    assert_eq!(stale.status, 409);
    assert_eq!(stale.body["error"], "rev_conflict");
    // location edit is validated and rebuilt
    let rev = ok.body["rev"].as_i64().unwrap();
    let loc = call(
        "PUT",
        &format!("/v1/hubs/{hub}"),
        t(&alice),
        Some(json!({"rev":rev,"location":LOC2})),
    );
    assert_eq!(loc.status, 200);
    assert_eq!(loc.body["location"], LOC2);

    // admins cannot kick admins or the owner; they can kick members
    assert_eq!(
        call(
            "DELETE",
            &format!("/v1/hubs/{hub}/members/{}", owner.id),
            t(&alice),
            None
        )
        .status,
        403
    );
    // presence + sync
    let sync = |u: &User, known: Value, state: &str, home: Value| {
        call(
            "POST",
            "/v1/sync",
            t(u),
            Some(json!({"known":known,"state":state,"home_in":home,"appear_offline":false})),
        )
    };
    let s0 = sync(&owner, json!({}), "launcher", json!([]));
    assert_eq!(s0.status, 200, "{:?}", s0.body);
    // the global hub of another test may be there too
    let own = s0.body["hubs"].as_array().unwrap().iter();
    assert_eq!(own.filter(|h| h["kind"] == "hub").count(), 3);
    let s1 = sync(&alice, json!({}), "in_game", json!([hub]));
    let roster = &s1.body["roster"][&hub];
    let find = |acc: &str| {
        roster
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["account_id"] == acc)
            .map(|e| e["state"].clone())
    };
    assert_eq!(find(&owner.id), Some(json!("launcher")));
    assert_eq!(find(&alice.id), Some(json!("home")));
    // unchanged hubs are not sent again; removed hubs are reported
    let listed = s1.body["hubs"].as_array().unwrap();
    let mine = listed.iter().find(|h| h["id"] == hub.as_str()).unwrap();
    let known = json!({ hub.clone(): mine["rev"] });
    let s2 = sync(&alice, known, "launcher", json!([]));
    assert!(s2.body["hubs"]
        .as_array()
        .unwrap()
        .iter()
        .all(|h| h["id"] != hub.as_str()));
    let s3 = sync(&carol, json!({"deadbeef": 1}), "launcher", json!([]));
    assert_eq!(s3.body["removed"], json!(["deadbeef"]));
    // appear offline hides me
    call(
        "POST",
        "/v1/sync",
        t(&bob),
        Some(json!({"state":"launcher","appear_offline":true})),
    );
    let s4 = sync(&owner, json!({}), "launcher", json!([]));
    assert!(s4.body["roster"][&hub]
        .as_array()
        .unwrap()
        .iter()
        .all(|e| e["account_id"] != bob.id.as_str()));

    // kick, leave, revoke
    assert_eq!(
        call(
            "DELETE",
            &format!("/v1/hubs/{hub}/members/{}", bob.id),
            t(&alice),
            None
        )
        .status,
        204
    );
    assert_eq!(
        call("GET", &format!("/v1/hubs/{hub}"), t(&bob), None).status,
        404
    );
    assert_eq!(
        call("POST", &format!("/v1/hubs/{hub}/leave"), t(&owner), None).status,
        409
    );
    assert_eq!(
        call(
            "DELETE",
            &format!("/v1/hubs/{hub}/invites/{inv_id}"),
            t(&alice),
            None
        )
        .status,
        204
    );

    // alice leaves; account deletion hands the hub to the oldest remaining member
    assert_eq!(
        call("POST", &format!("/v1/hubs/{hub}/leave"), t(&alice), None).status,
        204
    );
    let _ = (&alice.key, &bob.key);
    assert_eq!(call("POST", "/v1/auth/logout", t(&bob), None).status, 204);
    assert_eq!(call("GET", "/v1/me", t(&bob), None).status, 401);
    assert_eq!(call("DELETE", "/v1/me", t(&carol), None).status, 204);
    assert_eq!(
        call("DELETE", &format!("/v1/hubs/{hub}"), t(&alice), None).status,
        404
    );
    assert_eq!(
        call("DELETE", &format!("/v1/hubs/{hub}"), t(&owner), None).status,
        204
    );
}

fn invite(u: &User, hub: &str) -> String {
    let r = call(
        "POST",
        &format!("/v1/hubs/{hub}/invites"),
        t(u),
        Some(json!({})),
    );
    assert_eq!(r.status, 201, "{:?}", r.body);
    r.body["code"].as_str().unwrap().to_owned()
}

fn join(u: &User, code: &str) -> Reply {
    call(
        "POST",
        "/v1/invites/join",
        t(u),
        Some(json!({ "code": code })),
    )
}

/// The server counts in whole seconds, and "made after the removal" needs a later one.
fn next_second() {
    std::thread::sleep(std::time::Duration::from_millis(1100));
}

/// Somebody who was removed stays out until they get a new invite, and nobody can take the
/// VRChat id of another member.
#[test]
#[ignore = "needs a running server"]
fn removed_people_and_copied_ids() {
    // a different range of Discord ids than `full_flow`, which may run at the same time
    let salt = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos()
        + 5_000_000_000;
    let did =
        |seed: u8| 200_000_000_000_000_000u64 + (salt % 1_000_000_000_000_000) as u64 + seed as u64;
    let user = |seed: u8, name: &str| login_as(seed, name, salt, did(seed));
    let owner = user(1, "Owner");
    let alice = user(2, "Alice");
    let bob = user(3, "Bob");
    let hub = call(
        "POST",
        "/v1/hubs",
        t(&owner),
        Some(json!({"name": "Crew", "location": LOC, "kind": "hub"})),
    )
    .body["id"]
        .as_str()
        .expect("hub made")
        .to_owned();
    let member = |u: &User| format!("/v1/hubs/{hub}/members/{}", u.id);

    let old = invite(&owner, &hub);
    assert_eq!(join(&alice, &old).status, 200);
    assert_eq!(join(&bob, &old).status, 200);
    let r = call(
        "PUT",
        &format!("{}/role", member(&alice)),
        t(&owner),
        Some(json!({"role": "admin"})),
    );
    assert_eq!(r.status, 204, "{:?}", r.body);
    let from_alice = invite(&alice, &hub);

    // an admin who becomes a member again has no working invites
    let r = call(
        "PUT",
        &format!("{}/role", member(&alice)),
        t(&owner),
        Some(json!({"role": "member"})),
    );
    assert_eq!(r.status, 204, "{:?}", r.body);
    let gone = format!("/v1/invites/{from_alice}/preview");
    assert_eq!(call("GET", &gone, None, None).status, 404);

    // removed: the old code is refused for bob, and still works for others
    assert_eq!(call("DELETE", &member(&bob), t(&owner), None).status, 204);
    let r = join(&bob, &old);
    assert_eq!(
        (r.status, r.body["error"].as_str()),
        (403, Some("removed")),
        "{:?}",
        r.body
    );
    let carol = user(4, "Carol");
    assert_eq!(join(&carol, &old).status, 200);
    let export = call("GET", "/v1/me/export", t(&bob), None).body;
    assert_eq!(export["removed_from"][0]["hub_id"], hub.as_str());
    assert!(export["account"]["last_seen"].is_i64());

    // a new account does not get around it either
    assert_eq!(call("DELETE", "/v1/me", t(&bob), None).status, 204);
    let bob = user(3, "Bob");
    assert_eq!(join(&bob, &old).status, 404);

    // a new invite lets them back in, and an old removal is then forgotten
    let new = invite(&owner, &hub);
    assert_eq!(join(&bob, &new).status, 200);
    assert_eq!(call("DELETE", &member(&bob), t(&owner), None).status, 204);
    assert_eq!(join(&bob, &new).status, 403);
    next_second();
    let new = invite(&owner, &hub);
    assert_eq!(join(&bob, &new).status, 200);

    // copied VRChat ids: not when joining, not by logging in again later
    let alice_usr = format!("usr_{}", uuid_from(salt + 2));
    let (_, r) = try_login(5, "Alice", salt, did(5), &alice_usr);
    assert_eq!(r.status, 200, "{:?}", r.body);
    let copy = User {
        key: SigningKey::from_bytes(&[5; 32]),
        token: r.body["token"].as_str().unwrap().to_owned(),
        id: r.body["account"]["id"].as_str().unwrap().to_owned(),
    };
    let r = join(&copy, &new);
    assert_eq!(
        (r.status, r.body["error"].as_str()),
        (409, Some("usr_taken")),
        "{:?}",
        r.body
    );
    let (_, r) = try_login(3, "Alice", salt, did(3), &alice_usr);
    assert_eq!(
        (r.status, r.body["error"].as_str()),
        (409, Some("usr_taken")),
        "{:?}",
        r.body
    );
    // an id nobody in the hub uses is fine
    let (_, r) = try_login(
        3,
        "Bob 2",
        salt,
        did(3),
        &format!("usr_{}", uuid_from(salt + 77)),
    );
    assert_eq!(r.status, 200, "{:?}", r.body);

    // tokens that can't be ours
    for bad in ["x", "", &"A".repeat(200)] {
        assert_eq!(call("GET", "/v1/me", Some(bad), None).status, 401);
    }
    let sync = call(
        "POST",
        "/v1/sync",
        t(&owner),
        Some(json!({"known": {}, "state": "launcher", "home_in": [], "appear_offline": false})),
    );
    assert_eq!(sync.body["poll_secs_idle"], 180, "{:?}", sync.body);
    assert_eq!(
        call("DELETE", &format!("/v1/hubs/{hub}"), t(&owner), None).status,
        204
    );
}

/// The Discord user the local server knows as a developer (`DEVELOPER_DISCORD_IDS`).
const DEV_DISCORD: u64 = 400000000000000001;

/// The account the local server puts on every global hub (`GLOBAL_HUB_OWNER`).
const HOST: &str = "usr_11111111-2222-4333-8444-555555555555";

/// A global hub spreads people over instances: they fill in order, friends stay where they are,
/// and one player's report never moves anybody else.
#[test]
#[ignore = "needs a running server with DEVELOPER_DISCORD_IDS=400000000000000001 and GLOBAL_HUB_OWNER (README)"]
fn global_hub_overflow() {
    let salt = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos()
        + 9_000_000_000;
    let user = |seed: u8| {
        let did = 300_000_000_000_000_000u64 + (salt % 1_000_000_000_000_000) as u64 + seed as u64;
        login_as(seed, &format!("P{seed}"), salt, did)
    };
    let dev = login_as(200, "Dev", salt, DEV_DISCORD);
    let make = |per: u32| {
        call(
            "POST",
            "/v1/hubs",
            t(&dev),
            Some(json!({"name":"Lobby","location":LOC,"kind":"global","per_instance":per})),
        )
    };
    assert_eq!(make(0).status, 400);
    assert_eq!(make(81).status, 400);
    let made = make(2);
    assert_eq!(made.status, 201, "{:?}", made.body);
    assert_eq!(made.body["per_instance"], 2);
    let hub = made.body["id"].as_str().unwrap().to_owned();
    // whoever makes it, the shared account is the owner, and it is always Friends+
    let world = "wrld_c1644b5b-3ca4-45b4-97c6-a2a0de70d469";
    let home = format!("{world}:Home~hidden({HOST})~region(eu)");
    let night = format!("{world}:Night~hidden({HOST})~region(us)");
    assert_eq!(made.body["location"], home.as_str());
    let path = format!("/v1/hubs/{hub}");
    let place = |u: &User, full: &[u32], closed: &[u32]| {
        call(
            "POST",
            &format!("{path}/place"),
            t(u),
            Some(json!({"full": full, "closed": closed})),
        )
    };
    let number = |u: &User, full: &[u32], closed: &[u32]| {
        let r = place(u, full, closed);
        assert_eq!(r.status, 200, "{:?}", r.body);
        assert_eq!(r.body["per_instance"], 2);
        r.body["number"].as_u64().unwrap()
    };
    // twice: a sync counts before it writes down where this person is
    let sync = |u: &User, inside: Value, hidden: bool| {
        let once = || sync_once(u, &inside, hidden);
        once();
        once()["places"][&hub].clone()
    };
    let p: Vec<User> = (1..=6).map(user).collect();

    // two each, and asking again keeps the place
    let got: Vec<u64> = p[..5].iter().map(|u| number(u, &[], &[])).collect();
    assert_eq!(got, [1, 1, 2, 2, 3]);
    assert_eq!(number(&p[0], &[], &[]), 1);
    assert_eq!(sync(&p[5], json!({}), false)["number"], 3);
    assert_eq!(
        sync(&p[5], json!({}), false)["here"],
        0,
        "on the way is not there"
    );

    // full as VRChat sees it: only the one who saw it moves
    assert_eq!(number(&p[0], &[1], &[]), 3);
    assert_eq!(
        number(&p[5], &[], &[]),
        1,
        "the free place in 1 is filled again"
    );

    // being inside counts, hiding doesn't, made-up numbers and hubs are ignored
    assert_eq!(sync(&p[1], json!({&hub: 1}), false)["here"], 1);
    assert_eq!(sync(&p[2], json!({&hub: 2}), false)["here"], 2);
    assert_eq!(sync(&p[2], json!({&hub: 2}), false)["instances"], 2);
    assert_eq!(sync(&p[2], json!({&hub: 2}), true)["here"], 1);
    assert_eq!(sync(&p[1], json!({&hub: 999, "nope": 1}), false)["here"], 0);

    // closed: one report moves the reporter, three close it for everyone
    let r = call(
        "PUT",
        &path,
        t(&dev),
        Some(json!({"rev": 1, "location": LOC2})),
    );
    assert_eq!(r.body["location"], night.as_str());
    assert_eq!(number(&p[0], &[], &[1]), 2);
    assert_eq!(number(&p[1], &[], &[]), 1);
    assert_eq!(number(&p[1], &[], &[1]), 2);
    assert_eq!(number(&p[2], &[], &[1]), 3);
    assert_eq!(number(&p[3], &[], &[]), 3);
    assert_eq!(sync(&p[4], json!({}), false)["number"], 4);
    let export = call("GET", "/v1/me/export", t(&p[2]), None).body;
    assert_eq!(export["global_hub_places"][0]["number"], 3);
    assert_eq!(export["closed_instances_reported"][0]["number"], 1);

    // a new place starts from the beginning, and everyone gets the new link
    let r = call(
        "PUT",
        &path,
        t(&dev),
        Some(json!({"rev": 2, "location": LOC, "per_instance": 1})),
    );
    assert_eq!(r.status, 200, "{:?}", r.body);
    let r = place(&p[4], &[], &[]);
    assert_eq!(
        (r.body["number"].as_u64(), r.body["location"].as_str()),
        (Some(1), Some(home.as_str()))
    );

    // nothing left, too much, not for players, not for normal hubs
    let all: Vec<u32> = (1..=50).collect();
    assert_eq!(place(&p[0], &all, &[]).body["error"], "all_full");
    assert_eq!(place(&p[0], &[1; 51], &[]).status, 400);
    assert_eq!(
        call("PUT", &path, t(&p[0]), Some(json!({"rev":3,"name":"x"}))).status,
        403
    );
    assert_eq!(call("DELETE", &path, t(&p[0]), None).status, 403);
    let own = call(
        "POST",
        "/v1/hubs",
        t(&p[0]),
        Some(json!({"name":"x","location":LOC,"per_instance":5})),
    );
    assert_eq!(own.status, 400);
    let own = call(
        "POST",
        "/v1/hubs",
        t(&p[0]),
        Some(json!({"name":"x","location":LOC})),
    );
    assert_eq!(own.body["location"], LOC, "personal hubs keep their owner");
    let own = format!("/v1/hubs/{}/place", own.body["id"].as_str().unwrap());
    assert_eq!(call("POST", &own, t(&p[0]), Some(json!({}))).status, 409);
    assert_eq!(call("POST", &own, t(&p[1]), Some(json!({}))).status, 404);

    assert_eq!(call("DELETE", &path, t(&dev), None).status, 204);
    assert_eq!(place(&p[0], &[], &[]).status, 404);
}

fn sync_once(u: &User, inside: &Value, hidden: bool) -> Value {
    let r = call(
        "POST",
        "/v1/sync",
        t(u),
        Some(json!({"state":"in_game","inside":inside,"appear_offline":hidden})),
    );
    assert_eq!(r.status, 200, "{:?}", r.body);
    r.body
}

#[test]
#[ignore = "needs a running server"]
fn oversized_and_odd_requests() {
    let salt = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos()
        + 9_000_000_000;
    let did = 300_000_000_000_000_000u64 + (salt % 1_000_000_000_000_000) as u64;
    let u = login_as(7, "Odd", salt, did);

    // far over the limit, with and without a login
    let big = json!({"code": "A".repeat(3_000_000)});
    for (path, token) in [("/v1/auth/login", None), ("/v1/invites/join", t(&u))] {
        assert_eq!(call("POST", path, token, Some(big.clone())).status, 413);
    }
    // just under it: read in full, then refused for what it says
    let near = json!({"code": "A".repeat(16_000)});
    let r = call("POST", "/v1/invites/join", t(&u), Some(near));
    assert_eq!(r.status, 404, "{:?}", r.body);
    // no body at all
    assert_eq!(
        call("POST", "/v1/invites/join", t(&u), None).status,
        400,
        "empty body"
    );

    // only hub ids are kept from `home_in`
    let id = "0123456789abcdef0123456789abcdef";
    let r = call(
        "POST",
        "/v1/sync",
        t(&u),
        Some(json!({"state": "home", "home_in": [id, "<b>text</b>", "x".repeat(5000)]})),
    );
    assert_eq!(r.status, 200, "{:?}", r.body);
    let export = call("GET", "/v1/me/export", t(&u), None).body;
    let kept = export["presence"]["home_in"].as_str().unwrap();
    assert_eq!(kept, format!("[\"{id}\"]"));
    assert_eq!(call("DELETE", "/v1/me", t(&u), None).status, 204);
}

type Socket = tungstenite::WebSocket<std::net::TcpStream>;

/// Open the push connection of `u` (plain http only: the local server).
fn listen(u: &User) -> Socket {
    use tungstenite::client::IntoClientRequest;
    let host = base().trim_start_matches("http://").to_owned();
    let mut req = format!("ws://{host}/v1/live")
        .into_client_request()
        .unwrap();
    req.headers_mut().insert(
        "Authorization",
        format!("Bearer {}", u.token).parse().unwrap(),
    );
    let tcp = std::net::TcpStream::connect(&host).unwrap();
    tcp.set_read_timeout(Some(std::time::Duration::from_secs(8)))
        .unwrap();
    tungstenite::client(req, tcp).expect("push connection").0
}

/// Read messages until one fits; panics after 8 quiet seconds.
fn wait_for(ws: &mut Socket, what: &str, fits: impl Fn(&Value) -> bool) -> Value {
    loop {
        let m = ws.read().unwrap_or_else(|e| panic!("{what}: {e}"));
        if let tungstenite::Message::Text(text) = m {
            let v: Value = serde_json::from_str(&text).unwrap();
            if fits(&v) {
                return v;
            }
        }
    }
}

fn is_sync(v: &Value) -> bool {
    v["type"] == "sync"
}

#[test]
#[ignore = "needs a running server with DEVELOPER_DISCORD_IDS=400000000000000001"]
fn changes_are_pushed() {
    let salt = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let owner = login(41, "Owner", salt);
    let friend = login(42, "Friend", salt);
    let stranger = login(43, "Stranger", salt);
    let dev = login_as(44, "Dev", salt, 400000000000000001);

    assert_eq!(call("GET", "/v1/live", None, None).status, 401);
    assert_eq!(call("GET", "/v1/live", t(&owner), None).status, 426);

    let hub = call(
        "POST",
        "/v1/hubs",
        t(&owner),
        Some(json!({"name":"Live","kind":"hub","location":LOC})),
    );
    assert_eq!(hub.status, 201, "{:?}", hub.body);
    let hub = hub.body["id"].as_str().unwrap().to_owned();
    let mut at_owner = listen(&owner);
    let mut at_stranger = listen(&stranger);

    // joining with an invite reaches the owner
    assert_eq!(join(&friend, &invite(&owner, &hub)).status, 200);
    wait_for(&mut at_owner, "joined", is_sync);
    let mut at_friend = listen(&friend);

    // the friend starts VRChat in the hub, then hides
    let state = |v: &Value, want: Value| {
        v["type"] == "presence"
            && v["hub_id"] == hub.as_str()
            && v["account_id"] == friend.id.as_str()
            && v["state"] == want
    };
    let sync = |body: Value| {
        let r = call("POST", "/v1/sync", t(&friend), Some(body));
        assert_eq!(r.status, 200, "{:?}", r.body);
        r.body
    };
    let r = sync(json!({"state":"in_game","home_in":[hub]}));
    assert_eq!(r["live"], true);
    wait_for(&mut at_owner, "at home", |v| state(v, json!("home")));
    sync(json!({"state":"in_game"}));
    wait_for(&mut at_owner, "left home", |v| state(v, json!("in_game")));
    sync(json!({"state":"in_game","appear_offline":true}));
    wait_for(&mut at_owner, "hidden", |v| state(v, Value::Null));

    // a global hub: everyone gets the count, also people who are in no hub together
    let global = call(
        "POST",
        "/v1/hubs",
        t(&dev),
        Some(json!({"name":"Everyone","kind":"global","location":LOC2})),
    );
    assert_eq!(global.status, 201, "{:?}", global.body);
    let global = global.body["id"].as_str().unwrap().to_owned();
    wait_for(&mut at_stranger, "new global hub", is_sync);
    let here = |v: &Value, n: Value| v["type"] == "counts" && v["hubs"][&global]["here"] == n;
    let mut inside = json!({});
    inside[&global] = json!(1);
    sync(json!({"state":"in_game","inside":inside}));
    wait_for(&mut at_stranger, "entered", |v| here(v, json!(1)));
    sync(json!({"state":"in_game"}));
    wait_for(&mut at_stranger, "left", |v| here(v, Value::Null));

    // nothing changed: nothing is sent, and a stranger never hears about the hub
    sync(json!({"state":"in_game"}));
    at_stranger
        .get_ref()
        .set_read_timeout(Some(std::time::Duration::from_secs(3)))
        .unwrap();
    assert!(at_stranger.read().is_err(), "quiet");

    // a kick reaches the one who was removed as well
    let path = format!("/v1/hubs/{hub}/members/{}", friend.id);
    assert_eq!(call("DELETE", &path, t(&owner), None).status, 204);
    wait_for(&mut at_friend, "kicked", is_sync);

    // logging out closes the connection
    assert_eq!(
        call("POST", "/v1/auth/logout", t(&friend), None).status,
        204
    );
    loop {
        match at_friend.read() {
            Ok(tungstenite::Message::Close(_)) => break,
            Ok(_) => {}
            Err(e) => panic!("not closed: {e}"),
        }
    }
    let path = format!("/v1/hubs/{global}");
    assert_eq!(call("DELETE", &path, t(&dev), None).status, 204);
}
