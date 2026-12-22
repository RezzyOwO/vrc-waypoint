//! The Waypoint server in the desktop app: the sync thread, the actions behind the
//! buttons, and the dialogs for sharing, inviting and joining.
//!
//! All network calls run on worker threads (`bg`); the UI only shows results. Everything the
//! server sends is validated again before it is saved (see `vrcwaypoint::waypoint`).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use dioxus::prelude::*;
use futures_channel::mpsc::UnboundedSender;
use vrcwaypoint::config::{Config, DiscordPrefs, GlobalMain};
use vrcwaypoint::instance::Instance;
use vrcwaypoint::live;
use vrcwaypoint::sys;
use vrcwaypoint::vrcapi::UserInfo;
use vrcwaypoint::waypoint::{self, CredStore, GlobalNews, Server};
use vrcwaypoint::whereabouts::Watcher;
use vrcwaypoint_shared::rules::{code_from_link_or_text, Role};
use vrcwaypoint_shared::status::Level;
use vrcwaypoint_shared::wire::{
    AdminStats, AnnounceCreate, AnnounceLevel, Announcement, InvitePreview, LiveMsg, PresenceState,
    SyncReq, SyncResp,
};

use crate::icons::{Icon, I};
use crate::settings::{IconBox, Kv, Row, Sec};
use crate::state::*;
use crate::ui::*;

/// Ask the sync thread to run now (after sharing, joining, editing).
pub static SYNC_NOW: AtomicBool = AtomicBool::new(false);

#[derive(Clone)]
struct Me {
    id: String,
    name: String,
    location: String,
}

static ME: Mutex<Option<Me>> = Mutex::new(None);

/// When VRChat's log last named a new place. The log is ahead of VRChat's API, so for a while the
/// API's answer doesn't replace it.
static LOG_SAID: Mutex<Option<Instant>> = Mutex::new(None);
const LOG_LEADS: Duration = Duration::from_secs(60);

fn log_leads() -> bool {
    let said = LOG_SAID.lock().ok().and_then(|t| *t);
    said.is_some_and(|t| t.elapsed() < LOG_LEADS)
}

/// Called whenever the VRChat user changes (login, logout, location update).
pub fn set_me(u: Option<&UserInfo>) {
    if let Ok(mut m) = ME.lock() {
        let before = m.as_ref().map(|m| (m.id.clone(), m.location.clone()));
        *m = u.map(|u| Me {
            id: u.id.clone(),
            name: u.display_name.clone(),
            location: match &before {
                Some((id, l)) if *id == u.id && log_leads() => l.clone(),
                _ => u.location.clone(),
            },
        });
        // entering or leaving an instance: tell the hubs now, also while the slow tray interval runs
        if before.is_some_and(|(_, l)| Some(l) != m.as_ref().map(|m| m.location.clone())) {
            SYNC_NOW.store(true, Ordering::SeqCst);
        }
    }
}

/// Where VRChat's API says I am, once a minute. It also corrects a wrong line in the log.
pub fn confirm_location(id: &str, location: &str) {
    if !log_leads() {
        move_to(Some(id), location);
    }
}

/// Take over a new location and tell the hubs at once.
fn move_to(id: Option<&str>, location: &str) {
    let Ok(mut m) = ME.lock() else { return };
    let Some(m) = m.as_mut() else { return };
    if id.is_none_or(|id| id == m.id) && m.location != location {
        m.location = location.to_owned();
        SYNC_NOW.store(true, Ordering::SeqCst);
    }
}

/// Is the main window on screen? In the tray nobody reads the member list, so syncs get rarer.
static WINDOW_SHOWN: AtomicBool = AtomicBool::new(true);

/// Called when the window is shown or hidden; showing it brings the lists up to date at once.
pub fn set_window_shown(shown: bool) {
    if !WINDOW_SHOWN.swap(shown, Ordering::SeqCst) && shown {
        SYNC_NOW.store(true, Ordering::SeqCst);
    }
}

/// Seconds between syncs in the tray when the server names no number. Shorter than the 150 s
/// after which older servers show someone as offline.
const TRAY_POLL_SECS: u64 = 120;

/// How long to wait after a good sync. `poll` and `idle` come from the server.
fn wait_after_sync(poll: u32, idle: Option<u32>, shared: bool, shown: bool) -> u64 {
    // nothing shared: only the global hub list and the count are wanted; a new global hub should
    // still reach everyone within a couple of minutes
    let open = if shared {
        u64::from(poll).clamp(15, 600)
    } else {
        120
    };
    if shown {
        open
    } else {
        open.max(idle.map_or(TRAY_POLL_SECS, |i| u64::from(i).clamp(60, 900)))
    }
}

/// How long to wait after `fails` failed syncs in a row: 30 s, 1, 2, 4, then every 5 minutes, plus
/// up to a quarter more, so a server that comes back is not hit by every app in the same second.
fn wait_after_failure(fails: u32, spread: f64) -> u64 {
    let base = (30u64 << fails.saturating_sub(1).min(4)).min(300);
    base + (base as f64 * 0.25 * spread.clamp(0.0, 1.0)) as u64
}

fn me() -> Result<Me, String> {
    ME.lock()
        .ok()
        .and_then(|m| m.clone())
        .ok_or_else(|| "Log in to VRChat first; Waypoint uses that name for your hubs.".to_owned())
}

#[derive(Clone, PartialEq, Default)]
pub enum Link {
    /// nothing shared, nothing to do
    #[default]
    Idle,
    Online,
    /// The server wants a Discord account linked first (mandatory).
    DiscordRequired,
    Error(String),
}

#[derive(Clone, PartialEq, Default)]
pub struct WpState {
    pub link: Link,
    /// Short fingerprint of this PC's account key (for the developer list).
    pub fingerprint: String,
    pub developer: bool,
    /// Linked Discord account name (from the server).
    pub discord: String,
    /// Hubs open to everyone, from the server.
    pub globals: Vec<waypoint::GlobalHub>,
    /// Announcements that are running now.
    pub announcements: Vec<Announcement>,
}

pub enum WpMsg {
    Synced(Box<SyncResp>),
    /// Who is around now, pushed by the server: the last sync answer with the change in it.
    Around(Box<SyncResp>),
    State(WpState),
}

/// The push connection, seen from the sync thread.
#[derive(Default)]
struct Push {
    live: Option<live::Live>,
    /// Counts the connections, so a late word from an old one is not taken for the current one.
    number: u32,
    /// Connections in a row that never came up or broke at once.
    fails: u32,
    retry_at: Option<Instant>,
}

impl Push {
    /// Connect if there is no connection and it is time to try.
    fn keep_up(&mut self, srv: &mut Server, tx: &Sender<(u32, live::Event)>) {
        if self.live.is_some() || self.retry_at.is_some_and(|t| Instant::now() < t) {
            return;
        }
        self.number += 1;
        let n = self.number;
        self.live = srv.listen(tx.clone(), move |e| (n, e)).ok();
    }

    /// The connection is gone. Returns how long to wait before the sync that brings what was
    /// missed and connects again; `None` = the next regular one will do.
    fn closed(&mut self, open: Duration) -> Option<Duration> {
        self.live = None;
        if open >= Duration::from_secs(60) {
            // it worked: a new server version, or the network came back
            self.fails = 0;
            self.retry_at = None;
            return Some(Duration::from_millis(1_000 + (spread() * 9_000.0) as u64));
        }
        self.fails = self.fails.saturating_add(1);
        let wait = Duration::from_secs(wait_after_failure(self.fails, spread()));
        self.retry_at = Some(Instant::now() + wait);
        None
    }

    /// Logged out or another account.
    fn stop(&mut self) {
        self.number += 1;
        self.live = None;
        self.retry_at = None;
    }
}

/// 0 to 1, different in every app, so they don't all call the server in the same moment.
fn spread() -> f64 {
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_millis());
    f64::from(ms) / 1000.0
}

fn state_with(before: &WpState, resp: &SyncResp) -> WpState {
    WpState {
        globals: waypoint::globals(resp),
        ..before.clone()
    }
}

fn server(cfg: &Config) -> Result<Server, String> {
    let m = me()?;
    Server::new(&cfg.server.url, &m.id, &m.name).map_err(err_str)
}

// ---------- sync thread ----------

/// Every minute (the server can change that) while at least one hub is shared, every 2
/// minutes otherwise (just the global hub list), less often in the tray or while the server
/// cannot be reached: send my presence, get changed hubs and who
/// is around. In between the server pushes what changes (see `vrcwaypoint::live`), and entering or
/// leaving an instance is reported at once.
pub fn start_sync(tx: UnboundedSender<Msg>) {
    std::thread::Builder::new()
        .name("waypoint-sync".into())
        .spawn(move || {
            let mut next = Instant::now();
            let mut conn: Option<((String, String, String), Server)> = None;
            let mut last_state = WpState::default();
            let mut me_age = 0u32;
            let mut fails = 0u32;
            let (push_tx, push_rx) = std::sync::mpsc::channel();
            let mut push = Push::default();
            let mut last_resp: Option<SyncResp> = None;
            let mut last_counts: Option<LiveMsg> = None;
            let mut was_in: Vec<String> = Vec::new();
            let mut log = Watcher::default();
            loop {
                // a second passes, or something is pushed
                let first = push_rx.recv_timeout(Duration::from_millis(1000)).ok();
                let mut moved = false;
                let mut soon: Option<Duration> = None;
                for (n, e) in first
                    .into_iter()
                    .chain(std::iter::from_fn(|| push_rx.try_recv().ok()))
                {
                    if n != push.number {
                        continue;
                    }
                    match e {
                        live::Event::Open => soon = Some(Duration::ZERO),
                        live::Event::Closed(open) => soon = soon.or(push.closed(open)),
                        live::Event::Msg(LiveMsg::Sync) => {
                            soon = Some(Duration::from_millis((spread() * 1_500.0) as u64));
                        }
                        live::Event::Msg(m) => {
                            if let Some(r) = last_resp.as_mut() {
                                came_or_went(r, &m);
                                moved |= live::apply(r, &m);
                            }
                            if matches!(m, LiveMsg::Counts { .. }) {
                                last_counts = Some(m);
                            }
                        }
                    }
                }
                if let Some(wait) = soon {
                    next = next.min(Instant::now() + wait);
                }
                if let (true, Some(r)) = (moved, &last_resp) {
                    last_state = state_with(&last_state, r);
                    let state = Msg::Wp(WpMsg::State(last_state.clone()));
                    let around = Msg::Wp(WpMsg::Around(Box::new(r.clone())));
                    if tx.unbounded_send(state).is_err() || tx.unbounded_send(around).is_err() {
                        return;
                    }
                }
                if let Some(place) = log.poll() {
                    if let Ok(mut t) = LOG_SAID.lock() {
                        *t = Some(Instant::now());
                    }
                    move_to(None, &place);
                }
                let forced = SYNC_NOW.swap(false, Ordering::SeqCst);
                if !forced && Instant::now() < next {
                    continue;
                }
                let Ok(cfg) = Config::load() else { continue };
                if cfg.server.relink_discord {
                    // logged out: nothing goes to the server until Discord is linked again
                    if last_state.link != Link::DiscordRequired {
                        last_state = WpState {
                            link: Link::DiscordRequired,
                            ..WpState::default()
                        };
                        if tx
                            .unbounded_send(Msg::Wp(WpMsg::State(last_state.clone())))
                            .is_err()
                        {
                            return;
                        }
                    }
                    conn = None;
                    push.stop();
                    last_resp = None;
                    next = Instant::now() + Duration::from_secs(2);
                    continue;
                }
                let Some(m) = ME.lock().ok().and_then(|m| m.clone()) else {
                    next = Instant::now() + Duration::from_secs(3);
                    continue;
                };
                // every hub is online: put hubs that only exist on this PC on the server
                // (older versions kept them local). A failure (offline, hub limit) is tried again
                // at the next round.
                let cfg = if cfg.homeworlds.iter().any(|h| h.remote.is_none()) {
                    for id in cfg
                        .homeworlds
                        .iter()
                        .filter(|h| h.remote.is_none())
                        .map(|h| h.id.clone())
                        .collect::<Vec<_>>()
                    {
                        if let Err(e) = share_hub(id.clone()) {
                            vrcwaypoint::sys::log(&format!("upload hub {id}: {e}"));
                            break;
                        }
                    }
                    Config::load().unwrap_or(cfg)
                } else {
                    cfg
                };
                let shared = cfg.homeworlds.iter().any(|h| h.remote.is_some());
                let key = (cfg.server.url.clone(), m.id.clone(), m.name.clone());
                if conn.as_ref().map(|c| &c.0) != Some(&key) {
                    push.stop();
                    last_resp = None;
                    match Server::new(&cfg.server.url, &m.id, &m.name) {
                        Ok(s) => conn = Some((key, s)),
                        Err(e) => {
                            conn = None;
                            last_state.link = Link::Error(err_str(e));
                            if tx
                                .unbounded_send(Msg::Wp(WpMsg::State(last_state.clone())))
                                .is_err()
                            {
                                return;
                            }
                            next = Instant::now() + Duration::from_secs(30);
                            continue;
                        }
                    }
                }
                let srv = &mut conn.as_mut().expect("set above").1;
                let vrchat = sys::is_running(sys::VRCHAT_EXE);
                let home_in: Vec<String> = cfg
                    .homeworlds
                    .iter()
                    .filter(|_| !cfg.server.hide_home)
                    .filter_map(|h| {
                        let r = h.remote.as_ref()?;
                        let inst = Instance::parse_location(&h.location).ok()?;
                        (vrchat && is_home(&m.location, &inst)).then(|| r.id.clone())
                    })
                    .collect();
                // I came or went: the player count of that hub is out of date
                for h in &cfg.homeworlds {
                    let id = h.remote.as_ref().map(|r| &r.id);
                    if id.is_some_and(|id| home_in.contains(id) != was_in.contains(id)) {
                        crate::state::check_count(&h.id);
                    }
                }
                was_in.clone_from(&home_in);
                // only for a server that knows about instances: an older one refuses the field
                let inside: BTreeMap<String, u32> = last_state
                    .globals
                    .iter()
                    .filter(|g| vrchat && g.place.is_some() && !cfg.server.hide_home)
                    .filter_map(|g| Some((g.id.clone(), global_number(&m.location, &g.location)?)))
                    .collect();
                let req = SyncReq {
                    inside,
                    known: waypoint::known_revs(&cfg),
                    state: if vrchat {
                        PresenceState::InGame
                    } else {
                        PresenceState::Launcher
                    },
                    home_in,
                    appear_offline: cfg.server.appear_offline,
                };
                let wait;
                match srv.sync(&req) {
                    Ok(mut resp) => {
                        fails = 0;
                        // the server reuses its count for a few seconds; a pushed one can be newer
                        if let Some(c) = &last_counts {
                            live::apply(&mut resp, c);
                        }
                        last_resp = Some(resp.clone());
                        if resp.live {
                            push.keep_up(srv, &push_tx);
                        }
                        // The account (developer flag, Discord name) only comes with a login, and a
                        // saved session skips that: ask for it now and then, so a change on the
                        // server (new developer, renamed Discord) reaches the app.
                        me_age += 1;
                        if srv.account.is_none() || me_age >= 10 {
                            me_age = 0;
                            let _ = srv.me();
                        }
                        wait = wait_after_sync(
                            resp.poll_secs,
                            resp.poll_secs_idle,
                            shared,
                            WINDOW_SHOWN.load(Ordering::SeqCst),
                        );
                        let st = WpState {
                            link: Link::Online,
                            fingerprint: srv.fingerprint().unwrap_or_default(),
                            developer: srv.account.as_ref().is_some_and(|a| a.developer),
                            discord: srv
                                .account
                                .as_ref()
                                .map(|a| a.discord_name.clone())
                                .unwrap_or_default(),
                            globals: waypoint::globals(&resp),
                            announcements: resp.announcements.clone(),
                        };
                        if st != last_state {
                            last_state = st.clone();
                            if tx.unbounded_send(Msg::Wp(WpMsg::State(st))).is_err() {
                                return;
                            }
                        }
                        if tx
                            .unbounded_send(Msg::Wp(WpMsg::Synced(Box::new(resp))))
                            .is_err()
                        {
                            return;
                        }
                    }
                    Err(e) => {
                        // offline or the server is down: keep the cached hubs, try again later.
                        // "Link Discord" is not an outage: wait until the user did it.
                        let need = waypoint::is_discord_required(&e);
                        fails = fails.saturating_add(1);
                        wait = if need {
                            3600
                        } else {
                            wait_after_failure(fails, spread())
                        };
                        let st = WpState {
                            link: if need {
                                Link::DiscordRequired
                            } else {
                                Link::Error(err_str(e))
                            },
                            ..last_state.clone()
                        };
                        if st != last_state {
                            last_state = st.clone();
                            if tx.unbounded_send(Msg::Wp(WpMsg::State(st))).is_err() {
                                return;
                            }
                        }
                    }
                }
                next = Instant::now() + Duration::from_secs(wait);
            }
        })
        .expect("spawn waypoint sync thread");
}

/// Handle what the sync thread sent (on the UI side).
pub fn handle(store: AppStore, m: WpMsg) {
    match m {
        WpMsg::State(s) => {
            *crate::state::GLOBALS
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = s.globals.clone();
            if s.link == Link::Online
                && !s.discord.is_empty()
                && store.cfg.peek().server.discord.as_deref() != Some(s.discord.as_str())
            {
                let name = s.discord.clone();
                let _ = store.update_cfg(|c| {
                    // an answer from before a logout must not bring the login back
                    if !c.server.relink_discord {
                        c.server.discord = Some(name);
                    }
                    Ok(())
                });
            }
            let mut wp = store.wp;
            if *wp.peek() != s {
                wp.set(s);
            }
        }
        WpMsg::Synced(mut resp) => {
            if let Ok(g) = GONE.lock() {
                resp.hubs.retain(|h| !g.contains(&h.hub.id));
            }
            crate::status::handle(store, crate::status::StatusMsg::Synced);
            let mut changed = false;
            let mut news = None;
            let before = store.cfg.peek().homeworlds.clone();
            let r = store.update_cfg(|c| {
                // from before a logout or an account deletion: don't bring the hubs back
                if c.server.relink_discord {
                    return Ok(());
                }
                changed = waypoint::apply_sync(c, &resp);
                news = waypoint::follow_global(c, &resp);
                Ok(())
            });
            match news {
                Some(GlobalNews::Moved(n)) => {
                    store.toast(format!("{n} moved to a new place."), false);
                    changed = true;
                }
                Some(GlobalNews::Gone(n)) => {
                    store.toast(format!("{n} is no longer there. Pick another hub."), false);
                }
                None => {}
            }
            if changed {
                if let Some(m) = moved_message(&before, &store.cfg.peek().homeworlds) {
                    store.toast(m, false);
                }
            }
            if let Err(e) = r {
                store.toast(e, true);
            }
            if changed {
                crate::state::REFRESH_COUNTS.store(true, Ordering::SeqCst);
            }
            show_around(store, &resp);
        }
        WpMsg::Around(resp) => show_around(store, &resp),
    }
}

fn show_around(store: AppStore, resp: &SyncResp) {
    let around = waypoint::around(&store.cfg.peek(), resp);
    let mut people = store.people;
    let cur = people.peek().clone();
    if cur.launcher != around.launcher || cur.in_game != around.in_game || cur.home != around.home {
        let mut p = cur;
        p.launcher = around.launcher;
        p.in_game = around.in_game;
        p.home = around.home;
        people.set(p);
    }
}

/// A member entered or left a hub's instance: look at its player count again. `before` is the
/// picture without the change.
fn came_or_went(before: &SyncResp, m: &LiveMsg) {
    let LiveMsg::Presence {
        hub_id,
        account_id,
        state,
    } = m
    else {
        return;
    };
    let was = live::state_of(before, hub_id, account_id);
    let home = Some(PresenceState::Home);
    if (was == home) == (*state == home) {
        return;
    }
    let Ok(cfg) = Config::load() else { return };
    let hub = (cfg.homeworlds.iter()).find(|h| h.remote.as_ref().is_some_and(|r| &r.id == hub_id));
    if let Some(h) = hub {
        crate::state::check_count(&h.id);
    }
}

// ---------- actions (blocking: call through `bg`) ----------

fn load() -> Result<Config, String> {
    Config::load().map_err(err_str)
}

/// Change the config as it is now (not as it was before a slow server call) and sync.
fn change_and_sync(f: impl FnOnce(&mut Config)) -> Result<(), String> {
    change(f)?;
    SYNC_NOW.store(true, Ordering::SeqCst);
    Ok(())
}

fn change<T>(f: impl FnOnce(&mut Config) -> T) -> Result<T, String> {
    Config::update(|c| Ok(f(c)))
        .map(|(_, t)| t)
        .map_err(err_str)
}

/// What to say when somebody else moved a hub.
fn moved_message(
    before: &[vrcwaypoint::config::Homeworld],
    now: &[vrcwaypoint::config::Homeworld],
) -> Option<String> {
    now.iter().find_map(|h| {
        let old = before.iter().find(|b| b.id == h.id)?;
        if h.pending_location.is_some() && h.pending_location != old.pending_location {
            Some(format!(
                "{} was moved to another world. Choose on Home if you want to go along.",
                h.label
            ))
        } else if h.location != old.location {
            Some(format!("{} moved to a new instance.", h.label))
        } else {
            None
        }
    })
}

/// Set to stop a Discord login that is waiting for the browser.
pub static LINK_CANCEL: AtomicBool = AtomicBool::new(false);

fn open_in_browser(url: &str) -> Result<(), String> {
    #[cfg(windows)]
    let r = std::process::Command::new("rundll32.exe")
        .args(["url.dll,FileProtocolHandler", url])
        .spawn();
    #[cfg(not(windows))]
    let r = std::process::Command::new("xdg-open").arg(url).spawn();
    r.map(|_| ())
        .map_err(|e| format!("Could not open your browser: {e}"))
}

/// Log out of Waypoint: end the server session and require Discord to be linked again at the
/// next login. The account key stays, so the same Discord brings the account back.
pub fn logout_waypoint() {
    if let Ok(mut srv) = load().and_then(|c| server(&c)) {
        let _ = srv.logout();
    }
    let _ = change(|c| {
        c.server.discord = None;
        c.server.relink_discord = true;
    });
}

/// Link this PC to a Discord account: open the browser, wait for Discord to send it back,
/// finish on the server. Returns the Discord name.
pub fn link_discord() -> Result<String, String> {
    LINK_CANCEL.store(false, Ordering::SeqCst);
    let cfg = load()?;
    let m = me()?;
    let flow = waypoint::DiscordFlow::begin(&cfg.server.url).map_err(err_str)?;
    open_in_browser(&flow.url)?;
    let proof = flow
        .wait(Duration::from_secs(300), &LINK_CANCEL)
        .map_err(err_str)?;
    let acc = Server::new(&cfg.server.url, &m.id, &m.name)
        .and_then(|mut s| s.link_discord(proof))
        .map_err(err_str)?;
    change_and_sync(|c| {
        c.server.discord = Some(acc.discord_name.clone());
        c.server.relink_discord = false;
    })?;
    Ok(acc.discord_name)
}

/// When the main hub is a global hub: find the instance to go to now, together with everyone else
/// who is on the way, and remember it. `Ok(None)`: the main hub is a normal one. When the server
/// can't be reached the last known instance is used. After `until` nobody is asked any more.
pub fn find_global(until: Instant) -> Result<Option<GlobalMain>, String> {
    let cfg = load()?;
    let Some(main) = cfg.global_main.clone() else {
        return Ok(None);
    };
    let Some(id) = main.id.clone() else {
        return Ok(Some(main)); // from an older version; the next sync names it
    };
    let late = || Instant::now() >= until;
    let my_place = ME
        .lock()
        .ok()
        .and_then(|m| m.as_ref().map(|m| m.location.clone()))
        .filter(|_| sys::is_running(sys::VRCHAT_EXE))
        .and_then(|l| global_number(&l, &main.location));
    let mut vrchat = vrcwaypoint::vrcapi::Client::from_store().ok();
    let found = server(&cfg).map_err(anyhow::Error::msg).and_then(|mut s| {
        waypoint::find_place(
            |req| s.place(&id, req),
            |inst, number, per_instance| {
                // where I am already has room for me
                if late() || my_place == Some(number) {
                    return None;
                }
                let (status, body) = vrchat.as_mut()?.instance_info(inst).ok()?;
                Some(waypoint::room(status, &body, per_instance))
            },
        )
    });
    let (base, number) = match found {
        Ok(f) => f,
        Err(e) => {
            let full = e
                .downcast_ref::<waypoint::ServerError>()
                .is_some_and(|s| s.code == "all_full");
            if full {
                return Err(err_str(e));
            }
            sys::log(&format!("global hub: using the last known instance: {e:#}"));
            return Ok(Some(main));
        }
    };
    let now = GlobalMain {
        location: base.location(),
        number,
        ..main
    };
    change(|c| {
        // unless another hub was picked meanwhile
        if let Some(g) = c.global_main.as_mut().filter(|g| g.id == now.id) {
            g.location.clone_from(&now.location);
            g.number = now.number;
        }
    })?;
    Ok(Some(now))
}

/// Developers only: delete a global hub for everyone.
pub fn delete_global(id: String) -> Result<(), String> {
    let cfg = load()?;
    server(&cfg)?.delete_hub(&id).map_err(err_str)?;
    SYNC_NOW.store(true, Ordering::SeqCst);
    Ok(())
}

/// Developers only: change a global hub for everyone.
pub fn edit_global(
    hub: waypoint::GlobalHub,
    label: String,
    location: String,
    per_instance: Option<u32>,
) -> Result<(), String> {
    let cfg = load()?;
    server(&cfg)?
        .update_global_hub(&hub.id, hub.rev, &label, &location, per_instance)
        .map_err(err_str)?;
    SYNC_NOW.store(true, Ordering::SeqCst);
    Ok(())
}

/// Developers only: create a hub every Waypoint user gets.
pub fn create_global(
    label: String,
    location: String,
    per_instance: Option<u32>,
) -> Result<(), String> {
    let cfg = load()?;
    server(&cfg)?
        .create_global_hub(&label, &location, per_instance)
        .map_err(err_str)?;
    SYNC_NOW.store(true, Ordering::SeqCst);
    Ok(())
}

/// Put a local hub on the server (the server now owns its name and instance).
pub fn share_hub(local_id: String) -> Result<(), String> {
    // one at a time: the sync thread uploads hubs too, and both at once would make two
    static SHARING: Mutex<()> = Mutex::new(());
    let _one = SHARING.lock().unwrap_or_else(|e| e.into_inner());
    let cfg = load()?;
    let hw = cfg
        .homeworlds
        .iter()
        .find(|h| h.id == local_id)
        .ok_or("That hub no longer exists.")?
        .clone();
    if hw.remote.is_some() {
        return Ok(());
    }
    Instance::parse_location(&hw.location)
        .map_err(|e| format!("This hub's home is invalid ({e})."))?;
    let full = server(&cfg)?
        .create_hub(&hw.label, &hw.location)
        .map_err(err_str)?;
    change_and_sync(|c| {
        waypoint::attach(c, &local_id, &full);
    })
}

#[derive(Clone, PartialEq)]
pub struct NewInvite {
    pub code: String,
    pub link: String,
}

pub fn create_invite(local_id: String) -> Result<NewInvite, String> {
    let cfg = load()?;
    let r = cfg
        .homeworlds
        .iter()
        .find(|h| h.id == local_id)
        .and_then(|h| h.remote.clone())
        .ok_or("This hub is not online yet. Try again in a moment.")?;
    let inv = server(&cfg)?
        .create_invite(&r.id, None, None)
        .map_err(err_str)?;
    let code = inv.code.ok_or("The server sent no code.")?;
    let plain: String = code.chars().filter(|c| *c != '-').collect();
    Ok(NewInvite {
        link: format!("{}/i/{plain}", cfg.server.url.trim_end_matches('/')),
        code,
    })
}

pub fn preview(code: String) -> Result<InvitePreview, String> {
    let cfg = load()?;
    Server::new(
        &cfg.server.url,
        "usr_00000000-0000-0000-0000-000000000000",
        "x",
    )
    .map_err(err_str)?
    .preview(&code)
    .map_err(err_str)
}

/// Join with a code or link. Returns the hub's name.
pub fn join(code: String) -> Result<String, String> {
    let full = server(&load()?)?.join(&code).map_err(err_str)?;
    let ok = change(|cfg| {
        if !waypoint::apply_hub(cfg, &full) {
            return false;
        }
        // joining a hub makes it the active one, so Play and Steam's Play button go there
        if let Some(id) = cfg
            .homeworlds
            .iter()
            .find(|h| h.remote.as_ref().is_some_and(|r| r.id == full.hub.id))
            .map(|h| h.id.clone())
        {
            cfg.active = Some(id);
            cfg.global_main = None;
        }
        true
    })?;
    if !ok {
        return Err("The server sent a hub this app cannot use.".into());
    }
    SYNC_NOW.store(true, Ordering::SeqCst);
    Ok(full.hub.name)
}

/// Forget a hub on this PC right away (no network), and say what is left to do on the server.
/// The caller then tells the server in the background with [`tell_server_gone`], so the button
/// feels instant.
/// Server ids of hubs being deleted right now: a sync that lands in between must not bring
/// them back.
static GONE: Mutex<Vec<String>> = Mutex::new(Vec::new());

pub fn forget_hub(local_id: &str) -> Result<Option<vrcwaypoint::config::Remote>, String> {
    let remote = change(|cfg| {
        let remote = cfg
            .homeworlds
            .iter()
            .find(|h| h.id == local_id)
            .and_then(|h| h.remote.clone());
        cfg.homeworlds.retain(|h| h.id != local_id);
        if cfg.active.as_deref() == Some(local_id) {
            cfg.active = cfg.homeworlds.first().map(|h| h.id.clone());
        }
        remote
    })?;
    if let (Some(r), Ok(mut g)) = (&remote, GONE.lock()) {
        g.push(r.id.clone());
    }
    Ok(remote)
}

/// Is this server hub still waiting to be deleted or left (not undone)?
pub fn still_gone(remote_id: &str) -> bool {
    GONE.lock().is_ok_and(|g| g.iter().any(|x| x == remote_id))
}

/// Undo [`forget_hub`]: put the hub back where it was and stop the pending server call.
/// Returns its name.
pub fn undo_forget(hw: vrcwaypoint::config::Homeworld, at: usize) -> Result<String, String> {
    if let (Some(r), Ok(mut g)) = (&hw.remote, GONE.lock()) {
        g.retain(|x| x != &r.id);
    }
    let name = hw.label.clone();
    change(|cfg| {
        if cfg.homeworlds.iter().any(|h| h.id == hw.id) {
            return;
        }
        let at = at.min(cfg.homeworlds.len());
        if cfg.active.is_none() {
            cfg.active = Some(hw.id.clone());
        }
        cfg.homeworlds.insert(at, hw);
    })?;
    Ok(name)
}

/// Owner: delete on the server. Anyone else: leave. Runs after the hub is already gone from
/// this PC; if the server refuses, the next sync brings the hub back and the user is told.
pub fn tell_server_gone(r: vrcwaypoint::config::Remote) -> Result<(), String> {
    let done = |id: &str| {
        if let Ok(mut g) = GONE.lock() {
            g.retain(|x| x != id);
        }
    };
    let cfg = load()?;
    let mut s = match server(&cfg) {
        Ok(s) => s,
        Err(e) => {
            done(&r.id);
            return Err(e);
        }
    };
    let res = if r.role.can_delete_hub() {
        s.delete_hub(&r.id)
    } else {
        s.leave_hub(&r.id)
    };
    done(&r.id);
    match res {
        Ok(()) => Ok(()),
        Err(e) => {
            let gone = e
                .downcast_ref::<waypoint::ServerError>()
                .is_some_and(|se| se.status == 404);
            vrcwaypoint::sys::log(&format!(
                "delete hub {}: server said {e:#} (gone: {gone})",
                r.id
            ));
            if gone {
                Ok(())
            } else {
                SYNC_NOW.store(true, Ordering::SeqCst);
                Err(format!("Could not remove the hub online: {}", err_str(e)))
            }
        }
    }
}

/// Owner or admin: change the shared name and instance.
pub fn edit_remote(local_id: String, label: String, location: String) -> Result<(), String> {
    let cfg = load()?;
    let r = cfg
        .homeworlds
        .iter()
        .find(|h| h.id == local_id)
        .and_then(|h| h.remote.clone())
        .ok_or("That hub is not shared.")?;
    let full = server(&cfg)?
        .update_hub(&r.id, r.rev, Some(&label), Some(&location))
        .map_err(err_str)?;
    change_and_sync(|c| {
        waypoint::apply_hub(c, &full);
        // I made this change myself: no need to ask me about the new world
        waypoint::accept_pending(c, &local_id);
    })
}

/// Go along with a hub that was moved to another world.
pub fn accept_world(local_id: String) -> Result<(), String> {
    change(|c| {
        waypoint::accept_pending(c, &local_id);
    })
}

/// Owner or admin: remove a member from a shared hub, and move it to a new instance if asked.
pub fn kick(local_id: String, usr_id: String, move_hub: bool) -> Result<(), String> {
    let cfg = load()?;
    let r = cfg
        .homeworlds
        .iter()
        .find(|h| h.id == local_id)
        .and_then(|h| h.remote.clone())
        .ok_or("That hub is not shared.")?;
    // Ids are what each app claims, so two accounts can carry the same one. The list shows them
    // as one person, and there is no telling which is real: both go, the real one can come back
    // with a new invite.
    let accounts: Vec<String> = r
        .accounts
        .iter()
        .filter(|(_, u)| **u == usr_id)
        .map(|(a, _)| a.clone())
        .collect();
    if accounts.is_empty() {
        return Err("That member is not on the server list.".into());
    }
    let mut srv = server(&cfg)?;
    for a in &accounts {
        srv.kick(&r.id, a).map_err(err_str)?;
    }
    SYNC_NOW.store(true, Ordering::SeqCst);
    if move_hub {
        renew_instance(&mut srv, &local_id, &r.id)
            .map_err(|e| format!("Removed, but the hub is still in the old instance: {e}"))?;
    }
    Ok(())
}

fn renew_instance(srv: &mut Server, local_id: &str, hub: &str) -> Result<(), String> {
    // the kick changed the hub's rev: ask for the current one first
    let now = srv.hub(hub).map_err(err_str)?;
    let location = waypoint::new_instance(&now.hub.location).map_err(err_str)?;
    let full = srv
        .update_hub(hub, now.hub.rev, None, Some(&location))
        .map_err(err_str)?;
    change_and_sync(|c| {
        waypoint::apply_hub(c, &full);
        waypoint::accept_pending(c, local_id);
    })
}

/// Download everything the server holds about me and save it as a JSON file in the Downloads
/// folder. Returns the file's path.
pub fn export_data() -> Result<String, String> {
    let cfg = load()?;
    let doc = server(&cfg)?.export_data().map_err(err_str)?;
    let text = serde_json::to_string_pretty(&doc).map_err(err_str)?;
    let home = std::env::var_os("USERPROFILE").ok_or("Cannot find your user folder.")?;
    let dir = std::path::Path::new(&home).join("Downloads");
    let dir = if dir.is_dir() { dir } else { home.into() };
    let stamp = vrcwaypoint::config::now_unix();
    let path = dir.join(format!("vrc-waypoint-export-{stamp}.json"));
    std::fs::write(&path, text).map_err(|e| format!("Could not save {}: {e}", path.display()))?;
    Ok(path.display().to_string())
}

/// Open an official legal page (`privacy`, `terms`, `imprint`) in the browser.
pub fn open_legal(page: &str) {
    crate::updater::open_url_string(vrcwaypoint::config::legal_url(page));
}

/// Delete the account on the server, then log out of everything on this PC. `Err`: the server did
/// not confirm it, and nothing changed here. `Ok(Some(_))`: the account is deleted, but something
/// on this PC could not be removed.
pub fn delete_account() -> Result<Option<String>, String> {
    server(&load()?)?.delete_account().map_err(err_str)?;
    // Every step runs, also when another one fails. The config comes first: it stops the sync
    // thread, which would otherwise make a new key.
    let steps = [
        change(forget_account),
        waypoint::KeyringStore.delete().map_err(err_str),
        logout_vrchat(),
    ];
    let failed: Vec<String> = steps.into_iter().filter_map(Result::err).collect();
    Ok((!failed.is_empty()).then(|| failed.join(" ")))
}

/// The account is gone: drop its hubs, and ask for Discord at the next login.
fn forget_account(cfg: &mut Config) {
    cfg.server.discord = None;
    cfg.server.relink_discord = true;
    cfg.homeworlds.retain(|h| h.remote.is_none());
    if cfg
        .active
        .as_ref()
        .is_some_and(|a| !cfg.homeworlds.iter().any(|h| &h.id == a))
    {
        cfg.active = cfg.homeworlds.first().map(|h| h.id.clone());
    }
}

/// End the session at VRChat (best effort) and remove it from this PC.
pub fn logout_vrchat() -> Result<(), String> {
    if let Ok(mut c) = vrcwaypoint::vrcapi::Client::from_store() {
        let _ = c.logout();
    }
    vrcwaypoint::vrcapi::store::delete().map_err(err_str)
}

// ---------- admin (developers) ----------

pub fn admin_stats() -> Result<AdminStats, String> {
    server(&load()?)?.admin_stats().map_err(err_str)
}

pub fn announce(req: AnnounceCreate) -> Result<(), String> {
    server(&load()?)?
        .announce(&req)
        .map(|_| ())
        .map_err(err_str)?;
    // the new message should reach this PC at once
    SYNC_NOW.store(true, Ordering::SeqCst);
    Ok(())
}

pub fn remove_announcement(id: String) -> Result<(), String> {
    server(&load()?)?
        .remove_announcement(&id)
        .map_err(err_str)?;
    SYNC_NOW.store(true, Ordering::SeqCst);
    Ok(())
}

/// Open an announcement's link in the default browser. Only plain `https://` links.
fn open_https(url: &str) {
    if url.starts_with("https://") && !url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        let _ = std::process::Command::new("rundll32.exe")
            .args(["url.dll,FileProtocolHandler", url])
            .spawn();
    }
}

pub fn fingerprint() -> Result<String, String> {
    let cfg = load()?;
    // the claim is only needed to log in; the key alone gives the fingerprint
    let m = me().unwrap_or(Me {
        id: "usr_00000000-0000-0000-0000-000000000000".into(),
        name: "x".into(),
        location: String::new(),
    });
    Server::new(&cfg.server.url, &m.id, &m.name)
        .and_then(|mut s| s.fingerprint())
        .map_err(err_str)
}

/// May this role edit, invite, etc.? Local hubs: yes.
pub fn role_of(hw: &vrcwaypoint::config::Homeworld) -> Option<Role> {
    hw.remote.as_ref().map(|r| r.role)
}

// ---------- UI ----------

/// The live part of the invite dialog.
#[component]
pub fn InviteOnline(crew: String) -> Element {
    let store = use_context::<AppStore>();
    let hw = store
        .cfg
        .read()
        .homeworlds
        .iter()
        .find(|h| h.id == crew)
        .cloned();
    let Some(hw) = hw else { return rsx! {} };
    let mut busy = use_signal(|| false);
    let mut made = use_signal(|| None::<NewInvite>);
    let mut copied = use_signal(|| 0u8);
    let role = role_of(&hw);
    let id = hw.id.clone();

    let share = {
        let id = id.clone();
        move |_| {
            let id = id.clone();
            busy.set(true);
            spawn(async move {
                // one press does it all: share the hub, then make the first invite
                let r = bg(move || {
                    share_hub(id.clone())?;
                    create_invite(id)
                })
                .await;
                busy.set(false);
                let _ = store.update_cfg(|_| Ok(()));
                match r {
                    Ok(n) => made.set(Some(n)),
                    Err(e) => store.toast(e, true),
                }
            });
        }
    };
    let make = {
        let id = id.clone();
        move |_| {
            let id = id.clone();
            busy.set(true);
            spawn(async move {
                let r = bg(move || create_invite(id)).await;
                busy.set(false);
                match r {
                    Ok(n) => made.set(Some(n)),
                    Err(e) => store.toast(e, true),
                }
            });
        }
    };
    let mut copy = move |which: u8, text: String| match copy_text(&text) {
        Ok(()) => {
            copied.set(which);
            spawn(async move {
                tokio::time::sleep(Duration::from_millis(1800)).await;
                copied.set(0);
            });
        }
        Err(e) => store.toast(e, true),
    };

    rsx! {
        section { class: "inv-card", style: "--i: 0",
            div { class: "inv-head",
                span { class: "inv-label", "Invite link and code" }
            }
            match (role, made()) {
                (None, _) => rsx! {
                    p { class: "inv-desc", "This hub is not online yet. Waypoint puts every hub online by itself; if that has not worked, try again here and you get the first invite right away." }
                    div { class: "btns",
                        Button { disabled: busy(), onclick: share, Icon { i: I::Cloud } "Put online and invite" }
                    }
                },
                (Some(r), _) if !r.can_invite() => rsx! {
                    p { class: "inv-desc", "Ask the owner or an admin of this hub for an invite." }
                },
                (Some(_), None) => rsx! {
                    p { class: "inv-desc", "Make a link or code for a friend. It works for 7 days and 10 people, and you can make a new one any time." }
                    div { class: "btns",
                        Button { disabled: busy(), onclick: make, Icon { i: I::Link } "Create invite" }
                    }
                },
                (Some(_), Some(n)) => {
                    let (code, link) = (n.code.clone(), n.link.clone());
                    let (c2, l2) = (code.clone(), link.clone());
                    rsx! {
                        div { class: "inv-code selectable", "aria-label": "Invite code", span { class: "inv-prefix", "{code}" } }
                        div { class: "btns",
                            Button { variant: Variant::Secondary, onclick: move |_| copy(1, l2.clone()), Icon { i: if copied() == 1 { I::Check } else { I::Copy } } if copied() == 1 { "Copied" } else { "Copy invite link" } }
                            Button { variant: Variant::Outline, onclick: move |_| copy(2, c2.clone()), if copied() == 2 { "Copied" } else { "Copy code" } }
                        }
                        p { class: "inv-note",
                            Icon { i: I::Users, size: 14 }
                            span { "Friends open the link, or choose Join a hub and paste the code. Both of you need VRC Waypoint." }
                        }
                    }
                }
            }
        }
    }
}

/// Is this text an invite (link or code) rather than a VRChat launch link?
pub fn looks_like_invite(text: &str) -> bool {
    let t = text.trim();
    !t.contains("wrld_") && !t.starts_with("vrchat:") && code_from_link_or_text(t).is_some()
}

/// The Join a hub dialog. One field takes an invite link, an invite code or a plain VRChat home
/// link. What was pasted is recognised as you type: an invite shows the hub and who made it, a
/// VRChat link shows the world. A plain link becomes a local hub named after its world.
#[component]
pub fn JoinDialog(onclose: EventHandler<()>) -> Element {
    let mut store = use_context::<AppStore>();
    // opened by an invite link in the browser: the code is filled in, the click stays the user's
    let mut text = use_signal(|| {
        let mut waiting = store.join_code;
        let code = waiting.peek().clone();
        if code.is_some() {
            waiting.set(None);
        }
        code.map(|c| vrcwaypoint_shared::rules::format_invite_code(&c))
            .unwrap_or_default()
    });
    let mut error = use_signal(|| None::<String>);
    let mut busy = use_signal(|| false);

    let code = use_memo(move || {
        let t = text.read().clone();
        if looks_like_invite(&t) {
            code_from_link_or_text(&t)
        } else {
            None
        }
    });
    let wid = use_memo(move || {
        let t = text.read().clone();
        let t = t.trim();
        if t.is_empty() || code().is_some() || Instance::parse_any(t).is_err() {
            return None;
        }
        extract_world_id(t).ok().map(|w| w.to_string())
    });
    let invite = use_resource(move || {
        let c = code();
        async move {
            let c = c?;
            Some(bg(move || preview(c)).await)
        }
    });
    let world = use_resource(move || {
        let id = wid();
        async move {
            let id = id?;
            let cached = store.worlds.peek().get(&id).cloned();
            let r = match cached {
                Some(w) => Ok(w),
                None => {
                    let id2 = id.clone();
                    bg(move || fetch_world(&id2)).await
                }
            };
            if let Ok(w) = &r {
                if store.worlds.peek().get(&w.id) != Some(w) {
                    crate::images::prefetch(crate::images::world_keys(w.image.clone()));
                    let mut worlds = store.worlds;
                    worlds.write().insert(w.id.clone(), w.clone());
                }
            }
            Some(r)
        }
    });

    let invite_ok = matches!(&*invite.read_unchecked(), Some(Some(Ok(_))));
    let link_ok = wid().is_some();
    let ready = !busy() && (invite_ok || link_ok);

    let mut submit = move || {
        if busy() {
            return;
        }
        error.set(None);
        if let Some(c) = code() {
            busy.set(true);
            spawn(async move {
                let r = bg(move || join(c)).await;
                busy.set(false);
                match r {
                    Ok(name) => {
                        let mut cfg = store.cfg;
                        if let Ok(fresh) = Config::load() {
                            cfg.set(fresh);
                        }
                        store.editor.set(None);
                        store.toast(format!("Joined {name}."), false);
                    }
                    Err(e) => error.set(Some(e)),
                }
            });
        } else if let Some(id) = wid() {
            let name = store
                .worlds
                .peek()
                .get(&id)
                .map(|w| w.name.clone())
                .unwrap_or_else(|| "Home hub".to_owned());
            let r = clean_label(&name)
                .or_else(|_| clean_label("Home hub"))
                .and_then(|label| {
                    let inst =
                        Instance::parse_any(text.read().trim()).map_err(|e| e.to_string())?;
                    save_homeworld(store, None, label, &inst).map(|_| ())
                });
            match r {
                Ok(()) => {
                    store.editor.set(None);
                    store.toast("Hub added.", false);
                }
                Err(e) => error.set(Some(e)),
            }
        }
    };
    let paste = move |_| {
        if let Ok(t) = arboard::Clipboard::new().and_then(|mut c| c.get_text()) {
            text.set(t.chars().take(512).collect());
            error.set(None);
        }
    };
    let unknown = text.read().trim().chars().count() >= 12 && code().is_none() && wid().is_none();
    let action = if invite_ok { "Join hub" } else { "Add hub" };

    rsx! {
        Dialog { title: "Join a hub", class: "hubm joinm", onclose: move |_| onclose.call(()),
            div { class: "hm-head",
                span { class: "hm-badge", Icon { i: I::UserPlus, size: 16 } }
                div {
                    div { class: "hm-title", "Join a hub" }
                    div { class: "hm-sub", "Paste the invite a friend sent you, or a VRChat instance link." }
                }
            }
            div { class: "jm-field",
                div { class: "jm-input",
                    span { class: "jm-lead", Icon { i: I::Link, size: 16 } }
                    input {
                        class: "dx-input",
                        r#type: "text",
                        value: "{text}",
                        placeholder: "Invite link or code",
                        maxlength: "512",
                        onmounted: crate::ui::focus_soon,
                        spellcheck: "false",
                        oninput: move |e| { text.set(e.value()); error.set(None); },
                        onkeydown: move |e: KeyboardEvent| if e.key() == Key::Enter && ready { submit() },
                    }
                    button { class: "jm-paste", r#type: "button", onclick: paste, "Paste" }
                }
                div { class: "jm-help", "ABCDE-FGHJK, an invite link, or a vrchat://launch link" }
            }
            div { class: "jm-slot",
                if let Some(Some(r)) = &*invite.read_unchecked() {
                    match r {
                        Ok(p) => rsx! {
                            div { class: "jm-card",
                                span { class: "jm-av", "{initials(&p.hub_name)}" }
                                div { class: "jm-text",
                                    div { class: "jm-name ellip", "{p.hub_name}" }
                                    div { class: "jm-meta ellip", "Made by {p.owner_name} · {p.member_count} members" }
                                }
                                span { class: "jm-tag", "Invite" }
                            }
                            p { class: "jm-note", "Members see your VRChat name and you see theirs. Each name is what that person's app reports; Waypoint cannot check it." }
                        },
                        Err(e) => rsx! { p { class: "err jm-in", "{e}" } },
                    }
                } else if code().is_some() {
                    div { class: "jm-card jm-wait", span { class: "spinner sm" } "Checking the invite…" }
                } else if let Some(r) = wid().and_then(|_| world.read_unchecked().clone().flatten()) {
                    match r {
                        Ok(w) => rsx! {
                            div { class: "jm-card",
                                div { class: "jm-pic",
                                    if let Some(k) = w.image.clone() {
                                        img { key: "{k}", src: "/img/{k}", alt: "", draggable: "false", decoding: "async" }
                                    } else {
                                        Icon { i: I::Image, size: 18 }
                                    }
                                }
                                div { class: "jm-text",
                                    div { class: "jm-name ellip", "{w.name}" }
                                    div { class: "jm-meta ellip", "by {w.author}" }
                                }
                                span { class: "jm-tag", "VRChat link" }
                            }
                            p { class: "jm-note", "Added to your hubs under the world's name and put on the Waypoint server, so you can invite friends." }
                        },
                        Err(e) => rsx! { p { class: "err jm-in", "{e}" } },
                    }
                } else if wid().is_some() {
                    div { class: "jm-card jm-wait", span { class: "spinner sm" } "Looking up the world…" }
                } else if unknown {
                    p { class: "err jm-in", "That is not an invite or a VRChat instance link." }
                } else {
                    div { class: "jm-idle",
                        div { class: "jm-step", Icon { i: I::UserPlus, size: 14 } span { "Invite link or code from a friend. Keeps the hub in sync." } }
                        div { class: "jm-step", Icon { i: I::Globe, size: 14 } span { "A VRChat instance link (vrchat://launch) makes a new hub of your own." } }
                    }
                }
                if let Some(e) = error() { p { class: "err jm-in", "{e}" } }
            }
            div { class: "btns end",
                Button { variant: Variant::Outline, onclick: move |_| crate::ui::dismiss(move || onclose.call(())), "Cancel" }
                Button { disabled: !ready, onclick: move |_| submit(),
                    if busy() { span { class: "spinner sm" } }
                    "{action}"
                }
            }
        }
    }
}

/// Is the Discord link missing? It is mandatory: without it the app only asks for it.
pub fn discord_needed(store: AppStore) -> bool {
    let linked = store.cfg.read().server.discord.is_some();
    let link = store.wp.read().link.clone();
    link == Link::DiscordRequired || (!linked && link != Link::Online)
}

/// Full-window screen until a Discord account is linked.
#[component]
pub fn DiscordGate() -> Element {
    let store = use_context::<AppStore>();
    let mut busy = use_signal(|| false);
    let mut err = use_signal(|| None::<String>);
    let offline = match &store.wp.read().link {
        Link::Error(e) => Some(e.clone()),
        _ => None,
    };
    let link_it = move |_| {
        busy.set(true);
        err.set(None);
        spawn(async move {
            let r = bg(link_discord).await;
            busy.set(false);
            match r {
                Ok(name) => {
                    store.toast(format!("Linked to Discord as {name}."), false);
                    SYNC_NOW.store(true, Ordering::SeqCst);
                }
                Err(e) => err.set(Some(e)),
            }
        });
    };
    let animated = crate::ui::motion(store.cfg.read().ui.animations);
    let net = crate::views::gate_net(animated);
    rsx! {
        // below the update window (z 3000), so an update can always be installed from here; above
        // the app, and under the VRChat gate so that one can fade out onto this screen
        div { class: "gate", style: "z-index: 2900;",
            div { class: "gate-bg", "aria-hidden": "true",
                div { class: "gate-net", dangerous_inner_html: "{net}" }
                for d in crate::views::gate_dots() {
                    span { key: "{d.0}", class: "gate-dot", style: "{d.1}" }
                }
            }
            crate::views::DragFill {}
            div { class: "gate-shell",
                div { class: "gate-main",
                    div { class: "gate-brand g-in",
                        span { class: "gate-mark", Icon { i: I::Logo, size: 30 } }
                        span { class: "gate-name", "VRC " b { "Waypoint" } }
                    }
                    h1 { class: "g-in", "Link your Discord" }
                    p { class: "gate-sub g-in", "Your Discord account is your Waypoint identity, so your hubs follow you to a new PC." }
                    if let Some(o) = offline {
                        p { class: "gate-error", role: "alert", "{o}" }
                        p { class: "gate-hint", "Waypoint needs to reach its server once to link your Discord." }
                    }
                    if let Some(e) = err() { p { class: "gate-error", role: "alert", "{e}" } }
                    div { class: "btns gate-btns g-in",
                        if busy() {
                            Button { variant: Variant::Outline, onclick: move |_| LINK_CANCEL.store(true, Ordering::SeqCst), "Cancel" }
                        } else {
                            Button { onclick: link_it, Icon { i: I::Link, size: 16 } "Link Discord" }
                        }
                    }
                    if busy() { p { class: "gate-sub", role: "status", "Waiting for Discord in your browser…" } }
                    div { class: "gate-foot g-in",
                        span {
                            "By linking you confirm that you are 18 or older and accept the "
                            a { class: "gate-link", href: "#", onclick: move |ev| { ev.prevent_default(); open_legal("terms"); }, "terms" }
                            ". What happens with your data is in the "
                            a { class: "gate-link", href: "#", onclick: move |ev| { ev.prevent_default(); open_legal("privacy"); }, "privacy policy" }
                            "."
                        }
                    }
                }
                aside { class: "gate-side",
                    div { class: "gate-side-mark", Icon { i: I::Logo, size: 84 } }
                    h2 { "What Waypoint sees" }
                    p { class: "gate-sub", "Only what it needs to recognise you on any PC." }
                    ul { class: "gate-points",
                        li { span { class: "gp-ico", Icon { i: I::UserCheck, size: 16 } } "Your Discord name and id" }
                        li { span { class: "gp-ico", Icon { i: I::Lock, size: 16 } } "No email, no servers, no messages" }
                        li { span { class: "gp-ico", Icon { i: I::Shield, size: 16 } } "Your VRChat password is never stored" }
                    }
                }
            }
        }
    }
}

/// Hub counts for the Account page: (all, created by me, joined from others).
pub fn hub_counts(cfg: &Config) -> (usize, usize, usize) {
    let all = cfg.homeworlds.len();
    let joined = cfg
        .homeworlds
        .iter()
        .filter(|h| h.remote.as_ref().is_some_and(|r| r.role != Role::Owner))
        .count();
    (all, all - joined, joined)
}

/// `1a2b-3c4d-5e6f-7a8b` -> `1a2b-\u{2022}\u{2022}\u{2022}\u{2022}-\u{2022}\u{2022}\u{2022}\u{2022}-7a8b`
fn mask_key(fp: &str) -> String {
    let parts: Vec<&str> = fp.split('-').collect();
    if parts.len() < 3 {
        return "\u{2022}\u{2022}\u{2022}\u{2022}".to_owned();
    }
    let mid = parts[1..parts.len() - 1]
        .iter()
        .map(|p| "\u{2022}".repeat(p.chars().count()))
        .collect::<Vec<_>>()
        .join("-");
    format!("{}-{}-{}", parts[0], mid, parts[parts.len() - 1])
}

/// Settings > Account: Discord, account key and server status as three cards.
#[component]
pub fn Connections() -> Element {
    let store = use_context::<AppStore>();
    let wp = store.wp.read().clone();
    let mut fp = use_signal(String::new);
    let mut reveal = use_signal(|| false);
    use_hook(move || {
        spawn(async move {
            if let Ok(f) = bg(fingerprint).await {
                fp.set(f);
            }
        });
    });
    let shown_fp = if wp.fingerprint.is_empty() {
        fp()
    } else {
        wp.fingerprint.clone()
    };
    let discord = if wp.discord.is_empty() {
        store.cfg.read().server.discord.clone().unwrap_or_default()
    } else {
        wp.discord.clone()
    };
    let linked = !discord.is_empty();
    let discord_name = discord.trim_start_matches('@').to_owned();
    let (status, bad) = match &wp.link {
        Link::Idle => ("Not used yet".to_owned(), false),
        Link::Online => ("Connected".to_owned(), false),
        Link::DiscordRequired => ("Discord is not linked yet".to_owned(), true),
        Link::Error(e) => (format!("Not connected: {e}"), true),
    };
    let online = matches!(wp.link, Link::Online);
    let url = store.cfg.read().server.url.clone();
    let host = url
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_end_matches('/')
        .to_owned();
    let key_text = if reveal() {
        shown_fp.clone()
    } else {
        mask_key(&shown_fp)
    };
    rsx! {
        Sec { title: "Connections",
            div { class: "s-row",
                IconBox { icon: I::MessageCircle }
                div { class: "s-tx",
                    div { class: "s-t selectable ellip", "Discord" if linked { " · {discord_name}" } }
                    div { class: "s-d", "Shows next to your name in hubs and brings your hubs back on a new PC." }
                }
                span { class: "s-state", "data-tone": if linked { "ok" } else { "off" }, span { class: "s-dot" } if linked { "Linked" } else { "Not linked" } }
            }
            div { class: "s-row",
                IconBox { icon: I::KeyRound }
                div { class: "s-tx",
                    div { class: "s-t ellip", "Account key " span { class: "mono selectable", "{key_text}" } }
                    div { class: "s-d", "Share it only with developers who ask."
                        if wp.developer { " You are a developer." }
                    }
                }
                div { class: "s-ctl",
                    button {
                        class: "acct-ib",
                        r#type: "button",
                        title: if reveal() { "Hide" } else { "Show" },
                        "aria-label": if reveal() { "Hide the account key" } else { "Show the account key" },
                        onclick: move |_| reveal.set(!reveal()),
                        Icon { i: if reveal() { I::EyeOff } else { I::Eye }, size: 15 }
                    }
                    button {
                        class: "acct-ib",
                        r#type: "button",
                        title: "Copy",
                        "aria-label": "Copy the account key",
                        disabled: shown_fp.is_empty(),
                        onclick: {
                            let k = shown_fp.clone();
                            move |_| match copy_text(&k) {
                                Ok(()) => store.toast("Account key copied.", false),
                                Err(e) => store.toast(e, true),
                            }
                        },
                        Icon { i: I::Copy, size: 15 }
                    }
                }
            }
            div { class: "s-row", title: "{url}",
                IconBox { icon: I::Server }
                div { class: "s-tx",
                    div { class: "s-t", "Waypoint server" }
                    div { class: "s-d mono selectable ellip", "{host}" }
                    if bad { div { class: "s-d err", "{status}" } }
                }
                span { class: "s-state", "data-tone": if bad { "down" } else if online { "ok" } else { "off" }, span { class: "s-dot" } if online { "Online" } else if bad { "Problem" } else { "Idle" } }
            }
        }
    }
}

/// Settings > Account: the hubs I am in.
#[component]
pub fn AccountHubs() -> Element {
    let store = use_context::<AppStore>();
    let hubs = store.cfg.read().homeworlds.clone();
    let (_, created, _) = hub_counts(&store.cfg.read());
    let more = hubs.len().saturating_sub(3);
    let note = format!(
        "{created} of {} created",
        vrcwaypoint_shared::rules::MAX_OWNED_HUBS
    );
    rsx! {
        Sec { title: "Your hubs", note,
            if hubs.is_empty() {
                Row { icon: I::Users, title: "No hubs yet", desc: "Create one from Home or the Hubs page." }
            }
            for hw in hubs.iter().take(3) {
                {
                    let role = hw.remote.as_ref().map(|r| r.role);
                    let people = hw.remote.as_ref().map(|r| r.accounts.len()).unwrap_or(hw.members.len());
                    let chip = match role {
                        Some(Role::Owner) | None => "Owner",
                        Some(Role::Admin) => "Admin",
                        _ => "Member",
                    };
                    rsx! {
                        div { key: "{hw.id}", class: "s-row",
                            IconBox { icon: I::Users }
                            div { class: "s-tx",
                                div { class: "s-t ellip", "{hw.label}" }
                                div { class: "s-d", "{people} members" }
                            }
                            span { class: "s-chip", "{chip}" }
                        }
                    }
                }
            }
            if more > 0 {
                p { class: "s-note", "{more} more on the Hubs page." }
            } else if !hubs.is_empty() {
                p { class: "s-note", "Invite people and change your hubs on the Hubs page." }
            }
        }
    }
}

/// Rich Presence on its own switch, and what it may say.
#[component]
fn DiscordPrivacy(prefs: DiscordPrefs, appear: bool) -> Element {
    let store = use_context::<AppStore>();
    let on = prefs.enabled && !appear;
    let save = move |f: fn(&mut DiscordPrefs, bool), v: bool| {
        if let Err(e) = store.update_cfg(|c| {
            f(&mut c.discord, v);
            Ok(())
        }) {
            store.toast(e, true);
        }
    };
    rsx! {
        Sec { title: "Discord Rich Presence",
            Row { icon: I::MessageCircle, title: "Show on Discord", desc: if appear { "Off while you appear offline." } else { "Your hubs still see you when this is off." },
                Switch { checked: on, disabled: appear, label: "Show Waypoint on Discord", onchange: move |v| save(|d, v| d.enabled = v, v) }
            }
            Row { icon: I::Radio, title: "What you are doing", desc: "In the launcher, in VRChat or at home.",
                Switch { checked: prefs.show_activity, disabled: !on, label: "Show what I am doing on Discord", onchange: move |v| save(|d, v| d.show_activity = v, v) }
            }
            Row { icon: I::House, title: "Hub name", desc: "The name of your main hub.",
                Switch { checked: prefs.show_hub, disabled: !on, label: "Show hub name on Discord", onchange: move |v| save(|d, v| d.show_hub = v, v) }
            }
            Row { icon: I::Users, title: "People in the hub", desc: "Needs your activity and the hub name.",
                Switch { checked: prefs.show_people, disabled: !on || !prefs.show_activity || !prefs.show_hub, label: "Show how many people are in the hub on Discord", onchange: move |v| save(|d, v| d.show_people = v, v) }
            }
            Row { icon: I::Clock, title: "Elapsed time", desc: "How long you have been at it.",
                Switch { checked: prefs.show_time, disabled: !on, label: "Show elapsed time on Discord", onchange: move |v| save(|d, v| d.show_time = v, v) }
            }
            if !crate::discord::DOWNLOAD_URL.is_empty() {
                Row { icon: I::Download, title: "Download button", desc: "Adds a \"Get VRC Waypoint\" button.",
                    Switch { checked: prefs.show_button, disabled: !on, label: "Show download button on Discord", onchange: move |v| save(|d, v| d.show_button = v, v) }
                }
            }
        }
    }
}

/// An example of the Discord profile card with the current choices, made by the same code that
/// fills the real one.
#[component]
fn DiscordPreview(prefs: DiscordPrefs, appear: bool) -> Element {
    let store = use_context::<AppStore>();
    let hub = store
        .active_peek()
        .map(|(h, _)| h.label)
        .filter(|l| !l.trim().is_empty())
        .unwrap_or_else(|| "My hub".to_owned());
    let a = crate::discord::build(
        &prefs,
        crate::discord::Kind::Home,
        Some(hub),
        Some((2, 5)),
        0,
    );
    let people = a
        .party
        .map(|(n, max)| format!(" ({n} of {max})"))
        .unwrap_or_default();
    rsx! {
        Sec { title: "On your Discord profile", note: "Example",
            div { class: "s-rpc",
                if prefs.enabled && !appear {
                    span { class: "s-rpc-art", Icon { i: I::Logo, size: 30 } }
                    div { class: "s-tx",
                        div { class: "s-t", "VRC Waypoint" }
                        if let Some(k) = a.kind { div { class: "s-rpc-l", "{k.details()}" } }
                        if let Some(s) = a.state { div { class: "s-rpc-l", "{s}{people}" } }
                        if a.start.is_some() { div { class: "s-rpc-l", "12:34 elapsed" } }
                    }
                } else {
                    span { class: "s-mut", "Nothing about Waypoint is shown." }
                }
            }
        }
    }
}

/// Settings > Privacy: what my hubs and Discord can see, each with its own switches, how I am
/// signed in, and my data.
#[component]
pub fn PrivacySettings() -> Element {
    let store = use_context::<AppStore>();
    let mut busy = use_signal(|| false);
    let server = store.cfg.read().server.clone();
    let rpc = store.cfg.read().discord.clone();
    let (appear, hide_home) = (server.appear_offline, server.hide_home);
    let in_instance = !(appear || hide_home);
    let save = move |f: fn(&mut Config, bool), v: bool| {
        store
            .update_cfg(|c| {
                f(c, v);
                Ok(())
            })
            .map_err(|e| store.toast(e, true))
            .is_ok()
    };
    // the hubs should see it now, not at the next round
    let save_sync = move |f: fn(&mut Config, bool), v: bool| {
        if save(f, v) {
            SYNC_NOW.store(true, Ordering::SeqCst);
        }
    };
    rsx! {
        div { class: "s-three s-priv",
            div { class: "s-col",
                Sec { title: "Your hubs",
                    Row { icon: I::EyeOff, title: "Appear offline", desc: "Hides you from your hubs and from Discord.",
                        Switch { checked: appear, label: "Appear offline", onchange: move |v| save_sync(|c, v| c.server.appear_offline = v, v) }
                    }
                    Row { icon: I::MapPin, title: "Hide in the hub's world", desc: "You stay online, but not shown as in the instance.",
                        Switch { checked: hide_home, label: "Hide when I am in the hub's world", onchange: move |v| save_sync(|c, v| c.server.hide_home = v, v) }
                    }
                }
                Sec { title: "What your hubs see",
                    Kv { label: "Online status",
                        span { class: "s-state", "data-tone": if appear { "off" } else { "ok" }, span { class: "s-dot" } if appear { "Hidden" } else { "Shown" } }
                    }
                    Kv { label: "In the hub's world",
                        span { class: "s-state", "data-tone": if in_instance { "ok" } else { "off" }, span { class: "s-dot" } if in_instance { "Shown" } else { "Hidden" } }
                    }
                    Kv { label: "Discord name",
                        span { class: "s-state", "data-tone": "off", span { class: "s-dot" } "Never shown" }
                    }
                }
            }
            DiscordPrivacy { prefs: rpc.clone(), appear }
            div { class: "s-col",
                DiscordPreview { prefs: rpc, appear }
                Sec { title: "Sign-in and security",
                    Kv { label: "VRChat password", "Never saved" }
                    Kv { label: "VRChat session", "Only on this PC" }
                    Kv { label: "Your login goes to", "VRChat only" }
                }
            }
        }
        section { class: "s-sec",
            h3 { class: "s-h", "Your data" }
            div { class: "s-three",
                button {
                    class: "s-card s-act",
                    r#type: "button",
                    disabled: busy(),
                    onclick: move |_| {
                        busy.set(true);
                        spawn(async move {
                            match bg(export_data).await {
                                Ok(path) => store.toast(format!("Saved to {path}"), false),
                                Err(e) => store.toast(e, true),
                            }
                            busy.set(false);
                        });
                    },
                    IconBox { icon: I::Download }
                    div { class: "s-tx",
                        div { class: "s-t", "Export my data" }
                        div { class: "s-d", "Everything held about you, as JSON" }
                    }
                    Icon { i: I::Download, size: 15 }
                }
                button { class: "s-card s-act", r#type: "button", onclick: move |_| open_legal("privacy"),
                    IconBox { icon: I::FileText }
                    div { class: "s-tx",
                        div { class: "s-t", "Privacy policy" }
                        div { class: "s-d", "What is stored and who sees it" }
                    }
                    Icon { i: I::ExternalLink, size: 15 }
                }
                button { class: "s-card s-act", r#type: "button", onclick: move |_| open_legal("terms"),
                    IconBox { icon: I::BookOpen }
                    div { class: "s-tx",
                        div { class: "s-t", "Terms of use" }
                        div { class: "s-d", "The rules for using Waypoint" }
                    }
                    Icon { i: I::ExternalLink, size: 15 }
                }
            }
        }
    }
}

/// The phrase that must be typed to delete the Waypoint account.
const DELETE_PHRASE: &str = "I WANT TO DELETE MY ACCOUNT";

/// Settings > Account: the danger zone; deleting asks in a modal.
#[component]
pub fn DangerZone() -> Element {
    let store = use_context::<AppStore>();
    let mut modal = use_signal(|| false);
    let mut typed = use_signal(String::new);
    let mut busy = use_signal(|| false);
    let ready = typed().trim() == DELETE_PHRASE && !busy();
    let mut close = move || {
        // the answer decides what happens next
        if !busy() {
            modal.set(false);
            typed.set(String::new());
        }
    };
    rsx! {
        Sec { title: "Danger zone",
            Row { title: "Delete Waypoint account", desc: "Deletes your account on the server and logs you out. Your VRChat account is not touched.",
                Button { variant: Variant::Destructive, size: Size::Sm, onclick: move |_| modal.set(true), Icon { i: I::Trash } "Delete account" }
            }
        }
        if modal() {
            Dialog {
                title: "Delete your Waypoint account?",
                description: "This deletes your account on the server. Hubs you own pass to another member; a hub with nobody else in it is deleted. You are logged out of VRChat and Discord in this app, and your shared hubs are removed from this PC. It cannot be undone.",
                onclose: move |_| close(),
                p { class: "set-note", "Type " span { class: "mono selectable", "{DELETE_PHRASE}" } " to confirm." }
                TextInput { value: typed(), maxlength: 64, autofocus: true, placeholder: DELETE_PHRASE, oninput: move |v| typed.set(v) }
                div { class: "btns end",
                    Button { variant: Variant::Outline, disabled: busy(), onclick: move |_| crate::ui::dismiss(close), Icon { i: I::X } "Cancel" }
                    Button {
                        variant: Variant::Destructive,
                        disabled: !ready,
                        onclick: move |_| {
                            busy.set(true);
                            // not tied to this page: once the account is gone, the logout must happen
                            dioxus::core::spawn_forever(async move {
                                let r = bg(delete_account).await;
                                if let Ok(mut b) = busy.try_write() { *b = false; }
                                match r {
                                    Ok(left) => {
                                        if let Ok(mut m) = modal.try_write() { *m = false; }
                                        if let Ok(mut t) = typed.try_write() { t.clear(); }
                                        signed_out(store);
                                        match left {
                                            None => store.toast("Waypoint account deleted. You are logged out.", false),
                                            Some(e) => store.toast(format!("Waypoint account deleted, but not everything could be removed from this PC: {e}"), true),
                                        }
                                    }
                                    Err(e) => store.toast(format!("Could not delete your account. {e}"), true),
                                }
                            });
                        },
                        Icon { i: I::Trash } "Delete my account"
                    }
                }
            }
        }
    }
}

// ---------- announcements ----------

/// Messages from the developers, above the Home page. A closed one stays closed (its id is
/// saved); a critical one cannot be closed.
/// "World name by Author" of a location, as far as VRChat told us.
fn world_name(store: AppStore, location: &str) -> String {
    let world = Instance::parse_location(location)
        .ok()
        .and_then(|i| store.worlds.read().get(&i.world.to_string()).cloned());
    match world {
        Some(w) if w.author.is_empty() => format!("\"{}\"", w.name),
        Some(w) => format!("\"{}\" by {}", w.name, w.author),
        None => "another world".into(),
    }
}

#[component]
pub fn AnnouncementBanners() -> Element {
    let store = use_context::<AppStore>();
    let wp = store.wp.read().clone();
    let dismissed = store.cfg.read().ui.dismissed_notes.clone();
    let shown: Vec<Announcement> = wp
        .announcements
        .into_iter()
        .filter(|a| !a.dismissible() || !dismissed.contains(&a.id))
        .collect();
    let moved: Vec<(String, String, String)> = store
        .cfg
        .read()
        .homeworlds
        .iter()
        .filter_map(|h| {
            let to = h.pending_location.as_deref()?;
            Some((h.id.clone(), h.label.clone(), world_name(store, to)))
        })
        .collect();
    if shown.is_empty() && moved.is_empty() {
        return rsx! {};
    }
    rsx! {
        div { class: "notes",
            // the owner of a joined hub picked another world: nothing changes without a yes
            for (id, label, world) in moved {
                {
                    let leave = id.clone();
                    rsx! {
                        div { key: "moved-{id}", class: "note", "data-level": "warning", role: "alert",
                            span { class: "note-ico", Icon { i: I::Compass, size: 16 } }
                            div { class: "note-text",
                                div { class: "note-title", "\"{label}\" moved to {world}" }
                                div { class: "note-body", "Launch and Steam keep using the old world until you say yes." }
                            }
                            Button { variant: Variant::Outline, size: Size::Sm, onclick: move |_| store.confirm_delete.clone().set(Some(leave.clone())), "Leave hub" }
                            Button {
                                size: Size::Sm,
                                onclick: move |_| {
                                    let id = id.clone();
                                    spawn(async move {
                                        let r = bg(move || accept_world(id)).await;
                                        let _ = store.update_cfg(|_| Ok(()));
                                        if let Err(e) = r {
                                            store.toast(e, true);
                                        }
                                    });
                                },
                                "Use new world"
                            }
                        }
                    }
                }
            }
            for a in shown {
                {
                    let id = a.id.clone();
                    let link = a.link.clone();
                    rsx! {
                        div { key: "{a.id}", class: "note", "data-level": a.level.as_str(), role: if a.level == AnnounceLevel::Info { "status" } else { "alert" },
                            span { class: "note-ico", Icon { i: if a.level == AnnounceLevel::Info { I::Info } else { I::TriangleAlert }, size: 16 } }
                            div { class: "note-text",
                                div { class: "note-title", "{a.title}" }
                                if !a.body.is_empty() { div { class: "note-body", "{a.body}" } }
                            }
                            if let Some(l) = link {
                                Button { variant: Variant::Outline, size: Size::Sm, onclick: move |_| open_https(&l), Icon { i: I::ExternalLink } "Open" }
                            }
                            if a.dismissible() {
                                button {
                                    class: "note-x",
                                    r#type: "button",
                                    title: "Close",
                                    "aria-label": "Close this message",
                                    onclick: move |_| {
                                        let id = id.clone();
                                        let _ = store.update_cfg(|c| {
                                            if !c.ui.dismissed_notes.contains(&id) {
                                                c.ui.dismissed_notes.push(id);
                                            }
                                            // keep the list short: at most the last 50 ids
                                            let n = c.ui.dismissed_notes.len();
                                            if n > 50 {
                                                c.ui.dismissed_notes.drain(..n - 50);
                                            }
                                            Ok(())
                                        });
                                    },
                                    Icon { i: I::X, size: 14 }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

// ---------- admin tab ----------

/// Bars for a short series (hours or days). The last bar is "now".
#[component]
fn BarChart(values: Vec<i64>, tips: Vec<String>, tall: Option<bool>, slots: usize) -> Element {
    // no numbers yet: a row of empty bars, so the card keeps its shape
    let values = if values.is_empty() {
        vec![0; slots]
    } else {
        values
    };
    let empty = values.iter().all(|v| *v == 0);
    let max = values.iter().copied().max().unwrap_or(0).max(1);
    let last = values.len().saturating_sub(1);
    rsx! {
        div { class: "adm-bars", "data-tall": "{tall.unwrap_or(false)}",
            if empty {
                span { class: "adm-nodata", "No data yet" }
            }
            for (i, v) in values.iter().copied().enumerate() {
                {
                    let h = (v * 100 / max).max(if v > 0 { 6 } else { 0 });
                    rsx! {
                div { key: "{i}", class: "adm-bar-col", style: "--i: {i}", "data-tip": "{tips.get(i).cloned().unwrap_or_default()}", "data-tip-pos": "above",
                    span { class: "adm-bar", "data-now": "{i == last}", "data-zero": "{v == 0}", style: "height: {h}%" }
                }
                    }
                }
            }
        }
    }
}

fn hours_tips(v: &[i64], unit: &str) -> Vec<String> {
    let n = v.len();
    v.iter()
        .enumerate()
        .map(|(i, x)| {
            let when = match n - 1 - i {
                0 => "This hour".to_owned(),
                1 => "1 hour ago".to_owned(),
                h => format!("{h} hours ago"),
            };
            format!("{when} · {x} {unit}")
        })
        .collect()
}

fn days_tips(v: &[i64], unit: &str) -> Vec<String> {
    let n = v.len();
    v.iter()
        .enumerate()
        .map(|(i, x)| {
            let when = match n - 1 - i {
                0 => "Today".to_owned(),
                1 => "Yesterday".to_owned(),
                d => format!("{d} days ago"),
            };
            format!("{when} · {x} {unit}")
        })
        .collect()
}

/// Settings > Admin (developers only): who uses Waypoint, how the server is doing, and
/// announcements for everyone. Counts only, no names.
#[component]
pub fn AdminSettings() -> Element {
    let store = use_context::<AppStore>();
    let mut stats = use_signal(|| None::<AdminStats>);
    let mut loading = use_signal(|| false);
    let mut level = use_signal(|| AnnounceLevel::Info);
    let mut title = use_signal(String::new);
    let mut body = use_signal(String::new);
    let mut link = use_signal(String::new);
    let mut hours = use_signal(|| "24".to_owned());
    let mut sending = use_signal(|| false);
    let mut refresh = move || {
        if loading() {
            return;
        }
        loading.set(true);
        spawn(async move {
            match bg(admin_stats).await {
                Ok(s) => stats.set(Some(s)),
                Err(e) => store.toast(e, true),
            }
            loading.set(false);
        });
    };
    use_hook(move || {
        refresh();
    });
    // numbers refresh by themselves while the tab is open
    use_future(move || async move {
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            refresh();
        }
    });
    let req = AnnounceCreate {
        level: level(),
        title: title(),
        body: body(),
        link: Some(link()).filter(|l| !l.trim().is_empty()),
        hours: hours().trim().parse().unwrap_or(0),
    };
    let problem = req.check().err();
    let ready = problem.is_none() && !sending();
    let loaded = stats().is_some();
    let s = stats().unwrap_or_default();
    let num = |v: i64| {
        if loaded {
            v.to_string()
        } else {
            "–".to_owned()
        }
    };
    let tiles: [(I, &str, String, &str); 6] = [
        (
            I::Radio,
            "Online now",
            num(s.online),
            "Synced in the last 5 minutes",
        ),
        (I::Gamepad, "In game", num(s.in_game), "VRChat is running"),
        (I::Clock, "Daily", num(s.day), "Seen in the last 24 hours"),
        (
            I::Calendar,
            "Monthly",
            num(s.month),
            "Seen in the last 30 days",
        ),
        (
            I::UserPlus,
            "New, 7 days",
            num(s.new_week),
            "Accounts created in the last 7 days",
        ),
        (I::Users, "Accounts", num(s.accounts), "Ever signed in"),
    ];
    let peak_day = s.peak_14d.last().copied().unwrap_or(0);
    let peak_24 = s.online_24h.iter().copied().max().unwrap_or(0);
    let signups_14: i64 = s.signups_14d.iter().sum();
    let ok_pct = if s.checks_expected_24h > 0 {
        s.checks_ok_24h * 1000 / s.checks_expected_24h
    } else {
        0
    };
    let (tone, headline) = match s.health.as_ref().map(|h| h.level) {
        Some(Level::Ok) => ("ok", "Healthy"),
        Some(Level::Slow) => ("warn", "Slow"),
        Some(Level::Maintenance) => ("warn", "Maintenance"),
        None => ("wait", "Checking"),
    };
    let check_ms = s.health.as_ref().map(|h| h.check_ms).unwrap_or(0);
    let uptime = s
        .health
        .as_ref()
        .and_then(|h| h.uptime_pct)
        .map(|p| format!("{p}%"))
        .unwrap_or_else(|| "–".to_owned());
    let lat_avg = {
        let live: Vec<i64> = s.latency_24h.iter().copied().filter(|m| *m > 0).collect();
        if live.is_empty() {
            0
        } else {
            live.iter().sum::<i64>() / live.len() as i64
        }
    };
    let rows: [(I, &str, String); 6] = [
        (
            I::Hash,
            "Hubs",
            if loaded {
                format!("{} ({} global)", s.hubs, s.hubs_global)
            } else {
                num(s.hubs)
            },
        ),
        (I::UserCheck, "Memberships", num(s.memberships)),
        (I::Link, "Open invites", num(s.invites_active)),
        (I::KeyRound, "Signed-in sessions", num(s.sessions)),
        (I::House, "In a home instance", num(s.home)),
        (I::EyeOff, "Appearing offline", num(s.hidden)),
    ];
    rsx! {
        div { class: "s-stats",
            for (icon, label, value, hint) in tiles {
                div { key: "{label}", "data-tip": "{hint}", "data-tip-pos": "below",
                    span { class: "s-svc-head", Icon { i: icon, size: 14 } "{label}" }
                    b { "{value}" }
                }
            }
        }
        div { class: "s-three",
            Sec { title: "Online, 24 hours", note: format!("peak {peak_24} · today {peak_day}"), class: "s-chart",
                BarChart { tall: true, slots: 24, values: s.online_24h.clone(), tips: hours_tips(&s.online_24h, "online") }
                div { class: "s-axis", span { "24 h ago" } span { "Now" } }
            }
            Sec { title: "New accounts", note: format!("{signups_14} in 14 days"), class: "s-chart",
                BarChart { tall: true, slots: 14, values: s.signups_14d.clone(), tips: days_tips(&s.signups_14d, "new") }
                div { class: "s-axis", span { "14 days ago" } span { "Today" } }
            }
            Sec { title: "Server", note: headline.to_owned(), tone: tone, class: "s-chart",
                BarChart { tall: true, slots: 24, values: s.latency_24h.clone(), tips: hours_tips(&s.latency_24h, "ms") }
                div { class: "s-axis", span { "Database check time" } span { "Now" } }
            }
        }
        div { class: "s-four",
            Sec { title: "Health",
                Kv { label: "Uptime, 30 days", "{uptime}" }
                Kv { label: "Checks, 24 h", "{s.checks_ok_24h}/{s.checks_expected_24h} · {ok_pct / 10}.{ok_pct % 10}%" }
                Kv { label: "Database, now", "{check_ms} ms" }
                Kv { label: "Avg · max, 24 h", "{lat_avg} · {s.ms_max_24h} ms" }
                Kv { label: "Server version", if s.server_version.is_empty() { "–" } else { "{s.server_version}" } }
            }
            Sec { title: "Hubs and sessions",
                for (_, label, value) in rows {
                    Kv { key: "{label}", label, "{value}" }
                }
            }
            section { class: "s-sec",
                h3 { class: "s-h", "New announcement" }
                div { class: "s-card s-form",
                div { class: "adm-levels", role: "radiogroup", "aria-label": "Level",
                    for (l, label) in [(AnnounceLevel::Info, "Info"), (AnnounceLevel::Warning, "Warning"), (AnnounceLevel::Critical, "Critical")] {
                        button {
                            key: "{label}",
                            class: "adm-level",
                            r#type: "button",
                            role: "radio",
                            "aria-checked": "{level() == l}",
                            "data-on": "{level() == l}",
                            onclick: move |_| level.set(l),
                            "{label}"
                        }
                    }
                }
                TextInput { value: title(), maxlength: 80, placeholder: "Title", oninput: move |v| title.set(v) }
                TextInput { value: body(), maxlength: 400, placeholder: "Message (optional)", oninput: move |v| body.set(v) }
                TextInput { value: link(), maxlength: 200, placeholder: "https:// link (optional)", oninput: move |v| link.set(v) }
                div { class: "adm-row",
                    span { class: "acard-note", "Runs for" }
                    div { class: "adm-hours", TextInput { value: hours(), numeric: true, maxlength: 3, oninput: move |v: String| hours.set(v.chars().filter(char::is_ascii_digit).collect()) } }
                    span { class: "acard-note", "hours" }
                    Button {
                        variant: Variant::Primary,
                        disabled: !ready,
                        title: problem.unwrap_or(""),
                        onclick: move |_| {
                            let req = AnnounceCreate {
                                level: level(),
                                title: title(),
                                body: body(),
                                link: Some(link()).filter(|l| !l.trim().is_empty()),
                                hours: hours().trim().parse().unwrap_or(0),
                            };
                            sending.set(true);
                            spawn(async move {
                                match bg(move || announce(req)).await {
                                    Ok(()) => {
                                        title.set(String::new());
                                        body.set(String::new());
                                        link.set(String::new());
                                        store.toast("Announcement published.", false);
                                        refresh();
                                    }
                                    Err(e) => store.toast(e, true),
                                }
                                sending.set(false);
                            });
                        },
                        Icon { i: I::Send } "Publish"
                    }
                }
                }
            }
            section { class: "s-sec",
                h3 { class: "s-h", "Running"
                    em { "{s.announcements.len()}" }
                    button {
                        class: "acct-ib",
                        r#type: "button",
                        title: "Refresh",
                        "aria-label": "Refresh the numbers",
                        disabled: loading(),
                        onclick: move |_| refresh(),
                        Icon { i: I::RefreshCw, size: 15 }
                    }
                }
                div { class: "s-card s-form",
                if s.announcements.is_empty() {
                    div { class: "adm-empty",
                        span { class: "adm-empty-ico", Icon { i: I::Radio, size: 18 } }
                        span { class: "adm-empty-title", "No announcements are running" }
                        span { class: "acard-note", "What you publish shows here, with the time it has left. Everyone sees it on Home." }
                    }
                }
                div { class: "adm-list",
                    for a in s.announcements.clone() {
                        {
                            let id = a.id.clone();
                            let left = (a.ends_at - crate::status::now()).max(0) / 3600;
                            rsx! {
                                div { key: "{a.id}", class: "adm-item", "data-level": a.level.as_str(),
                                    span { class: "adm-lv", Icon { i: if a.level == AnnounceLevel::Info { I::Info } else { I::TriangleAlert }, size: 15 } }
                                    div { class: "adm-item-text",
                                        div { class: "adm-item-title ellip", "{a.title}" }
                                        div { class: "acard-sub", "{a.level.as_str()} · {left} h left" }
                                    }
                                    button {
                                        class: "acct-ib",
                                        r#type: "button",
                                        title: "Remove",
                                        "aria-label": "Remove this announcement",
                                        onclick: move |_| {
                                            let id = id.clone();
                                            spawn(async move {
                                                match bg(move || remove_announcement(id)).await {
                                                    Ok(()) => refresh(),
                                                    Err(e) => store.toast(e, true),
                                                }
                                            });
                                        },
                                        Icon { i: I::Trash, size: 15 }
                                    }
                                }
                            }
                        }
                    }
                }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vrcwaypoint::config::Homeworld;

    #[test]
    fn syncs_get_rarer_in_the_tray_and_when_the_server_is_down() {
        // on screen: what the server says
        assert_eq!(wait_after_sync(60, Some(180), true, true), 60);
        assert_eq!(wait_after_sync(60, Some(180), false, true), 120);
        // tray: the server's number, or one that is safe with older servers
        assert_eq!(wait_after_sync(60, Some(180), true, false), 180);
        assert_eq!(wait_after_sync(60, None, true, false), 120);
        assert_eq!(wait_after_sync(600, Some(180), true, false), 600);
        assert_eq!(wait_after_sync(0, Some(0), true, false), 60);
        let w: Vec<u64> = (1..8).map(|n| wait_after_failure(n, 0.0)).collect();
        assert_eq!(w, [30, 60, 120, 240, 300, 300, 300]);
        assert_eq!(wait_after_failure(1, 1.0), 37);
        assert_eq!(wait_after_failure(u32::MAX, 9.0), 375);
    }

    #[test]
    fn a_deleted_account_leaves_no_login_and_no_shared_hub() {
        let hub = |id: &str, shared: bool| Homeworld {
            id: id.into(),
            label: "Crew".into(),
            location: "wrld_x:1".into(),
            pending_location: None,
            members: vec![],
            remote: shared.then(|| vrcwaypoint::config::Remote {
                id: "h1".into(),
                rev: 1,
                role: Role::Owner,
                accounts: BTreeMap::new(),
            }),
        };
        let mut cfg = Config {
            homeworlds: vec![hub("shared", true), hub("local", false)],
            active: Some("shared".into()),
            ..Config::default()
        };
        cfg.server.discord = Some("someone".into());
        forget_account(&mut cfg);
        assert_eq!(cfg.server.discord, None);
        assert!(cfg.server.relink_discord, "Discord is asked for again");
        assert_eq!(cfg.homeworlds.len(), 1);
        assert_eq!(cfg.active.as_deref(), Some("local"));
    }

    #[test]
    fn moved_hubs_are_announced_once() {
        let hw = |loc: &str, pending: Option<&str>| Homeworld {
            id: "h".into(),
            label: "Crew".into(),
            location: loc.into(),
            pending_location: pending.map(Into::into),
            members: vec![],
            remote: None,
        };
        let say = |a: Homeworld, b: Homeworld| moved_message(&[a], &[b]);
        assert!(say(hw("a", None), hw("a", None)).is_none());
        assert!(say(hw("a", None), hw("b", None))
            .unwrap()
            .contains("new instance"));
        assert!(say(hw("a", None), hw("a", Some("b")))
            .unwrap()
            .contains("another world"));
        assert!(say(hw("a", Some("b")), hw("a", Some("b"))).is_none());
        assert!(moved_message(&[], &[hw("a", None)]).is_none());
    }
}
