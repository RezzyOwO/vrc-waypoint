//! One running copy of the app.
//!
//! Closing the window only hides it (the app keeps running in the tray), so starting the exe
//! again used to leave one more process in the background every time. Now the first copy
//! listens on a fixed loopback port; a later start says hello there, the running copy shows
//! its window, and the new start quits. Only 127.0.0.1 is used, nothing leaves the PC.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use futures_channel::mpsc::{unbounded, UnboundedReceiver, UnboundedSender};
use vrcwaypoint_shared::rules::{code_from_link_or_text, normalize_invite_code};

/// The dev launcher (see `sys::data_name`) has its own port so both copies can run at once.
const PORT: u16 = 47_613;
const DEV_PORT: u16 = 47_614;
const HELLO: &str = "vrc-waypoint show";
/// Followed by an invite code: show the window with that invite in the Join dialog.
const HELLO_JOIN: &str = "vrc-waypoint join ";
const OK: &str = "vrc-waypoint ok";

/// What a later start asks the running copy to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    Show,
    /// An invite link was opened. Only the checked code travels, never the link itself, and
    /// joining still needs a click in the dialog.
    Join(String),
}

impl Request {
    fn line(&self) -> String {
        match self {
            Request::Show => format!("{HELLO}\n"),
            Request::Join(code) => format!("{HELLO_JOIN}{code}\n"),
        }
    }
    fn parse(line: &str) -> Option<Request> {
        let l = line.trim_end();
        if l == HELLO {
            return Some(Request::Show);
        }
        normalize_invite_code(l.strip_prefix(HELLO_JOIN)?).map(Request::Join)
    }
}

/// The invite code in `vrcwaypoint://join/CODE`, when Windows started the app for such a link.
pub fn invite_arg(args: impl Iterator<Item = String>) -> Option<String> {
    args.skip(1)
        .find(|a| a.starts_with("vrcwaypoint://join/"))
        .and_then(|a| code_from_link_or_text(&a))
}

/// Requests for the running copy; taken once by the app.
static SHOW: OnceLock<Mutex<Option<UnboundedReceiver<Request>>>> = OnceLock::new();

fn addr() -> SocketAddr {
    let dev = vrcwaypoint::sys::is_dev();
    SocketAddr::from((Ipv4Addr::LOCALHOST, if dev { DEV_PORT } else { PORT }))
}

/// Hand a request to the running copy. True only if it answered as ours.
fn wake_running(req: &Request) -> bool {
    let Ok(mut s) = TcpStream::connect_timeout(&addr(), Duration::from_millis(500)) else {
        return false;
    };
    let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
    if s.write_all(req.line().as_bytes()).is_err() {
        return false;
    }
    let mut line = String::new();
    let _ = BufReader::new(s).read_line(&mut line);
    line.trim_end() == OK
}

/// Call first in `main`. Returns false when another copy is running and took over `req`: this
/// start should quit. If the port is busy with something that isn't us, the
/// app runs anyway (no single-instance guard is better than not starting).
pub fn claim(req: &Request) -> bool {
    // just updated: the old copy may still be letting go of the port
    let tries = if std::env::args().any(|a| a == "--updated") {
        20
    } else {
        1
    };
    for i in 0..tries {
        match TcpListener::bind(addr()) {
            Ok(l) => {
                let (tx, rx) = unbounded();
                let _ = SHOW.set(Mutex::new(Some(rx)));
                let _ = std::thread::Builder::new()
                    .name("single-instance".into())
                    .spawn(move || serve(&l, &tx));
                return true;
            }
            Err(_) => {
                if i + 1 < tries {
                    std::thread::sleep(Duration::from_millis(250));
                    continue;
                }
                return !wake_running(req);
            }
        }
    }
    true
}

fn serve(l: &TcpListener, tx: &UnboundedSender<Request>) {
    for s in l.incoming().flatten() {
        let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
        let mut line = String::new();
        // requests are short: a stray client can't make us buffer more
        let mut r = BufReader::new((&s).take(128));
        if r.read_line(&mut line).is_err() {
            continue;
        }
        if let Some(req) = Request::parse(&line) {
            let _ = (&s).write_all(format!("{OK}\n").as_bytes());
            if tx.unbounded_send(req).is_err() {
                return;
            }
        }
    }
}

/// The requests from later starts (None after the first call).
pub fn requests() -> Option<UnboundedReceiver<Request>> {
    SHOW.get()?.lock().ok()?.take()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_survive_the_trip_and_nothing_else_does() {
        let join = Request::Join("ABCDEFGHJK".into());
        for r in [Request::Show, join.clone()] {
            assert_eq!(Request::parse(&r.line()), Some(r));
        }
        for bad in [
            "",
            "vrc-waypoint",
            "vrc-waypoint join ",
            "vrc-waypoint join ../../x",
            "GET / HTTP/1.1",
        ] {
            assert_eq!(Request::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn only_join_links_give_a_code() {
        let arg = |a: &str| invite_arg(["app.exe".to_owned(), a.to_owned()].into_iter());
        assert_eq!(
            arg("vrcwaypoint://join/ABCDE-FGHJK").as_deref(),
            Some("ABCDEFGHJK")
        );
        // browsers may add a slash
        assert_eq!(
            arg("vrcwaypoint://join/ABCDEFGHJK/").as_deref(),
            Some("ABCDEFGHJK")
        );
        for bad in [
            "--tray",
            "ABCDEFGHJK",
            "vrcwaypoint://other/ABCDEFGHJK",
            "vrcwaypoint://join/abc --delete-data",
            "https://x.example/i/ABCDEFGHJK",
        ] {
            assert_eq!(arg(bad), None, "{bad}");
        }
        assert_eq!(
            invite_arg(["vrcwaypoint://join/ABCDEFGHJK".to_owned()].into_iter()),
            None
        );
    }
}
