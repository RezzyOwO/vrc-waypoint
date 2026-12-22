//! Local settings and state in `%APPDATA%\VRCWaypoint\config.json`.
//!
//! For Steam it keeps what is needed to restore safely: the user's original launch
//! options per Steam account and the exact value we last wrote.
//! Never holds secrets (tokens and cookies live in Credential Manager).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use vrcwaypoint_shared::instance::Instance;
use vrcwaypoint_shared::rules::{Role, MAX_INSTANCES};

pub const CONFIG_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub version: u32,
    #[serde(default)]
    pub steam: SteamState,
    /// Saved hubs, on this PC only and shared ones.
    #[serde(default)]
    pub homeworlds: Vec<Homeworld>,
    /// `id` of the active homeworld.
    #[serde(default)]
    pub active: Option<String>,
    /// Set when a global hub is the main hub instead of `active`. Follows the server; cleared
    /// when a normal hub becomes main or the global hub is gone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub global_main: Option<GlobalMain>,
    /// Local boot preferences. Never from a server.
    #[serde(default)]
    pub boot: BootPrefs,
    /// Look of the desktop app.
    #[serde(default)]
    pub ui: UiPrefs,
    /// The Waypoint server. Holds no secrets: the account key and token are in
    /// Credential Manager.
    #[serde(default)]
    pub server: ServerPrefs,
    /// Discord Rich Presence.
    #[serde(default)]
    pub discord: DiscordPrefs,
    #[serde(default)]
    pub updates: UpdatePrefs,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            version: CONFIG_VERSION,
            steam: SteamState::default(),
            homeworlds: Vec::new(),
            active: None,
            global_main: None,
            boot: BootPrefs::default(),
            ui: UiPrefs::default(),
            server: ServerPrefs::default(),
            discord: DiscordPrefs::default(),
            updates: UpdatePrefs::default(),
        }
    }
}

/// How the app updates, and the oldest version that may still be used.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdatePrefs {
    /// Get new versions on its own. Off: the app only says that there is one.
    #[serde(default = "default_true")]
    pub auto: bool,
    /// Last minimum version the Waypoint server named. Kept here so that going offline doesn't
    /// unlock a copy that is too old.
    #[serde(default)]
    pub min_version: String,
    /// The same from the signed update manifest: the oldest build time allowed.
    #[serde(default)]
    pub min_built_at: u64,
    /// Build whose changes the user has seen; another one running means "What's new" is due.
    #[serde(default)]
    pub seen_build: String,
    /// Dev launcher only: build updates from the source on this PC instead of downloading signed
    /// builds. `None` = not chosen: on when Git and Rust are installed. The main launcher ignores
    /// this and takes signed builds only.
    #[serde(default)]
    pub from_source: Option<bool>,
}

impl Default for UpdatePrefs {
    fn default() -> Self {
        UpdatePrefs {
            auto: true,
            min_version: String::new(),
            min_built_at: 0,
            seen_build: String::new(),
            from_source: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlobalMain {
    /// Server hub id: what the hub is recognised by when it moves. Missing in older configs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub label: String,
    /// The hub's place (instance number 1), kept up to date with every sync.
    pub location: String,
    /// Which of its instances to go to, as last heard.
    #[serde(default = "one")]
    pub number: u32,
}

fn one() -> u32 {
    1
}

impl GlobalMain {
    /// The instance to go to. Validated like everything read from the file.
    pub fn instance(&self) -> Option<Instance> {
        let n = self.number.clamp(1, MAX_INSTANCES);
        Some(Instance::parse_location(&self.location).ok()?.numbered(n))
    }
}

/// A saved homeworld: a label plus the instance location. The location is
/// re-validated every time it is used (config on disk is not trusted).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Homeworld {
    pub id: String,
    pub label: String,
    pub location: String,
    /// The hub's owner or an admin moved it to a different world. Launch keeps using `location`
    /// until the user accepts the new one, so nobody else can silently decide which world opens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_location: Option<String>,
    /// Members of the hub (VRChat `usr_` IDs plus a cached name); re-validated before use.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub members: Vec<Member>,
    /// Set when this hub is shared through the Waypoint server. `None` = local only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<Remote>,
}

/// The server side of a shared hub, as last seen. Untrusted like the rest of the file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Remote {
    /// Server hub id.
    pub id: String,
    /// Last seen `rev`; sent back so only changes come down.
    pub rev: i64,
    /// My role there: `owner`, `admin` or `member`.
    pub role: Role,
    /// Server account id -> VRChat `usr_` id of each member (claimed, unverified).
    #[serde(default)]
    pub accounts: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerPrefs {
    #[serde(default = "default_server_url")]
    pub url: String,
    /// Show me as offline to the people in my hubs.
    #[serde(default)]
    pub appear_offline: bool,
    /// Do not tell my hubs when I am in the hub's world (they still see me as online).
    #[serde(default)]
    pub hide_home: bool,
    /// Set by Log out: the next login must link Discord again before the server is used.
    #[serde(default)]
    pub relink_discord: bool,
    /// Name of the Discord account linked to this PC (a cache: the server is the authority).
    /// Linking is mandatory; while this is empty the app asks for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discord: Option<String>,
}

/// The server every user's app talks to.
pub const PRODUCTION_SERVER: &str = "https://waypoint.rezzyowo.net";
/// The test server, with its own accounts and hubs: the dev launcher and `cargo run`.
pub const DEV_SERVER: &str = "https://waypoint-dev.rezzyowo.net";

/// Address of a legal page (`privacy`, `terms`, `imprint`): always the official one, also in the
/// dev launcher and whatever server the config names.
pub fn legal_url(page: &str) -> String {
    format!("{PRODUCTION_SERVER}/{page}")
}

pub fn default_server_url() -> String {
    let test_copy = crate::sys::is_dev() || crate::sys::is_cargo_build();
    if test_copy {
        DEV_SERVER
    } else {
        PRODUCTION_SERVER
    }
    .to_owned()
}

impl Default for ServerPrefs {
    fn default() -> Self {
        ServerPrefs {
            url: default_server_url(),
            appear_offline: false,
            hide_home: false,
            relink_discord: false,
            discord: None,
        }
    }
}

/// Discord Rich Presence (local only: shown by the Discord app on this PC).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscordPrefs {
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Include the active hub's name.
    #[serde(default = "default_true")]
    pub show_hub: bool,
    /// Say if I am in the launcher, in VRChat or in the hub (off: only that Waypoint is open).
    #[serde(default = "default_true")]
    pub show_activity: bool,
    /// How many people are in the hub with me (shown next to the hub's name).
    #[serde(default = "default_true")]
    pub show_people: bool,
    /// The running clock.
    #[serde(default = "default_true")]
    pub show_time: bool,
    /// Show the "Get VRC Waypoint" button (only used once there is a download page).
    #[serde(default)]
    pub show_button: bool,
}

impl Default for DiscordPrefs {
    fn default() -> Self {
        DiscordPrefs {
            enabled: true,
            show_hub: true,
            show_activity: true,
            show_people: true,
            show_time: true,
            show_button: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub id: String,
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiPrefs {
    /// Play animations (also off when Windows asks for reduced motion).
    #[serde(default = "default_true")]
    pub animations: bool,
    /// App theme id (see `THEMES`); unknown ids fall back to the first one.
    #[serde(default = "default_theme")]
    pub theme: String,
    /// How solid the window background is, in percent. Text and pictures stay solid.
    /// Read it with [`UiPrefs::opacity_pct`].
    #[serde(default = "default_opacity")]
    pub opacity: u8,
    /// Blur what is behind the window (Windows 11 22H2 and later).
    #[serde(default)]
    pub glass: bool,
    /// The first-run setup (hub, Steam) was finished or skipped.
    #[serde(default)]
    pub onboarded: bool,
    /// Announcements the user closed (ids). Pruned to the ones still running.
    #[serde(default)]
    pub dismissed_notes: Vec<String>,
}

fn default_true() -> bool {
    true
}

fn default_theme() -> String {
    THEMES[0].to_string()
}

fn default_opacity() -> u8 {
    100
}

/// Lowest window opacity: below this, text gets hard to read over a bright desktop.
pub const MIN_OPACITY: u8 = 50;
/// Opacity that frosted glass starts with: on a solid window the blur would not be visible.
pub const GLASS_OPACITY: u8 = 80;

/// Ids of the app themes, in the order the picker shows them.
pub const THEMES: [&str; 7] = [
    "charcoal", "midnight", "mocha", "onyx", "forest", "rosewood", "violet",
];

/// The theme id to use for a stored value: unknown or empty ids become the default.
pub fn theme_or_default(id: &str) -> &'static str {
    THEMES
        .iter()
        .copied()
        .find(|t| *t == id)
        .unwrap_or(THEMES[0])
}

impl UiPrefs {
    /// The window opacity to use: a stored value outside the allowed range is clamped.
    pub fn opacity_pct(&self) -> u8 {
        self.opacity.clamp(MIN_OPACITY, 100)
    }

    /// Switch frosted glass. A solid window becomes see-through with it, and solid again after.
    pub fn set_glass(&mut self, on: bool) {
        self.glass = on;
        match (on, self.opacity_pct()) {
            (true, 100) => self.opacity = GLASS_OPACITY,
            (false, GLASS_OPACITY) => self.opacity = 100,
            _ => {}
        }
    }
}

impl Default for UiPrefs {
    fn default() -> Self {
        UiPrefs {
            animations: true,
            theme: default_theme(),
            opacity: default_opacity(),
            glass: false,
            onboarded: false,
            dismissed_notes: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootPrefs {
    #[serde(default)]
    pub desktop: bool,
    /// Startup parameters that are switched on: id (see `launch::PARAMS`) -> value.
    #[serde(default)]
    pub params: BTreeMap<String, String>,
    /// While playing in VR, shrink the VRChat game window to its smallest size.
    #[serde(default)]
    pub shrink_vr_window: bool,
    /// When VRChat closes unexpectedly inside a hub's instance, offer to start it again and
    /// return to that instance.
    #[serde(default = "default_true")]
    pub crash_return: bool,
    /// Old fields, moved into `params` when the config is loaded.
    #[serde(default, skip_serializing)]
    pub fps: Option<u16>,
    #[serde(default, skip_serializing)]
    pub profile: Option<u8>,
}

impl Default for BootPrefs {
    fn default() -> Self {
        BootPrefs {
            desktop: false,
            params: BTreeMap::new(),
            shrink_vr_window: false,
            crash_return: true,
            fps: None,
            profile: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SteamState {
    /// Steam account (32-bit account ID) last seen as active while Steam ran.
    /// `ActiveUser` is 0 while Steam is closed (spike S7), so we remember it.
    #[serde(default)]
    pub last_active_account: Option<u32>,
    /// Keyed by account ID (as string, JSON keys must be strings).
    #[serde(default)]
    pub backups: BTreeMap<String, SteamBackup>,
    /// Keep Steam's Play button in step with the active hub automatically (on by default).
    #[serde(default = "yes")]
    pub sync: bool,
    /// May Waypoint use Steam's local debugging port, so the Play button changes while Steam is
    /// open? `None` = not asked yet. Never switched on without a yes: any program on this PC can
    /// control Steam through that port.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live: Option<bool>,
    /// Waypoint made the flag file that opens the port (another tool may have made it instead;
    /// then turning live changes off or uninstalling leaves the file alone).
    #[serde(default)]
    pub flag_ours: bool,
    /// Steam's Play button goes through Waypoint's starter (see `play`): hubs switch at once and
    /// Steam's launch options are written only once. `None` = not asked yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starter: Option<bool>,
}

fn yes() -> bool {
    true
}

impl Default for SteamState {
    fn default() -> Self {
        SteamState {
            last_active_account: None,
            backups: BTreeMap::new(),
            sync: true,
            live: None,
            flag_ours: false,
            starter: None,
        }
    }
}

/// What we need to put an account's launch options back exactly as they were.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SteamBackup {
    /// The user's own launch options before we first wrote (`None` = key absent).
    pub original: Option<String>,
    /// Exactly what we wrote last time.
    pub last_written: Option<String>,
    /// The file we edit, for reference.
    pub file: PathBuf,
    /// Unix seconds of the first write.
    pub created_at: u64,
}

pub fn config_dir() -> Result<PathBuf> {
    if let Some(d) = std::env::var_os("VRCWAYPOINT_CONFIG_DIR") {
        return Ok(PathBuf::from(d));
    }
    let appdata = std::env::var_os("APPDATA").ok_or_else(|| anyhow!("%APPDATA% is not set"))?;
    Ok(PathBuf::from(appdata).join(crate::sys::data_name()))
}

pub fn config_path() -> Result<PathBuf> {
    Ok(config_dir()?.join("config.json"))
}

impl Config {
    /// `id` of the player's own hub that is the main hub; `None` while a global hub is.
    pub fn own_main(&self) -> Option<&str> {
        self.active
            .as_deref()
            .filter(|_| self.global_main.is_none())
    }

    /// Missing file = defaults. A broken file is an error: it may hold the only
    /// record of the user's original Steam launch options, so we never silently
    /// reset it.
    pub fn load() -> Result<Config> {
        Self::load_from(&config_path()?)
    }

    pub fn load_from(path: &Path) -> Result<Config> {
        let text = match fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Config::default()),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        let cfg: Config = serde_json::from_str(&text).with_context(|| {
            format!(
                "{} is damaged; fix or move it away and try again",
                path.display()
            )
        })?;
        if cfg.version > CONFIG_VERSION {
            bail!(
                "{} was written by a newer VRC Waypoint (config v{}); update the app",
                path.display(),
                cfg.version
            );
        }
        let mut cfg = cfg;
        if let Some(f) = cfg.boot.fps.take() {
            cfg.boot.params.entry("fps".into()).or_insert(f.to_string());
        }
        if let Some(p) = cfg.boot.profile.take() {
            cfg.boot
                .params
                .entry("profile".into())
                .or_insert(p.to_string());
        }
        Ok(cfg)
    }

    pub fn save(&self) -> Result<()> {
        self.save_to(&config_path()?)
    }

    /// The main launcher used the dev server before production existed, and saved its address.
    /// Point such a config at production. Returns false when there was nothing to do.
    ///
    /// The two servers share no data: hubs I own lose their link to the dev server, so the sync
    /// uploads them to production. Hubs of other people are theirs to upload, so they are dropped;
    /// joining again takes a new invite.
    pub fn move_to_production(&mut self) -> bool {
        if self.server.url.trim_end_matches('/') != DEV_SERVER {
            return false;
        }
        self.server.url = PRODUCTION_SERVER.to_owned();
        // production doesn't know this account yet: the app asks to link Discord
        self.server.discord = None;
        self.homeworlds
            .retain(|h| h.remote.as_ref().is_none_or(|r| r.role == Role::Owner));
        for h in &mut self.homeworlds {
            h.remote = None;
        }
        let gone = |id: &String| !self.homeworlds.iter().any(|h| &h.id == id);
        if self.active.as_ref().is_some_and(gone) {
            self.active = self.homeworlds.first().map(|h| h.id.clone());
        }
        true
    }

    /// Load the config, change it and save it as one step. Several threads change it (sync, Steam,
    /// buttons); loading, working for a while and saving the old copy would undo whatever the
    /// others saved in between. So: do slow work first, then change only what is needed here.
    /// Do not call this again from inside `f`.
    pub fn update<T>(f: impl FnOnce(&mut Config) -> Result<T>) -> Result<(Config, T)> {
        Self::update_at(&config_path()?, f)
    }

    fn update_at<T>(path: &Path, f: impl FnOnce(&mut Config) -> Result<T>) -> Result<(Config, T)> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _one_at_a_time = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut cfg = Self::load_from(path)?;
        let out = f(&mut cfg)?;
        cfg.save_to(path)?;
        Ok((cfg, out))
    }

    /// Save only what the Steam writer owns (the backups and the last account), so a Steam write
    /// that takes a while does not undo other changes.
    pub fn save_steam_record(&self) -> Result<()> {
        Self::update(|c| {
            c.steam.backups = self.steam.backups.clone();
            c.steam.last_active_account = self.steam.last_active_account;
            Ok(())
        })
        .map(|_| ())
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let json = serde_json::to_string_pretty(self)?;
        atomic_write(path, json.as_bytes())
    }
}

/// Write to a temp file next to `path`, flush it to disk, then rename over the
/// target (on Windows `std::fs::rename` replaces an existing file).
pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU32, Ordering};
    // a name of its own for each write, so two writers never share a temp file
    static N: AtomicU32 = AtomicU32::new(0);
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(
        ".{}-{}.vrcwaypoint.tmp",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let tmp = PathBuf::from(tmp);
    let write = || -> Result<()> {
        let mut f =
            fs::File::create(&tmp).with_context(|| format!("creating {}", tmp.display()))?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        if fs::read(&tmp)? != bytes {
            bail!("verification of {} failed; nothing changed", tmp.display());
        }
        fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))
    };
    let r = write();
    if r.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    r
}

pub fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appearance_defaults_and_glass() {
        // a config from before these options existed: solid window, no glass
        let mut u: UiPrefs = serde_json::from_str(r#"{"theme":"mocha"}"#).unwrap();
        assert_eq!((u.opacity_pct(), u.glass), (100, false));
        assert!(THEMES.iter().all(|t| theme_or_default(t) == *t));

        // glass makes a solid window see-through, and gives the solid window back
        u.set_glass(true);
        assert_eq!((u.opacity_pct(), u.glass), (GLASS_OPACITY, true));
        u.set_glass(false);
        assert_eq!((u.opacity_pct(), u.glass), (100, false));
        // an opacity the user picked is kept
        u.opacity = 65;
        u.set_glass(true);
        u.set_glass(false);
        assert_eq!(u.opacity_pct(), 65);
        // hand-edited values stay readable
        u.opacity = 0;
        assert_eq!(u.opacity_pct(), MIN_OPACITY);
    }

    #[test]
    fn round_trip_and_damaged_file() {
        let dir = std::env::temp_dir().join(format!("vrcw-cfg-{}", std::process::id()));
        let p = dir.join("config.json");
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(Config::load_from(&p).unwrap().steam.backups.len(), 0);

        let mut c = Config::default();
        c.steam.last_active_account = Some(42);
        c.steam.backups.insert(
            "42".into(),
            SteamBackup {
                original: None,
                last_written: Some("x".into()),
                file: "f".into(),
                created_at: 1,
            },
        );
        c.save_to(&p).unwrap();
        let back = Config::load_from(&p).unwrap();
        assert_eq!(back.steam.backups["42"], c.steam.backups["42"]);

        fs::write(&p, "{not json").unwrap();
        assert!(Config::load_from(&p).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn changes_from_many_threads_are_all_kept() {
        let dir = std::env::temp_dir().join(format!("vrcw-cfg-many-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let p = dir.join("config.json");
        std::thread::scope(|s| {
            for t in 0..4 {
                let p = &p;
                s.spawn(move || {
                    for i in 0..10 {
                        Config::update_at(p, |c| {
                            c.ui.dismissed_notes.push(format!("{t}-{i}"));
                            Ok(())
                        })
                        .unwrap();
                    }
                });
            }
        });
        let c = Config::load_from(&p).unwrap();
        assert_eq!(c.ui.dismissed_notes.len(), 40);
        // no temp files left behind
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn old_configs_have_not_agreed_to_live_changes() {
        let c: Config = serde_json::from_str(r#"{"version":1,"steam":{"sync":true}}"#).unwrap();
        assert_eq!(c.steam.live, None);
        assert!(!c.steam.flag_ours);
    }

    #[test]
    fn moving_to_production_keeps_only_my_hubs() {
        let hub = |id: &str, role: Option<&str>| {
            let mut h = serde_json::json!({"id": id, "label": id, "location": "x"});
            if let Some(r) = role {
                h["remote"] = serde_json::json!({"id": "r", "rev": 1, "role": r});
            }
            h
        };
        let mut c: Config = serde_json::from_value(serde_json::json!({
            "version": 1,
            "active": "theirs",
            "server": {"url": DEV_SERVER, "discord": "someone", "appear_offline": true},
            "homeworlds": [
                hub("theirs", Some("member")),
                hub("mine", Some("owner")),
                hub("local", None),
            ],
        }))
        .unwrap();
        assert!(c.move_to_production());
        assert_eq!(c.server.url, PRODUCTION_SERVER);
        assert_eq!(c.server.discord, None);
        assert!(c.server.appear_offline, "other choices stay");
        let ids: Vec<&str> = c.homeworlds.iter().map(|h| h.id.as_str()).collect();
        assert_eq!(ids, ["mine", "local"]);
        assert!(c.homeworlds.iter().all(|h| h.remote.is_none()));
        assert_eq!(c.active.as_deref(), Some("mine"));

        // once only, and never for a server the user set
        assert!(!c.move_to_production());
        c.server.url = "http://127.0.0.1:8787".into();
        assert!(!c.move_to_production());
    }

    #[test]
    fn tests_and_cargo_run_use_the_dev_server() {
        assert_eq!(default_server_url(), DEV_SERVER);
    }

    #[test]
    fn legal_pages_are_the_official_ones() {
        let url = legal_url("terms#vrchat");
        assert_eq!(url, "https://waypoint.rezzyowo.net/terms#vrchat");
    }

    #[test]
    fn old_configs_keep_updating() {
        let c: Config = serde_json::from_str(r#"{"version":1}"#).unwrap();
        assert_eq!(c.updates, UpdatePrefs::default());
        assert!(c.updates.auto);
        assert_eq!(c.updates.from_source, None);
    }
}
