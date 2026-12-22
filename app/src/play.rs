//! The starter behind Steam's Play button (`starter/`).
//!
//! Steam's launch options say `"…\play\waypoint-play.exe" %command%`, written once. The starter
//! reads `hub.txt` next to it and starts VRChat in that hub. Switching hubs only rewrites
//! `hub.txt`, so it works at once with Steam open, and needs no port into Steam.
//!
//! The folder is in the app's data (`%LOCALAPPDATA%\VRCWaypoint\play`), not next to the app: an
//! update, a moved app or a half-finished uninstall must never leave Play without its program.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::config::atomic_write;
use crate::instance::Instance;
use crate::launch::BootOptions;
use crate::sys;

pub const EXE: &str = "waypoint-play.exe";
const HUB_FILE: &str = "hub.txt";
/// The app's own exe, while Play goes to a global hub: the starter runs it with [`REFRESH_ARG`]
/// first, so that `hub.txt` names an instance with room even when the app is closed.
const APP_FILE: &str = "app.txt";
/// Find the main hub's instance, write `hub.txt` and quit, without a window.
/// Also in `starter/src/main.rs`.
pub const REFRESH_ARG: &str = "--refresh-hub";
pub const COMMAND: &str = "%command%";

#[derive(Debug, Clone)]
pub struct Starter {
    dir: PathBuf,
}

impl Starter {
    /// This user's starter folder (each launcher, main and dev, has its own).
    pub fn locate() -> Option<Starter> {
        let local = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty())?;
        Some(Self::at(
            Path::new(&local).join(sys::data_name()).join("play"),
        ))
    }

    pub fn at(dir: PathBuf) -> Starter {
        Starter { dir }
    }

    pub fn exe(&self) -> PathBuf {
        self.dir.join(EXE)
    }

    fn hub_file(&self) -> PathBuf {
        self.dir.join(HUB_FILE)
    }

    pub fn installed(&self) -> bool {
        self.exe().is_file()
    }

    /// Put the starter in place, or a newer one over an older one. While VRChat runs Windows may
    /// keep the old file locked; that one works too, so it stays until the next try.
    pub fn install(&self, bytes: &[u8]) -> Result<()> {
        let exe = self.exe();
        if fs::read(&exe).is_ok_and(|have| have == bytes) {
            return Ok(());
        }
        fs::create_dir_all(&self.dir)
            .with_context(|| format!("creating {}", self.dir.display()))?;
        match atomic_write(&exe, bytes) {
            Err(_) if self.installed() => Ok(()),
            r => r.context("Couldn't put the Steam starter in place"),
        }
    }

    /// Where Play goes from now on. Read by `starter/src/main.rs`: the link, then one argument a
    /// line. `None`: VRChat starts normally.
    pub fn set_hub(&self, hub: Option<(&Instance, &BootOptions)>) -> Result<()> {
        let Some((inst, boot)) = hub else {
            return match fs::remove_file(self.hub_file()) {
                Err(e) if e.kind() != ErrorKind::NotFound => Err(e.into()),
                _ => Ok(()),
            };
        };
        boot.validate()?;
        let mut lines = vec![inst.launch_url()];
        lines.extend(boot.args());
        let text = lines.join("\n") + "\n";
        if fs::read_to_string(self.hub_file()).is_ok_and(|have| have == text) {
            return Ok(());
        }
        fs::create_dir_all(&self.dir)
            .with_context(|| format!("creating {}", self.dir.display()))?;
        atomic_write(&self.hub_file(), text.as_bytes())
    }

    /// Which app the starter asks for a fresh instance before it starts VRChat. `None`: nobody.
    pub fn set_app(&self, app: Option<&Path>) -> Result<()> {
        let file = self.dir.join(APP_FILE);
        let Some(app) = app.and_then(Path::to_str) else {
            return match fs::remove_file(file) {
                Err(e) if e.kind() != ErrorKind::NotFound => Err(e.into()),
                _ => Ok(()),
            };
        };
        if fs::read_to_string(&file).is_ok_and(|have| have == app) {
            return Ok(());
        }
        fs::create_dir_all(&self.dir)
            .with_context(|| format!("creating {}", self.dir.display()))?;
        atomic_write(&file, app.as_bytes())
    }

    /// Only once no Steam account's launch options name the starter any more.
    pub fn remove(&self) {
        if let Err(e) = fs::remove_dir_all(&self.dir) {
            if e.kind() != ErrorKind::NotFound {
                sys::log(&format!("could not delete {}: {e}", self.dir.display()));
            }
        }
    }

    /// What goes into Steam's launch options.
    pub fn option(&self) -> String {
        format!("\"{}\" {COMMAND}", self.exe().display())
    }

    /// Do these launch options run this starter (not another launcher's)?
    pub fn is_in(&self, opts: &str) -> bool {
        opts.to_lowercase()
            .contains(&format!("\"{}\"", self.exe().display()).to_lowercase())
    }
}

/// Do these launch options run a Waypoint starter, this launcher's or the other one's?
pub fn names_starter(opts: &str) -> bool {
    split(opts).is_some()
}

/// Launch options split around the quoted path of a starter: (before, path in quotes, after).
fn split(opts: &str) -> Option<(&str, &str, &str)> {
    // ASCII lowercase keeps every byte position
    let end = opts.to_ascii_lowercase().find(&format!("\\{EXE}\""))? + 1 + EXE.len() + 1;
    let start = opts[..end - 1].rfind('"')?;
    Some((&opts[..start], &opts[start..end], &opts[end..]))
}

/// The player's own options out of launch options that run a starter.
pub fn strip(opts: &str) -> Option<String> {
    let Some((before, _, after)) = split(opts) else {
        return Some(opts.to_owned());
    };
    let own = format!("{}{}", before, after.trim_start());
    let own = own.trim();
    // `%command%` with nothing in front of it says nothing
    let own = match own.get(..COMMAND.len()) {
        Some(c) if c.eq_ignore_ascii_case(COMMAND) => own[COMMAND.len()..].trim_start(),
        _ => own,
    };
    (!own.is_empty()).then(|| own.to_owned())
}

/// `ours` (from [`Starter::option`]) together with the player's own options. A program the player
/// put in front of the game stays there: the starter runs first and starts it with the hub added
/// behind the game. `None`: their command is inside quotes, where nothing can be put in front.
pub fn combine(own: &str, ours: &str) -> Option<String> {
    let own = own.trim();
    let Some(at) = own.to_ascii_lowercase().find(COMMAND) else {
        return Some(format!("{ours} {own}"));
    };
    if own[..at].matches('"').count() % 2 == 1 {
        return None;
    }
    let (_, exe, _) = split(ours)?;
    Some(format!("{exe} {own}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const OURS: &str = r#""C:\Users\A B\VRCWaypoint\play\waypoint-play.exe" %command%"#;

    #[test]
    fn own_options_survive_a_round_trip() {
        for (own, both) in [
            ("--fps=90 --x", format!("{OURS} --fps=90 --x")),
            (r#"--dir="C:\a  b""#, format!(r#"{OURS} --dir="C:\a  b""#)),
            (
                "tool.exe %command% --x",
                r#""C:\Users\A B\VRCWaypoint\play\waypoint-play.exe" tool.exe %command% --x"#
                    .into(),
            ),
            (
                r#""C:\my tools\w.exe" -a %COMMAND%"#,
                r#""C:\Users\A B\VRCWaypoint\play\waypoint-play.exe" "C:\my tools\w.exe" -a %COMMAND%"#
                    .into(),
            ),
        ] {
            assert_eq!(combine(own, OURS).unwrap(), both);
            assert!(names_starter(&both));
            assert_eq!(strip(&both).as_deref(), Some(own));
        }
        assert_eq!(strip(OURS), None);
        assert_eq!(combine(r#"cmd /c "start %command%""#, OURS), None);
        assert!(!names_starter("--fps=90 waypoint-play.exe"));
        assert_eq!(strip("--fps=90").as_deref(), Some("--fps=90"));
    }

    #[test]
    fn files_come_and_go() {
        let dir = std::env::temp_dir().join(format!("wp-play-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let s = Starter::at(dir.join("play"));
        assert!(!s.installed());
        s.set_hub(None).unwrap();
        s.install(b"one").unwrap();
        s.install(b"two").unwrap();
        assert_eq!(fs::read(s.exe()).unwrap(), b"two");

        let inst = Instance::parse_location(
            "wrld_4cf554b4-430c-4f8f-b53e-1f294eed230b:Home~hidden(usr_c1644b5b-3ca4-45b4-97c6-a2a0de70d469)~region(eu)",
        )
        .unwrap();
        let mut boot = BootOptions {
            desktop: true,
            ..Default::default()
        };
        boot.params.insert("resolution".into(), "1280x720".into());
        s.set_hub(Some((&inst, &boot))).unwrap();
        assert_eq!(
            fs::read_to_string(s.hub_file()).unwrap(),
            format!(
                "{}\n--no-vr\n-screen-width\n1280\n-screen-height\n720\n",
                inst.launch_url()
            )
        );
        s.set_hub(None).unwrap();
        assert!(!s.hub_file().exists() && s.installed());
        let app = s.dir.join(APP_FILE);
        s.set_app(Some(Path::new("C:\\A b\\vrc-waypoint.exe")))
            .unwrap();
        assert_eq!(
            fs::read_to_string(&app).unwrap(),
            "C:\\A b\\vrc-waypoint.exe"
        );
        s.set_app(None).unwrap();
        s.set_app(None).unwrap();
        assert!(!app.exists());
        s.remove();
        assert!(!s.installed());
        let _ = fs::remove_dir_all(&dir);
    }
}
