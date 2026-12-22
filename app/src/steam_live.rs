//! Change VRChat's Steam launch options while Steam is running, without closing it.
//!
//! Steam keeps `localconfig.vdf` in memory and rewrites it, so editing the file only works while
//! Steam is closed. Steam's own UI is a browser (CEF). When Steam starts with its debugging port
//! on, we can ask that UI to set the launch options, exactly like Steam's Properties dialog does.
//!
//! The port is on 127.0.0.1 only. It is switched on by an empty file `.cef-enable-remote-debugging`
//! in the Steam folder, which Steam reads at start-up (so it takes effect the next time the user
//! starts Steam; we never restart Steam for it).
//!
//! The port has no password: any program running on this PC could control Steam through it. So it
//! is off until the user says yes ([`choose`]), and the UI says what it means.

use std::fs;
use std::io::ErrorKind;
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};

use crate::config::SteamState;
use crate::steam::Steam;

pub const PORT: u16 = 8080;
const FLAG_FILE: &str = ".cef-enable-remote-debugging";
const TIMEOUT: Duration = Duration::from_secs(4);

pub fn flag_path(steam: &Steam) -> PathBuf {
    steam.root.join(FLAG_FILE)
}

/// Is the flag file in place (Steam will open the port the next time it starts)?
pub fn flag_enabled(steam: &Steam) -> bool {
    flag_path(steam).is_file()
}

/// Create the flag file. Steam reads it only at start-up; nothing is restarted.
pub fn enable_flag(steam: &Steam) -> Result<()> {
    let p = flag_path(steam);
    fs::write(&p, b"").with_context(|| format!("creating {}", p.display()))
}

/// Remove the flag file (the port stays open until Steam restarts).
pub fn disable_flag(steam: &Steam) -> Result<()> {
    match fs::remove_file(flag_path(steam)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// Record the user's yes or no and put the flag file in line with it. `legacy`: this PC was set up
/// by a version that made the file without asking, so an existing file counts as ours.
/// Only a file Waypoint made is removed; another tool may need its own.
pub fn choose(steam: &Steam, state: &mut SteamState, on: bool, legacy: bool) -> Result<()> {
    if legacy && state.live.is_none() && flag_enabled(steam) {
        state.flag_ours = true;
    }
    if on {
        if !flag_enabled(steam) {
            enable_flag(steam)?;
            state.flag_ours = true;
        }
    } else if state.flag_ours {
        disable_flag(steam)?;
        state.flag_ours = false;
    }
    state.live = Some(on);
    Ok(())
}

/// WebSocket URL of Steam's own UI page (`SharedJSContext`), if the port is open.
fn target_url() -> Result<String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(TIMEOUT))
        .build()
        .into();
    let list: Value = agent
        .get(format!("http://127.0.0.1:{PORT}/json"))
        .call()
        .map_err(|e| anyhow!("Steam's live-update port is closed ({e})"))?
        .body_mut()
        .read_json()?;
    list.as_array()
        .into_iter()
        .flatten()
        .find(|t| t["title"].as_str() == Some("SharedJSContext"))
        .and_then(|t| t["webSocketDebuggerUrl"].as_str())
        .map(str::to_owned)
        .ok_or_else(|| anyhow!("Steam's UI page was not found on the live-update port"))
}

/// Is live update available right now?
pub fn available() -> bool {
    target_url().is_ok()
}

/// Set (or clear, with `None`) the launch options of `app_id` in the running Steam client.
pub fn set_launch_options(app_id: &str, value: Option<&str>) -> Result<()> {
    let id: u32 = app_id.parse().context("app id")?;
    let url = target_url()?;
    let addr: SocketAddr = ([127, 0, 0, 1], PORT).into();
    let stream = TcpStream::connect_timeout(&addr, TIMEOUT)?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    let (mut ws, _) = tungstenite::client(url.as_str(), stream)
        .map_err(|e| anyhow!("connecting to Steam's UI: {e}"))?;
    // serde_json escapes the string, so the expression can't be broken out of
    let text = serde_json::to_string(value.unwrap_or(""))?;
    let expr = format!("SteamClient.Apps.SetAppLaunchOptions({id}, {text})");
    let req = json!({
        "id": 1,
        "method": "Runtime.evaluate",
        "params": { "expression": expr, "returnByValue": true }
    });
    ws.send(tungstenite::Message::text(req.to_string()))
        .map_err(|e| anyhow!("sending to Steam: {e}"))?;
    let start = Instant::now();
    while start.elapsed() < TIMEOUT * 2 {
        let msg = ws
            .read()
            .map_err(|e| anyhow!("Steam did not answer: {e}"))?;
        let tungstenite::Message::Text(t) = msg else {
            continue;
        };
        let v: Value = serde_json::from_str(t.as_str())?;
        if v["id"] != 1 {
            continue;
        }
        let _ = ws.close(None);
        if v.get("error").is_some() || v["result"].get("exceptionDetails").is_some() {
            bail!("Steam refused the change");
        }
        return Ok(());
    }
    bail!("Steam did not answer in time")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flag_file_roundtrip() {
        let d = std::env::temp_dir().join(format!("wp-live-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        let st = Steam { root: d.clone() };
        assert!(!flag_enabled(&st));
        enable_flag(&st).unwrap();
        assert!(flag_enabled(&st));
        disable_flag(&st).unwrap();
        disable_flag(&st).unwrap();
        assert!(!flag_enabled(&st));
        fs::remove_dir_all(d).ok();
    }

    #[test]
    fn choosing_only_touches_our_own_file() {
        let d = std::env::temp_dir().join(format!("wp-live-choose-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        let st = Steam { root: d.clone() };
        // yes, then no: our file comes and goes
        let mut s = SteamState::default();
        choose(&st, &mut s, true, false).unwrap();
        assert!(flag_enabled(&st) && s.flag_ours && s.live == Some(true));
        choose(&st, &mut s, false, false).unwrap();
        assert!(!flag_enabled(&st) && !s.flag_ours && s.live == Some(false));
        // another tool made it: it stays
        enable_flag(&st).unwrap();
        let mut s = SteamState::default();
        choose(&st, &mut s, true, false).unwrap();
        choose(&st, &mut s, false, false).unwrap();
        assert!(flag_enabled(&st));
        // made by a version that never asked: "no" removes it
        let mut s = SteamState::default();
        choose(&st, &mut s, false, true).unwrap();
        assert!(!flag_enabled(&st));
        fs::remove_dir_all(d).ok();
    }
}
