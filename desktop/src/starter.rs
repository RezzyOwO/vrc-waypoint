//! Steam's Play button through the starter: the app's side of `vrcwaypoint::play`.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use vrcwaypoint::config::Config;
use vrcwaypoint::play::Starter;
use vrcwaypoint::steam::{self, Steam};

use crate::state::{boot_options, err_str, main_place};

/// `starter/src/main.rs`, compiled by `build.rs` (empty on other systems than Windows).
const EXE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/waypoint-play.exe"));

/// Steam took the starter while it was open. Its file says so only later.
static TAKEN_LIVE: AtomicBool = AtomicBool::new(false);

pub fn available() -> bool {
    !EXE.is_empty() && Starter::locate().is_some()
}

/// The user said yes (and it exists on this system).
pub fn chosen(cfg: &Config) -> bool {
    cfg.steam.starter == Some(true) && available()
}

/// Put the starter in place, or the one that came with this version over an older one.
pub fn install() -> Result<Starter, String> {
    let s = Starter::locate().ok_or("Windows didn't say where app data goes.")?;
    s.install(EXE).map_err(err_str)?;
    Ok(s)
}

/// Point the starter at the main hub as it is saved now. Also while the starter is switched off
/// but still in Steam's options (waiting for Steam to close). Does nothing if it isn't there.
pub fn follow_hub() -> Result<(), String> {
    // two quick switches: the later one has to win
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(s) = Starter::locate().filter(Starter::installed) else {
        return Ok(());
    };
    let cfg = Config::load().map_err(err_str)?;
    // Play with the app closed: the starter asks the app for an instance that has room
    let app = cfg.global_main.as_ref().and(std::env::current_exe().ok());
    s.set_app(app.as_deref()).map_err(err_str)?;
    match main_place(&cfg) {
        Some((_, inst)) => s.set_hub(Some((&inst, &boot_options(&cfg.boot)))),
        None => s.set_hub(None),
    }
    .map_err(err_str)
}

/// Play starts VRChat normally until the next hub change.
pub fn forget_hub() {
    if let Some(s) = Starter::locate() {
        let _ = s.set_hub(None);
        let _ = s.set_app(None);
    }
}

/// Follows the instance of a global hub as it changes (the hub itself: `state::steam_follow`).
pub fn follow_number() {
    if !Config::load().is_ok_and(|c| c.steam.sync) {
        return;
    }
    if let Err(e) = follow_hub() {
        vrcwaypoint::sys::log(&format!("starter hub: {e}"));
    }
}

/// Started by the starter ([`vrcwaypoint::play::REFRESH_ARG`]): VRChat waits for this, so it is
/// short, has no window and changes nothing but the saved instance.
pub fn refresh() {
    let until = Instant::now() + Duration::from_secs(4);
    let Ok(cfg) = Config::load() else { return };
    if cfg.global_main.is_none() || !cfg.steam.sync || cfg.server.relink_discord {
        return;
    }
    // who I am: from the last run, there is no window that logs in
    let Some(saved) = crate::statecache::load() else {
        return;
    };
    crate::online::set_me(Some(&saved.me));
    match crate::online::find_global(until) {
        Ok(_) => follow_number(),
        Err(e) => vrcwaypoint::sys::log(&format!("refresh hub: {e}")),
    }
}

pub fn taken_live() {
    TAKEN_LIVE.store(true, Ordering::SeqCst);
}

/// Is the starter behind Play for the Steam account in use?
pub fn in_steam() -> bool {
    let look = || -> Option<bool> {
        let s = Starter::locate().filter(Starter::installed)?;
        let accounts = Steam::locate(None).ok()?.accounts().ok()?;
        let cfg = Config::load().ok()?;
        let (a, _) = steam::pick_account(&accounts, None, &cfg).ok()?;
        let last = cfg.steam.backups.get(&a.id.to_string())?;
        let ours = |o: &Option<String>| o.as_deref().is_some_and(|o| s.is_in(o));
        Some(
            ours(&last.last_written)
                && (TAKEN_LIVE.load(Ordering::SeqCst) || ours(&steam::current_options(&a).ok()?)),
        )
    };
    look().unwrap_or(false)
}

/// At start: keep the starter up to date for as long as Steam may use it. `true`: the user chose
/// it, but it never got into Steam (Steam was open until the app closed), so that is still to do.
pub fn at_start() -> bool {
    let Ok(cfg) = Config::load() else {
        return false;
    };
    let there = Starter::locate().is_some_and(|s| s.installed());
    if !available() || !(there || chosen(&cfg)) {
        return false;
    }
    if let Err(e) = install() {
        vrcwaypoint::sys::log(&format!("starter: {e}"));
    }
    if cfg.steam.sync {
        if let Err(e) = follow_hub() {
            vrcwaypoint::sys::log(&format!("starter hub: {e}"));
        }
    }
    // it was in Steam before and isn't now: the player took it out, and that stays so until they
    // switch hubs or press "Write now"
    let written = Starter::locate().is_some_and(|s| {
        cfg.steam
            .backups
            .values()
            .any(|b| b.last_written.as_deref().is_some_and(|o| s.is_in(o)))
    });
    chosen(&cfg) && cfg.steam.sync && !written
}
