//! Spotting a VRChat crash from VRChat's own log (`output_log_*.txt`), so the app can offer to
//! take the player back to the instance they were in. Everything here is local: no network,
//! and only the last megabytes of the newest log are read.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// How much of the end of the log is read.
const TAIL_BYTES: u64 = 4 * 1024 * 1024;
/// A log older than this (since the exit was noticed) belongs to another run.
const MAX_AGE: Duration = Duration::from_secs(180);

/// What the log says about the run that just ended.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Session {
    /// The last instance the player joined (`wrld_…:…~…`), if any.
    pub location: Option<String>,
    /// VRChat logged its own shutdown, so the exit was a normal quit.
    pub quit_clean: bool,
}

impl Session {
    /// The instance to offer a way back to: only when the run did not end with a normal quit.
    pub fn crashed_in(&self) -> Option<&str> {
        if self.quit_clean {
            None
        } else {
            self.location.as_deref()
        }
    }
}

/// Read the joined instance and the quit marker out of log text.
pub fn parse_log(text: &str) -> Session {
    let mut s = Session::default();
    for line in text.lines() {
        if let Some(i) = line.find("[Behaviour] Joining ") {
            let rest = line[i + "[Behaviour] Joining ".len()..].trim();
            // "Joining or Creating Room: …" is not a location
            if rest.starts_with("wrld_") && !rest.contains(' ') {
                s.location = Some(rest.to_owned());
                // a new join after an old quit marker (should not happen) means it is running
                s.quit_clean = false;
            }
        } else if line.contains("OnApplicationQuit") || line.contains("HandleApplicationQuit") {
            s.quit_clean = true;
        }
    }
    s
}

/// `%USERPROFILE%\AppData\LocalLow\VRChat\VRChat`
pub fn log_dir() -> Option<PathBuf> {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))?;
    Some(
        PathBuf::from(home)
            .join("AppData")
            .join("LocalLow")
            .join("VRChat")
            .join("VRChat"),
    )
}

/// The newest `output_log_*.txt` in `dir` with its modification time.
pub(crate) fn newest_log(dir: &Path) -> Option<(PathBuf, SystemTime)> {
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .filter(|e| {
            let n = e.file_name();
            let n = n.to_string_lossy();
            n.starts_with("output_log_") && n.ends_with(".txt")
        })
        .filter_map(|e| Some((e.path(), e.metadata().ok()?.modified().ok()?)))
        .max_by_key(|(_, t)| *t)
}

/// The run that just ended, from the newest log in `dir`. `None` if there is no fresh log.
pub fn last_session_in(dir: &Path) -> Option<Session> {
    let (path, modified) = newest_log(dir)?;
    if SystemTime::now()
        .duration_since(modified)
        .is_ok_and(|age| age > MAX_AGE)
    {
        return None;
    }
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(TAIL_BYTES)))
        .ok()?;
    let mut bytes = Vec::new();
    f.read_to_end(&mut bytes).ok()?;
    Some(parse_log(&String::from_utf8_lossy(&bytes)))
}

/// [`last_session_in`] for VRChat's real log folder.
pub fn last_session() -> Option<Session> {
    last_session_in(&log_dir()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: &str = "wrld_4cf554b4-430c-4f8f-b53e-1f294eed230b";

    fn line(msg: &str) -> String {
        format!("2026.12.20 21:00:00 Log        -  {msg}\n")
    }

    #[test]
    fn last_join_wins_and_room_lines_are_ignored() {
        let log = line("[Behaviour] Joining or Creating Room: Some World")
            + &line(&format!(
                "[Behaviour] Joining {W}:111~friends(usr_a)~region(eu)"
            ))
            + &line(&format!(
                "[Behaviour] Joining {W}:222~friends(usr_a)~region(eu)~nonce(x)"
            ))
            + &line("[Behaviour] OnPlayerJoined Someone");
        let s = parse_log(&log);
        assert_eq!(
            s.crashed_in(),
            Some(format!("{W}:222~friends(usr_a)~region(eu)~nonce(x)").as_str())
        );
    }

    #[test]
    fn normal_quit_is_not_a_crash() {
        let log = line(&format!(
            "[Behaviour] Joining {W}:1~hidden(usr_a)~region(us)"
        )) + &line("VRCApplication: OnApplicationQuit at 1234.5");
        let s = parse_log(&log);
        assert!(s.quit_clean);
        assert_eq!(s.crashed_in(), None);
    }

    #[test]
    fn no_join_means_nothing_to_return_to() {
        assert_eq!(
            parse_log(&line("[Behaviour] Entering Room: X")).crashed_in(),
            None
        );
    }

    #[test]
    fn folder_scan_uses_newest_fresh_log() {
        let dir = std::env::temp_dir().join(format!("wp-crash-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("output_log_2026-12-20_20-00-00.txt"),
            line(&format!(
                "[Behaviour] Joining {W}:9~hidden(usr_a)~region(us)"
            )),
        )
        .unwrap();
        let s = last_session_in(&dir).unwrap();
        assert!(s.crashed_in().is_some());
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(last_session_in(&dir).is_none());
    }
}
