//! Process checks (is Steam / VRChat running?).

use std::time::{Duration, Instant};

use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};

pub const VRCHAT_EXE: &str = "VRChat.exe";
pub const STEAM_EXE: &str = "steam.exe";

/// True if a process with this exact image name (case-insensitive) runs.
pub fn is_running(image_name: &str) -> bool {
    let Ok(mut sys) = System::new() else {
        // can't tell: assume running, so callers take the safe path
        return true;
    };
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
    sys.processes()
        .values()
        .any(|p| p.name().to_string_lossy().eq_ignore_ascii_case(image_name))
}

/// One process scan, several names: `out[i]` = `names[i]` is running.
pub fn running(names: &[&str]) -> Vec<bool> {
    let Ok(mut sys) = System::new() else {
        return vec![true; names.len()];
    };
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
    let mut out = vec![false; names.len()];
    for p in sys.processes().values() {
        let n = p.name().to_string_lossy();
        for (i, want) in names.iter().enumerate() {
            if n.eq_ignore_ascii_case(want) {
                out[i] = true;
            }
        }
    }
    out
}

/// Poll until the process is gone or the timeout passes. Returns true if gone.
pub fn wait_until_exited(image_name: &str, timeout: Duration) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if !is_running(image_name) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    !is_running(image_name)
}

/// Last resort for quitting: end this process at the OS level (TerminateProcess on Windows).
/// Plain `process::exit` runs the DLL shutdown code, which can hang while WebView2 is
/// still tearing down; this cannot. Falls back to `process::exit` if the call fails.
pub fn kill_self() -> ! {
    log("kill_self: ending the process");
    // Windows: ask the OS tool first; it does not depend on WebView2 or our own process table
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("taskkill")
            .args(["/F", "/PID", &std::process::id().to_string()])
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .spawn();
        std::thread::sleep(Duration::from_millis(400));
    }
    if let Ok(pid) = sysinfo::get_current_pid() {
        if let Ok(mut sys) = System::new() {
            sys.refresh_processes_specifics(
                ProcessesToUpdate::Some(&[pid]),
                true,
                ProcessRefreshKind::nothing(),
            );
            if let Some(p) = sys.process(pid) {
                p.kill();
            }
        }
    }
    std::process::exit(0)
}

/// True for the dev launcher (the copy that follows `develop`); false for the main launcher.
pub fn is_dev() -> bool {
    data_name().ends_with("Dev")
}

/// True for a copy that runs from a cargo build folder (`cargo run`, tests), not an installed one.
pub fn is_cargo_build() -> bool {
    std::env::current_exe().is_ok_and(|e| e.components().any(|c| c.as_os_str() == "target"))
}

/// Name of this copy's settings, cache and login folders. A second install (the dev launcher)
/// has a `dev.channel` file next to its exe and gets its own `VRCWaypoint-Dev`, so the two
/// copies never share or overwrite each other's data.
pub fn data_name() -> &'static str {
    static NAME: std::sync::OnceLock<&str> = std::sync::OnceLock::new();
    NAME.get_or_init(|| {
        let dev = std::env::current_exe()
            .ok()
            .is_some_and(|e| e.with_file_name("dev.channel").exists());
        if dev {
            "VRCWaypoint-Dev"
        } else {
            "VRCWaypoint"
        }
    })
}

#[cfg(windows)]
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// Where Windows keeps, per user, which program opens `vrcwaypoint://` links.
#[cfg(windows)]
const LINK_KEY: &str = r"Software\Classes\vrcwaypoint";

/// The command Windows runs for a link; `%1` is the link, as one quoted argument.
#[cfg(any(windows, test))]
fn link_command(exe: &std::path::Path) -> String {
    format!("\"{}\" \"%1\"", exe.display())
}

/// The program in a command made by [`link_command`].
#[cfg(any(windows, test))]
fn link_program(command: &str) -> Option<&str> {
    command.strip_prefix('"')?.split_once('"').map(|x| x.0)
}

/// Make invite pages able to open this app (`vrcwaypoint://join/CODE`). Per user, no admin
/// rights. Another installed copy that is still there keeps the links; a copy that runs from a
/// cargo build folder never takes them.
#[cfg(windows)]
pub fn register_links() -> std::io::Result<()> {
    use winreg::{enums::HKEY_CURRENT_USER, RegKey};
    if is_cargo_build() {
        return Ok(());
    }
    let exe = std::env::current_exe()?;
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let command = hkcu
        .open_subkey(format!(r"{LINK_KEY}\shell\open\command"))
        .and_then(|k| k.get_value::<String, _>(""))
        .unwrap_or_default();
    if link_program(&command).is_some_and(|p| std::path::Path::new(p).is_file()) {
        return Ok(());
    }
    let (key, _) = hkcu.create_subkey(LINK_KEY)?;
    key.set_value("", &"URL:VRC Waypoint invite")?;
    key.set_value("URL Protocol", &"")?;
    let (cmd, _) = key.create_subkey(r"shell\open\command")?;
    cmd.set_value("", &link_command(&exe))
}

/// Undo [`register_links`], if the links open this copy.
#[cfg(windows)]
pub fn unregister_links() -> std::io::Result<()> {
    use winreg::{enums::HKEY_CURRENT_USER, RegKey};
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let command = hkcu
        .open_subkey(format!(r"{LINK_KEY}\shell\open\command"))
        .and_then(|k| k.get_value::<String, _>(""))
        .unwrap_or_default();
    if command.eq_ignore_ascii_case(&link_command(&std::env::current_exe()?)) {
        hkcu.delete_subkey_all(LINK_KEY)?;
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn register_links() -> std::io::Result<()> {
    Ok(())
}

#[cfg(not(windows))]
pub fn unregister_links() -> std::io::Result<()> {
    Ok(())
}

/// Is "start with Windows" on for this user?
#[cfg(windows)]
pub fn autostart_enabled() -> bool {
    use winreg::{enums::HKEY_CURRENT_USER, RegKey};
    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(RUN_KEY)
        .and_then(|k| k.get_value::<String, _>(data_name()))
        .is_ok()
}

#[cfg(not(windows))]
pub fn autostart_enabled() -> bool {
    false
}

/// Turn "start with Windows" on or off (per user, no admin rights). The app then starts
/// hidden in the tray (`--tray`).
#[cfg(windows)]
pub fn set_autostart(on: bool) -> Result<(), String> {
    use winreg::{enums::HKEY_CURRENT_USER, enums::KEY_SET_VALUE, RegKey};
    let key = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(RUN_KEY, KEY_SET_VALUE)
        .map_err(|e| format!("Can't change the startup setting: {e}"))?;
    if on {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        key.set_value(data_name(), &format!("\"{}\" --tray", exe.display()))
            .map_err(|e| format!("Can't change the startup setting: {e}"))
    } else {
        match key.delete_value(data_name()) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("Can't change the startup setting: {e}")),
        }
    }
}

#[cfg(not(windows))]
pub fn set_autostart(_on: bool) -> Result<(), String> {
    Err("Start with Windows only works on Windows.".into())
}

/// Append one line to `%LOCALAPPDATA%\VRCWaypoint\debug.log` (temp folder elsewhere), so a
/// problem that only shows on the user's PC (tray Quit, deleting a hub) can be traced.
/// Keeps the file small: it starts over past 256 KB.
pub fn log(line: &str) {
    use std::io::Write;
    let dir = std::env::var_os("LOCALAPPDATA")
        .map(|d| std::path::PathBuf::from(d).join(data_name()))
        .unwrap_or_else(std::env::temp_dir);
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("debug.log");
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > 256 * 1024) {
        let _ = std::fs::remove_file(&path);
    }
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = writeln!(f, "[{secs}] {line}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_command_quotes_both_parts() {
        let exe = std::path::Path::new(r"C:\Users\A B\VRC Waypoint\vrc-waypoint.exe");
        let c = link_command(exe);
        assert_eq!(c, r#""C:\Users\A B\VRC Waypoint\vrc-waypoint.exe" "%1""#);
        assert_eq!(link_program(&c), exe.to_str());
        assert_eq!(link_program("vrc-waypoint.exe %1"), None);
    }
}
