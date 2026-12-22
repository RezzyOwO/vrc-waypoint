//! The program behind Steam's Play button.
//!
//! VRChat's launch options in Steam say `"…\waypoint-play.exe" %command%`, once. Steam then runs
//! this with the command that starts VRChat. We add the current hub's launch link and start that
//! command. The hub is in `hub.txt` next to this exe, written by the app; so switching hubs never
//! has to touch Steam.
//!
//! When that hub is a global hub, its instance may be full or closed by now. `app.txt` then names
//! the app, which is run first (without a window) to bring `hub.txt` up to date. That gets a few
//! seconds; without an answer the saved link is used.
//!
//! One rule above all: Play must work. Whatever is missing, odd or broken, VRChat is started
//! exactly the way Steam asked for.
//!
//! One file without dependencies: `desktop/build.rs` compiles it with plain `rustc`.
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const HUB_FILE: &str = "hub.txt";
const APP_FILE: &str = "app.txt";
/// Same as `REFRESH_ARG` in `app/src/play.rs`.
const REFRESH_ARG: &str = "--refresh-hub";
const REFRESH_TIME: Duration = Duration::from_secs(6);
const LINK: &str = "vrchat://launch?id=";
const MAX_FILE: u64 = 8 * 1024;
const MAX_ARGS: usize = 64;

fn main() {
    let mut args = std::env::args_os().skip(1);
    let Some(program) = args.next() else {
        sys::message(
            "This little program starts VRChat in your hub when you press Play in Steam. \
             You don't need to open it yourself.",
        );
        return;
    };
    let args: Vec<OsString> = args.collect();
    let mut hub = hub_args();
    // only when the hub will be used: someone joining a friend shouldn't wait
    if with_hub(&program, args.clone(), hub.clone(), sys::vrchat_running) != args {
        if let Some(app) = app_path() {
            refresh(&app, REFRESH_TIME);
            hub = hub_args();
        }
    }
    let args = with_hub(&program, args, hub, sys::vrchat_running);
    match Command::new(&program).args(args).spawn() {
        // stay until it is done: Steam started us and counts us as the game until then
        Ok(mut child) => {
            let code = child.wait().ok().and_then(|s| s.code()).unwrap_or(0);
            std::process::exit(code);
        }
        Err(e) => {
            sys::message(&format!(
                "VRChat could not be started.\n\n{e}\n\nTo start it without VRC Waypoint: in \
                 Steam, right-click VRChat, open Properties and clear the Launch Options."
            ));
            std::process::exit(1);
        }
    }
}

/// The app to ask for a fresh hub, if there is one to ask.
fn app_path() -> Option<PathBuf> {
    let file = std::env::current_exe().ok()?.with_file_name(APP_FILE);
    if std::fs::metadata(&file).ok()?.len() > MAX_FILE {
        return None;
    }
    let app = PathBuf::from(std::fs::read_to_string(file).ok()?.trim());
    (app.is_absolute() && app.is_file()).then_some(app)
}

/// Let the app write `hub.txt` again. Waits until it is done, but not longer than `time`; it may
/// go on after that, which helps the next start.
fn refresh(app: &Path, time: Duration) {
    let until = Instant::now() + time;
    let Ok(mut child) = Command::new(app).arg(REFRESH_ARG).spawn() else {
        return;
    };
    while Instant::now() < until && matches!(child.try_wait(), Ok(None)) {
        std::thread::sleep(Duration::from_millis(30));
    }
}

/// The app's `hub.txt`: the launch link on the first line, then one argument per line.
/// Empty when there is no hub or anything about the file is off.
fn hub_args() -> Vec<String> {
    let Ok(path) = std::env::current_exe().map(|e| e.with_file_name(HUB_FILE)) else {
        return Vec::new();
    };
    match std::fs::metadata(&path) {
        Ok(m) if m.len() <= MAX_FILE => {}
        _ => return Vec::new(),
    }
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| parse(&t))
        .unwrap_or_default()
}

/// All or nothing: one bad line and the file counts as empty.
fn parse(text: &str) -> Option<Vec<String>> {
    let args: Vec<String> = text.lines().map(str::to_owned).collect();
    let (link, rest) = args.split_first()?;
    let plain = |s: &String| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_graphic() && !b"\"'`\\".contains(&b))
    };
    let ok = args.len() <= MAX_ARGS
        && args.iter().all(plain)
        && link.starts_with(LINK)
        && link.len() > LINK.len()
        // a trailing slash ends up in the instance name (spike S13)
        && !link.ends_with('/')
        // only one link, and it comes first
        && !rest.iter().any(|a| is_link(OsStr::new(a)));
    ok.then_some(args)
}

/// Steam's arguments with the hub put in right behind the game's own exe. They stay as they are
/// when there is no hub, when the command isn't one we know, when Steam already passes a link
/// (joining a friend), or when VRChat runs: a link would then start a second client.
fn with_hub(
    program: &OsStr,
    mut args: Vec<OsString>,
    hub: Vec<String>,
    vrchat_running: impl Fn() -> bool,
) -> Vec<OsString> {
    if hub.is_empty() || args.iter().any(|a| is_link(a)) {
        return args;
    }
    // the player's own options may put another program in front of the game
    let at = if is_game(program) {
        0
    } else if let Some(i) = args.iter().position(|a| is_game(a)) {
        i + 1
    } else {
        return args;
    };
    if vrchat_running() {
        return args;
    }
    // Steam's own "VR or Desktop" choice may have added it already
    let desktop = args.iter().any(|a| a == "--no-vr");
    let hub = hub
        .into_iter()
        .filter(|a| !(desktop && a == "--no-vr"))
        .map(OsString::from);
    args.splice(at..at, hub);
    args
}

fn is_link(arg: &OsStr) -> bool {
    let a = arg.to_string_lossy().to_ascii_lowercase();
    a.starts_with("vrchat:") || a.starts_with("--url=")
}

fn is_game(arg: &OsStr) -> bool {
    let a = arg.to_string_lossy().to_ascii_lowercase();
    let name = a.rsplit(['\\', '/']).next().unwrap_or_default();
    ["launch.exe", "start_protected_game.exe", "vrchat.exe"].contains(&name)
}

#[cfg(windows)]
mod sys {
    use std::ffi::c_void;

    const TH32CS_SNAPPROCESS: u32 = 2;
    const INVALID_HANDLE: *mut c_void = -1isize as *mut c_void;
    const MB_ICONINFORMATION: u32 = 0x40;
    const MB_SETFOREGROUND: u32 = 0x1_0000;

    /// `PROCESSENTRY32W`
    #[repr(C)]
    struct Entry {
        size: u32,
        usage: u32,
        pid: u32,
        heap: usize,
        module: u32,
        threads: u32,
        parent: u32,
        priority: i32,
        flags: u32,
        exe: [u16; 260],
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> *mut c_void;
        fn Process32FirstW(snapshot: *mut c_void, entry: *mut Entry) -> i32;
        fn Process32NextW(snapshot: *mut c_void, entry: *mut Entry) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }
    #[link(name = "user32")]
    extern "system" {
        fn MessageBoxW(owner: *mut c_void, text: *const u16, title: *const u16, kind: u32) -> i32;
    }

    /// Is VRChat.exe running? Can't tell counts as yes: then no link is passed.
    pub fn vrchat_running() -> bool {
        // SAFETY: plain Win32 calls; `entry` is a valid PROCESSENTRY32W with its size set, and
        // the snapshot handle is checked, used only here and closed once.
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap == INVALID_HANDLE || snap.is_null() {
                return true;
            }
            let mut entry: Entry = std::mem::zeroed();
            entry.size = std::mem::size_of::<Entry>() as u32;
            let mut more = Process32FirstW(snap, &mut entry) != 0;
            let mut found = !more;
            while more && !found {
                let len = entry.exe.iter().position(|c| *c == 0).unwrap_or(260);
                found =
                    String::from_utf16_lossy(&entry.exe[..len]).eq_ignore_ascii_case("VRChat.exe");
                more = Process32NextW(snap, &mut entry) != 0;
            }
            CloseHandle(snap);
            found
        }
    }

    pub fn message(text: &str) {
        let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
        let (text, title) = (wide(text), wide("VRC Waypoint"));
        // SAFETY: both strings end in NUL and live until the call returns.
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                text.as_ptr(),
                title.as_ptr(),
                MB_ICONINFORMATION | MB_SETFOREGROUND,
            );
        }
    }
}

/// Only so the workspace builds and tests on other systems; the starter is for Windows.
#[cfg(not(windows))]
mod sys {
    pub fn vrchat_running() -> bool {
        true
    }
    pub fn message(text: &str) {
        eprintln!("{text}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HUB: &str = "vrchat://launch?id=wrld_1:Home~region(eu)";

    fn run(cmd: &[&str], hub: &[&str], running: bool) -> Vec<String> {
        with_hub(
            OsStr::new(cmd[0]),
            cmd[1..].iter().map(OsString::from).collect(),
            hub.iter().map(|s| s.to_string()).collect(),
            || running,
        )
        .into_iter()
        .map(|a| a.into_string().unwrap())
        .collect()
    }

    #[test]
    fn hub_goes_right_behind_the_game() {
        let game = r"D:\Steam Games\VRChat\launch.exe";
        assert_eq!(run(&[game], &[HUB], false), [HUB]);
        assert_eq!(
            run(
                &[game, "--no-vr", "--mine"],
                &[HUB, "--no-vr", "--fps=90"],
                false
            ),
            [HUB, "--fps=90", "--no-vr", "--mine"]
        );
        // the player's own wrapper stays in front
        assert_eq!(
            run(&["tool.exe", "-x", game, "--mine"], &[HUB], false),
            ["-x", game, HUB, "--mine"]
        );
    }

    #[test]
    fn steam_s_command_stays_as_it_is_when_in_doubt() {
        let game = r"C:\VRChat\LAUNCH.EXE";
        // no hub, VRChat runs, an unknown command, or Steam already passes a link
        assert_eq!(run(&[game, "--mine"], &[], false), ["--mine"]);
        assert_eq!(run(&[game, "--mine"], &[HUB], true), ["--mine"]);
        assert_eq!(run(&["cmd.exe", "/c"], &[HUB], false), ["/c"]);
        for link in ["vrchat:", "VRCHAT://launch?id=x", "--url=launch?id=x"] {
            assert_eq!(run(&[game, link], &[HUB], false), [link]);
        }
    }

    #[cfg(unix)]
    #[test]
    fn play_never_waits_long_for_the_app() {
        let t = Instant::now();
        refresh(Path::new("/nowhere/app"), Duration::from_secs(5));
        refresh(Path::new("/bin/true"), Duration::from_secs(5));
        assert!(t.elapsed() < Duration::from_secs(4));
        // an app that hangs
        let hang = std::env::temp_dir().join(format!("wp-hang-{}", std::process::id()));
        std::fs::write(&hang, "#!/bin/sh\nsleep 3\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hang, std::fs::Permissions::from_mode(0o755)).unwrap();
        let t = Instant::now();
        refresh(&hang, Duration::from_millis(200));
        assert!(t.elapsed() < Duration::from_secs(2));
        let _ = std::fs::remove_file(hang);
    }

    #[test]
    fn hub_file_is_checked() {
        let ok = format!("{HUB}\n--fps=90\n-screen-width\n1920\n");
        assert_eq!(
            parse(&ok).unwrap(),
            [HUB, "--fps=90", "-screen-width", "1920"]
        );
        assert_eq!(parse(&ok.replace('\n', "\r\n")).unwrap().len(), 4);
        for bad in [
            "",
            "\n",
            "--fps=90",
            "https://example.com",
            "vrchat://launch?id=",
            "vrchat://launch?id=x/",
            "vrchat://launch?id=x\n\n--fps=90",
            "vrchat://launch?id=x --a b",
            "vrchat://launch?id=x\n\"quoted\"",
            "vrchat://launch?id=x\nvrchat://launch?id=y",
        ] {
            assert_eq!(parse(bad), None, "{bad:?}");
        }
        assert_eq!(parse(&format!("{HUB}\n{}", "-a\n".repeat(MAX_ARGS))), None);
    }
}
