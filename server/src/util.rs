//! Small helpers: errors, JSON replies, random bytes, hashing, base64.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::de::DeserializeOwned;
use serde::Serialize;
use sha2::{Digest, Sha256};
use vrcwaypoint_shared::wire::ErrorBody;
use worker::*;

pub const MAX_BODY: usize = 16 * 1024;

/// An error that becomes a JSON reply `{error, message}` with a status.
#[derive(Debug)]
pub struct ApiError {
    pub status: u16,
    pub code: &'static str,
    pub message: String,
}

pub type ApiResult<T> = std::result::Result<T, ApiError>;

pub fn api_err(status: u16, code: &'static str, message: impl Into<String>) -> ApiError {
    ApiError {
        status,
        code,
        message: message.into(),
    }
}

impl From<worker::Error> for ApiError {
    fn from(e: worker::Error) -> Self {
        // Never show internals to the client; the log has them.
        console_error!("internal error: {e}");
        api_err(500, "internal", "Something went wrong on the server.")
    }
}

impl From<serde_json::Error> for ApiError {
    fn from(e: serde_json::Error) -> Self {
        api_err(400, "bad_request", format!("Bad JSON: {e}"))
    }
}

pub fn json<T: Serialize>(v: &T) -> ApiResult<Response> {
    Ok(Response::from_json(v)?)
}

pub fn error_response(e: &ApiError) -> Response {
    let body = ErrorBody {
        error: e.code.to_owned(),
        message: e.message.clone(),
    };
    Response::from_json(&body)
        .map(|r| r.with_status(e.status))
        .unwrap_or_else(|_| Response::error("error", 500).unwrap())
}

pub async fn read_json<T: DeserializeOwned>(req: &mut Request) -> ApiResult<T> {
    Ok(serde_json::from_slice(&read_body(req).await?)?)
}

/// The request body, empty when there is none. At most [`MAX_BODY`] is ever held in memory. A
/// little more is read and thrown away, so the answer reaches a client that is still sending.
pub async fn read_body(req: &mut Request) -> ApiResult<Vec<u8>> {
    use futures_util::StreamExt;
    const GIVE_UP: usize = 4 << 20;
    let mut out = Vec::new();
    if req.inner().body().is_none() {
        return Ok(out);
    }
    let mut seen = 0;
    let mut stream = req.stream()?;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        seen += chunk.len();
        if seen > GIVE_UP {
            break;
        }
        if seen <= MAX_BODY {
            out.extend_from_slice(&chunk);
        }
    }
    if seen > MAX_BODY {
        return Err(api_err(413, "too_large", "Request body is too large."));
    }
    Ok(out)
}

/// What the per-address limits count. One IPv6 customer gets a whole /64 (or more), so its
/// addresses count as one; otherwise a new address for every request would avoid every limit.
pub fn limit_key(ip: &str) -> String {
    match ip.trim().parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V6(v6)) => match v6.to_ipv4_mapped() {
            Some(v4) => v4.to_string(),
            None => {
                let s = v6.segments();
                format!("{:x}:{:x}:{:x}:{:x}::/64", s[0], s[1], s[2], s[3])
            }
        },
        Ok(v4) => v4.to_string(),
        Err(_) => "unknown".into(),
    }
}

/// Fill with random bytes from the Workers runtime (`crypto.getRandomValues`).
pub fn random_bytes<const N: usize>() -> [u8; N] {
    use worker::js_sys::{Function, Reflect, Uint8Array};
    use worker::wasm_bindgen::JsValue;
    let mut out = [0u8; N];
    let crypto = Reflect::get(&worker::js_sys::global(), &JsValue::from_str("crypto"))
        .expect("crypto global");
    let f: Function = Reflect::get(&crypto, &JsValue::from_str("getRandomValues"))
        .expect("getRandomValues")
        .into();
    let arr = Uint8Array::new_with_length(N as u32);
    f.call1(&crypto, &arr).expect("getRandomValues call");
    arr.copy_to(&mut out);
    out
}

pub fn random_id() -> String {
    hex(&random_bytes::<16>())
}

/// Could [`random_id`] have made this?
pub fn is_random_id(s: &str) -> bool {
    s.len() == 32
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn hex(b: &[u8]) -> String {
    const H: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        s.push(H[(x >> 4) as usize] as char);
        s.push(H[(x & 15) as usize] as char);
    }
    s
}

pub fn sha256_hex(parts: &[&[u8]]) -> String {
    let mut h = Sha256::new();
    for p in parts {
        h.update(p);
    }
    hex(&h.finalize())
}

pub fn b64(b: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(b)
}

pub fn unb64(s: &str) -> Option<Vec<u8>> {
    if s.len() > 512 {
        return None;
    }
    URL_SAFE_NO_PAD.decode(s).ok()
}

pub fn now() -> i64 {
    (Date::now().as_millis() / 1000) as i64
}

/// Escape text for an HTML body or attribute.
pub fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&#39;"),
            c => o.push(c),
        }
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hub_ids_are_strict() {
        assert!(is_random_id(&hex(&[0xab; 16])));
        for bad in ["", "abc", &"A".repeat(32), &"g".repeat(32), &"a".repeat(33)] {
            assert!(!is_random_id(bad), "{bad}");
        }
    }

    #[test]
    fn one_ipv6_network_is_one_address() {
        assert_eq!(limit_key("203.0.113.7"), "203.0.113.7");
        assert_eq!(limit_key("::ffff:203.0.113.7"), "203.0.113.7");
        let a = limit_key("2001:db8:1:2::1");
        assert_eq!(a, limit_key("2001:db8:1:2:ffff:ffff:ffff:ffff"));
        assert_ne!(a, limit_key("2001:db8:1:3::1"));
        assert_eq!(limit_key("nonsense"), "unknown");
    }
}
