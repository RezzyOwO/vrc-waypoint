//! App state (signals) and actions. Anything slow (network, launching, file
//! scans) runs on a worker thread; the UI thread only updates signals.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use dioxus::prelude::*;
use futures_channel::mpsc::UnboundedSender;

use vrcwaypoint::config::{BootPrefs, Config, Homeworld};
use vrcwaypoint::instance::{
    Access, GroupAccess, GroupId, Instance, InstanceName, Region, UserId, WorldId,
};
use vrcwaypoint::launch::{self, BootOptions, Locations, Via};
use vrcwaypoint::steam::{self, Steam};
use vrcwaypoint::steam_live;
use vrcwaypoint::sys;
use vrcwaypoint::vrcapi::{self, UserInfo, WorldInfo};
use vrcwaypoint::waypoint::GlobalHub;
use vrcwaypoint_shared::rules::MAX_INSTANCES;

use crate::starter;

/// Ask the monitor thread to refresh player counts at its next tick.
pub static REFRESH_COUNTS: AtomicBool = AtomicBool::new(true);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Page {
    Home,
    Hubs,
    Settings,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SettingsTab {
    Launch,
    Appearance,
    Privacy,
    Account,
    /// Developers only.
    Admin,
    About,
}

#[derive(Clone, PartialEq, Eq)]
pub enum Editor {
    New,
    Edit(String),
    /// a global hub (server id), developers only
    EditGlobal(String),
    Import,
}

/// The logged-in VRChat user.
pub type User = UserInfo;

/// What the monitor knows about other VRChat users.
#[derive(Clone, PartialEq, Default)]
pub struct People {
    /// friends (online ones up to date, offline ones as last seen)
    pub friends: HashMap<String, UserInfo>,
    /// crew members who aren't friends
    pub others: HashMap<String, UserInfo>,
    /// ids of members who have the Waypoint launcher open (not necessarily VRChat),
    /// from the Waypoint server. Kept across monitor rounds (see `Msg::People` handling).
    pub launcher: HashSet<String>,
    /// members the server says have VRChat running
    pub in_game: HashSet<String>,
    /// (server hub id, member id) pairs: in that hub's home instance
    pub home: HashSet<(String, String)>,
    pub known: bool,
    /// still the copy saved by the last run (no live answer yet)
    pub cached: bool,
}

impl People {
    pub fn get(&self, id: &str) -> Option<&UserInfo> {
        self.friends.get(id).or_else(|| self.others.get(id))
    }
}

#[derive(Clone, Copy, PartialEq, Default)]
pub struct Procs {
    pub vrchat: bool,
    pub steam: bool,
}

#[derive(Clone, PartialEq, Default)]
pub struct Counts {
    /// people per homeworld id
    pub per: HashMap<String, u32>,
    pub total: u32,
    /// instances with at least one person
    pub instances: u32,
    pub known: bool,
}

/// What happened in a hub's home instance.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FeedKind {
    Joined,
    Left,
    /// the instance was empty and has people again
    Reopened,
}

/// One line of the Home activity feed. Kept for this run only.
#[derive(Clone, PartialEq, Debug)]
pub struct FeedEvent {
    /// local hub id
    pub hub: String,
    pub kind: FeedKind,
    /// member name (empty for `Reopened`)
    pub who: String,
    /// seconds since 1970
    pub at: i64,
}

impl FeedEvent {
    pub fn text(&self) -> String {
        match self.kind {
            FeedKind::Joined => format!("{} joined", self.who),
            FeedKind::Left => format!("{} left", self.who),
            FeedKind::Reopened => "Instance reopened".to_string(),
        }
    }
}

pub const FEED_MAX: usize = 40;

pub fn now_epoch() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

impl AppStore {
    /// Add events (newest first), keeping the latest `FEED_MAX`.
    pub fn push_feed(self, events: Vec<FeedEvent>) {
        if events.is_empty() {
            return;
        }
        let mut feed = self.feed;
        let mut f = feed.write();
        for e in events {
            f.insert(0, e);
        }
        f.truncate(FEED_MAX);
    }
}

#[derive(Clone, PartialEq)]
pub struct Toast {
    pub msg: String,
    pub err: bool,
    pub id: u64,
    /// how long it stays, in ms (the progress line runs this long)
    pub ms: u64,
    /// fading out
    pub leaving: bool,
    /// second line: what to do next
    pub hint: Option<String>,
    /// button on the toast (Undo)
    pub action: Option<ToastAction>,
}

/// What the button on a toast does.
#[derive(Clone, PartialEq)]
pub enum ToastAction {
    /// Put a deleted or left hub back (at its old place in the list).
    RestoreHub(Box<vrcwaypoint::config::Homeworld>, usize),
}

impl ToastAction {
    pub fn label(&self) -> &'static str {
        "Undo"
    }
}

/// Split an error into a short line and what to do about it. Errors are plain sentences from
/// the core crate or the Waypoint server; a few well-known cases get a next step.
pub fn explain(msg: &str) -> (String, Option<String>) {
    let l = msg.to_lowercase();
    let has = |w: &[&str]| w.iter().any(|x| l.contains(x));
    let hint = if has(&[
        "cannot reach",
        "can't reach",
        "could not reach",
        "timed out",
        "timeout",
        "dns",
        "connection",
        "network",
        "offline",
    ]) {
        "Check your internet connection, then try again."
    } else if has(&["429", "too many", "rate limit", "rate-limit"]) {
        "VRChat or the server asked us to slow down. Wait a minute and try again."
    } else if has(&[
        "401",
        "unauthorized",
        "not logged in",
        "session expired",
        "log in again",
        "login",
    ]) {
        "Your session ran out. Log in again under Settings, Account."
    } else if has(&[
        "403",
        "forbidden",
        "only the owner",
        "not allowed",
        "permission",
    ]) {
        "Ask the hub's owner or an admin to do this."
    } else if has(&["steam"])
        && has(&[
            "not found",
            "couldn't find",
            "could not find",
            "not running",
            "closed",
        ])
    {
        "Open Steam, then try again. Waypoint never closes Steam for you."
    } else if has(&["clipboard"]) {
        "Another app may be holding the clipboard. Try again in a moment."
    } else if has(&["disk", "access is denied", "permission denied", "read-only"]) {
        "Windows blocked the file. Close other programs using it, then try again."
    } else {
        ""
    };
    (msg.to_owned(), (!hint.is_empty()).then(|| hint.to_owned()))
}

/// Progress of the start-up session check. The app needs a VRChat login to be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Gate {
    Checking,
    Login,
    /// A saved session exists but VRChat couldn't be reached.
    Offline(String),
}

#[derive(Clone, Copy)]
pub struct AppStore {
    pub cfg: Signal<Config>,
    pub user: Signal<Option<User>>,
    pub procs: Signal<Procs>,
    pub counts: Signal<Counts>,
    /// hub activity, newest first
    pub feed: Signal<Vec<FeedEvent>>,
    /// label of the running action
    pub busy: Signal<Option<&'static str>>,
    pub toast: Signal<Option<Toast>>,
    pub page: Signal<Page>,
    pub login_open: Signal<bool>,
    /// What the login gate shows while nobody is logged in.
    pub gate: Signal<Gate>,
    pub editor: Signal<Option<Editor>>,
    pub confirm_delete: Signal<Option<String>>,
    pub steam_msg: Signal<Option<(String, bool)>>,
    pub people: Signal<People>,
    pub worlds: Signal<HashMap<String, WorldInfo>>,
    /// hub id whose invite dialog is open
    pub invite: Signal<Option<String>>,
    /// Home shows a global hub
    pub global: Signal<bool>,
    /// which one (server id); none picked: the main one, else the first
    pub global_id: Signal<Option<String>>,
    /// global hub (server id) a developer wants to delete: asks first
    pub confirm_delete_global: Signal<Option<String>>,
    /// Hub shown on Home when it is not the active one (switched to, not yet made active).
    pub view: Signal<Option<String>>,
    pub members_open: Signal<bool>,
    /// the Ctrl+K command palette is open
    pub palette: Signal<bool>,
    pub settings_tab: Signal<SettingsTab>,
    /// Page to return to from Settings (the app sidebar is hidden there).
    pub back_page: Signal<Page>,
    /// window width in CSS pixels (drives the responsive layout)
    pub width: Signal<f64>,
    pub update: Signal<crate::updater::UpdateState>,
    /// mouse is over the toast: its timer waits
    pub toast_hold: Signal<bool>,
    /// Steam write waiting for Steam to close (true = write, false = restore)
    pub steam_pending: Signal<Option<bool>>,
    /// a question about changing the Play button while Steam is open (at most once per run)
    pub steam_ask: Signal<Option<SteamAsk>>,
    /// the member somebody wants to remove: asks first
    pub confirm_kick: Signal<Option<KickAsk>>,
    /// code of an invite link opened in the browser, waiting for the Join dialog
    pub join_code: Signal<Option<String>>,
    /// the startup-parameters dialog is open
    pub params_open: Signal<bool>,
    /// the Waypoint server connection
    pub wp: Signal<crate::online::WpState>,
    /// everything the main screen shows is loaded (the loading screen is gone)
    pub booted: Signal<bool>,
    /// the loading screen is fading out
    pub boot_out: Signal<bool>,
    /// server, VRChat API and Discord status (sidebar dot, About)
    pub status: Signal<crate::status::StatusState>,
    /// VRChat crashed in a hub's instance: offer the way back
    pub crash: Signal<Option<CrashAsk>>,
}

/// Messages from the monitor thread.
pub enum Msg {
    Procs(Procs),
    Counts(Counts),
    People(People),
    Me(UserInfo),
    World(WorldInfo),
    Wp(crate::online::WpMsg),
    Status(crate::status::StatusMsg),
    /// VRChat ended without a normal quit; the instance it was in (from its log)
    Crashed(String),
}

/// The "VRChat closed unexpectedly" prompt.
#[derive(Clone, PartialEq)]
pub struct CrashAsk {
    pub label: String,
    pub location: String,
}

/// Run blocking work on a fresh thread and await the result.
pub async fn bg<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = futures_channel::oneshot::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx.await.expect("worker thread ended without a result")
}

pub fn err_str(e: impl std::fmt::Display) -> String {
    format!("{e:#}")
}

/// Hubs (ids of `homeworlds`) whose player count is likely out of date, and when to ask.
static CHECK_COUNTS: std::sync::Mutex<BTreeMap<String, Instant>> =
    std::sync::Mutex::new(BTreeMap::new());
/// VRChat needs a moment until its count knows about somebody new.
const COUNT_AFTER: Duration = Duration::from_secs(4);
/// At least this long between two such checks, however busy the hubs are.
const COUNT_GAP: Duration = Duration::from_secs(15);

/// Somebody came to or left this hub: ask VRChat for its player count soon, not at the next round.
pub fn check_count(hub: &str) {
    let mut list = CHECK_COUNTS.lock().unwrap_or_else(|e| e.into_inner());
    list.entry(hub.to_owned())
        .or_insert_with(|| Instant::now() + COUNT_AFTER);
}

/// Take the hubs whose time has come.
fn counts_due() -> HashSet<String> {
    let mut list = CHECK_COUNTS.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    let due = list.iter().filter(|(_, t)| **t <= now);
    let due: HashSet<String> = due.map(|(id, _)| id.clone()).collect();
    list.retain(|id, _| !due.contains(id));
    due
}

// ---------- monitor thread ----------

/// Every 3 s: is VRChat / Steam running. Every 60 s (or on request) while logged
/// in: player counts of the saved homeworlds via the VRChat API.
pub fn start_monitor(tx: UnboundedSender<Msg>) {
    std::thread::Builder::new()
        .name("monitor".into())
        .spawn(move || {
            let mut last_counts: Option<Instant> = None;
            let mut last_check: Option<Instant> = None;
            let mut counts = Counts::default();
            let mut net = NetState::default();
            let mut vrchat_was_up = false;
            loop {
                let r = sys::running(&[sys::VRCHAT_EXE, sys::STEAM_EXE]);
                if vrchat_was_up && !r[0] {
                    // gone: a normal quit logs it, a crash does not
                    if let Some(loc) = vrcwaypoint::crash::last_session()
                        .and_then(|s| s.crashed_in().map(str::to_owned))
                    {
                        if tx.unbounded_send(Msg::Crashed(loc)).is_err() {
                            return;
                        }
                    }
                }
                vrchat_was_up = r[0];
                if tx
                    .unbounded_send(Msg::Procs(Procs {
                        vrchat: r[0],
                        steam: r[1],
                    }))
                    .is_err()
                {
                    return;
                }
                // VRChat asks tools not to call on a fixed clock: 60 to 74 seconds, a new value each time
                let gap = 60
                    + u64::from(
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map_or(0, |d| d.subsec_nanos())
                            % 15,
                    );
                let due = last_counts.is_none_or(|t| t.elapsed() >= Duration::from_secs(gap));
                if REFRESH_COUNTS.swap(false, Ordering::SeqCst) || due {
                    last_counts = Some(Instant::now());
                    last_check = last_counts;
                    counts_due();
                    if let Some(c) = fetch_counts(None) {
                        counts = c.clone();
                        if tx.unbounded_send(Msg::Counts(c)).is_err() {
                            return;
                        }
                    }
                    if net.refresh(&tx).is_err() {
                        return;
                    }
                } else if counts.known && last_check.is_none_or(|t| t.elapsed() >= COUNT_GAP) {
                    let due = counts_due();
                    if !due.is_empty() {
                        last_check = Some(Instant::now());
                        if let Some(c) = fetch_counts(Some((&due, &counts))) {
                            counts = c.clone();
                            if tx.unbounded_send(Msg::Counts(c)).is_err() {
                                return;
                            }
                        }
                    }
                }
                std::thread::sleep(Duration::from_secs(3));
            }
        })
        .expect("spawn monitor thread");
}

/// The global hubs (set from the Waypoint sync, read by the monitor): the world and the player
/// count of the instance people go to now are fetched like a hub's.
pub static GLOBALS: std::sync::Mutex<Vec<GlobalHub>> = std::sync::Mutex::new(Vec::new());

fn global_hubs() -> Vec<GlobalHub> {
    GLOBALS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Where the count of a global hub's instance is kept in [`Counts::per`].
pub fn global_key(id: &str) -> String {
    format!("global:{id}")
}

/// Which instance of a global hub `location` (from VRChat) is, if it is one. `base`: its place.
pub fn global_number(location: &str, base: &str) -> Option<u32> {
    if !location.starts_with("wrld_") {
        return None;
    }
    let base = Instance::parse_location(base).ok()?;
    if !location.starts_with(base.world.as_str()) {
        return None;
    }
    (1..=MAX_INSTANCES).find(|n| is_home(location, &base.numbered(*n)))
}

/// Friends / members / worlds, kept between monitor rounds.
#[derive(Default)]
struct NetState {
    /// everyone ever seen, as last seen
    seen: HashMap<String, UserInfo>,
    offline_at: Option<Instant>,
    others_at: Option<Instant>,
    others: HashMap<String, UserInfo>,
    /// everyone in the hubs at the last look, to notice somebody new
    members: HashSet<String>,
    worlds_done: HashSet<String>,
    /// ids that the latest online-friends call returned (reset each round)
    online_now: HashSet<String>,
}

impl NetState {
    /// One round. `Err` only when the UI is gone.
    fn refresh(&mut self, tx: &UnboundedSender<Msg>) -> Result<(), ()> {
        let send = |m| tx.unbounded_send(m).map_err(|_| ());
        let Ok(cfg) = Config::load() else {
            return Ok(());
        };
        let Ok(mut c) = vrcapi::Client::from_store() else {
            return Ok(());
        };
        let Ok(me) = c.current_user() else {
            return Ok(());
        };
        // worlds of the crews, once per run, first: the Home picture is what people wait for
        let locs: Vec<String> = cfg
            .homeworlds
            .iter()
            .flat_map(|h| [Some(h.location.clone()), h.pending_location.clone()])
            .flatten()
            .chain(global_hubs().into_iter().map(|g| g.location))
            .collect();
        for loc in &locs {
            let Ok(inst) = Instance::parse_location(loc) else {
                continue;
            };
            let w = inst.world.to_string();
            if !self.worlds_done.contains(&w) {
                if let Ok(info) = c.world(&inst.world) {
                    self.worlds_done.insert(w);
                    send(Msg::World(info))?;
                }
            }
        }

        let me = c.with_profile_pictures(me);
        crate::online::confirm_location(&me.id, &me.info.location);
        send(Msg::Me(me.info.clone()))?;

        // Friends. The online list comes first and is shown at once; the (long, one page per
        // 1.5 s) offline list and the crew members who aren't friends follow and re-send.
        let t0 = Instant::now();
        self.online_now.clear();
        let old = |t: Option<Instant>, s| t.is_none_or(|t| t.elapsed() >= Duration::from_secs(s));
        let Ok(online) = c.friends(false) else {
            return Ok(());
        };
        for u in online {
            self.seen.insert(u.id.clone(), u.clone());
            self.online_now.insert(u.id.clone());
        }
        eprintln!(
            "[timing] online friends ready after {} ms",
            t0.elapsed().as_millis()
        );
        self.send_people(tx)?;

        if old(self.offline_at, 600) {
            if let Ok(list) = c.friends(true) {
                self.offline_at = Some(Instant::now());
                for u in list {
                    // an online entry is newer than the offline list
                    if !self.online_now.contains(&u.id) {
                        self.seen.insert(u.id.clone(), u);
                    }
                }
                eprintln!(
                    "[timing] offline friends ready after {} ms",
                    t0.elapsed().as_millis()
                );
                self.send_people(tx)?;
            }
        }

        // crew members who aren't friends (and the crew owners): every 5 min, max 15, and right
        // away when somebody new is in a hub, so they don't stand there without a picture
        let members: HashSet<String> = (cfg.homeworlds.iter())
            .flat_map(|h| h.members.iter().map(|m| m.id.clone()))
            .collect();
        let somebody_new =
            (members.difference(&self.members)).any(|id| !self.seen.contains_key(id));
        self.members = members;
        if somebody_new || old(self.others_at, 300) {
            self.others_at = Some(Instant::now());
            let mut ids: Vec<UserId> = Vec::new();
            for hw in &cfg.homeworlds {
                let owner = Instance::parse_location(&hw.location)
                    .ok()
                    .and_then(|i| owner_of(&i.access).cloned());
                for id in hw
                    .members
                    .iter()
                    .filter_map(|m| UserId::parse(&m.id).ok())
                    .chain(owner)
                {
                    if id.as_str() != me.id
                        && !self.seen.contains_key(id.as_str())
                        && !ids.contains(&id)
                    {
                        ids.push(id);
                    }
                }
            }
            let mut fresh: HashMap<String, UserInfo> = HashMap::new();
            for (n, id) in ids.into_iter().take(15).enumerate() {
                if let Ok(u) = c.user(&id) {
                    fresh.insert(u.id.clone(), u);
                }
                // show each batch of three as it arrives instead of waiting for all
                if n % 3 == 2 && !fresh.is_empty() {
                    self.others = fresh.clone();
                    self.send_people(tx)?;
                }
            }
            self.others = fresh;
            eprintln!(
                "[timing] crew members ready after {} ms",
                t0.elapsed().as_millis()
            );
        }
        self.send_people(tx)
    }

    /// Send what we know now: online friends current, everyone else as last seen.
    fn send_people(&self, tx: &UnboundedSender<Msg>) -> Result<(), ()> {
        let friends: HashMap<String, UserInfo> = self
            .seen
            .iter()
            .map(|(k, u)| {
                let mut u = u.clone();
                if !self.online_now.contains(k) {
                    u.location = "offline".into();
                    u.state = "offline".into();
                }
                (k.clone(), u)
            })
            .collect();
        crate::images::prefetch(
            friends
                .values()
                .filter(|u| self.online_now.contains(&u.id))
                .chain(self.others.values())
                .filter_map(UserInfo::picture)
                .collect(),
        );
        tx.unbounded_send(Msg::People(People {
            friends,
            others: self.others.clone(),
            launcher: HashSet::new(),
            in_game: HashSet::new(),
            home: HashSet::new(),
            known: true,
            cached: false,
        }))
        .map_err(|_| ())
    }
}

/// The number of players in VRChat's answer about an instance (404: nobody has opened it).
fn people_in((status, body): (u16, serde_json::Value)) -> u32 {
    if status == 404 {
        return 0;
    }
    let n = body.get("n_users").or_else(|| body.get("userCount"));
    n.and_then(|v| v.as_u64())
        .map_or(0, |v| v.min(10_000) as u32)
}

/// Player counts from VRChat. `only`: ask just for these hubs and keep the other numbers.
fn fetch_counts(only: Option<(&HashSet<String>, &Counts)>) -> Option<Counts> {
    let cfg = Config::load().ok()?;
    let globals = global_hubs();
    if cfg.homeworlds.is_empty() && globals.is_empty() {
        return Some(Counts {
            known: true,
            ..Default::default()
        });
    }
    let mut client = vrcapi::Client::from_store().ok()?;
    let mut by_loc: HashMap<String, u32> = HashMap::new();
    let mut counts = Counts {
        known: true,
        ..Default::default()
    };
    let keyed: Vec<(String, String)> = cfg
        .homeworlds
        .iter()
        .map(|h| (h.id.clone(), h.location.clone()))
        .chain(
            globals
                .iter()
                .filter_map(|g| Some((global_key(&g.id), g.instance()?.location()))),
        )
        .collect();
    for (key, location) in &keyed {
        let Ok(inst) = Instance::parse_location(location) else {
            continue;
        };
        let loc = inst.location();
        let n = match by_loc.get(&loc) {
            Some(n) => *n,
            None => {
                let kept = only
                    .filter(|(hubs, _)| !hubs.contains(key))
                    .and_then(|(_, old)| old.per.get(key).copied());
                let n = match kept {
                    Some(n) => n,
                    // logged out / rate limited: stop, keep the old numbers
                    None => people_in(client.instance_info(&inst).ok()?),
                };
                by_loc.insert(loc, n);
                counts.total += n;
                if n > 0 {
                    counts.instances += 1;
                }
                n
            }
        };
        counts.per.insert(key.clone(), n);
    }
    Some(counts)
}

// ---------- people ----------

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Presence {
    Home,
    /// inside VRChat (the game is running)
    InGame,
    Offline,
}

pub fn owner_of(a: &Access) -> Option<&UserId> {
    match a {
        Access::FriendsPlus { owner }
        | Access::Friends { owner }
        | Access::InvitePlus { owner }
        | Access::Invite { owner } => Some(owner),
        _ => None,
    }
}

/// Is `location` (from VRChat) the crew's home instance?
pub fn is_home(location: &str, home: &Instance) -> bool {
    if location == home.location() {
        return true;
    }
    let prefix = format!("{}:{}~", home.world, home.name);
    let tag = match &home.access {
        Access::Group { group, .. } => Some(group.to_string()),
        a => owner_of(a).map(ToString::to_string),
    };
    location.starts_with(&prefix)
        && location.contains(&format!("~region({})", home.region.code()))
        && tag.is_none_or(|t| location.contains(&format!("({t})")))
}

/// Presence from the VRChat API fields. Only "inside the game" counts as online:
/// `location` is a world id, `private` or `traveling` while someone is in VRChat.
/// State `active` (website or app) comes with location `offline`, so it is offline here.
pub fn presence(u: &UserInfo, home: Option<&Instance>) -> Presence {
    let loc = u.location.as_str();
    if u.status == "offline" || u.state == "offline" && (loc.is_empty() || loc == "offline") {
        return Presence::Offline;
    }
    if home.is_some_and(|h| is_home(loc, h)) {
        return Presence::Home;
    }
    if loc.starts_with("wrld_") || loc == "private" || loc == "traveling" {
        Presence::InGame
    } else {
        Presence::Offline
    }
}

/// CSS class for a VRChat status colour.
pub fn status_class(status: &str, p: Presence) -> &'static str {
    if p == Presence::Offline {
        return "s-off";
    }
    match status {
        "join me" => "s-join",
        "ask me" => "s-ask",
        "busy" => "s-busy",
        _ => "s-active",
    }
}

pub fn initials(name: &str) -> String {
    let s: String = name
        .chars()
        .filter(|c| c.is_alphanumeric())
        .take(2)
        .collect();
    if s.is_empty() {
        "?".into()
    } else {
        s.to_uppercase()
    }
}

/// One row of the member list.
#[derive(Clone, PartialEq)]
pub struct MemberView {
    pub id: String,
    pub name: String,
    pub image: Option<String>,
    pub status: String,
    pub line: String,
    pub presence: Presence,
    pub is_me: bool,
    pub is_owner: bool,
    /// in the crew's saved list (can be removed)
    pub listed: bool,
    /// VRChat's last-active time (ISO text, empty when unknown); orders the offline list
    pub seen: String,
}

/// Seconds since 1970 for VRChat's `2026-12-01T10:00:00.000Z` style times.
pub fn iso_epoch(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    let num = |a: usize, n: usize| -> Option<i64> { s.get(a..a + n)?.parse().ok() };
    if b.len() < 19 || b[4] != b'-' || b[10] != b'T' {
        return None;
    }
    let (y, m, d) = (num(0, 4)?, num(5, 2)?, num(8, 2)?);
    let (h, mi, se) = (num(11, 2)?, num(14, 2)?, num(17, 2)?);
    let y2 = y - i64::from(m <= 2);
    let era = y2.div_euclid(400);
    let yoe = y2.rem_euclid(400);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + h * 3600 + mi * 60 + se)
}

/// "just now", "5 min ago", "3 h ago", "2 d ago" for an age in seconds.
pub fn ago_label(secs: i64) -> String {
    match secs {
        ..=89 => "just now".into(),
        90..=3_599 => format!("{} min ago", (secs + 30) / 60),
        3_600..=86_399 => format!("{} h ago", secs / 3600),
        86_400..=2_591_999 => format!("{} d ago", secs / 86_400),
        _ => "a while ago".into(),
    }
}

/// Members of a crew: you, the instance owner and the saved members.
pub fn crew_members(
    hw: &Homeworld,
    people: &People,
    me: Option<&User>,
    vrchat_running: bool,
) -> Vec<MemberView> {
    let inst = Instance::parse_location(&hw.location).ok();
    let owner = inst
        .as_ref()
        .and_then(|i| owner_of(&i.access))
        .map(ToString::to_string);
    let mut ids: Vec<(String, String, bool)> = Vec::new();
    if let Some(m) = me {
        ids.push((m.id.clone(), m.display_name.clone(), false));
    }
    if let Some(o) = owner.as_ref().filter(|o| me.is_none_or(|m| &m.id != *o)) {
        ids.push((o.clone(), String::new(), false));
    }
    for m in &hw.members {
        if UserId::parse(&m.id).is_ok() {
            match ids.iter_mut().find(|(id, _, _)| id == &m.id) {
                Some(e) => {
                    e.2 = true;
                    if e.1.is_empty() {
                        e.1 = m.name.clone();
                    }
                }
                None => ids.push((m.id.clone(), m.name.clone(), true)),
            }
        }
    }
    let mut out: Vec<MemberView> = ids
        .into_iter()
        .map(|(id, cached, listed)| {
            let is_me = me.is_some_and(|m| m.id == id);
            let info = if is_me { me } else { people.get(&id) };
            let mut p = info.map_or(Presence::Offline, |u| presence(u, inst.as_ref()));
            if is_me {
                // our own presence comes from the running game, not the API
                p = if !vrchat_running {
                    Presence::Offline
                } else if p == Presence::Home {
                    Presence::Home
                } else {
                    Presence::InGame
                };
            } else if p == Presence::Offline {
                // the Waypoint server knows members the VRChat API does not show (not friends)
                let in_home = hw
                    .remote
                    .as_ref()
                    .is_some_and(|r| people.home.contains(&(r.id.clone(), id.clone())));
                if in_home {
                    p = Presence::Home;
                } else if people.in_game.contains(&id) {
                    p = Presence::InGame;
                }
            }
            let status = info.map(|u| u.status.clone()).unwrap_or_default();
            let seen = info.map(|u| u.last_seen.clone()).unwrap_or_default();
            let desc = info
                .map(|u| u.status_description.clone())
                .unwrap_or_default();
            let line = match p {
                Presence::Offline => match iso_epoch(&seen) {
                    Some(t) => {
                        let now = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map_or(0, |d| d.as_secs() as i64);
                        format!("Seen {}", ago_label((now - t).max(0)))
                    }
                    None => "Offline".to_string(),
                },
                _ if !desc.is_empty() => desc,
                Presence::Home => "In the hub".into(),
                Presence::InGame => "In VRChat".into(),
            };
            let name = info
                .map(|u| u.display_name.clone())
                .filter(|n| !n.is_empty())
                .unwrap_or(if cached.is_empty() {
                    id.chars().take(12).collect()
                } else {
                    cached
                });
            MemberView {
                is_owner: owner.as_deref() == Some(id.as_str()),
                image: info.and_then(|u| u.picture()),
                id,
                name,
                status,
                line,
                presence: p,
                is_me,
                listed,
                seen,
            }
        })
        .collect();
    out.sort_by(|a, b| {
        a.presence
            .cmp(&b.presence)
            // most recently seen first (ISO times sort as text; unknown goes last)
            .then_with(|| b.seen.cmp(&a.seen))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    out
}

/// Open a member's VRChat profile in the browser. The link is rebuilt from a validated
/// `usr_` ID, never taken from API data.
pub fn open_profile(id: &str) {
    if UserId::parse(id).is_err() {
        return;
    }
    let url = format!("https://vrchat.com/home/user/{id}");
    let _ = std::process::Command::new("rundll32.exe")
        .args(["url.dll,FileProtocolHandler", url.as_str()])
        .spawn();
}

/// A member about to be removed.
#[derive(Clone, PartialEq)]
pub struct KickAsk {
    pub crew: String,
    pub id: String,
    pub name: String,
}

/// Remove a member (the dialog has asked). On a shared hub that is the server's call (owner or
/// admin only); on a local hub it only edits the list on this PC. Adding happens through invites.
/// `move_hub`: also move the hub to a new instance, which the removed person does not know.
pub fn remove_member(store: AppStore, crew: &str, id: &str, move_hub: bool) {
    let remote = store
        .cfg
        .peek()
        .homeworlds
        .iter()
        .find(|h| h.id == crew)
        .and_then(|h| h.remote.clone());
    if let Some(r) = remote {
        if !r.role.can_edit() {
            store.toast("Only the owner or an admin can remove members.", true);
            return;
        }
        let (crew, id) = (crew.to_owned(), id.to_owned());
        // forever: the dialog that called this is gone before the answer is there
        dioxus::core::spawn_forever(async move {
            let r = bg(move || crate::online::kick(crew, id, move_hub)).await;
            let _ = store.update_cfg(|_| Ok(()));
            match r {
                Ok(()) if move_hub => {
                    store.toast("Member removed. The hub has a new instance.", false)
                }
                Ok(()) => store.toast("Member removed.", false),
                Err(e) => store.toast(e, true),
            }
        });
        return;
    }
    let r = store.update_cfg(|c| {
        let hw = c
            .homeworlds
            .iter_mut()
            .find(|h| h.id == crew)
            .ok_or("That hub no longer exists.")?;
        hw.members.retain(|m| m.id != id);
        Ok(())
    });
    match r {
        Ok(()) => REFRESH_COUNTS.store(true, Ordering::SeqCst),
        Err(e) => store.toast(e, true),
    }
}

// ---------- small helpers ----------

/// How long a toast stays: a short base plus reading time. Errors get longer.
fn toast_ms(chars: usize, err: bool) -> u64 {
    let (base, per_char, max) = if err {
        (3000, 25, 6500)
    } else {
        (2200, 25, 4500)
    };
    (base + chars as u64 * per_char).min(max)
}

impl AppStore {
    pub fn toast(self, msg: impl Into<String>, err: bool) {
        let msg = msg.into();
        let (msg, hint) = if err { explain(&msg) } else { (msg, None) };
        let ms = toast_ms(
            msg.chars().count() + hint.as_ref().map_or(0, |h| h.chars().count()),
            err,
        );
        self.show(msg, hint, err, ms, None);
    }

    /// A toast with an Undo button that stays a little longer. Returns its id.
    pub fn toast_undo(self, msg: impl Into<String>, action: ToastAction) -> u64 {
        self.show(msg.into(), None, false, 6000, Some(action))
    }

    fn show(
        self,
        msg: String,
        hint: Option<String>,
        err: bool,
        ms: u64,
        action: Option<ToastAction>,
    ) -> u64 {
        let mut t = self.toast;
        let hold = self.toast_hold;
        let id = fastish_id();
        // A toast with Undo is not pushed away by a plain notice (that would take Undo away);
        // errors still win.
        if action.is_none()
            && !err
            && t.peek()
                .as_ref()
                .is_some_and(|x| x.action.is_some() && !x.leaving)
        {
            return 0;
        }
        // A new toast starts unheld: the mouse may have left the old one while it was removed.
        let mut hold_w = hold;
        hold_w.set(false);
        t.set(Some(Toast {
            msg,
            err,
            id,
            ms,
            leaving: false,
            hint,
            action,
        }));
        let mine = move |t: &Signal<Option<Toast>>| t.peek().as_ref().is_some_and(|x| x.id == id);
        // spawn_forever: the caller may be a component that unmounts right away (the login
        // gate does), and a plain spawn would die with it, leaving the toast on screen forever.
        dioxus::core::spawn_forever(async move {
            // Count down only while the mouse is not on the toast. Real time is measured (a sleep
            // runs a little long), so the toast goes when its line has run down.
            let mut left = Duration::from_millis(ms);
            let mut last = std::time::Instant::now();
            while !left.is_zero() {
                tokio::time::sleep(left.min(Duration::from_millis(100))).await;
                if !mine(&t) {
                    return;
                }
                let now = std::time::Instant::now();
                if !*hold.peek() {
                    left = left.saturating_sub(now - last);
                }
                last = now;
            }
            self.close_toast(id);
        });
        id
    }

    /// Let the toast with this id slide out, then remove it.
    pub fn close_toast(self, id: u64) {
        let mut t = self.toast;
        if !t.peek().as_ref().is_some_and(|x| x.id == id && !x.leaving) {
            return;
        }
        if let Some(x) = t.write().as_mut() {
            x.leaving = true;
        }
        dioxus::core::spawn_forever(async move {
            tokio::time::sleep(Duration::from_millis(220)).await;
            if t.peek().as_ref().is_some_and(|x| x.id == id) {
                t.set(None);
            }
        });
    }

    /// Run what a toast's button does, then close the toast.
    pub fn run_toast_action(self, a: ToastAction) {
        let mut t = self.toast;
        t.set(None);
        let mut hold = self.toast_hold;
        hold.set(false);
        match a {
            ToastAction::RestoreHub(hw, at) => match crate::online::undo_forget(*hw, at) {
                Ok(name) => {
                    let mut cfg = self.cfg;
                    if let Ok(fresh) = Config::load() {
                        cfg.set(fresh);
                    }
                    REFRESH_COUNTS.store(true, Ordering::SeqCst);
                    self.toast(format!("\"{name}\" is back."), false);
                }
                Err(e) => self.toast(e, true),
            },
        }
    }

    /// Is the toast with this id gone (closed, expired or replaced)?
    pub fn toast_gone(&self, id: u64) -> bool {
        !self.toast.peek().as_ref().is_some_and(|x| x.id == id)
    }

    /// Load the config fresh from disk, change it, save it, update the signal.
    pub fn update_cfg(
        self,
        f: impl FnOnce(&mut Config) -> Result<(), String>,
    ) -> Result<(), String> {
        let (cfg, ()) = Config::update(|c| f(c).map_err(anyhow::Error::msg)).map_err(err_str)?;
        let mut s = self.cfg;
        s.set(cfg);
        Ok(())
    }

    /// Is any dialog on screen? (subscribes)
    pub fn dialog_open(&self) -> bool {
        self.editor.read().is_some()
            || self.invite.read().is_some()
            || self.confirm_delete.read().is_some()
            || self.confirm_delete_global.read().is_some()
            || self.confirm_kick.read().is_some()
            || self.steam_ask.read().is_some()
            || self.crash.read().is_some()
            || (self.params_open)()
            || crate::update_ui::news_open()
    }

    /// Like [`AppStore::active`] without subscribing (for event handlers).
    pub fn active_peek(&self) -> Option<(Homeworld, Option<Instance>)> {
        let cfg = self.cfg.peek();
        let id = cfg.active.as_ref()?;
        let hw = cfg.homeworlds.iter().find(|h| &h.id == id)?.clone();
        let inst = Instance::parse_location(&hw.location).ok();
        Some((hw, inst))
    }

    /// The hub Home shows: the one picked in the switcher, else the active one.
    pub fn viewed(&self) -> Option<(Homeworld, Option<Instance>)> {
        let cfg = self.cfg.read();
        let id = self
            .view
            .read()
            .clone()
            .filter(|v| cfg.homeworlds.iter().any(|h| &h.id == v))
            .or_else(|| cfg.active.clone())?;
        let hw = cfg.homeworlds.iter().find(|h| h.id == id)?.clone();
        let inst = Instance::parse_location(&hw.location).ok();
        Some((hw, inst))
    }

    /// The global hub Home shows: the picked one, else the main one, else the first.
    pub fn shown_global(&self) -> Option<GlobalHub> {
        let wp = self.wp.read();
        let cfg = self.cfg.read();
        let main = cfg.global_main.as_ref();
        if wp.globals.is_empty() && wp.link != crate::online::Link::Online {
            // the server can't be reached: the last known place still works
            return main.map(|m| GlobalHub {
                id: m.id.clone().unwrap_or_default(),
                name: m.label.clone(),
                location: m.location.clone(),
                online: 0,
                rev: 0,
                per_instance: 0,
                place: None,
            });
        }
        let by_id = |id: Option<&String>| wp.globals.iter().find(|g| Some(&g.id) == id);
        by_id(self.global_id.read().as_ref())
            .or_else(|| by_id(main.and_then(|m| m.id.as_ref())))
            .or_else(|| wp.globals.first())
            .cloned()
    }

    /// In VRChat and inside any instance of the main global hub.
    pub fn in_main_global(&self) -> bool {
        self.procs.read().vrchat
            && self.cfg.read().global_main.as_ref().is_some_and(|g| {
                let user = self.user.read();
                user.as_ref()
                    .is_some_and(|u| global_number(&u.location, &g.location).is_some())
            })
    }

    pub fn active(&self) -> Option<(Homeworld, Option<Instance>)> {
        let cfg = self.cfg.read();
        let id = cfg.active.as_ref()?;
        let hw = cfg.homeworlds.iter().find(|h| &h.id == id)?.clone();
        let inst = Instance::parse_location(&hw.location).ok();
        Some((hw, inst))
    }
}

fn fastish_id() -> u64 {
    use std::sync::atomic::AtomicU64;
    static N: AtomicU64 = AtomicU64::new(1);
    N.fetch_add(1, Ordering::Relaxed)
}

pub fn copy_text(text: &str) -> Result<(), String> {
    arboard::Clipboard::new()
        .and_then(|mut c| c.set_text(text.to_owned()))
        .map_err(|e| format!("Couldn't copy: {e}"))
}

pub fn access_label(a: &Access) -> &'static str {
    match a {
        Access::Public => "Public",
        Access::FriendsPlus { .. } => "Friends+",
        Access::Friends { .. } => "Friends",
        Access::InvitePlus { .. } => "Invite+",
        Access::Invite { .. } => "Invite",
        Access::Group {
            access: GroupAccess::Plus,
            ..
        } => "Group+",
        Access::Group {
            access: GroupAccess::Members,
            ..
        } => "Group",
        Access::Group {
            access: GroupAccess::Public,
            ..
        } => "Group public",
    }
}

pub fn access_code(a: &Access) -> &'static str {
    match a {
        Access::Public => "public",
        Access::FriendsPlus { .. } => "friends-plus",
        Access::Friends { .. } => "friends",
        Access::InvitePlus { .. } => "invite-plus",
        Access::Invite { .. } => "invite",
        Access::Group {
            access: GroupAccess::Plus,
            ..
        } => "group-plus",
        Access::Group {
            access: GroupAccess::Members,
            ..
        } => "group-members",
        Access::Group {
            access: GroupAccess::Public,
            ..
        } => "group-public",
    }
}

pub fn region_label(r: Region) -> &'static str {
    match r {
        Region::Europe => "Europe",
        Region::UsEast => "US East",
        Region::UsWest => "US West",
        Region::Japan => "Japan",
    }
}

// ---------- homeworld form ----------

#[derive(Clone, PartialEq, Default)]
pub struct HwForm {
    pub label: String,
    pub world: String,
    pub name: String,
    pub region: String,
    pub access: String,
    pub owner: String,
    pub group: String,
}

impl HwForm {
    pub fn new_default() -> Self {
        HwForm {
            name: "Home".into(),
            region: "eu".into(),
            access: "friends-plus".into(),
            ..Default::default()
        }
    }

    pub fn from_homeworld(h: &Homeworld, me: Option<&str>) -> Self {
        let mut f = HwForm {
            label: h.label.clone(),
            ..HwForm::new_default()
        };
        // a hub waiting in a new world: edit what everyone else already has, not the old place
        let loc = h.pending_location.as_ref().unwrap_or(&h.location);
        if let Ok(i) = Instance::parse_location(loc) {
            f.world = i.world.to_string();
            f.name = i.name.to_string();
            f.region = i.region.code().into();
            f.access = access_code(&i.access).into();
            match &i.access {
                Access::FriendsPlus { owner }
                | Access::Friends { owner }
                | Access::InvitePlus { owner }
                | Access::Invite { owner } => {
                    if Some(owner.as_str()) != me {
                        f.owner = owner.to_string();
                    }
                }
                Access::Group { group, .. } => f.group = group.to_string(),
                Access::Public => {}
            }
        }
        f
    }

    /// Validate with the same strict parsers as the CLI.
    pub fn build(&self, me: Option<&str>) -> Result<(String, Instance), String> {
        let label = clean_label(&self.label)?;
        let world = extract_world_id(&self.world)?;
        let name = InstanceName::parse(self.name.trim()).map_err(|e| e.to_string())?;
        let region = Region::parse(self.region.trim()).map_err(|e| e.to_string())?;
        let owner = || -> Result<UserId, String> {
            let o = self.owner.trim();
            let o = if o.is_empty() {
                me.ok_or("Log in to VRChat first: you are the owner of the instance.")?
            } else {
                o
            };
            UserId::parse(o).map_err(|e| e.to_string())
        };
        let group = |access| -> Result<Access, String> {
            Ok(Access::Group {
                group: GroupId::parse(self.group.trim()).map_err(|e| e.to_string())?,
                access,
            })
        };
        let access = match self.access.as_str() {
            "public" => Access::Public,
            "friends-plus" => Access::FriendsPlus { owner: owner()? },
            "friends" => Access::Friends { owner: owner()? },
            "invite-plus" => Access::InvitePlus { owner: owner()? },
            "invite" => Access::Invite { owner: owner()? },
            "group-plus" => group(GroupAccess::Plus)?,
            "group-members" => group(GroupAccess::Members)?,
            "group-public" => group(GroupAccess::Public)?,
            _ => return Err("Pick an access type.".into()),
        };
        Ok((
            label,
            Instance {
                world,
                name,
                access,
                region,
            },
        ))
    }
}

/// Pull `wrld_<uuid>` out of a pasted world ID or vrchat.com world link.
pub fn extract_world_id(text: &str) -> Result<WorldId, String> {
    let t = text.trim();
    let start = t
        .find("wrld_")
        .ok_or("Paste a world ID (wrld_…) or a vrchat.com world link.")?;
    let cand: String = t[start..].chars().take(5 + 36).collect();
    WorldId::parse(&cand).map_err(|e| e.to_string())
}

/// Plain text, no control or bidi-override characters, max 40 chars.
pub fn clean_label(label: &str) -> Result<String, String> {
    let l: String = label
        .chars()
        .filter(|c| {
            !c.is_control()
                && !('\u{202A}'..='\u{202E}').contains(c)
                && !('\u{2066}'..='\u{2069}').contains(c)
        })
        .collect();
    let l = l.trim();
    if l.is_empty() {
        return Err("Give the hub a name.".into());
    }
    Ok(l.chars().take(40).collect())
}

pub fn save_homeworld(
    store: AppStore,
    id: Option<String>,
    label: String,
    inst: &Instance,
) -> Result<String, String> {
    let location = inst.location();
    let mut saved = String::new();
    store.update_cfg(|cfg| {
        match id.and_then(|id| cfg.homeworlds.iter_mut().find(|h| h.id == id)) {
            Some(h) => {
                h.label = label;
                h.location = location;
                h.pending_location = None;
                saved = h.id.clone();
            }
            None => {
                let id = format!(
                    "hw{:x}",
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_nanos())
                        .unwrap_or(0)
                );
                cfg.homeworlds.push(Homeworld {
                    id: id.clone(),
                    label,
                    location,
                    pending_location: None,
                    members: Vec::new(),
                    remote: None,
                });
                saved = id.clone();
                if cfg.active.is_none() {
                    cfg.active = Some(id);
                }
            }
        }
        Ok(())
    })?;
    REFRESH_COUNTS.store(true, Ordering::SeqCst);
    Ok(saved)
}

/// Look a world up on VRChat (name, author, capacity, picture) for the hub editor.
pub fn fetch_world(id: &str) -> Result<WorldInfo, String> {
    let wid = WorldId::parse(id).map_err(|e| e.to_string())?;
    let mut c = vrcapi::Client::from_store()
        .map_err(|_| "Log in to VRChat to look up worlds.".to_owned())?;
    c.world(&wid).map_err(|e| {
        let m = err_str(e);
        if m.contains("404") || m.to_lowercase().contains("not found") {
            "VRChat has no world with that ID.".to_owned()
        } else {
            m
        }
    })
}

// ---------- actions ----------

pub fn boot_options(b: &BootPrefs) -> BootOptions {
    BootOptions {
        desktop: b.desktop,
        params: b.params.clone(),
    }
}

/// Launch when VRChat is closed; self-invite when it already runs (never a
/// second launch link, spike S5).
fn go_home_blocking() -> Result<String, String> {
    let cfg = Config::load().map_err(err_str)?;
    // a global hub: ask the server where people go right now, never trust the saved copy alone
    let global = crate::online::find_global(Instant::now() + Duration::from_secs(20))?;
    let nth = global.as_ref().map_or(1, |g| g.number);
    let (label, inst) = match global {
        Some(g) => {
            let inst = g.instance().ok_or("That hub has no valid place.")?;
            (g.label, inst)
        }
        None => {
            let id = cfg.active.as_ref().ok_or("Add a hub first.")?;
            let hw = cfg
                .homeworlds
                .iter()
                .find(|h| &h.id == id)
                .ok_or("Add a hub first.")?;
            let inst = Instance::parse_location(&hw.location)
                .map_err(|e| format!("\"{}\" is invalid ({e}); edit or delete it.", hw.label))?;
            (hw.label.clone(), inst)
        }
    };
    let nth = if nth > 1 {
        format!(" (instance {nth})")
    } else {
        String::new()
    };
    if sys::is_running(sys::VRCHAT_EXE) {
        let mut c = vrcapi::Client::from_store().map_err(|_| {
            "VRChat is open. Log in to VRChat here so Waypoint can send you an invite.".to_owned()
        })?;
        c.invite_self(&inst).map_err(err_str)?;
        return Ok(format!(
            "Invite to \"{label}\"{nth} sent. Accept it in your VRChat notifications."
        ));
    }
    let plan = launch::plan(
        &inst,
        &boot_options(&cfg.boot),
        Via::Auto,
        &Locations {
            vrchat_dir: None,
            steam_dir: None,
        },
    )
    .map_err(err_str)?;
    launch::run(&plan, None).map_err(err_str)?;
    Ok(format!("VRChat is starting into \"{label}\"{nth}."))
}

/// Start VRChat straight into `location` (after a crash VRChat is not running).
fn rejoin_blocking(label: &str, location: &str) -> Result<String, String> {
    if sys::is_running(sys::VRCHAT_EXE) {
        return Err("VRChat is already running.".into());
    }
    let cfg = Config::load().map_err(err_str)?;
    let inst = Instance::parse_location(location)
        .map_err(|e| format!("Can't return to \"{label}\" ({e})."))?;
    let plan = launch::plan(
        &inst,
        &boot_options(&cfg.boot),
        Via::Auto,
        &Locations {
            vrchat_dir: None,
            steam_dir: None,
        },
    )
    .map_err(err_str)?;
    launch::run(&plan, None).map_err(err_str)?;
    Ok(format!("VRChat is starting back into \"{label}\"."))
}

/// Which hub (saved or global) the instance `location` belongs to, by its name. A global hub
/// counts with all of its instances.
pub fn hub_label_for(cfg: &Config, location: &str) -> Option<String> {
    let main = cfg.global_main.iter();
    let mut globals = main
        .map(|g| (g.label.clone(), g.location.clone()))
        .chain(global_hubs().into_iter().map(|g| (g.name, g.location)));
    cfg.homeworlds
        .iter()
        .map(|h| (h.label.clone(), h.location.clone()))
        .find(|(_, l)| Instance::parse_location(l).is_ok_and(|i| is_home(location, &i)))
        .or_else(|| globals.find(|(_, l)| global_number(location, l).is_some()))
        .map(|(n, _)| n)
}

/// The player chose (or the countdown chose) to go back.
pub fn crash_return(store: AppStore, ask: CrashAsk) {
    let mut busy = store.busy;
    let mut crash = store.crash;
    crash.set(None);
    if must_update(store) {
        return;
    }
    if busy.peek().is_some() {
        return;
    }
    busy.set(Some(if store.procs.peek().steam {
        "Launching…"
    } else {
        "Starting Steam…"
    }));
    spawn(async move {
        let r = bg(move || rejoin_blocking(&ask.label, &ask.location)).await;
        busy.set(None);
        match r {
            Ok(m) => store.toast(m, false),
            Err(e) => store.toast(e, true),
        }
    });
}

/// Too old to be used (see [`crate::updater::locked`]): says so and answers `true`.
fn must_update(store: AppStore) -> bool {
    let locked = crate::updater::locked(store);
    if locked {
        store.toast("Update VRC Waypoint first.", true);
    }
    locked
}

pub fn go_home(store: AppStore) {
    if store.busy.peek().is_some() || must_update(store) {
        return;
    }
    let mut busy = store.busy;
    let joining = store.procs.peek().vrchat;
    busy.set(Some(if joining {
        "Sending invite…"
    } else if !store.procs.peek().steam {
        "Starting Steam…"
    } else {
        "Launching…"
    }));
    spawn(async move {
        let r = bg(go_home_blocking).await;
        busy.set(None);
        if store.cfg.peek().global_main.is_some() {
            // the instance that was found is in the file now; the others should see me on the way
            let _ = store.update_cfg(|_| Ok(()));
            crate::online::SYNC_NOW.store(true, Ordering::SeqCst);
        }
        match r {
            Ok(m) => store.toast(m, false),
            Err(e) => store.toast(e, true),
        }
    });
}

fn remember_active_account(cfg: &mut Config) {
    if let Some(id) = steam::registry_active_user() {
        if cfg.steam.last_active_account != Some(id) {
            cfg.steam.last_active_account = Some(id);
            let _ = cfg.save_steam_record();
        }
    }
}

/// The main hub's name and the instance to go to now.
pub fn main_place(cfg: &Config) -> Option<(String, Instance)> {
    match &cfg.global_main {
        Some(g) => Some((g.label.clone(), g.instance()?)),
        None => {
            let (label, loc) = main_hub(cfg)?;
            Some((label, Instance::parse_location(&loc).ok()?))
        }
    }
}

/// The main hub as (name, location): the global hub when it was made main, else the active hub.
/// Of a global hub this is its first instance: what stands in Steam's own launch options can only
/// change while Steam is closed, so it doesn't follow every full instance. The starter does.
pub fn main_hub(cfg: &Config) -> Option<(String, String)> {
    if let Some(g) = &cfg.global_main {
        return Some((g.label.clone(), g.location.clone()));
    }
    let id = cfg.active.as_ref()?;
    cfg.homeworlds
        .iter()
        .find(|h| &h.id == id)
        .map(|h| (h.label.clone(), h.location.clone()))
}

/// No main hub: Launch has nothing to start, and Steam gets the player's own options back.
pub fn clear_main_hub(store: AppStore) {
    if let Err(e) = store.update_cfg(|c| {
        c.active = None;
        c.global_main = None;
        Ok(())
    }) {
        store.toast(e, true);
    }
}

/// What goes into Steam's launch options: the active hub's location and the boot options.
pub fn steam_inputs(cfg: &Config) -> (Option<String>, String) {
    let loc = match &cfg.global_main {
        Some(g) => Some(g.location.clone()),
        None => cfg
            .active
            .as_ref()
            .and_then(|id| cfg.homeworlds.iter().find(|h| &h.id == id))
            .map(|h| h.location.clone()),
    };
    (loc, format!("{:?}", cfg.boot))
}

/// Questions about changing the Play button while Steam is open.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum SteamAsk {
    /// Never asked: recommend the starter.
    Starter,
    /// Settings: say what the open port means before switching it on.
    TurnOn,
    /// Switched on (the starter or the port), but Steam has not been closed since.
    Restart,
    /// An older version switched it on without asking: keep it or turn it off.
    Keep,
}

/// The user's yes or no to changing the Play button while Steam is open (Steam's local debugging
/// port, see `steam_live`). Steam reads the file only when it starts; nothing is restarted.
pub fn set_live(on: bool) -> Result<(), String> {
    let st = Steam::locate(None).map_err(err_str)?;
    Config::update(|c| {
        let legacy = c.ui.onboarded;
        steam_live::choose(&st, &mut c.steam, on, legacy)
    })
    .map(|_| ())
    .map_err(err_str)
}

/// At start: is there something to ask or to put back? Never switches anything on by itself.
pub fn live_at_start() -> Option<SteamAsk> {
    let cfg = Config::load().ok()?;
    let st = Steam::locate(None).ok()?;
    if cfg.ui.onboarded && cfg.steam.starter.is_none() && starter::available() {
        return Some(SteamAsk::Starter);
    }
    if starter::chosen(&cfg) {
        return None;
    }
    old_port(&cfg, &st)
}

/// The debugging port of earlier versions: something to ask or to put back?
fn old_port(cfg: &Config, st: &Steam) -> Option<SteamAsk> {
    let there = steam_live::flag_enabled(st);
    match cfg.steam.live {
        // agreed before, but the file is gone (a Steam reinstall): put it back
        Some(true) if !there => {
            let _ = set_live(true);
            None
        }
        None if there && cfg.ui.onboarded => Some(SteamAsk::Keep),
        _ => None,
    }
}

/// The user's yes or no to the starter. Yes puts it behind Play (right away, or once Steam has
/// closed). No after a yes goes back to writing the hub into Steam's options.
pub fn choose_starter(store: AppStore, on: bool) {
    dioxus::core::spawn_forever(async move {
        let r = bg(move || {
            if on {
                starter::install()?;
            }
            let (cfg, before) = Config::update(|c| {
                if on {
                    c.steam.sync = true;
                }
                Ok(c.steam.starter.replace(on))
            })
            .map_err(err_str)?;
            // no, and an earlier version left the port open: that question is still to answer
            let next = match Steam::locate(None) {
                Ok(st) if !on && before.is_none() => old_port(&cfg, &st),
                _ => None,
            };
            Ok::<_, String>((before == Some(true), next))
        })
        .await;
        let _ = store.update_cfg(|_| Ok(()));
        match r {
            Ok(_) if on => {
                // a new choice: if Steam is open, ask about the one restart it needs
                RESTART_ASKED.store(false, Ordering::SeqCst);
                steam_action(store, true, false);
            }
            Ok((was_on, next)) => {
                if was_on {
                    let hub = main_hub(&store.cfg.peek()).is_some();
                    steam_action(store, hub, false);
                }
                if next.is_some() {
                    store.steam_ask.clone().set(next);
                }
            }
            Err(e) => store.toast(e, true),
        }
    });
}

/// [`set_live`] from a button: does it in the background, then refreshes the settings.
pub fn choose_live(store: AppStore, on: bool) {
    dioxus::core::spawn_forever(async move {
        let r = bg(move || {
            set_live(on)?;
            Ok::<bool, String>(sys::is_running(sys::STEAM_EXE) && !steam_live::available())
        })
        .await;
        let _ = store.update_cfg(|_| Ok(()));
        match r {
            Ok(needs_restart) if on && needs_restart => {
                let mut ask = store.steam_ask;
                ask.set(Some(SteamAsk::Restart));
            }
            Ok(_) if on => {}
            Ok(_) => store.toast(
                "Turned off. Steam closes the port the next time it restarts.",
                false,
            ),
            Err(e) => store.toast(e, true),
        }
    });
}

/// Follow hub changes: when the active hub (or what goes into the options) changes, write Steam's
/// launch options right away; with no hub left, put the player's own options back.
pub fn steam_follow(
    store: AppStore,
    prev: (Option<String>, String),
    now: (Option<String>, String),
) {
    if prev == now || !store.cfg.peek().steam.sync {
        return;
    }
    let apply = now.0.is_some();
    let through_starter = starter::chosen(&store.cfg.peek());
    // the starter follows at once; Steam doesn't have to know
    dioxus::core::spawn_forever(async move {
        if let Err(e) = bg(starter::follow_hub).await {
            store.toast(
                format!("Steam's Play button still has the old hub: {e}"),
                true,
            );
        }
    });
    if !apply && through_starter {
        return;
    }
    if !apply && store.cfg.peek().steam.backups.is_empty() {
        return;
    }
    spawn(async move {
        // another write may be running: wait for it instead of dropping this one
        for _ in 0..100 {
            if store.busy.peek().is_none() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
        steam_action(store, apply, false);
    });
}

/// Write (or restore) Steam launch options. Steam must be closed, except when the user
/// confirmed a quick restart: then Steam is closed, written, and started again.
fn steam_blocking(apply: bool, restart: bool) -> Result<String, String> {
    let mut cfg = Config::load().map_err(err_str)?;
    remember_active_account(&mut cfg);
    let st = Steam::locate(None).map_err(err_str)?;
    let accounts = st.accounts().map_err(err_str)?;
    let (account, _) = steam::pick_account(&accounts, None, &cfg).map_err(err_str)?;
    if apply && starter::chosen(&cfg) {
        return starter_blocking(&st, &account, &mut cfg, restart);
    }
    if !apply {
        // while the restore waits for Steam to close, Play already starts VRChat normally
        starter::forget_hub();
    }
    if apply {
        let (label, location) = main_hub(&cfg).ok_or("Pick a main hub first.")?;
        let hw = Homeworld {
            id: String::new(),
            label,
            location,
            pending_location: None,
            members: Vec::new(),
            remote: None,
        };
        let inst = Instance::parse_location(&hw.location).map_err(|e| e.to_string())?;
        let ours =
            launch::launch_options_string(&inst, &boot_options(&cfg.boot)).map_err(err_str)?;
        let live = steam_is_live(restart, &cfg)?;
        if live {
            let r = steam::apply_live(&account, &mut cfg, &ours).map_err(err_str)?;
            return Ok(format!(
                "Steam account {}: Play now goes to \"{}\" (Steam stayed open).",
                r.account, hw.label
            ));
        }
        steam::ensure_steam_closed(&st, restart, false).map_err(err_str)?;
        let r = steam::apply(
            &account,
            &mut cfg,
            steam::ApplyOptions {
                ours: &ours,
                dry_run: false,
            },
        )
        .map_err(err_str);
        reopen_steam(&st, restart);
        let r = r?;
        Ok(if r.written {
            format!(
                "Steam account {}: Play now goes to \"{}\".",
                r.account, hw.label
            )
        } else {
            format!("Steam account {}: already set.", r.account)
        })
    } else {
        if steam_is_live(restart, &cfg)? {
            return Ok(
                match steam::restore_live(&account, &mut cfg).map_err(err_str)? {
                    None => format!("Waypoint hasn't changed Steam account {}.", account.label()),
                    Some(r) => format!(
                        "Steam account {}: your own launch options are back (Steam stayed open).",
                        r.account
                    ),
                },
            );
        }
        steam::ensure_steam_closed(&st, restart, false).map_err(err_str)?;
        let r = steam::restore(&account, &mut cfg, false, false).map_err(err_str);
        reopen_steam(&st, restart);
        Ok(match r? {
            None => format!("Waypoint hasn't changed Steam account {}.", account.label()),
            Some(r) => format!(
                "Steam account {}: your own launch options are back.",
                r.account
            ),
        })
    }
}

/// Put the starter behind Play. Needed once per Steam account; after that only the hub file
/// changes and Steam is left alone.
fn starter_blocking(
    st: &Steam,
    account: &steam::Account,
    cfg: &mut Config,
    restart: bool,
) -> Result<String, String> {
    let ours = starter::install()?.option();
    starter::follow_hub()?;
    let place = match main_hub(cfg) {
        Some((label, _)) => format!("Play in Steam now goes to \"{label}\"."),
        None => "Play in Steam goes to your hub as soon as you have one.".into(),
    };
    if starter::in_steam() {
        return Ok(place);
    }
    if steam_is_live(restart, cfg)? {
        steam::apply_live(account, cfg, &ours).map_err(err_str)?;
        starter::taken_live();
    } else {
        steam::ensure_steam_closed(st, restart, false).map_err(err_str)?;
        let r = steam::apply(
            account,
            cfg,
            steam::ApplyOptions {
                ours: &ours,
                dry_run: false,
            },
        )
        .map_err(err_str);
        reopen_steam(st, restart);
        r?;
    }
    // the port into Steam has done its job; the starter doesn't need it
    if cfg.steam.live != Some(false) {
        if let Err(e) = set_live(false) {
            sys::log(&format!("closing Steam's port: {e}"));
        }
    }
    Ok(place)
}

static RESTART_ASKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Sentinel error: Steam is open and live update is not available, so the change must wait.
const MUST_WAIT: &str = "\u{0}must-wait";

/// `Ok(true)`: Steam is open and takes the change live. `Ok(false)`: Steam is closed (or the user
/// confirmed a restart), write the file. `Err(MUST_WAIT)`: Steam is open and can't take it live.
fn steam_is_live(restart: bool, cfg: &Config) -> Result<bool, String> {
    if restart || !sys::is_running(sys::STEAM_EXE) {
        return Ok(false);
    }
    if cfg.steam.live != Some(false) && steam_live::available() {
        Ok(true)
    } else {
        Err(MUST_WAIT.into())
    }
}

/// What the first-run Steam step needs to know.
#[derive(Clone, Copy, PartialEq, Default)]
pub struct SteamProbe {
    pub found: bool,
    pub running: bool,
    /// The starter is behind Play.
    pub starter: bool,
}

pub fn steam_probe() -> SteamProbe {
    let found = Steam::locate(None).is_ok();
    let running = found && sys::is_running(sys::STEAM_EXE);
    SteamProbe {
        found,
        running,
        starter: found && starter::in_steam(),
    }
}

/// The one restart the player confirmed: Steam closes, the Play button is written, Steam opens
/// again (with its port on, if that was chosen instead of the starter).
pub fn steam_restart_once(store: AppStore) {
    let write = {
        let cfg = store.cfg.peek();
        starter::chosen(&cfg) || (cfg.steam.sync && cfg.active.is_some())
    };
    if write {
        steam_action(store, true, true);
        return;
    }
    if store.busy.peek().is_some() {
        return;
    }
    let mut busy = store.busy;
    busy.set(Some("Restarting Steam…"));
    spawn(async move {
        let r = bg(|| {
            let st = Steam::locate(None).map_err(err_str)?;
            steam::ensure_steam_closed(&st, true, false).map_err(err_str)?;
            reopen_steam(&st, true);
            Ok::<(), String>(())
        })
        .await;
        busy.set(None);
        if let Err(e) = r {
            store.toast(e, true);
        }
    });
}

fn reopen_steam(st: &Steam, restart: bool) {
    if restart {
        let _ = std::process::Command::new(st.exe()).spawn();
    }
}

/// Write / restore launch options. Waypoint never closes Steam on its own: while Steam runs,
/// the change waits and is written the moment Steam closes ([`steam_closed`]). `restart` is
/// only passed after the user confirmed "Restart Steam now".
pub fn steam_action(store: AppStore, apply: bool, restart: bool) {
    if store.busy.peek().is_some() {
        return;
    }
    let mut pending = store.steam_pending;
    pending.set(None);
    run_steam(store, apply, restart);
}

/// "Restore my options": back to the player's own, and it stays that way when hubs change.
pub fn steam_restore(store: AppStore) {
    let r = store.update_cfg(|c| {
        c.steam.sync = false;
        if c.steam.starter == Some(true) {
            c.steam.starter = Some(false);
        }
        Ok(())
    });
    match r {
        Ok(()) => steam_action(store, false, false),
        Err(e) => store.toast(e, true),
    }
}

/// Steam just closed: write what was waiting.
pub fn steam_closed(store: AppStore) {
    // copy out first: a peek held across set() would panic (already borrowed)
    let waiting = *store.steam_pending.peek();
    if let Some(apply) = waiting {
        let mut pending = store.steam_pending;
        pending.set(None);
        run_steam(store, apply, false);
    }
}

fn run_steam(store: AppStore, apply: bool, restart: bool) {
    let mut busy = store.busy;
    let mut msg = store.steam_msg;
    let mut cfg_sig = store.cfg;
    busy.set(Some(if restart {
        "Restarting Steam…"
    } else if apply {
        "Writing to Steam…"
    } else {
        "Restoring…"
    }));
    spawn(async move {
        let r = bg(move || steam_blocking(apply, restart)).await;
        busy.set(None);
        if let Ok(c) = Config::load() {
            cfg_sig.set(c);
        }
        match r {
            Ok(m) => msg.set(Some((m, false))),
            Err(e) if e == MUST_WAIT => {
                let mut pending = store.steam_pending;
                pending.set(Some(apply));
                msg.set(Some((
                    "Saved. Steam is open, so Waypoint writes it the moment Steam closes.".into(),
                    false,
                )));
                // never restarted on our own: ask, once per run, unless the answer was no; the
                // first-run setup asks by itself
                let ask_what = {
                    let cfg = store.cfg.peek();
                    if !cfg.ui.onboarded {
                        None
                    } else if cfg.steam.starter.is_none() && starter::available() {
                        Some(SteamAsk::Starter)
                    } else if starter::chosen(&cfg) || cfg.steam.live == Some(true) {
                        Some(SteamAsk::Restart)
                    } else {
                        None
                    }
                };
                if ask_what.is_some()
                    && !RESTART_ASKED.swap(true, std::sync::atomic::Ordering::SeqCst)
                {
                    let mut ask = store.steam_ask;
                    ask.set(ask_what);
                }
            }
            Err(e) => msg.set(Some((e, true))),
        }
    });
}

pub fn check_session(store: AppStore) {
    let mut user = store.user;
    let mut gate = store.gate;
    gate.set(Gate::Checking);
    spawn(async move {
        let r = bg(|| -> Option<Result<User, String>> {
            let Ok(Some(_)) = vrcapi::store::load() else {
                return None;
            };
            let mut c = vrcapi::Client::from_store().ok()?;
            Some(match c.current_user() {
                Ok(u) => Ok(c.with_profile_pictures(u).info),
                Err(e) => {
                    let m = format!("{e:#}");
                    // expired: forget it. Network trouble: keep it.
                    if m.contains("not authorised") || m.contains("needs 2FA") {
                        let _ = vrcapi::store::delete();
                    }
                    Err(m)
                }
            })
        })
        .await;
        let had_saved = store.user.peek().is_some();
        match r {
            Some(Ok(u)) => {
                // a different account than the saved copy: drop the saved data
                if store.user.peek().as_ref().is_some_and(|s| s.id != u.id) {
                    store.people.clone().set(People::default());
                    store.counts.clone().set(Counts::default());
                    crate::statecache::set_seeded(false);
                }
                if store.user.peek().as_ref() != Some(&u) {
                    user.set(Some(u));
                }
                REFRESH_COUNTS.store(true, Ordering::SeqCst);
            }
            None => {
                drop_saved(store);
                gate.set(Gate::Login);
            }
            // no network: keep showing the saved copy rather than a blocking screen
            Some(Err(e))
                if had_saved && !e.contains("not authorised") && !e.contains("needs 2FA") =>
            {
                store.toast("Can't reach VRChat. Showing what was saved.", true);
            }
            Some(Err(e)) => {
                drop_saved(store);
                gate.set(Gate::Offline(e));
            }
        }
    });
}

/// The saved login is gone or refused: forget what was shown from the last run.
fn drop_saved(store: AppStore) {
    crate::statecache::set_seeded(false);
    crate::statecache::clear();
    store.user.clone().set(None);
    store.people.clone().set(People::default());
    store.counts.clone().set(Counts::default());
    store.booted.clone().set(false);
    store.boot_out.clone().set(false);
}

pub fn logout(store: AppStore) {
    spawn(async move {
        let _ = bg(|| {
            // Waypoint first: its session needs the VRChat name that is still known here
            crate::online::logout_waypoint();
            crate::online::logout_vrchat()
        })
        .await;
        signed_out(store);
        store.toast("Logged out of VRChat and Discord.", false);
    });
}

/// The saved logins are gone: forget what is on screen and in the saved copy, and show the login.
pub fn signed_out(store: AppStore) {
    if let Ok(fresh) = Config::load() {
        store.cfg.clone().set(fresh);
    }
    drop_saved(store);
    // Discord is asked for again; without this the old answer counts until the next sync
    store.wp.clone().set(crate::online::WpState {
        link: crate::online::Link::DiscordRequired,
        ..Default::default()
    });
    crate::online::SYNC_NOW.store(true, Ordering::SeqCst);
    store.gate.clone().set(Gate::Login);
}

/// Config at start-up, plus the error to show if it couldn't be read.
pub fn initial_config() -> (Config, Option<String>) {
    match Config::load() {
        Ok(c) => (c, None),
        Err(e) => (Config::default(), Some(format!("{e:#}"))),
    }
}

/// Feed events between two player counts of one hub: `Reopened` when it was empty
/// and has people now. `old` is `None` before the first count (nothing to compare).
pub fn reopen_event(hub: &str, old: Option<u32>, new: u32, at: i64) -> Option<FeedEvent> {
    (old? == 0 && new > 0).then(|| FeedEvent {
        hub: hub.to_string(),
        kind: FeedKind::Reopened,
        who: String::new(),
        at,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn toasts_are_short_but_readable() {
        assert_eq!(super::toast_ms(6, false), 2350); // "Saved."
        assert_eq!(super::toast_ms(400, false), 4500);
        assert_eq!(super::toast_ms(40, true), 4000);
        assert_eq!(super::toast_ms(400, true), 6500);
    }

    #[test]
    fn iso_times_and_ages() {
        assert_eq!(super::iso_epoch("1970-01-02T00:00:01.000Z"), Some(86_401));
        assert_eq!(super::iso_epoch("2000-03-01T00:00:00Z"), Some(951_868_800));
        assert_eq!(super::iso_epoch("nope"), None);
        assert_eq!(super::ago_label(30), "just now");
        assert_eq!(super::ago_label(600), "10 min ago");
        assert_eq!(super::ago_label(7_300), "2 h ago");
        assert_eq!(super::ago_label(3 * 86_400), "3 d ago");
    }

    use super::*;

    #[test]
    fn world_id_from_link() {
        let id = "wrld_4cf554b4-430c-4f8f-b53e-1f294eed230b";
        assert_eq!(extract_world_id(id).unwrap().as_str(), id);
        assert_eq!(
            extract_world_id(&format!("https://vrchat.com/home/world/{id}/info"))
                .unwrap()
                .as_str(),
            id
        );
        assert!(extract_world_id("hello").is_err());
    }

    #[test]
    fn home_detection() {
        let me = "usr_c1644b5b-3ca4-45b4-97c6-a2a0de70d469";
        let home = Instance::parse_location(&format!(
            "wrld_4cf554b4-430c-4f8f-b53e-1f294eed230b:Home~hidden({me})~region(eu)"
        ))
        .unwrap();
        assert!(is_home(&home.location(), &home));
        assert!(is_home(&format!("{}~nonce(abc)", home.location()), &home));
        assert!(!is_home(
            &format!("wrld_4cf554b4-430c-4f8f-b53e-1f294eed230b:Home~hidden({me})~region(us)"),
            &home
        ));
        assert!(!is_home("wrld_4cf554b4-430c-4f8f-b53e-1f294eed230b:Home~hidden(usr_00000000-0000-0000-0000-000000000000)~region(eu)", &home));
        assert!(!is_home("private", &home));
        let u = UserInfo {
            location: "private".into(),
            status: "active".into(),
            ..Default::default()
        };
        assert_eq!(presence(&u, Some(&home)), Presence::InGame);
        let u = UserInfo {
            location: "offline".into(),
            status: "offline".into(),
            ..Default::default()
        };
        assert_eq!(presence(&u, Some(&home)), Presence::Offline);
        // website or app only (state active, no game): not online
        let u = UserInfo {
            location: "offline".into(),
            state: "active".into(),
            status: "busy".into(),
            ..Default::default()
        };
        assert_eq!(presence(&u, Some(&home)), Presence::Offline);
    }

    #[test]
    fn every_instance_of_a_global_hub_is_recognised() {
        let base = "wrld_4cf554b4-430c-4f8f-b53e-1f294eed230b:Home~hidden(usr_c1644b5b-3ca4-45b4-97c6-a2a0de70d469)~region(eu)";
        let at = |name: &str| base.replace(":Home~", &format!(":{name}~"));
        assert_eq!(global_number(base, base), Some(1));
        assert_eq!(
            global_number(&format!("{}~nonce(abc)", at("Home-2")), base),
            Some(2)
        );
        for other in [&at("Home-51"), &at("Home-02"), &at("Homes"), "private", ""] {
            assert_eq!(global_number(other, base), None, "{other}");
        }
    }

    #[test]
    fn reopen_only_from_empty() {
        assert!(reopen_event("h", Some(0), 3, 1).is_some());
        assert!(reopen_event("h", Some(2), 3, 1).is_none());
        assert!(reopen_event("h", None, 3, 1).is_none());
        assert!(reopen_event("h", Some(0), 0, 1).is_none());
    }

    #[test]
    fn labels_are_cleaned() {
        assert_eq!(clean_label("  Chill\u{202E}Crew\n ").unwrap(), "ChillCrew");
        assert!(clean_label("   ").is_err());
        assert_eq!(clean_label(&"x".repeat(100)).unwrap().len(), 40);
    }

    #[test]
    fn form_round_trip() {
        let me = "usr_c1644b5b-3ca4-45b4-97c6-a2a0de70d469";
        let f = HwForm {
            label: "Test".into(),
            world: "https://vrchat.com/home/world/wrld_4cf554b4-430c-4f8f-b53e-1f294eed230b".into(),
            ..HwForm::new_default()
        };
        let (label, inst) = f.build(Some(me)).unwrap();
        assert_eq!(label, "Test");
        assert_eq!(
            inst.location(),
            format!("wrld_4cf554b4-430c-4f8f-b53e-1f294eed230b:Home~hidden({me})~region(eu)")
        );
        assert!(f.build(None).is_err(), "Friends+ needs an owner");
        let hw = Homeworld {
            id: "x".into(),
            label,
            location: inst.location(),
            members: Vec::new(),
            pending_location: None,
            remote: None,
        };
        assert_eq!(
            HwForm::from_homeworld(&hw, Some(me))
                .build(Some(me))
                .unwrap()
                .1,
            inst
        );
    }
}
