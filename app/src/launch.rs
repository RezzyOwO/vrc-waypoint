//! Launch VRChat into an instance (launcher mode).
//!
//! - Preferred: VRChat's own `launch.exe "vrchat://launch?id=…"` (spike S13: URL passed
//!   through unchanged, no Steam dialog, works without a registered `vrchat://` handler).
//! - Fallback: `steam.exe -- steam://run/438100//<url>` (never a trailing `/`).
//! - Always an argument array (CreateProcessW via `std::process::Command`), never a
//!   shell string, never `cmd /c start`, never the `open` crate.
//! - Never while `VRChat.exe` runs: a launch link starts a second client on the
//!   same account (spike S5).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};

use crate::instance::Instance;
use crate::steam::{registry_active_user, Steam, VRCHAT_APP_ID};
use crate::sys;

/// What a startup parameter looks like.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// just the flag
    Flag,
    /// `flag=N`, N within the range
    Int(i32, i32),
    /// `flag=HEX`, 1 to 16 hex digits
    Hex,
    /// `flag=name`: letters, digits, `_ - .`, up to 48 characters, no spaces
    Name,
    /// `flag N` (Unity style), one of the listed values
    Choice(&'static [&'static str]),
    /// `-screen-width W -screen-height H`, written `WxH`
    Resolution,
}

/// One startup parameter VRChat understands. Only these exist, each with a bounded value
/// (nothing free-form reaches the command line).
#[derive(Debug, Clone, Copy)]
pub struct Param {
    pub id: &'static str,
    pub label: &'static str,
    pub flag: &'static str,
    pub desc: &'static str,
    pub kind: Kind,
    /// value shown when the player turns the parameter on
    pub default: &'static str,
}

const fn flag(id: &'static str, label: &'static str, f: &'static str, desc: &'static str) -> Param {
    Param {
        id,
        label,
        flag: f,
        desc,
        kind: Kind::Flag,
        default: "",
    }
}

pub const PARAMS: &[Param] = &[
    flag(
        "debug_gui",
        "Debug GUI",
        "--enable-debug-gui",
        "Enables the debug menu (RShift + ` and 1-9) with network and Udon stats.",
    ),
    flag(
        "sdk_logs",
        "SDK log levels",
        "--enable-sdk-log-levels",
        "Writes a lot of extra SDK debug messages to the log.",
    ),
    flag(
        "udon_debug",
        "Udon debug logging",
        "--enable-udon-debug-logging",
        "Logs Udon heap and stack dumps, for world creators.",
    ),
    flag(
        "watch_worlds",
        "Watch worlds",
        "--watch-worlds",
        "Auto-joins new local test worlds when they are rebuilt in Unity.",
    ),
    flag(
        "watch_avatars",
        "Watch avatars",
        "--watch-avatars",
        "Switches to newer local test avatar builds.",
    ),
    flag(
        "skip_registry",
        "Skip registry install",
        "--skip-registry-install",
        "Doesn't update the vrchat:// protocol handler on launch.",
    ),
    flag(
        "hw_off",
        "Disable HW video decode",
        "--disable-hw-video-decoding",
        "Forces software video decoding, e.g. to fix green screens.",
    ),
    flag(
        "hw_on",
        "Enable HW video decode",
        "--enable-hw-video-decoding",
        "Forces GPU decoding for in-world video players.",
    ),
    flag(
        "amd_stutter",
        "AMD stutter workaround",
        "--enable-amd-stutter-workaround",
        "Rendering workaround that may reduce stutter on AMD GPUs.",
    ),
    flag(
        "world_checks",
        "Enforce world server checks",
        "--enforce-world-server-checks",
        "Requires worlds to pass server-side checks.",
    ),
    flag(
        "borderless",
        "Borderless window",
        "-popupwindow",
        "Runs the window without a border.",
    ),
    Param {
        id: "fps",
        label: "FPS cap",
        flag: "--fps",
        desc: "Frame rate cap. 0 removes the cap in Desktop mode.",
        kind: Kind::Int(0, 1000),
        default: "90",
    },
    Param {
        id: "profile",
        label: "Profile slot",
        flag: "--profile",
        desc: "A separate local cache and login slot (0 is the normal one).",
        kind: Kind::Int(0, 99),
        default: "1",
    },
    Param {
        id: "process_priority",
        label: "Process priority",
        flag: "--process-priority",
        desc: "Windows priority from -2 (idle) to 2 (high).",
        kind: Kind::Int(-2, 2),
        default: "1",
    },
    Param {
        id: "main_thread_priority",
        label: "Main thread priority",
        flag: "--main-thread-priority",
        desc: "Priority of Unity's main thread, -2 to 2.",
        kind: Kind::Int(-2, 2),
        default: "1",
    },
    Param {
        id: "affinity",
        label: "CPU affinity mask",
        flag: "--affinity",
        desc: "Hex bitmask of the CPU threads VRChat may use, e.g. FFFF.",
        kind: Kind::Hex,
        default: "FFFF",
    },
    Param {
        id: "midi",
        label: "MIDI device",
        flag: "--midi",
        desc: "Part of a MIDI device's name, for Udon MIDI. No spaces.",
        kind: Kind::Name,
        default: "",
    },
    Param {
        id: "fullscreen",
        label: "Fullscreen",
        flag: "-screen-fullscreen",
        desc: "0 = windowed, 1 = fullscreen.",
        kind: Kind::Choice(&["0", "1"]),
        default: "0",
    },
    Param {
        id: "resolution",
        label: "Resolution",
        flag: "",
        desc: "Window width x height in pixels.",
        kind: Kind::Resolution,
        default: "1920x1080",
    },
];

pub fn param(id: &str) -> Option<&'static Param> {
    PARAMS.iter().find(|p| p.id == id)
}

fn is_hex(v: &str) -> bool {
    (1..=16).contains(&v.len()) && v.chars().all(|c| c.is_ascii_hexdigit())
}

fn parse_resolution(v: &str) -> Option<(u16, u16)> {
    let (w, h) = v.split_once(['x', 'X'])?;
    let (w, h): (u16, u16) = (w.parse().ok()?, h.parse().ok()?);
    ((320..=16384).contains(&w) && (240..=16384).contains(&h)).then_some((w, h))
}

impl Param {
    pub fn check(&self, v: &str) -> Result<()> {
        let ok = match self.kind {
            Kind::Flag => v.is_empty(),
            Kind::Int(lo, hi) => v.parse::<i32>().is_ok_and(|n| (lo..=hi).contains(&n)),
            Kind::Hex => is_hex(v),
            Kind::Name => {
                (1..=48).contains(&v.len())
                    && v.chars()
                        .all(|c| c.is_ascii_alphanumeric() || "_-.".contains(c))
            }
            Kind::Choice(list) => list.contains(&v),
            Kind::Resolution => parse_resolution(v).is_some(),
        };
        if ok {
            Ok(())
        } else {
            bail!("{}: {}", self.label, self.hint())
        }
    }

    /// What a valid value looks like, for error messages.
    pub fn hint(&self) -> String {
        match self.kind {
            Kind::Flag => "takes no value".into(),
            Kind::Int(lo, hi) => format!("enter a whole number from {lo} to {hi}."),
            Kind::Hex => "use 1 to 16 hex digits (0-9, A-F), e.g. FFFF.".into(),
            Kind::Name => "use letters, digits, _ - . only (up to 48, no spaces).".into(),
            Kind::Choice(list) => format!("pick one of {}.", list.join(", ")),
            Kind::Resolution => "use WIDTHxHEIGHT, e.g. 1920x1080 (at least 320x240).".into(),
        }
    }

    /// Drop characters that can never be part of a valid value (for typing into the box).
    pub fn sanitize(&self, v: &str) -> String {
        let keep = |c: char| match self.kind {
            Kind::Flag | Kind::Choice(_) => false,
            Kind::Int(lo, _) => c.is_ascii_digit() || (lo < 0 && c == '-'),
            Kind::Hex => c.is_ascii_hexdigit(),
            Kind::Name => c.is_ascii_alphanumeric() || "_-.".contains(c),
            Kind::Resolution => c.is_ascii_digit() || c == 'x' || c == 'X',
        };
        v.chars().filter(|c| keep(*c)).take(48).collect()
    }

    fn args(&self, v: &str) -> Vec<String> {
        match self.kind {
            Kind::Flag => vec![self.flag.to_owned()],
            Kind::Int(..) | Kind::Hex | Kind::Name => vec![format!("{}={v}", self.flag)],
            Kind::Choice(_) => vec![self.flag.to_owned(), v.to_owned()],
            Kind::Resolution => {
                let (w, h) = parse_resolution(v).unwrap_or((1920, 1080));
                vec![
                    "-screen-width".into(),
                    w.to_string(),
                    "-screen-height".into(),
                    h.to_string(),
                ]
            }
        }
    }
}

/// Local boot options. Never taken from the server (R1): only the fixed
/// parameters of [`PARAMS`] exist, each with a bounded value.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BootOptions {
    /// `--no-vr`
    pub desktop: bool,
    /// parameter id -> value (empty for plain flags); only the switched-on ones
    pub params: std::collections::BTreeMap<String, String>,
}

impl BootOptions {
    pub fn validate(&self) -> Result<()> {
        for (id, v) in &self.params {
            param(id)
                .ok_or_else(|| anyhow!("unknown startup parameter {id}"))?
                .check(v)?;
        }
        if self.params.contains_key("hw_on") && self.params.contains_key("hw_off") {
            bail!("hardware video decoding can't be both enabled and disabled");
        }
        Ok(())
    }

    pub fn args(&self) -> Vec<String> {
        let mut a = Vec::new();
        if self.desktop {
            a.push("--no-vr".to_owned());
        }
        // catalog order, so the result doesn't depend on the map
        for p in PARAMS {
            if let Some(v) = self.params.get(p.id) {
                a.extend(p.args(v));
            }
        }
        a
    }
}

/// `<launch url> <boot args…>` as one string, for Steam's launch options.
pub fn launch_options_string(inst: &Instance, boot: &BootOptions) -> Result<String> {
    boot.validate()?;
    let mut parts = vec![inst.launch_url()];
    parts.extend(boot.args());
    Ok(parts.join(" "))
}

/// `steam://run/438100//<url>[%20<arg>…]`. No trailing slash (spike S13).
pub fn steam_run_url(inst: &Instance, boot: &BootOptions) -> String {
    let mut s = format!("steam://run/{VRCHAT_APP_ID}//{}", inst.launch_url());
    for a in boot.args() {
        s.push_str("%20");
        s.push_str(&a);
    }
    debug_assert!(!s.ends_with('/'));
    s
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Via {
    /// launch.exe if found, else Steam
    Auto,
    /// VRChat's launch.exe
    Launcher,
    /// steam://run via steam.exe
    Steam,
}

#[derive(Debug, Clone)]
pub struct LaunchPlan {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub via: &'static str,
}

pub struct Locations<'a> {
    pub vrchat_dir: Option<&'a Path>,
    pub steam_dir: Option<&'a Path>,
}

pub fn plan(
    inst: &Instance,
    boot: &BootOptions,
    via: Via,
    loc: &Locations<'_>,
) -> Result<LaunchPlan> {
    boot.validate()?;
    let steam = Steam::locate(loc.steam_dir);
    let vrchat_dir: Option<PathBuf> = match loc.vrchat_dir {
        Some(d) => Some(d.to_path_buf()),
        None => steam.as_ref().ok().and_then(Steam::vrchat_dir),
    };

    let launcher = |dir: PathBuf| -> Result<LaunchPlan> {
        let exe = dir.join("launch.exe");
        if !exe.is_file() {
            bail!("{} not found", exe.display());
        }
        let mut args = vec![inst.launch_url()];
        args.extend(boot.args());
        Ok(LaunchPlan {
            program: exe,
            args,
            cwd: Some(dir),
            via: "launch.exe",
        })
    };
    let via_steam = || -> Result<LaunchPlan> {
        let steam = Steam::locate(loc.steam_dir)?;
        let exe = steam.exe();
        if !exe.is_file() {
            bail!("{} not found", exe.display());
        }
        Ok(LaunchPlan {
            program: exe,
            args: vec!["--".into(), steam_run_url(inst, boot)],
            cwd: Some(steam.root.clone()),
            via: "steam",
        })
    };

    match via {
        Via::Launcher => launcher(vrchat_dir.ok_or_else(|| {
            anyhow!("VRChat install not found in any Steam library; pass --vrchat-dir")
        })?),
        Via::Steam => via_steam(),
        Via::Auto => match vrchat_dir {
            Some(d) => launcher(d),
            None => via_steam().context("VRChat's launch.exe not found and Steam fallback failed"),
        },
    }
}

/// Start the plan. Refuses while VRChat runs (spike S5).
pub fn run(plan: &LaunchPlan, steam_dir: Option<&Path>) -> Result<()> {
    if sys::is_running(sys::VRCHAT_EXE) {
        bail!(
            "VRChat is already running. Opening a launch link now would start a second VRChat \
             client on the same account. Close VRChat first (or use `vrc invite-self` to move \
             the running game)."
        );
    }
    if plan.via == "launch.exe" {
        ensure_steam_running(steam_dir, Duration::from_secs(120))?;
    }
    let mut cmd = std::process::Command::new(&plan.program);
    cmd.args(&plan.args);
    if let Some(d) = &plan.cwd {
        cmd.current_dir(d);
    }
    cmd.spawn()
        .with_context(|| format!("starting {}", plan.program.display()))?;
    Ok(())
}

/// Steam is open and logged in (`ActiveUser` != 0).
pub fn steam_ready() -> bool {
    sys::is_running(sys::STEAM_EXE) && (cfg!(not(windows)) || registry_active_user().is_some())
}

/// The Steam build of VRChat needs Steam open and logged in: with Steam closed,
/// `launch.exe` exits without starting the game (seen 2026-12-17). Start Steam
/// minimised if needed and wait until an account is logged in.
pub fn ensure_steam_running(steam_dir: Option<&Path>, timeout: Duration) -> Result<()> {
    if steam_ready() {
        return Ok(());
    }
    if !sys::is_running(sys::STEAM_EXE) {
        let steam = Steam::locate(steam_dir)?;
        std::process::Command::new(steam.exe())
            .arg("-silent")
            .current_dir(&steam.root)
            .spawn()
            .with_context(|| format!("starting {}", steam.exe().display()))?;
    }
    let start = Instant::now();
    while start.elapsed() < timeout {
        std::thread::sleep(Duration::from_secs(1));
        if steam_ready() {
            // give Steam a moment after login before VRChat asks it for a ticket
            std::thread::sleep(Duration::from_secs(3));
            return Ok(());
        }
    }
    bail!(
        "Steam did not finish logging in within {} s; open Steam, log in, and try again",
        timeout.as_secs()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inst() -> Instance {
        Instance::parse_location(
            "wrld_4cf554b4-430c-4f8f-b53e-1f294eed230b:Home~hidden(usr_c1644b5b-3ca4-45b4-97c6-a2a0de70d469)~region(eu)",
        )
        .unwrap()
    }

    fn opts(desktop: bool, p: &[(&str, &str)]) -> BootOptions {
        BootOptions {
            desktop,
            params: p
                .iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect(),
        }
    }

    #[test]
    fn boot_args() {
        let b = opts(
            true,
            &[
                ("resolution", "1920x1080"),
                ("profile", "1"),
                ("fps", "90"),
                ("debug_gui", ""),
            ],
        );
        assert_eq!(
            b.args(),
            [
                "--no-vr",
                "--enable-debug-gui",
                "--fps=90",
                "--profile=1",
                "-screen-width",
                "1920",
                "-screen-height",
                "1080"
            ]
        );
        assert!(opts(false, &[("fps", "5000")]).validate().is_err());
        assert!(opts(false, &[("profile", "100")]).validate().is_err());
        assert!(opts(false, &[("nope", "")]).validate().is_err());
        assert!(opts(false, &[("midi", "my pad")]).validate().is_err());
        assert!(opts(false, &[("midi", "Launchpad_X")]).validate().is_ok());
        assert!(opts(false, &[("affinity", "FFFF")]).validate().is_ok());
        assert!(opts(false, &[("affinity", "xyz")]).validate().is_err());
        assert!(opts(false, &[("hw_on", ""), ("hw_off", "")])
            .validate()
            .is_err());
        assert!(opts(false, &[("fullscreen", "2")]).validate().is_err());
    }

    #[test]
    fn typing_is_filtered() {
        let p = |id| param(id).unwrap();
        assert_eq!(p("fps").sanitize("9a0-"), "90");
        assert_eq!(p("process_priority").sanitize("-1x"), "-1");
        assert_eq!(p("affinity").sanitize("ff zz1"), "ff1");
        assert_eq!(p("midi").sanitize("my pad!"), "mypad");
        assert_eq!(p("resolution").sanitize("1920 x1080"), "1920x1080");
        assert!(p("fps").check("").is_err());
        assert!(p("fps").check("-1").is_err());
    }

    #[test]
    fn steam_url_has_no_trailing_slash() {
        let u = steam_run_url(&inst(), &BootOptions::default());
        assert!(u.starts_with("steam://run/438100//vrchat://launch?id=wrld_"));
        assert!(u.ends_with("~region(eu)"));
        let u = steam_run_url(
            &inst(),
            &BootOptions {
                desktop: true,
                ..Default::default()
            },
        );
        assert!(u.ends_with("~region(eu)%20--no-vr"));
    }

    #[test]
    fn launcher_plan_uses_argument_array() {
        let dir = std::env::temp_dir().join(format!("vrcw-launch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("launch.exe"), b"").unwrap();
        let boot = BootOptions {
            desktop: true,
            ..Default::default()
        };
        let p = plan(
            &inst(),
            &boot,
            Via::Launcher,
            &Locations {
                vrchat_dir: Some(&dir),
                steam_dir: None,
            },
        )
        .unwrap();
        assert_eq!(p.via, "launch.exe");
        assert_eq!(p.args, [inst().launch_url(), "--no-vr".to_owned()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn options_string_for_steam_mode() {
        let s = launch_options_string(&inst(), &opts(false, &[("fps", "144")])).unwrap();
        assert_eq!(s, format!("{} --fps=144", inst().launch_url()));
    }
}
