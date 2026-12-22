//! Server status for the sidebar dot and the About page: the Waypoint server (public
//! `/v1/status`), VRChat's own `/health`, and the local Discord Rich Presence connection.
//! Nothing here sends anything about the user.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use dioxus::prelude::*;
use futures_channel::mpsc::UnboundedSender;
use vrcwaypoint::config::Config;
use vrcwaypoint::{vrcapi, waypoint};
use vrcwaypoint_shared::status::{Level, ServerStatus};

use crate::state::{AppStore, Msg};

/// One reading of the Waypoint server.
#[derive(Clone, PartialEq)]
pub struct Reading {
    pub status: ServerStatus,
    /// Round trip from this PC, milliseconds.
    pub rtt_ms: u32,
}

#[derive(Clone, PartialEq, Default)]
pub struct StatusState {
    /// `None` = not asked yet; `Err` = cannot reach the server.
    pub server: Option<Result<Reading, String>>,
    /// VRChat's API: `None` = not asked yet.
    pub vrchat: Option<bool>,
    /// The Discord app is running and accepted our presence.
    pub rpc: bool,
    /// Unix seconds of the last answer to a hub sync (0 = none yet).
    pub last_sync: i64,
}

/// What the sidebar dot shows.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Wait,
    Ok,
    Warn,
    Down,
}

impl Tone {
    pub fn attr(self) -> &'static str {
        match self {
            Tone::Wait => "wait",
            Tone::Ok => "ok",
            Tone::Warn => "warn",
            Tone::Down => "down",
        }
    }
}

impl StatusState {
    /// Tone and one line for the Waypoint server.
    pub fn server_line(&self) -> (Tone, String) {
        match &self.server {
            None => (Tone::Wait, "Checking".into()),
            Some(Err(_)) => (Tone::Down, "Offline".into()),
            Some(Ok(r)) => match r.status.level {
                Level::Maintenance => (Tone::Warn, "Maintenance".into()),
                Level::Slow => (Tone::Warn, "Slow".into()),
                Level::Ok => (Tone::Ok, "Online".into()),
            },
        }
    }

    /// The dot: the server decides, a VRChat outage only warns.
    pub fn tone(&self) -> Tone {
        let (t, _) = self.server_line();
        if t == Tone::Ok && self.vrchat == Some(false) {
            Tone::Warn
        } else {
            t
        }
    }

    /// Hover text of the dot.
    pub fn tip(&self) -> String {
        let (_, line) = self.server_line();
        let mut s = format!("Waypoint server: {}", line.to_lowercase());
        if let Some(Ok(r)) = &self.server {
            s.push_str(&format!(" · {} ms", r.rtt_ms));
        }
        if self.vrchat == Some(false) {
            s.push_str(" · VRChat API down");
        }
        s
    }
}

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// "just now", "3 min ago", "2 h ago".
pub fn ago(t: i64) -> String {
    if t <= 0 {
        return "never".into();
    }
    let d = (now() - t).max(0);
    match d {
        0..=44 => "just now".into(),
        45..=3599 => format!("{} min ago", (d + 30) / 60),
        3600..=86_399 => format!("{} h ago", d / 3600),
        _ => format!("{} d ago", d / 86_400),
    }
}

pub enum StatusMsg {
    Poll {
        server: Result<Reading, String>,
        vrchat: bool,
        rpc: bool,
    },
    Synced,
}

pub fn handle(store: AppStore, m: StatusMsg) {
    let mut sig = store.status;
    let mut cur = sig.peek().clone();
    match m {
        StatusMsg::Poll {
            server,
            vrchat,
            rpc,
        } => {
            cur.server = Some(server);
            cur.vrchat = Some(vrchat);
            cur.rpc = rpc;
        }
        StatusMsg::Synced => cur.last_sync = now(),
    }
    if *sig.peek() != cur {
        sig.set(cur);
    }
}

/// Ask every minute (every 20 s while the server is unreachable, so the dot recovers quickly).
pub fn start(tx: UnboundedSender<Msg>) {
    std::thread::Builder::new()
        .name("waypoint-status".into())
        .spawn(move || {
            let mut vrchat = (true, Instant::now() - Duration::from_secs(3600));
            loop {
                let url = Config::load().map(|c| c.server.url).unwrap_or_default();
                let server = waypoint::fetch_status(&url)
                    .map(|(status, rtt_ms)| Reading { status, rtt_ms })
                    .map_err(|e| format!("{e:#}"));
                // VRChat's API: every 3 minutes is plenty
                if vrchat.1.elapsed() >= Duration::from_secs(180) {
                    vrchat = (vrcapi::health(), Instant::now());
                }
                let rpc = crate::discord::CONNECTED.load(Ordering::Relaxed);
                let down = server.is_err();
                let msg = Msg::Status(StatusMsg::Poll {
                    server,
                    vrchat: vrchat.0,
                    rpc,
                });
                if tx.unbounded_send(msg).is_err() {
                    return;
                }
                std::thread::sleep(Duration::from_secs(if down { 20 } else { 60 }));
            }
        })
        .expect("spawn status thread");
}
