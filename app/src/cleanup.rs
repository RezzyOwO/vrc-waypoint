//! Clean uninstall: put the player's own Steam launch options back, then remove what
//! the app left on the PC. The installer's uninstaller runs this through
//! `vrc-waypoint.exe --uninstall-cleanup [--delete-data]` before it deletes the app.
//!
//! Steam is never closed or killed. With Steam open, the options go back through Steam's own UI
//! when live update is on; otherwise nothing is touched and [`Outcome::SteamOpen`] tells the
//! uninstaller to ask the player to close Steam first. The config file holds the only record of
//! the original options, so it is only deleted after the restore worked.

use std::fs;
use std::path::Path;

use anyhow::{anyhow, Result};

use crate::config::{self, Config};
use crate::play::Starter;
use crate::steam::{self, Account, Steam};
use crate::waypoint::CredStore;
use crate::{steam_live, sys, update, vrcapi, waypoint};

/// Argument the uninstaller passes to the app exe.
pub const ARG: &str = "--uninstall-cleanup";
/// Also delete settings, saved logins and caches.
pub const ARG_DELETE_DATA: &str = "--delete-data";

/// Exit codes of `--uninstall-cleanup`.
pub const EXIT_DONE: i32 = 0;
pub const EXIT_STEAM_OPEN: i32 = 10;
pub const EXIT_FAILED: i32 = 11;

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Done,
    /// Steam runs and cannot take the change live: close Steam, then run it again.
    SteamOpen,
    Failed(String),
}

impl Outcome {
    pub fn exit_code(&self) -> i32 {
        match self {
            Outcome::Done => EXIT_DONE,
            Outcome::SteamOpen => EXIT_STEAM_OPEN,
            Outcome::Failed(_) => EXIT_FAILED,
        }
    }
}

/// How the restore reaches `localconfig.vdf`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Steam is closed: edit the file.
    File,
    /// Steam is open and takes it through its own UI.
    Live,
}

/// Waypoint changed this account: we have a record, or its options run our starter (then they
/// can't stay, also when the record is gone).
fn needs_restore(a: &Account, cfg: &Config) -> bool {
    cfg.steam.backups.contains_key(&a.id.to_string())
        || Starter::locate()
            .is_some_and(|s| matches!(steam::current_options(a), Ok(Some(o)) if s.is_in(&o)))
}

/// Put the original launch options back on every account that Waypoint changed.
/// Returns how many accounts were restored.
pub fn restore_all(accounts: &[Account], cfg: &mut Config, mode: Mode) -> Result<usize> {
    let mut n = 0;
    for a in accounts {
        if !needs_restore(a, cfg) {
            continue;
        }
        let r = match mode {
            Mode::File => steam::restore(a, cfg, false, false),
            Mode::Live => steam::restore_live(a, cfg),
        }
        .map_err(|e| anyhow!("Steam account {}: {e}", a.label()))?;
        if r.is_some() {
            n += 1;
        }
    }
    Ok(n)
}

/// Run the whole cleanup for this Windows user.
pub fn run(delete_data: bool) -> Outcome {
    match run_inner(delete_data) {
        Ok(o) => o,
        Err(e) => {
            sys::log(&format!("uninstall cleanup failed: {e:#}"));
            Outcome::Failed(format!("{e:#}"))
        }
    }
}

fn run_inner(delete_data: bool) -> Result<Outcome> {
    let mut cfg = Config::load()?;
    let steam = Steam::locate(None).ok();

    // without a userdata folder nobody has signed in to Steam yet: nothing to put back
    let accounts = match &steam {
        Some(st) if st.root.join("userdata").is_dir() => st.accounts()?,
        _ => Vec::new(),
    };
    if accounts.iter().any(|a| needs_restore(a, &cfg)) {
        let mode = if !sys::is_running(sys::STEAM_EXE) {
            Mode::File
        } else if steam_live::available() {
            Mode::Live
        } else {
            return Ok(Outcome::SteamOpen);
        };
        restore_all(&accounts, &mut cfg, mode)?;
    }
    // no account names the starter any more
    if let Some(s) = Starter::locate() {
        s.remove();
    }

    // what Waypoint added next to Steam: the debugging-port flag file. Versions that did not ask
    // first (`live` unset) always made it themselves; otherwise it may belong to another tool.
    if let Some(st) = &steam {
        if cfg.steam.flag_ours || cfg.steam.live.is_none() {
            let _ = steam_live::disable_flag(st);
        }
    }
    let _ = sys::set_autostart(false);
    let _ = sys::unregister_links();
    forget_logins();
    if delete_data {
        remove_data();
    }
    Ok(Outcome::Done)
}

/// Delete our entries from Windows Credential Manager (VRChat session, Waypoint account,
/// update token). A missing entry is fine.
fn forget_logins() {
    let _ = vrcapi::store::delete();
    let _ = waypoint::KeyringStore.delete();
    let _ = update::token::delete();
}

/// Settings (`%APPDATA%\VRCWaypoint`) and caches/logs (`%LOCALAPPDATA%\VRCWaypoint`).
fn remove_data() {
    if let Ok(d) = config::config_dir() {
        remove_dir(&d);
    }
    if let Some(l) = std::env::var_os("LOCALAPPDATA") {
        remove_dir(&Path::new(&l).join(sys::data_name()));
    }
}

fn remove_dir(dir: &Path) {
    if let Err(e) = fs::remove_dir_all(dir) {
        if e.kind() != std::io::ErrorKind::NotFound {
            sys::log(&format!("could not delete {}: {e}", dir.display()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::SteamBackup;
    use std::path::PathBuf;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("vrcwp-cleanup-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn account(id: u32, localconfig: PathBuf) -> Account {
        Account {
            id,
            persona: None,
            login_timestamp: None,
            localconfig,
            modified: None,
        }
    }

    fn vdf(options: &str) -> String {
        format!(
            "\"UserLocalConfigStore\"\n{{\n\t\"Software\"\n\t{{\n\t\t\"Valve\"\n\t\t{{\n\t\t\t\"Steam\"\n\t\t\t{{\n\t\t\t\t\"apps\"\n\t\t\t\t{{\n\t\t\t\t\t\"438100\"\n\t\t\t\t\t{{\n\t\t\t\t\t\t\"LaunchOptions\"\t\t\"{options}\"\n\t\t\t\t\t}}\n\t\t\t\t}}\n\t\t\t}}\n\t\t}}\n\t}}\n}}\n"
        )
    }

    #[test]
    fn puts_back_the_original_and_forgets_the_backup() {
        let dir = tmp("restore");
        std::env::set_var("VRCWAYPOINT_CONFIG_DIR", dir.join("cfg"));
        let lc = dir.join("localconfig.vdf");
        let ours = "vrchat://launch?id=wrld_12345678-1234-1234-1234-123456789abc:1 --fps=90 --enable-sdk-log-levels";
        fs::write(&lc, vdf(ours)).unwrap();

        let mut cfg = Config::default();
        cfg.steam.backups.insert(
            "42".into(),
            SteamBackup {
                original: Some("--enable-sdk-log-levels".into()),
                last_written: Some(ours.into()),
                file: lc.clone(),
                created_at: 1,
            },
        );
        let accounts = [account(42, lc.clone()), account(7, dir.join("other.vdf"))];

        assert_eq!(restore_all(&accounts, &mut cfg, Mode::File).unwrap(), 1);
        assert_eq!(
            fs::read_to_string(&lc).unwrap(),
            vdf("--enable-sdk-log-levels")
        );
        assert!(cfg.steam.backups.is_empty());
        // nothing left to do the second time
        assert_eq!(restore_all(&accounts, &mut cfg, Mode::File).unwrap(), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn exit_codes_are_distinct() {
        assert_eq!(Outcome::Done.exit_code(), 0);
        assert_eq!(Outcome::SteamOpen.exit_code(), 10);
        assert_eq!(Outcome::Failed("x".into()).exit_code(), 11);
    }
}
