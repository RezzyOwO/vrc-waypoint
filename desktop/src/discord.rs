//! Discord Rich Presence over Discord's local IPC (no network, no extra crates).
//!
//! Discord listens on a named pipe `\\.\pipe\discord-ipc-N` (a unix socket on Linux, which is
//! only used for tests). We say "In VRChat" or "In the launcher" plus the active hub's name.
//! Nothing is sent anywhere but the local Discord client; if Discord is not running the worker
//! just retries every 30 s. The worker thread is started on first use.

use std::io::{Read, Write};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use vrcwaypoint::config::DiscordPrefs;

/// The Waypoint application in the Discord developer portal.
pub const CLIENT_ID: &str = "1584242984164003893";
/// Name of the large image in the portal's Rich Presence > Art Assets.
pub const LARGE_IMAGE: &str = "logo";

const OP_HANDSHAKE: u32 = 0;
const OP_FRAME: u32 = 1;
const RETRY: Duration = Duration::from_secs(30);

/// Where the user is, from Discord's point of view.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Launcher,
    InGame,
    Home,
}

impl Kind {
    pub fn details(self) -> &'static str {
        match self {
            Kind::Launcher => "In the launcher",
            Kind::InGame => "In VRChat",
            Kind::Home => "At home",
        }
    }
    /// Art asset key and hover text of the small badge.
    fn badge(self) -> (&'static str, &'static str) {
        match self {
            Kind::Launcher => ("status_launcher", "In the launcher"),
            Kind::InGame => ("status_game", "In VRChat"),
            Kind::Home => ("status_home", "At home"),
        }
    }
}

/// What the profile shows.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Activity {
    /// What I am doing; `None` when the user keeps that private.
    pub kind: Option<Kind>,
    /// "Hub: name", when the user allows it.
    pub state: Option<String>,
    /// (people of the hub in the home instance, hub members); Discord shows "(2 of 5)".
    pub party: Option<(u32, u32)>,
    pub button: bool,
    /// Unix seconds when this started (Discord shows "elapsed"), when the user allows it.
    pub start: Option<u64>,
}

/// Where the "Get VRC Waypoint" button points. Empty until there is a website: no button then.
pub const DOWNLOAD_URL: &str = "";

/// The presence for the current app state, without what the user hides. The start time is when
/// the shown kind last changed.
pub fn presence(
    prefs: &DiscordPrefs,
    kind: Kind,
    hub: Option<String>,
    party: Option<(u32, u32)>,
) -> Activity {
    use std::sync::Mutex;
    static SINCE: Mutex<Option<(Option<Kind>, u64)>> = Mutex::new(None);
    // hidden: the clock must not restart either, that would tell when VRChat was started
    let shown = prefs.show_activity.then_some(kind);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let mut g = SINCE.lock().unwrap_or_else(|e| e.into_inner());
    let start = match *g {
        Some((k, t)) if k == shown => t,
        _ => {
            *g = Some((shown, now));
            now
        }
    };
    build(prefs, kind, hub, party, start)
}

/// Apply the user's choices. The people count only exists in the hub, so it would give away a
/// hidden activity, and Discord shows it behind the hub's name: it needs both.
pub fn build(
    prefs: &DiscordPrefs,
    kind: Kind,
    hub: Option<String>,
    party: Option<(u32, u32)>,
    start: u64,
) -> Activity {
    let state = hub
        .filter(|h| prefs.show_hub && !h.trim().is_empty())
        .map(|h| clip(&format!("Hub: {h}")));
    let count_ok =
        prefs.show_people && prefs.show_activity && state.is_some() && kind == Kind::Home;
    Activity {
        kind: prefs.show_activity.then_some(kind),
        state,
        party: party.filter(|(n, max)| count_ok && *n >= 1 && max >= n),
        button: prefs.show_button && !DOWNLOAD_URL.is_empty(),
        start: prefs.show_time.then_some(start),
    }
}

/// The Discord app accepted our connection (shown in About > Status).
pub static CONNECTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

static TX: OnceLock<Sender<Option<Activity>>> = OnceLock::new();

/// Set (or with `None` clear) the presence. Cheap; call it whenever the wanted value may have changed.
pub fn set(activity: Option<Activity>) {
    let tx = TX.get_or_init(|| {
        let (tx, rx) = channel();
        let _ = std::thread::Builder::new()
            .name("discord-presence".into())
            .spawn(move || worker(rx));
        tx
    });
    let _ = tx.send(activity);
}

trait Pipe: Read + Write {}
impl<T: Read + Write> Pipe for T {}

fn worker(rx: std::sync::mpsc::Receiver<Option<Activity>>) {
    let mut want: Option<Activity> = None;
    let mut sent: Option<Option<Activity>> = None; // what Discord currently shows
    let mut conn: Option<Box<dyn Pipe>> = None;
    let mut last_try: Option<Instant> = None;
    let mut nonce = 0u64;
    loop {
        // wait for a change, or wake up to retry a missing connection
        let timeout = if want.is_some() && conn.is_none() {
            RETRY
        } else {
            Duration::from_secs(3600)
        };
        match rx.recv_timeout(timeout) {
            Ok(a) => want = a,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        while let Ok(a) = rx.try_recv() {
            want = a;
        }
        if sent.as_ref() == Some(&want) && conn.is_some() {
            continue;
        }
        if conn.is_none() {
            if want.is_none() || last_try.is_some_and(|t| t.elapsed() < Duration::from_secs(5)) {
                continue;
            }
            last_try = Some(Instant::now());
            conn = connect();
            sent = None;
            CONNECTED.store(conn.is_some(), std::sync::atomic::Ordering::Relaxed);
        }
        if let Some(c) = conn.as_mut() {
            nonce += 1;
            if set_activity(c.as_mut(), want.as_ref(), nonce).is_ok() {
                sent = Some(want.clone());
            } else {
                conn = None;
                CONNECTED.store(false, std::sync::atomic::Ordering::Relaxed);
            }
        }
    }
}

fn connect() -> Option<Box<dyn Pipe>> {
    for n in 0..10 {
        if let Some(mut p) = open(n) {
            let hello = json!({ "v": 1, "client_id": CLIENT_ID }).to_string();
            if write_frame(&mut p, OP_HANDSHAKE, &hello).is_ok() && read_frame(&mut p).is_ok() {
                return Some(Box::new(p));
            }
        }
    }
    None
}

#[cfg(windows)]
fn open(n: u32) -> Option<std::fs::File> {
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(format!(r"\\.\pipe\discord-ipc-{n}"))
        .ok()
}

#[cfg(unix)]
fn open(n: u32) -> Option<std::os::unix::net::UnixStream> {
    let dir = std::env::var_os("VRCWAYPOINT_DISCORD_IPC")
        .or_else(|| std::env::var_os("XDG_RUNTIME_DIR"))?;
    let s = std::os::unix::net::UnixStream::connect(
        std::path::Path::new(&dir).join(format!("discord-ipc-{n}")),
    )
    .ok()?;
    let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
    Some(s)
}

fn set_activity(p: &mut dyn Pipe, a: Option<&Activity>, nonce: u64) -> std::io::Result<()> {
    let body = payload(a, std::process::id(), nonce);
    write_frame(p, OP_FRAME, &body)?;
    read_frame(p).map(|_| ())
}

fn payload(a: Option<&Activity>, pid: u32, nonce: u64) -> String {
    let activity = a.map_or(Value::Null, |a| {
        let mut v = json!({
            "assets": { "large_image": LARGE_IMAGE, "large_text": "VRC Waypoint" },
        });
        if let Some(k) = a.kind {
            let (badge, badge_text) = k.badge();
            v["details"] = json!(k.details());
            v["assets"]["small_image"] = json!(badge);
            v["assets"]["small_text"] = json!(badge_text);
        }
        if let Some(t) = a.start {
            v["timestamps"] = json!({ "start": t });
        }
        if let Some(s) = &a.state {
            v["state"] = json!(s);
        }
        if let Some((n, max)) = a.party {
            v["party"] = json!({ "id": "waypoint-hub", "size": [n, max] });
        }
        if a.button {
            v["buttons"] = json!([{ "label": "Get VRC Waypoint", "url": DOWNLOAD_URL }]);
        }
        v
    });
    json!({
        "cmd": "SET_ACTIVITY",
        "args": { "pid": pid, "activity": activity },
        "nonce": nonce.to_string(),
    })
    .to_string()
}

fn write_frame(p: &mut dyn Write, op: u32, body: &str) -> std::io::Result<()> {
    let mut buf = Vec::with_capacity(8 + body.len());
    buf.extend_from_slice(&op.to_le_bytes());
    buf.extend_from_slice(&(body.len() as u32).to_le_bytes());
    buf.extend_from_slice(body.as_bytes());
    p.write_all(&buf)?;
    p.flush()
}

fn read_frame(p: &mut dyn Read) -> std::io::Result<(u32, Vec<u8>)> {
    let mut head = [0u8; 8];
    p.read_exact(&mut head)?;
    let op = u32::from_le_bytes(head[..4].try_into().unwrap());
    let len = u32::from_le_bytes(head[4..].try_into().unwrap()) as usize;
    if len > 64 * 1024 {
        return Err(std::io::Error::other("frame too large"));
    }
    let mut body = vec![0u8; len];
    p.read_exact(&mut body)?;
    Ok((op, body))
}

/// Cut text to Discord's 128-byte field limit on a character boundary.
pub fn clip(s: &str) -> String {
    let s = s.trim();
    if s.len() <= 128 {
        return s.to_owned();
    }
    let mut end = 125;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &s[..end])
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    #[test]
    fn clip_keeps_char_boundaries() {
        assert_eq!(clip("  hi "), "hi");
        let long = "é".repeat(100);
        let c = clip(&long);
        assert!(c.len() <= 128 && c.ends_with("..."));
    }

    fn shown(prefs: &DiscordPrefs) -> Value {
        let a = build(prefs, Kind::Home, Some("Den".into()), Some((2, 5)), 7);
        let v: Value = serde_json::from_str(&payload(Some(&a), 1, 1)).unwrap();
        v["args"]["activity"].clone()
    }

    #[test]
    fn everything_shows_by_default() {
        let v = shown(&DiscordPrefs::default());
        assert_eq!(v["details"], "At home");
        assert_eq!(v["state"], "Hub: Den");
        assert_eq!(v["party"]["size"], json!([2, 5]));
        assert_eq!(v["timestamps"]["start"], 7);
    }

    #[test]
    fn each_detail_can_be_hidden_alone() {
        let all = DiscordPrefs::default;
        let v = shown(&DiscordPrefs {
            show_people: false,
            ..all()
        });
        assert!(v.get("party").is_none() && v["state"] == "Hub: Den");
        let v = shown(&DiscordPrefs {
            show_time: false,
            ..all()
        });
        assert!(v.get("timestamps").is_none() && v["details"] == "At home");
        // no hub name: no count either
        let v = shown(&DiscordPrefs {
            show_hub: false,
            ..all()
        });
        assert!(v.get("state").is_none() && v.get("party").is_none());
        assert_eq!(v["details"], "At home");
        // hidden activity: neither the badge nor the count may give it away
        let v = shown(&DiscordPrefs {
            show_activity: false,
            ..all()
        });
        assert!(v.get("details").is_none() && v.get("party").is_none());
        assert!(v["assets"].get("small_image").is_none());
        assert_eq!(v["state"], "Hub: Den");
    }

    #[test]
    fn talks_to_a_fake_discord() {
        let dir = std::env::temp_dir().join(format!("wp-discord-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let l = UnixListener::bind(dir.join("discord-ipc-0")).unwrap();
        std::env::set_var("VRCWAYPOINT_DISCORD_IPC", &dir);
        let srv = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let (op, b) = read_frame(&mut s).unwrap();
            assert_eq!(op, OP_HANDSHAKE);
            assert!(String::from_utf8(b).unwrap().contains(CLIENT_ID));
            write_frame(&mut s, OP_FRAME, r#"{"evt":"READY"}"#).unwrap();
            let (op, b) = read_frame(&mut s).unwrap();
            assert_eq!(op, OP_FRAME);
            write_frame(&mut s, OP_FRAME, "{}").unwrap();
            String::from_utf8(b).unwrap()
        });
        set(Some(Activity {
            kind: Some(Kind::Home),
            party: Some((2, 5)),
            button: false,
            state: Some("Hub: Test".into()),
            start: Some(1),
        }));
        let body = srv.join().unwrap();
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["cmd"], "SET_ACTIVITY");
        assert_eq!(v["args"]["activity"]["details"], "At home");
        assert_eq!(v["args"]["activity"]["party"]["size"][1], 5);
        assert_eq!(
            v["args"]["activity"]["assets"]["small_image"],
            "status_home"
        );
        assert_eq!(v["args"]["activity"]["state"], "Hub: Test");
        assert_eq!(v["args"]["activity"]["assets"]["large_image"], LARGE_IMAGE);
        let _ = std::fs::remove_dir_all(dir);
    }
}
