//! Steam: find the install, the accounts and VRChat; write and restore the
//! VRChat launch options in `userdata\<id>\config\localconfig.vdf` (Steam mode).
//!
//! Rules from spike S7:
//! - only write while Steam is closed (Steam overwrites the file on exit);
//! - keep the user's own launch options: store the original, put ours in front,
//!   restore exactly the original;
//! - `ActiveProcess\ActiveUser` is 0 while Steam is closed: remember the account
//!   last seen while Steam ran.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{anyhow, bail, Context, Result};

use crate::config::{self, Config, SteamBackup};
use crate::play;
use crate::sys;
use crate::vdf;

pub const VRCHAT_APP_ID: &str = "438100";
const STEAM_ID64_BASE: u64 = 76_561_197_960_265_728;

#[derive(Debug, Clone)]
pub struct Steam {
    pub root: PathBuf,
}

#[derive(Debug, Clone)]
pub struct Account {
    /// 32-bit account ID = the `userdata\<id>` folder name.
    pub id: u32,
    pub persona: Option<String>,
    /// `Timestamp` from loginusers.vdf (last login).
    pub login_timestamp: Option<u64>,
    pub localconfig: PathBuf,
    pub modified: Option<SystemTime>,
}

impl Account {
    pub fn label(&self) -> String {
        match &self.persona {
            Some(p) => format!("{} ({p})", self.id),
            None => self.id.to_string(),
        }
    }
}

impl Steam {
    /// From `--steam-dir`, else `HKCU\Software\Valve\Steam\SteamPath`.
    pub fn locate(override_dir: Option<&Path>) -> Result<Steam> {
        let root = match override_dir {
            Some(d) => d.to_path_buf(),
            None => registry_steam_path().ok_or_else(|| {
                anyhow!("Steam not found (no HKCU\\Software\\Valve\\Steam\\SteamPath); pass --steam-dir")
            })?,
        };
        if !root.is_dir() {
            bail!("Steam folder {} does not exist", root.display());
        }
        Ok(Steam { root })
    }

    pub fn exe(&self) -> PathBuf {
        self.root.join("steam.exe")
    }

    /// The account's Steam profile picture from Steam's own cache, as a `data:` URL.
    /// Steam keeps `config\avatarcache\<steamid64>.png` for accounts that signed in here.
    pub fn avatar_data_url(&self, account_id: u32) -> Option<String> {
        use base64::Engine;
        let id64 = STEAM_ID64_BASE + u64::from(account_id);
        let dir = self.root.join("config").join("avatarcache");
        for (ext, mime) in [("png", "image/png"), ("jpg", "image/jpeg")] {
            let path = dir.join(format!("{id64}.{ext}"));
            // a profile picture is small; refuse anything odd rather than load it
            let Ok(meta) = fs::metadata(&path) else {
                continue;
            };
            if meta.len() == 0 || meta.len() > 2_000_000 {
                continue;
            }
            if let Ok(bytes) = fs::read(&path) {
                let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
                return Some(format!("data:{mime};base64,{b64}"));
            }
        }
        None
    }

    /// Accounts that have a `localconfig.vdf`, with names from `loginusers.vdf`.
    pub fn accounts(&self) -> Result<Vec<Account>> {
        let names = self.login_users();
        let dir = self.root.join("userdata");
        let mut out = Vec::new();
        let entries = fs::read_dir(&dir).with_context(|| format!("reading {}", dir.display()))?;
        for e in entries.flatten() {
            let Some(id) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
                continue;
            };
            if id == 0 {
                continue;
            }
            let localconfig = e.path().join("config").join("localconfig.vdf");
            if !localconfig.is_file() {
                continue;
            }
            let modified = fs::metadata(&localconfig).and_then(|m| m.modified()).ok();
            let (persona, login_timestamp) = names
                .iter()
                .find(|(i, _, _)| *i == id)
                .map(|(_, p, t)| (p.clone(), *t))
                .unwrap_or((None, None));
            out.push(Account {
                id,
                persona,
                login_timestamp,
                localconfig,
                modified,
            });
        }
        out.sort_by_key(|a| a.id);
        Ok(out)
    }

    /// (account id, persona name, timestamp) from `config\loginusers.vdf`. Best effort.
    fn login_users(&self) -> Vec<(u32, Option<String>, Option<u64>)> {
        let path = self.root.join("config").join("loginusers.vdf");
        let Ok(text) = fs::read_to_string(&path) else {
            return Vec::new();
        };
        let Ok(tree) = vdf::read_tree(&text) else {
            return Vec::new();
        };
        let Some(users) = tree.get("users") else {
            return Vec::new();
        };
        users
            .entries()
            .iter()
            .filter_map(|(sid, u)| {
                let id64: u64 = sid.parse().ok()?;
                let id = u32::try_from(id64.checked_sub(STEAM_ID64_BASE)?).ok()?;
                let persona = u
                    .get("PersonaName")
                    .and_then(|v| v.str())
                    .map(str::to_owned);
                let ts = u
                    .get("Timestamp")
                    .and_then(|v| v.str())
                    .and_then(|v| v.parse().ok());
                Some((id, persona, ts))
            })
            .collect()
    }

    /// Steam library folders (from `steamapps\libraryfolders.vdf`), main folder first.
    pub fn library_folders(&self) -> Vec<PathBuf> {
        let mut out = vec![self.root.clone()];
        let path = self.root.join("steamapps").join("libraryfolders.vdf");
        if let Ok(text) = fs::read_to_string(&path) {
            if let Ok(tree) = vdf::read_tree(&text) {
                if let Some(lf) = tree.get("libraryfolders") {
                    for (_, entry) in lf.entries() {
                        if let Some(p) = entry.get("path").and_then(|v| v.str()) {
                            let p = PathBuf::from(p);
                            if !out.iter().any(|o| same_path(o, &p)) {
                                out.push(p);
                            }
                        }
                    }
                }
            }
        }
        out
    }

    /// VRChat's install folder (the one with `launch.exe`).
    pub fn vrchat_dir(&self) -> Option<PathBuf> {
        for lib in self.library_folders() {
            let apps = lib.join("steamapps");
            let installdir =
                fs::read_to_string(apps.join(format!("appmanifest_{VRCHAT_APP_ID}.acf")))
                    .ok()
                    .and_then(|t| vdf::read_tree(&t).ok())
                    .and_then(|t| {
                        t.get("AppState")?
                            .get("installdir")?
                            .str()
                            .map(str::to_owned)
                    })
                    .filter(|d| {
                        !d.is_empty() && !d.contains(['/', '\\', ':']) && d != ".." && d != "."
                    })
                    .unwrap_or_else(|| "VRChat".to_owned());
            let dir = apps.join("common").join(installdir);
            if dir.join("launch.exe").is_file() {
                return Some(dir);
            }
        }
        None
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| {
        p.to_string_lossy()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_lowercase()
    };
    norm(a) == norm(b)
}

#[cfg(windows)]
fn registry_steam_path() -> Option<PathBuf> {
    use winreg::{enums::HKEY_CURRENT_USER, RegKey};
    let key = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Software\Valve\Steam")
        .ok()?;
    let p: String = key.get_value("SteamPath").ok()?;
    Some(PathBuf::from(p))
}

#[cfg(not(windows))]
fn registry_steam_path() -> Option<PathBuf> {
    None
}

/// `HKCU\Software\Valve\Steam\ActiveProcess\ActiveUser`; `None` when 0 (Steam closed).
#[cfg(windows)]
pub fn registry_active_user() -> Option<u32> {
    use winreg::{enums::HKEY_CURRENT_USER, RegKey};
    let key = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Software\Valve\Steam\ActiveProcess")
        .ok()?;
    let id: u32 = key.get_value("ActiveUser").ok()?;
    (id != 0).then_some(id)
}

#[cfg(not(windows))]
pub fn registry_active_user() -> Option<u32> {
    None
}

/// Which account to use, and why. Order: `--account` > Steam's active user >
/// remembered from last time Steam ran > newest login in loginusers.vdf >
/// most recently changed localconfig.vdf.
pub fn pick_account(
    accounts: &[Account],
    explicit: Option<u32>,
    cfg: &Config,
) -> Result<(Account, String)> {
    if accounts.is_empty() {
        bail!("no Steam account with a localconfig.vdf found");
    }
    let by_id = |id: u32| accounts.iter().find(|a| a.id == id).cloned();
    if let Some(id) = explicit {
        let a = by_id(id).ok_or_else(|| anyhow!("Steam account {id} not found in userdata"))?;
        return Ok((a, "chosen with --account".into()));
    }
    if let Some(a) = registry_active_user().and_then(by_id) {
        return Ok((a, "logged in to Steam right now".into()));
    }
    if let Some(a) = cfg.steam.last_active_account.and_then(by_id) {
        return Ok((a, "last account seen while Steam was running".into()));
    }
    if accounts.len() == 1 {
        return Ok((accounts[0].clone(), "only account on this PC".into()));
    }
    if let Some(a) = accounts
        .iter()
        .filter(|a| a.login_timestamp.is_some())
        .max_by_key(|a| a.login_timestamp)
    {
        return Ok((a.clone(), "most recent Steam login".into()));
    }
    let a = accounts
        .iter()
        .max_by_key(|a| a.modified)
        .expect("non-empty");
    Ok((a.clone(), "most recently used localconfig.vdf".into()))
}

/// Does a launch-options string already contain a VRChat launch link?
pub fn contains_launch_link(opts: &str) -> bool {
    opts.to_ascii_lowercase().contains("vrchat://")
}

/// Did Waypoint write this: a launch link, or the starter?
fn is_ours(opts: &str) -> bool {
    contains_launch_link(opts) || play::names_starter(opts)
}

/// The player's own options inside a string we wrote earlier: everything except our launch link
/// and the startup parameters Waypoint adds (see `launch::PARAMS`).
pub fn strip_ours(opts: &str) -> Option<String> {
    let ours = |t: &str| {
        let t = t.to_ascii_lowercase();
        t.starts_with("vrchat://")
            || t == "--no-vr"
            || crate::launch::PARAMS.iter().any(|p| {
                !p.flag.is_empty() && (t == p.flag || t.starts_with(&format!("{}=", p.flag)))
            })
            || t == "-screen-width"
            || t == "-screen-height"
    };
    // flags written as two tokens: the value after them is ours too
    let takes_value = |t: &str| {
        let t = t.to_ascii_lowercase();
        t == "-screen-width" || t == "-screen-height" || t == "-screen-fullscreen"
    };
    // each word is kept with the space in front of it, so quoted paths stay exactly as they were
    let mut keep = String::new();
    let mut skip_next = false;
    let mut rest = opts;
    while !rest.trim_start().is_empty() {
        let start = rest.len() - rest.trim_start().len();
        let end = rest[start..]
            .find(char::is_whitespace)
            .map_or(rest.len(), |i| start + i);
        let (spaced, word) = (&rest[..end], &rest[start..end]);
        rest = &rest[end..];
        let bare = word.trim_end_matches('"');
        let drop = skip_next || ours(bare);
        skip_next = !skip_next && ours(bare) && takes_value(bare);
        // a quote that closes around our part belongs to the player
        keep.push_str(if drop { &word[bare.len()..] } else { spaced });
    }
    let keep = keep.trim();
    (!keep.is_empty()).then(|| keep.to_owned())
}

/// Decide the user's original options and the new value to write.
/// `ours` = our launch URL + boot args (already validated), or the starter ([`play`]).
///
/// Steam may show an older value (its file lags behind a live change), our last write, or a
/// string we wrote for another hub. All of those are ours. Anything else is the player's own
/// edit, and becomes their new original options.
pub fn plan_apply(
    current: Option<&str>,
    backup: Option<&SteamBackup>,
    ours: &str,
) -> Result<(Option<String>, String)> {
    let original: Option<String> = match (backup, current) {
        // exactly what we wrote last
        (Some(b), Some(cur)) if b.last_written.as_deref() == Some(cur) => b.original.clone(),
        // The starter's part is easy to tell apart, so whatever stands around it is the player's,
        // also when they changed it since.
        (_, Some(cur)) if play::names_starter(cur) && !contains_launch_link(cur) => {
            play::strip(cur)
        }
        (Some(b), Some(cur)) if is_ours(cur) => b.original.clone(),
        (Some(b), cur)
            if cur.map(str::to_owned) == b.last_written || cur == b.original.as_deref() =>
        {
            b.original.clone()
        }
        (Some(_), cur) => cur.map(str::to_owned),
        (None, Some(cur)) if is_ours(cur) => play::strip(cur).and_then(|c| strip_ours(&c)),
        (None, cur) => cur.map(str::to_owned),
    };
    let new = match original.as_deref().map(str::trim) {
        Some(o) if !o.is_empty() && play::names_starter(ours) => play::combine(o, ours)
            .ok_or_else(|| {
                anyhow!(
                    "Your own Steam launch options start VRChat from inside quotes ({o}), and the \
                     starter can't be added to that. Take the quotes out in Steam, or turn the \
                     starter off."
                )
            })?,
        Some(o) if !o.is_empty() => combine(o, ours),
        _ => ours.to_owned(),
    };
    Ok((original, new))
}

/// Our part plus the player's own options. Normally ours goes first. With `%command%` (Steam puts
/// the game's command line there) everything before it is a program that starts the game, so ours
/// has to come right after it to reach VRChat.
fn combine(own: &str, ours: &str) -> String {
    const CMD: &str = "%command%";
    // ASCII lowercase keeps every byte position
    let Some(at) = own.to_ascii_lowercase().find(CMD) else {
        return format!("{ours} {own}");
    };
    let mut end = at + CMD.len();
    // "%command%" in its own quotes: go behind the closing one
    if own[..at].ends_with('"') && own[end..].starts_with('"') {
        end += 1;
    }
    format!("{} {ours}{}", &own[..end], &own[end..])
}

/// Decide what to write on restore. `Ok(None)` = nothing to put back.
pub fn plan_restore(
    current: Option<&str>,
    backup: &SteamBackup,
    force: bool,
) -> Result<Option<Option<String>>> {
    let cur = current.map(str::to_owned);
    if cur == backup.original {
        return Ok(None);
    }
    // ours (any hub), or what we last wrote: put the original back. Anything else is the
    // player's own edit, which stays as it is.
    if force || cur == backup.last_written {
        return Ok(Some(backup.original.clone()));
    }
    match current {
        // the starter, with options the player changed around it since: keep those
        Some(c) if play::names_starter(c) && !contains_launch_link(c) => {
            return Ok(Some(play::strip(c)))
        }
        Some(c) if is_ours(c) => return Ok(Some(backup.original.clone())),
        _ => {}
    }
    Ok(None)
}

pub fn show(v: Option<&str>) -> String {
    match v {
        None => "(none)".into(),
        Some(s) => format!("{s:?}"),
    }
}

/// Make sure Steam is closed before touching localconfig.vdf.
pub fn ensure_steam_closed(steam: &Steam, close_steam: bool, dry_run: bool) -> Result<()> {
    if !sys::is_running(sys::STEAM_EXE) {
        return Ok(());
    }
    if dry_run {
        return Ok(());
    }
    if !close_steam {
        bail!(
            "Steam is running. Steam overwrites launch options when it exits, so they can only be \
             changed while it is closed. Exit Steam and try again (CLI: --close-steam)."
        );
    }
    std::process::Command::new(steam.exe())
        .arg("-shutdown")
        .spawn()
        .with_context(|| format!("starting {} -shutdown", steam.exe().display()))?;
    if !sys::wait_until_exited(sys::STEAM_EXE, Duration::from_secs(90)) {
        bail!("Steam did not close within 90 s; exit it manually and try again");
    }
    // give Steam a moment to finish flushing its files
    std::thread::sleep(Duration::from_secs(2));
    Ok(())
}

pub struct ApplyOptions<'a> {
    pub ours: &'a str,
    pub dry_run: bool,
}

/// What `apply` / `restore` did (or would do, on a dry run).
#[derive(Debug, Clone, serde::Serialize)]
pub struct Report {
    pub account: String,
    pub file: PathBuf,
    pub before: Option<String>,
    pub after: Option<String>,
    /// File changed (false on dry run or when nothing needed to change).
    pub written: bool,
    /// Backup copy made on this run.
    pub backup: Option<PathBuf>,
}

impl Report {
    pub fn print(&self) {
        println!("Steam account: {}", self.account);
        println!("  file:   {}", self.file.display());
        println!("  before: {}", show(self.before.as_deref()));
        println!("  after:  {}", show(self.after.as_deref()));
        if let Some(b) = &self.backup {
            println!("  backup: {}", b.display());
        }
        println!(
            "{}",
            if self.written {
                "Written."
            } else if self.before == self.after {
                "Nothing to change."
            } else {
                "(dry run, nothing written)"
            }
        );
    }
}

fn read_utf8(path: &Path) -> Result<String> {
    let bytes = fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    String::from_utf8(bytes)
        .map_err(|_| anyhow!("{} is not UTF-8; not touching it", path.display()))
}

/// Write our launch options for `account`. Steam must already be closed.
pub fn apply(account: &Account, cfg: &mut Config, opts: ApplyOptions<'_>) -> Result<Report> {
    let path = &account.localconfig;
    let text = read_utf8(path)?;
    let current = vdf::get_launch_options(&text, VRCHAT_APP_ID)?;
    let key = account.id.to_string();
    let backup = cfg.steam.backups.get(&key).cloned();
    let (original, new) = plan_apply(current.as_deref(), backup.as_ref(), opts.ours)?;
    let mut report = Report {
        account: account.label(),
        file: path.clone(),
        before: current.clone(),
        after: Some(new.clone()),
        written: false,
        backup: None,
    };
    if current.as_deref() == Some(new.as_str()) {
        return Ok(report);
    }
    let edited = vdf::set_launch_options(&text, VRCHAT_APP_ID, Some(&new))?;
    if opts.dry_run {
        return Ok(report);
    }
    if backup.is_none() {
        let bak = bak_path(path);
        fs::copy(path, &bak).with_context(|| format!("writing backup {}", bak.display()))?;
        report.backup = Some(bak);
    }
    // record the original before touching the file, so it can never be lost
    let created_at = backup
        .as_ref()
        .map_or_else(config::now_unix, |b| b.created_at);
    cfg.steam.backups.insert(
        key,
        SteamBackup {
            original,
            last_written: Some(new),
            file: path.clone(),
            created_at,
        },
    );
    cfg.save_steam_record()?;
    config::atomic_write(path, edited.as_bytes())?;
    report.written = true;
    Ok(report)
}

/// The record for an account, or one made up from the launch options themselves when they run
/// `starter` but the record is gone (settings deleted): its program is about to be removed, so
/// the options can't stay.
fn record(account: &Account, cfg: &Config, current: Option<&str>) -> Option<SteamBackup> {
    cfg.steam
        .backups
        .get(&account.id.to_string())
        .cloned()
        .or_else(|| {
            let cur = current?;
            play::Starter::locate()
                .is_some_and(|s| s.is_in(cur))
                .then(|| SteamBackup {
                    original: play::strip(cur),
                    last_written: Some(cur.to_owned()),
                    file: account.localconfig.clone(),
                    created_at: config::now_unix(),
                })
        })
}

/// VRChat's launch options for this account, as Steam last saved them.
pub fn current_options(account: &Account) -> Result<Option<String>> {
    vdf::get_launch_options(&read_utf8(&account.localconfig)?, VRCHAT_APP_ID)
}

/// Put the user's original launch options back. Steam must already be closed.
/// `Ok(None)` = VRC Waypoint never changed this account.
pub fn restore(
    account: &Account,
    cfg: &mut Config,
    force: bool,
    dry_run: bool,
) -> Result<Option<Report>> {
    let key = account.id.to_string();
    let path = &account.localconfig;
    let text = read_utf8(path)?;
    let current = vdf::get_launch_options(&text, VRCHAT_APP_ID)?;
    let Some(backup) = record(account, cfg, current.as_deref()) else {
        return Ok(None);
    };
    let mut report = Report {
        account: account.label(),
        file: path.clone(),
        before: current.clone(),
        after: backup.original.clone(),
        written: false,
        backup: None,
    };
    let Some(target) = plan_restore(current.as_deref(), &backup, force)? else {
        if !dry_run {
            cfg.steam.backups.remove(&key);
            cfg.save_steam_record()?;
        }
        return Ok(Some(report));
    };
    let edited = vdf::set_launch_options(&text, VRCHAT_APP_ID, target.as_deref())?;
    report.after = target;
    if dry_run {
        return Ok(Some(report));
    }
    config::atomic_write(path, edited.as_bytes())?;
    cfg.steam.backups.remove(&key);
    cfg.save_steam_record()?;
    report.written = true;
    Ok(Some(report))
}

/// Like [`apply`] but for a running Steam: Steam's own UI sets the options (see
/// [`crate::steam_live`]). The file is only read, never written; Steam saves it itself.
pub fn apply_live(account: &Account, cfg: &mut Config, ours: &str) -> Result<Report> {
    let path = &account.localconfig;
    let text = read_utf8(path)?;
    // the file may lag behind what Steam holds in memory; plan_apply accepts both our last
    // value and the original
    let current = vdf::get_launch_options(&text, VRCHAT_APP_ID)?;
    let key = account.id.to_string();
    let backup = cfg.steam.backups.get(&key).cloned();
    let (original, new) = plan_apply(current.as_deref(), backup.as_ref(), ours)?;
    let mut report = Report {
        account: account.label(),
        file: path.clone(),
        before: current,
        after: Some(new.clone()),
        written: false,
        backup: None,
    };
    // (the starter is written so rarely that the player may have taken it out since: set it again)
    if backup.as_ref().and_then(|b| b.last_written.as_deref()) == Some(new.as_str())
        && !play::names_starter(&new)
    {
        return Ok(report);
    }
    // record the original first, so it can never be lost
    let created_at = backup
        .as_ref()
        .map_or_else(config::now_unix, |b| b.created_at);
    let previous = backup.clone();
    cfg.steam.backups.insert(
        key.clone(),
        SteamBackup {
            original,
            last_written: Some(new.clone()),
            file: path.clone(),
            created_at,
        },
    );
    cfg.save_steam_record()?;
    if let Err(e) = crate::steam_live::set_launch_options(VRCHAT_APP_ID, Some(&new)) {
        match previous {
            Some(b) => cfg.steam.backups.insert(key, b),
            None => cfg.steam.backups.remove(&key),
        };
        cfg.save_steam_record()?;
        return Err(e);
    }
    report.written = true;
    Ok(report)
}

/// Like [`restore`] but for a running Steam. `Ok(None)` = never changed this account.
pub fn restore_live(account: &Account, cfg: &mut Config) -> Result<Option<Report>> {
    let key = account.id.to_string();
    let path = &account.localconfig;
    let text = read_utf8(path)?;
    let current = vdf::get_launch_options(&text, VRCHAT_APP_ID)?;
    let Some(backup) = record(account, cfg, current.as_deref()) else {
        return Ok(None);
    };
    // the file lags, so it may still show the original; a value that is neither ours nor the
    // original is the player's own edit, which stays
    let target = plan_restore(current.as_deref(), &backup, false)?;
    if target.is_none() && current != backup.original {
        cfg.steam.backups.remove(&key);
        cfg.save_steam_record()?;
        return Ok(Some(Report {
            account: account.label(),
            file: path.clone(),
            before: current.clone(),
            after: current,
            written: false,
            backup: None,
        }));
    }
    let target = target.unwrap_or(backup.original);
    crate::steam_live::set_launch_options(VRCHAT_APP_ID, target.as_deref())?;
    cfg.steam.backups.remove(&key);
    cfg.save_steam_record()?;
    Ok(Some(Report {
        account: account.label(),
        file: path.clone(),
        before: current,
        after: target,
        written: true,
        backup: None,
    }))
}

pub fn bak_path(localconfig: &Path) -> PathBuf {
    let mut p = localconfig.as_os_str().to_owned();
    p.push(".vrcwaypoint.bak");
    PathBuf::from(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn backup(original: Option<&str>, last: Option<&str>) -> SteamBackup {
        SteamBackup {
            original: original.map(Into::into),
            last_written: last.map(Into::into),
            file: "x".into(),
            created_at: 0,
        }
    }

    const OURS: &str = "vrchat://launch?id=A";

    #[test]
    fn first_apply_keeps_user_options() {
        let (orig, new) = plan_apply(Some("--enable-sdk-log-levels"), None, OURS).unwrap();
        assert_eq!(orig.as_deref(), Some("--enable-sdk-log-levels"));
        assert_eq!(new, format!("{OURS} --enable-sdk-log-levels"));

        let (orig, new) = plan_apply(None, None, OURS).unwrap();
        assert_eq!(orig, None);
        assert_eq!(new, OURS);

        let (orig, new) = plan_apply(Some("  "), None, OURS).unwrap();
        assert_eq!(orig.as_deref(), Some("  "));
        assert_eq!(new, OURS);
    }

    #[test]
    fn reapply_uses_stored_original() {
        let b = backup(Some("--x"), Some("vrchat://launch?id=OLD --x"));
        let (orig, new) = plan_apply(Some("vrchat://launch?id=OLD --x"), Some(&b), OURS).unwrap();
        assert_eq!(orig.as_deref(), Some("--x"));
        assert_eq!(new, format!("{OURS} --x"));
        // Steam reverted to the original: fine too
        assert!(plan_apply(Some("--x"), Some(&b), OURS).is_ok());
    }

    #[test]
    fn users_own_edit_becomes_the_new_original() {
        let b = backup(Some("--x"), Some("vrchat://launch?id=OLD --x"));
        let (orig, new) = plan_apply(Some("--y"), Some(&b), OURS).unwrap();
        assert_eq!(orig.as_deref(), Some("--y"));
        assert_eq!(new, format!("{OURS} --y"));
    }

    #[test]
    fn any_string_of_ours_keeps_the_original() {
        // another hub's link, other startup parameters, or a lagging file: never an error
        let b = backup(Some("--keep"), Some("vrchat://launch?id=B --keep"));
        for cur in [
            "vrchat://launch?id=A --no-vr --keep",
            "vrchat://launch?id=A --no-vr --enable-sdk-log-levels --keep",
            "--keep",
        ] {
            let (orig, new) = plan_apply(Some(cur), Some(&b), OURS).unwrap();
            assert_eq!(orig.as_deref(), Some("--keep"), "{cur}");
            assert_eq!(new, format!("{OURS} --keep"));
        }
    }

    #[test]
    fn existing_launch_link_without_backup_is_stripped() {
        let (orig, _) = plan_apply(
            Some("vrchat://launch?id=X --no-vr --fps=90 -screen-width 1920 -screen-height 1080 --mine"),
            None,
            OURS,
        )
        .unwrap();
        assert_eq!(orig.as_deref(), Some("--mine"));
        let (orig, _) = plan_apply(Some("VRCHAT://launch?id=X --no-vr"), None, OURS).unwrap();
        assert_eq!(orig, None);
    }

    #[test]
    fn command_placeholder_keeps_our_part_behind_the_game() {
        let new = |own: &str| plan_apply(Some(own), None, OURS).unwrap().1;
        assert_eq!(
            new("tool.exe %command% --x"),
            format!("tool.exe %command% {OURS} --x")
        );
        assert_eq!(new("%command%"), format!("%command% {OURS}"));
        assert_eq!(
            new(r#""C:\my tools\w.exe" %COMMAND%"#),
            format!(r#""C:\my tools\w.exe" %COMMAND% {OURS}"#)
        );
        assert_eq!(
            new(r#"w.exe "%command%" -y"#),
            format!(r#"w.exe "%command%" {OURS} -y"#)
        );
        // the next hub and the restore both start from the player's own text
        let b = backup(
            Some("tool.exe %command% --x"),
            Some("tool.exe %command% vrchat://launch?id=OLD --x"),
        );
        let cur = b.last_written.clone();
        let (orig, next) = plan_apply(cur.as_deref(), Some(&b), OURS).unwrap();
        assert_eq!(orig, b.original);
        assert_eq!(next, format!("tool.exe %command% {OURS} --x"));
        assert_eq!(
            plan_restore(Some(&next), &b, false).unwrap(),
            Some(b.original.clone())
        );
    }

    const STARTER: &str = r#""C:\U\play\waypoint-play.exe" %command%"#;

    #[test]
    fn starter_replaces_a_link_and_comes_off_again() {
        // first time, on top of the player's own options
        let (orig, new) = plan_apply(Some("--x"), None, STARTER).unwrap();
        assert_eq!(orig.as_deref(), Some("--x"));
        assert_eq!(new, format!("{STARTER} --x"));
        // coming from the old way (a link for one hub)
        let b = backup(Some("--x"), Some("vrchat://launch?id=OLD --no-vr --x"));
        let (orig, new) = plan_apply(b.last_written.as_deref(), Some(&b), STARTER).unwrap();
        assert_eq!(orig, b.original);
        assert_eq!(new, format!("{STARTER} --x"));
        // written again: nothing changes
        let b = backup(Some("--x"), Some(&new));
        let again = plan_apply(Some(&new), Some(&b), STARTER).unwrap();
        assert_eq!(again, (Some("--x".into()), new.clone()));
        // back to the old way
        let (orig, link) = plan_apply(Some(&new), Some(&b), OURS).unwrap();
        assert_eq!(orig.as_deref(), Some("--x"));
        assert_eq!(link, format!("{OURS} --x"));
        // off
        assert_eq!(
            plan_restore(Some(&new), &b, false).unwrap(),
            Some(Some("--x".into()))
        );
    }

    #[test]
    fn options_changed_around_the_starter_are_kept() {
        let b = backup(Some("--x"), Some(&format!("{STARTER} --x")));
        let edited = format!("{STARTER} --fps=120");
        let (orig, new) = plan_apply(Some(&edited), Some(&b), STARTER).unwrap();
        assert_eq!(orig.as_deref(), Some("--fps=120"));
        assert_eq!(new, edited);
        assert_eq!(
            plan_restore(Some(&edited), &b, false).unwrap(),
            Some(Some("--fps=120".into()))
        );
        // the other launcher's starter is not the player's either
        let other = r#""C:\U\dev\play\waypoint-play.exe" %command% --x"#;
        let (orig, new) = plan_apply(Some(other), None, STARTER).unwrap();
        assert_eq!(orig.as_deref(), Some("--x"));
        assert_eq!(new, format!("{STARTER} --x"));
        // nothing can go in front of a quoted command: say so, write nothing
        assert!(plan_apply(Some(r#"cmd /c "start %command%""#), None, STARTER).is_err());
    }

    #[test]
    fn stripping_keeps_quotes_and_spacing() {
        for (all, own) in [
            (
                r#"vrchat://launch?id=X --no-vr --dir="C:\a  b" --mine"#,
                Some(r#"--dir="C:\a  b" --mine"#),
            ),
            (
                r#"cmd /c "start %command% vrchat://launch?id=X""#,
                Some(r#"cmd /c "start %command%""#),
            ),
            (
                "tool %command% vrchat://launch?id=X -screen-width 100 --mine",
                Some("tool %command% --mine"),
            ),
            ("vrchat://launch?id=X", None),
        ] {
            assert_eq!(strip_ours(all).as_deref(), own, "{all}");
        }
    }

    #[test]
    fn restore_rules() {
        let b = backup(None, Some(OURS));
        assert_eq!(plan_restore(Some(OURS), &b, false).unwrap(), Some(None));
        assert_eq!(plan_restore(None, &b, false).unwrap(), None);
        // another hub's string is ours too
        assert_eq!(
            plan_restore(Some("vrchat://launch?id=Z --no-vr"), &b, false).unwrap(),
            Some(None)
        );
        // the player's own edit stays unless forced
        assert_eq!(
            plan_restore(Some("--user-changed"), &b, false).unwrap(),
            None
        );
        assert_eq!(
            plan_restore(Some("--user-changed"), &b, true).unwrap(),
            Some(None)
        );
    }

    #[test]
    fn picks_explicit_then_remembered_then_newest() {
        let acc = |id, ts| Account {
            id,
            persona: None,
            login_timestamp: ts,
            localconfig: "x".into(),
            modified: None,
        };
        let accounts = vec![acc(1, Some(10)), acc(2, Some(20)), acc(3, None)];
        let mut cfg = Config::default();
        assert_eq!(pick_account(&accounts, Some(3), &cfg).unwrap().0.id, 3);
        assert!(pick_account(&accounts, Some(9), &cfg).is_err());
        assert_eq!(pick_account(&accounts, None, &cfg).unwrap().0.id, 2);
        cfg.steam.last_active_account = Some(1);
        assert_eq!(pick_account(&accounts, None, &cfg).unwrap().0.id, 1);
    }

    #[test]
    fn finds_vrchat_and_accounts_in_fake_steam() {
        let root = std::env::temp_dir().join(format!("vrcw-steam-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let lib2 = root.join("lib2");
        fs::create_dir_all(root.join("steamapps")).unwrap();
        fs::create_dir_all(root.join("config")).unwrap();
        fs::write(
            root.join("steamapps/libraryfolders.vdf"),
            format!(
                "\"libraryfolders\"\n{{\n\t\"0\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n\t\"1\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n}}\n",
                vdf::escape(&root.to_string_lossy()),
                vdf::escape(&lib2.to_string_lossy())
            ),
        )
        .unwrap();
        let vrc = lib2.join("steamapps/common/VRChat");
        fs::create_dir_all(&vrc).unwrap();
        fs::write(vrc.join("launch.exe"), b"").unwrap();
        fs::write(
            lib2.join("steamapps/appmanifest_438100.acf"),
            "\"AppState\"\n{\n\t\"appid\"\t\t\"438100\"\n\t\"installdir\"\t\t\"VRChat\"\n}\n",
        )
        .unwrap();
        let ud = root.join("userdata/12345/config");
        fs::create_dir_all(&ud).unwrap();
        fs::write(
            ud.join("localconfig.vdf"),
            include_str!("../tests/fixtures/localconfig_lf.vdf"),
        )
        .unwrap();
        fs::write(
            root.join("config/loginusers.vdf"),
            format!(
                "\"users\"\n{{\n\t\"{}\"\n\t{{\n\t\t\"PersonaName\"\t\t\"Tester\"\n\t\t\"Timestamp\"\t\t\"5\"\n\t}}\n}}\n",
                STEAM_ID64_BASE + 12345
            ),
        )
        .unwrap();

        let steam = Steam::locate(Some(&root)).unwrap();
        assert_eq!(steam.vrchat_dir().unwrap(), vrc);
        let accounts = steam.accounts().unwrap();
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0].id, 12345);
        assert_eq!(accounts[0].persona.as_deref(), Some("Tester"));
        let _ = fs::remove_dir_all(&root);
    }
}
