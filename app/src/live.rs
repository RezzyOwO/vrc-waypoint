//! Changes the Waypoint server pushes over a WebSocket (`GET /v1/live`), so a friend who enters a
//! hub shows up at once and not at the next sync.
//!
//! Only a shortcut: every sync still brings the whole picture, so without this connection (older
//! server, a network that blocks WebSockets) everything works as before, just slower.

use std::io::{ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use tungstenite::client::IntoClientRequest;
use tungstenite::protocol::WebSocketConfig;
use tungstenite::{Message, WebSocket};
use vrcwaypoint_shared::wire::{LiveMsg, PresenceState, RosterEntry, SyncResp};

use crate::vrcapi::USER_AGENT;

const TIMEOUT: Duration = Duration::from_secs(10);
/// How often the reader looks up from the socket: to ping, and to see that it should stop.
const TICK: Duration = Duration::from_secs(5);
/// Connections that are quiet for longer are cut on the way.
const PING_EVERY: Duration = Duration::from_secs(45);
/// Nothing at all for this long, not even an answer to a ping: the connection is dead.
const DEAD_AFTER: Duration = Duration::from_secs(110);
/// The server's messages are small.
const MAX_MESSAGE: usize = 256 * 1024;

trait Stream: Read + Write + Send {}
impl<T: Read + Write + Send> Stream for T {}

pub enum Event {
    /// Connected. What changed since the last sync was missed.
    Open,
    Msg(LiveMsg),
    /// Over, or never came up. How long it was open.
    Closed(Duration),
}

/// A running connection. Dropping it ends the connection within a few seconds.
pub struct Live {
    stop: Arc<AtomicBool>,
}

impl Drop for Live {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// Connect on a thread of its own. Events arrive as `wrap(event)`; the last one is `Closed`.
/// `base` has to come from [`crate::waypoint::check_server_url`].
pub fn start<T: Send + 'static>(
    base: String,
    token: String,
    tx: Sender<T>,
    wrap: impl Fn(Event) -> T + Send + 'static,
) -> Result<Live> {
    let stop = Arc::new(AtomicBool::new(false));
    let live = Live { stop: stop.clone() };
    std::thread::Builder::new()
        .name("waypoint-live".into())
        .spawn(move || {
            let mut opened = None;
            let r = connect(&base, &token).and_then(|mut ws| {
                opened = Some(Instant::now());
                let _ = tx.send(wrap(Event::Open));
                listen(&mut ws, &stop, |m| tx.send(wrap(Event::Msg(m))).is_ok())
            });
            if let Err(e) = r {
                crate::sys::log(&format!("live connection: {e:#}"));
            }
            let open = opened.map_or(Duration::ZERO, |t| t.elapsed());
            let _ = tx.send(wrap(Event::Closed(open)));
        })
        .context("starting the live connection")?;
    Ok(live)
}

fn connect(base: &str, token: &str) -> Result<WebSocket<Box<dyn Stream>>> {
    let (scheme, rest) = base
        .split_once("://")
        .ok_or_else(|| anyhow!("bad server address"))?;
    let tls = scheme == "https";
    let authority = rest.split('/').next().unwrap_or_default();
    let (host, port) = match authority.split_once(':') {
        Some((h, p)) => (h, p.parse()?),
        None => (authority, if tls { 443 } else { 80 }),
    };
    let mut last = anyhow!("{host} has no address");
    let mut tcp = None;
    for addr in (host, port).to_socket_addrs()? {
        match TcpStream::connect_timeout(&addr, TIMEOUT) {
            Ok(s) => {
                tcp = Some(s);
                break;
            }
            Err(e) => last = e.into(),
        }
    }
    let tcp = tcp.ok_or(last)?;
    tcp.set_read_timeout(Some(TIMEOUT))?;
    tcp.set_write_timeout(Some(TIMEOUT))?;
    let timeouts = tcp.try_clone()?;
    let stream: Box<dyn Stream> = if tls {
        let name = rustls::pki_types::ServerName::try_from(host.to_owned())?;
        let conn = rustls::ClientConnection::new(tls_config()?, name)?;
        Box::new(rustls::StreamOwned::new(conn, tcp))
    } else {
        Box::new(tcp)
    };
    let ws = if tls { "wss" } else { "ws" };
    let mut req = format!("{ws}://{rest}/v1/live").into_client_request()?;
    let h = req.headers_mut();
    h.insert("Authorization", format!("Bearer {token}").parse()?);
    h.insert("User-Agent", USER_AGENT.parse()?);
    let limits = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE));
    let (ws, _) = tungstenite::client::client_with_config(req, stream, Some(limits))
        .map_err(|e| anyhow!("{e}"))?;
    timeouts.set_read_timeout(Some(TICK))?;
    Ok(ws)
}

/// The same checks as for the app's other calls (ureq): Mozilla's root certificates.
fn tls_config() -> Result<Arc<rustls::ClientConfig>> {
    let roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

fn listen(
    ws: &mut WebSocket<Box<dyn Stream>>,
    stop: &AtomicBool,
    mut got: impl FnMut(LiveMsg) -> bool,
) -> Result<()> {
    let (mut heard, mut pinged) = (Instant::now(), Instant::now());
    loop {
        if stop.load(Ordering::SeqCst) {
            let _ = ws.close(None);
            let _ = ws.flush();
            return Ok(());
        }
        match ws.read() {
            Ok(m) => {
                heard = Instant::now();
                if let Message::Text(t) = m {
                    // a kind of message from a newer server is skipped
                    if let Ok(m) = serde_json::from_str(&t) {
                        if !got(m) {
                            return Ok(());
                        }
                    }
                }
            }
            Err(tungstenite::Error::Io(e))
                if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(tungstenite::Error::ConnectionClosed) => return Ok(()),
            Err(e) => return Err(e.into()),
        }
        if heard.elapsed() > DEAD_AFTER {
            return Err(anyhow!("no answer any more"));
        }
        if pinged.elapsed() > PING_EVERY {
            pinged = Instant::now();
            ws.send(Message::Ping(Vec::new().into()))?;
        }
    }
}

/// Put a pushed change into the latest sync answer. `true` if that changed something.
pub fn apply(resp: &mut SyncResp, msg: &LiveMsg) -> bool {
    match msg {
        LiveMsg::Counts { at, online, hubs } => {
            if *at < resp.counted_at {
                return false;
            }
            resp.counted_at = *at;
            let before = (resp.places.clone(), resp.global_online.clone());
            for (id, p) in &mut resp.places {
                let c = hubs.get(id).copied().unwrap_or_default();
                (p.here, p.instances) = (c.here, c.instances);
            }
            for n in resp.global_online.values_mut() {
                *n = *online;
            }
            before != (resp.places.clone(), resp.global_online.clone())
        }
        LiveMsg::Presence {
            hub_id,
            account_id,
            state,
        } => {
            if state_of(resp, hub_id, account_id) == *state {
                return false;
            }
            let list = resp.roster.entry(hub_id.clone()).or_default();
            list.retain(|e| &e.account_id != account_id);
            if let Some(state) = *state {
                list.push(RosterEntry {
                    account_id: account_id.clone(),
                    state,
                });
            }
            true
        }
        LiveMsg::Sync => false,
    }
}

/// What the latest sync answer says about one member of a hub (`None` = offline).
pub fn state_of(resp: &SyncResp, hub: &str, account: &str) -> Option<PresenceState> {
    let list = resp.roster.get(hub)?;
    let entry = list.iter().find(|e| e.account_id == account)?;
    Some(entry.state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn resp() -> SyncResp {
        serde_json::from_value(json!({
            "server_time": 100, "hubs": [], "removed": [], "poll_secs": 60, "counted_at": 100,
            "roster": {"h": [{"account_id": "a", "state": "in_game"}]},
            "global_online": {"g": 5},
            "places": {"g": {"number": 2, "here": 3, "instances": 2}}
        }))
        .unwrap()
    }

    fn msg(v: serde_json::Value) -> LiveMsg {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn presence_moves_adds_and_removes_people() {
        let mut r = resp();
        let to =
            |state| msg(json!({"type":"presence","hub_id":"h","account_id":"a","state":state}));
        assert!(!apply(&mut r, &to(json!("in_game"))), "nothing new");
        assert!(apply(&mut r, &to(json!("home"))));
        assert_eq!(state_of(&r, "h", "a"), Some(PresenceState::Home));
        assert_eq!(r.roster["h"].len(), 1);
        assert!(apply(&mut r, &to(json!(null))));
        assert_eq!(state_of(&r, "h", "a"), None);
        assert!(apply(&mut r, &to(json!("launcher"))));
    }

    #[test]
    fn the_newer_count_wins() {
        let mut r = resp();
        let counts = |at, here| {
            msg(json!({"type":"counts","at":at,"online":6,
                "hubs":{"g":{"here":here,"instances":1}}}))
        };
        assert!(!apply(&mut r, &counts(99, 9)), "older than the sync");
        assert!(apply(&mut r, &counts(101, 4)));
        assert_eq!((r.places["g"].here, r.places["g"].number), (4, 2));
        assert_eq!(r.global_online["g"], 6);
        // a hub that is not named is empty
        assert!(apply(
            &mut r,
            &msg(json!({"type":"counts","at":102,"online":6,"hubs":{}}))
        ));
        assert_eq!((r.places["g"].here, r.places["g"].instances), (0, 0));
    }

    /// Runs a small WebSocket server and checks the request, the messages and the end.
    #[test]
    fn listens_until_dropped() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            let mut token = String::new();
            #[allow(clippy::result_large_err)]
            let check = |r: &tungstenite::handshake::server::Request, answer| {
                assert_eq!(r.uri().path(), "/v1/live");
                token = r.headers()["Authorization"].to_str().unwrap().to_owned();
                Ok(answer)
            };
            let mut ws = tungstenite::accept_hdr(s, check).unwrap();
            ws.send(Message::text(r#"{"type":"from_the_future"}"#))
                .unwrap();
            ws.send(Message::text(r#"{"type":"sync"}"#)).unwrap();
            let end = ws.read().unwrap();
            (token, end.is_close())
        });
        let (tx, rx) = std::sync::mpsc::channel();
        let live = start(base, "secret".into(), tx, |e| e).unwrap();
        let next = || rx.recv_timeout(Duration::from_secs(20)).unwrap();
        assert!(matches!(next(), Event::Open));
        assert!(matches!(next(), Event::Msg(LiveMsg::Sync)));
        drop(live);
        assert!(matches!(next(), Event::Closed(_)));
        assert_eq!(server.join().unwrap(), ("Bearer secret".to_owned(), true));
    }

    #[test]
    fn a_server_that_is_not_there_only_ends_it() {
        let (tx, rx) = std::sync::mpsc::channel();
        let _live = start("http://127.0.0.1:9".into(), "t".into(), tx, |e| e).unwrap();
        let e = rx.recv_timeout(Duration::from_secs(20)).unwrap();
        assert!(matches!(e, Event::Closed(Duration::ZERO)));
    }
}
