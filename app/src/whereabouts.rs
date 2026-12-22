//! Which instance the player is in, read from VRChat's own log while the game runs. The log says
//! so at once; VRChat's API is only asked about once a minute. A world can write the same lines
//! into the log, so the caller lets VRChat's own answer correct this one.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::crash::{log_dir, newest_log};

/// How often to look for the log of a new run.
const RESCAN: Duration = Duration::from_secs(5);
/// Read at most this much at once; the rest follows with the next look.
const CHUNK: u64 = 1024 * 1024;
/// VRChat's own location for someone between two worlds.
pub const TRAVELING: &str = "traveling";

/// Follows the newest log. Only what is written after the start counts: what stands in the log
/// before may be about a run that is long over.
#[derive(Default)]
pub struct Watcher {
    file: Option<(PathBuf, u64)>,
    scanned: Option<Instant>,
    /// The start of a line whose end is not written yet.
    rest: Vec<u8>,
    /// Named by "Joining", waiting for "Successfully joined room".
    joining: Option<String>,
}

impl Watcher {
    /// Where the player went since the last call: a location, or [`TRAVELING`].
    pub fn poll(&mut self) -> Option<String> {
        self.poll_in(&log_dir()?)
    }

    fn poll_in(&mut self, dir: &Path) -> Option<String> {
        if self.scanned.is_none_or(|t| t.elapsed() >= RESCAN) {
            let first = self.scanned.is_none();
            self.scanned = Some(Instant::now());
            if let Some((path, _)) = newest_log(dir) {
                if self.file.as_ref().map(|f| &f.0) != Some(&path) {
                    let len = path.metadata().map_or(0, |m| m.len());
                    self.file = Some((path, if first { len } else { 0 }));
                    self.rest.clear();
                    self.joining = None;
                }
            }
        }
        let (path, at) = self.file.as_mut()?;
        let mut f = File::open(path).ok()?;
        f.seek(SeekFrom::Start(*at)).ok()?;
        let read = f.take(CHUNK).read_to_end(&mut self.rest).ok()?;
        *at += read as u64;
        let end = self.rest.iter().rposition(|b| *b == b'\n')? + 1;
        let lines: Vec<u8> = self.rest.drain(..end).collect();
        self.read_lines(&String::from_utf8_lossy(&lines))
    }

    fn read_lines(&mut self, text: &str) -> Option<String> {
        let mut now = None;
        for line in text.lines() {
            let Some((head, msg)) = line.split_once("[Behaviour] ") else {
                continue;
            };
            // date, time, level and a dash; anything else is text inside another message
            if !head.trim_end().ends_with('-') {
                continue;
            }
            let msg = msg.trim_end();
            if let Some(loc) = msg.strip_prefix("Joining wrld_") {
                if !loc.contains(' ') && loc.len() < 300 {
                    self.joining = Some(format!("wrld_{loc}"));
                }
            } else if msg.starts_with("Successfully joined room") {
                now = self.joining.take().or(now);
            } else if msg.starts_with("OnLeftRoom") {
                now = Some(TRAVELING.to_owned());
            }
        }
        now
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const A: &str = "wrld_4cf554b4-430c-4f8f-b53e-1f294eed230b:Home~hidden(usr_a)~region(eu)";

    fn line(msg: &str) -> String {
        format!("2026.12.20 21:00:00 Debug      -  [Behaviour] {msg}\r\n")
    }

    #[test]
    fn joins_count_when_they_succeed() {
        let mut w = Watcher::default();
        assert_eq!(w.read_lines(&line(&format!("Joining {A}"))), None);
        assert_eq!(
            w.read_lines(&line("Joining or Creating Room: Some World")),
            None
        );
        assert_eq!(
            w.read_lines(&line("Successfully joined room")).as_deref(),
            Some(A)
        );
        assert_eq!(
            w.read_lines(&line("OnLeftRoom")).as_deref(),
            Some(TRAVELING)
        );
        // all at once: the last one is where the player is
        let all =
            line("OnLeftRoom") + &line(&format!("Joining {A}")) + &line("Successfully joined room");
        assert_eq!(w.read_lines(&all).as_deref(), Some(A));
        assert_eq!(w.read_lines(&line("OnPlayerJoined Someone")), None);
    }

    #[test]
    fn follows_the_file_and_skips_what_is_old() {
        let dir = std::env::temp_dir().join(format!("wp-where-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = |name: &str| {
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(dir.join(format!("output_log_{name}.txt")))
                .unwrap()
        };
        let joined = line(&format!("Joining {A}")) + &line("Successfully joined room");
        let mut old = log("1");
        old.write_all(joined.as_bytes()).unwrap();
        let mut w = Watcher::default();
        assert_eq!(w.poll_in(&dir), None, "from before the start");

        // a line that arrives in two pieces
        let (a, b) = joined.split_at(joined.len() - 9);
        old.write_all(a.as_bytes()).unwrap();
        assert_eq!(w.poll_in(&dir), None);
        old.write_all(b.as_bytes()).unwrap();
        assert_eq!(w.poll_in(&dir).as_deref(), Some(A));
        assert_eq!(w.poll_in(&dir), None, "said once");

        // a new run writes a new file, which counts from its first line
        std::thread::sleep(Duration::from_millis(50));
        log("2").write_all(joined.as_bytes()).unwrap();
        w.scanned = Some(Instant::now() - RESCAN);
        assert_eq!(w.poll_in(&dir).as_deref(), Some(A));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
