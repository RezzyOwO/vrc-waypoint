//! Tray icon: right-click menu (Launch / Open / Quit), left-click quick menu, and Quit.
//!
//! Quit used to call `process::exit(0)` from inside the event loop. On Windows that runs the
//! DLL shutdown code while WebView2 is still alive, which can hang and leaves a ghost icon
//! and leftover processes. Now Quit hides the tray icon, closes every window so the event loop
//! ends by itself (the normal clean exit), and a watchdog ends the process at the OS level if
//! that takes more than a couple of seconds. It never goes through the hide-to-tray close
//! behaviour, and the single-instance port is released with the process.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use dioxus::desktop::tao::dpi::{PhysicalPosition, PhysicalSize};
use dioxus::desktop::trayicon::menu::{Menu, MenuItem, PredefinedMenuItem};
use dioxus::desktop::trayicon::{
    Icon as TrayIconImage, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
};
use dioxus::desktop::{
    use_tray_icon_event_handler, use_tray_menu_event_handler, Config, DesktopContext,
    WindowCloseBehaviour,
};
use dioxus::prelude::*;

use crate::quick::{self, QuickRoot};
use crate::state::*;

const ICON32: &[u8] = include_bytes!("../icons/icon32.rgba");
const ICON32_DEV: &[u8] = include_bytes!("../icons/icon32-dev.rgba");

/// Where the tray icon is (physical screen pixels); the quick menu opens next to it.
#[derive(Clone, Copy)]
struct Anchor {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

static ANCHOR: Mutex<Option<Anchor>> = Mutex::new(None);
/// Height the quick menu wants (logical px); the menu reports it as its content changes.
static HEIGHT: AtomicU32 = AtomicU32::new(260);
/// When the quick menu last lost focus, to tell "click the icon to close" from "click to open".
static BLURRED: Mutex<Option<Instant>> = Mutex::new(None);

/// Everything the quick menu window needs from the main window.
#[derive(Clone)]
pub struct Shared {
    pub store: AppStore,
    pub main: DesktopContext,
    pub epoch: Signal<u64>,
    pub tray: Option<TrayIcon>,
    pub popup: Signal<Option<DesktopContext>>,
}

/// Props only need to compare equal: the handles inside never change.
impl PartialEq for Shared {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

/// Active hub name, people at home (everyone / others than you). Reads signals, so it is
/// reactive inside effects and components.
pub fn hub_summary(store: AppStore) -> (Option<String>, u32, u32) {
    if let Some(g) = &store.cfg.read().global_main {
        return (Some(g.label.clone()), 0, 0); // no member list there
    }
    let Some((hw, _)) = store.active() else {
        return (None, 0, 0);
    };
    let user = store.user.read().clone();
    let vrchat = store.procs.read().vrchat;
    let people = store.people.read().clone();
    let home: Vec<MemberView> = crew_members(&hw, &people, user.as_ref(), vrchat)
        .into_iter()
        .filter(|m| m.presence == Presence::Home)
        .collect();
    let others = home.iter().filter(|m| !m.is_me).count() as u32;
    (Some(hw.label), home.len() as u32, others)
}

/// Where the player's own VRChat session stands, for the tray tooltip, the quick menu and the
/// icon dot. Everything comes from state the app already has (process check, log reader,
/// own presence); nothing extra is read or sent.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SessionKind {
    /// VRChat ended without a normal quit and the way back is on offer
    Crashed,
    /// a launch, join or Steam step is running
    Busy,
    /// in the active hub's instance
    InHub,
    /// VRChat is running somewhere else
    Elsewhere,
    /// VRChat is not running
    Closed,
}

/// Pure part of the status, so it can be tested: the text and the kind.
pub fn session_text(
    crashed: bool,
    busy: Option<&str>,
    vrchat: bool,
    at_home: bool,
    hub: Option<&str>,
) -> (SessionKind, String) {
    if crashed {
        return (SessionKind::Crashed, "VRChat closed unexpectedly".into());
    }
    if let Some(b) = busy {
        return (SessionKind::Busy, b.to_string());
    }
    if !vrchat {
        return (SessionKind::Closed, "VRChat is not running".into());
    }
    match (at_home, hub) {
        (true, Some(h)) => (SessionKind::InHub, format!("You are in {h}")),
        (_, Some(h)) => (SessionKind::Elsewhere, format!("In VRChat, not in {h}")),
        _ => (SessionKind::Elsewhere, "In VRChat".into()),
    }
}

/// Session status from the live state. Reads signals, so it is reactive.
pub fn session_status(store: AppStore) -> (SessionKind, String) {
    let global = store
        .cfg
        .read()
        .global_main
        .as_ref()
        .map(|g| g.label.clone());
    let active = store.active().filter(|_| global.is_none());
    let vrchat = store.procs.read().vrchat;
    let at_home = active.as_ref().is_some_and(|(hw, _)| {
        let user = store.user.read().clone();
        let people = store.people.read().clone();
        crew_members(hw, &people, user.as_ref(), vrchat)
            .iter()
            .any(|m| m.is_me && m.presence == Presence::Home)
    }) || store.in_main_global();
    let crashed = store.crash.read().is_some();
    let busy = *store.busy.read();
    session_text(
        crashed,
        busy,
        vrchat,
        at_home,
        global
            .as_deref()
            .or(active.as_ref().map(|(hw, _)| hw.label.as_str())),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dot {
    None,
    Green,
    Amber,
}

/// The tray icon, with a small dot: amber after a crash, green while someone else is in the hub.
fn icon_image(dot: Dot) -> Option<TrayIconImage> {
    let mut px = if vrcwaypoint::sys::is_dev() {
        ICON32_DEV
    } else {
        ICON32
    }
    .to_vec();
    if dot != Dot::None {
        let fill = if dot == Dot::Amber {
            [0xe0, 0xa2, 0x4a, 0xff]
        } else {
            [0x4c, 0xc3, 0x8a, 0xff]
        };
        let (cx, cy) = (24.5f32, 24.5f32);
        for y in 0..32usize {
            for x in 0..32usize {
                let d = ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt();
                let c = if d <= 5.0 {
                    Some(fill)
                } else if d <= 7.0 {
                    Some([0x12, 0x12, 0x14, 0xff])
                } else {
                    None
                };
                if let Some(c) = c {
                    px[(y * 32 + x) * 4..(y * 32 + x) * 4 + 4].copy_from_slice(&c);
                }
            }
        }
    }
    TrayIconImage::from_rgba(px, 32, 32).ok()
}

pub fn show_main(main: &DesktopContext) {
    main.set_visible(true);
    main.set_minimized(false);
    main.set_focus();
}

/// Quit for real: no hide-to-tray, no leftovers.
pub fn quit(tray: Option<&TrayIcon>, windows: &[DesktopContext]) {
    if let Some(t) = tray {
        let _ = t.set_visible(false);
    }
    for w in windows {
        w.set_close_behavior(WindowCloseBehaviour::WindowCloses);
        w.close();
    }
}

/// Quit from the menu: the main window and the quick menu both close.
pub fn request_quit(s: &Shared) {
    vrcwaypoint::sys::log("tray: Quit pressed");
    // First of all, and on its own thread: end the process shortly after, whatever else
    // goes wrong below (a closing window that never answers, a handler that panics). The
    // tray icon is hidden first so Windows does not leave a ghost icon behind.
    if let Some(t) = s.tray.as_ref() {
        let _ = t.set_visible(false);
    }
    let _ = std::thread::Builder::new()
        .name("quit-watchdog".into())
        .spawn(|| {
            std::thread::sleep(Duration::from_millis(600));
            vrcwaypoint::sys::kill_self();
        });
    let mut ws = vec![s.main.clone()];
    ws.extend(s.popup.peek().clone());
    quit(s.tray.as_ref(), &ws);
}

/// The quick menu lost focus (or was closed by an action).
pub fn hide_quick(w: &DesktopContext) {
    *BLURRED.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    w.set_visible(false);
}

/// Set up the tray icon and its handlers. Call once from the root component.
pub fn install(store: AppStore, main: DesktopContext) {
    let tray = use_hook(|| {
        let menu = Menu::new();
        let go = MenuItem::with_id("go", "Launch / join hub", true, None);
        let open = MenuItem::with_id("open", "Open VRC Waypoint", true, None);
        let quit = MenuItem::with_id("quit", "Quit", true, None);
        let _ = menu.append_items(&[&go, &PredefinedMenuItem::separator(), &open, &quit]);
        let mut b = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .with_tooltip("VRC Waypoint");
        if let Ok(i) = TrayIconImage::from_rgba(ICON32.to_vec(), 32, 32) {
            b = b.with_icon(i);
        }
        let t = b.build().ok();
        if t.is_none() {
            // no tray (unusual desktop): closing the window must really close the app
            main.set_close_behavior(WindowCloseBehaviour::WindowCloses);
            show_main(&main);
        }
        t
    });
    let popup = use_signal(|| None::<DesktopContext>);
    let epoch = use_signal(|| 0u64);
    let shared = Shared {
        store,
        main: main.clone(),
        epoch,
        tray,
        popup,
    };

    // tooltip and icon dot follow the session: crash, launching, in the hub, who is home
    let t3 = shared.tray.clone();
    let last = use_hook(|| std::rc::Rc::new(std::cell::RefCell::new((String::new(), 9u8))));
    use_effect(move || {
        let (label, home, others) = hub_summary(store);
        let (kind, status) = session_status(store);
        let mut tip = match (&label, home) {
            (Some(l), h) if h > 0 => format!("{l} · {h} home"),
            (Some(l), _) => l.clone(),
            (None, _) => "VRC Waypoint".to_string(),
        };
        if kind != SessionKind::Closed || label.is_none() {
            tip = format!("{tip}\n{status}");
        }
        let dot = if kind == SessionKind::Crashed {
            Dot::Amber
        } else if others > 0 {
            Dot::Green
        } else {
            Dot::None
        };
        let code = dot as u8;
        let mut l = last.borrow_mut();
        if let Some(t) = &t3 {
            if l.0 != tip {
                let _ = t.set_tooltip(Some(tip.clone()));
            }
            if l.1 != code {
                let _ = t.set_icon(icon_image(dot));
            }
        }
        *l = (tip, code);
    });

    let (s1, m1) = (shared.clone(), main.clone());
    use_tray_menu_event_handler(move |e| match e.id().as_ref() {
        "go" => go_home(store),
        "open" => show_main(&m1),
        "quit" => request_quit(&s1),
        other
            if {
                vrcwaypoint::sys::log(&format!("tray: menu item {other}"));
                false
            } => {}
        _ => {}
    });

    let m2 = main.clone();
    use_tray_icon_event_handler(move |e| match e {
        TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            rect,
            ..
        } => {
            *ANCHOR.lock().unwrap_or_else(|e| e.into_inner()) = Some(Anchor {
                x: rect.position.x,
                y: rect.position.y,
                w: f64::from(rect.size.width),
                h: f64::from(rect.size.height),
            });
            toggle_quick(&shared);
        }
        TrayIconEvent::DoubleClick {
            button: MouseButton::Left,
            ..
        } => {
            if let Some(p) = popup.peek().as_ref() {
                p.set_visible(false);
            }
            show_main(&m2);
        }
        _ => {}
    });
}

fn toggle_quick(shared: &Shared) {
    let mut popup = shared.popup;
    let existing = popup.peek().clone();
    if let Some(p) = existing {
        if p.is_visible() {
            hide_quick(&p);
            return;
        }
        let just_closed = BLURRED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some_and(|t| t.elapsed() < Duration::from_millis(350));
        if just_closed {
            // the click that took focus away already closed it: this click means "close"
            return;
        }
        reveal(&p, shared);
        return;
    }
    // first use: build the window (hidden) now, so the app costs nothing until it is wanted
    let w = quick::window_builder(HEIGHT.load(Ordering::Relaxed));
    let cfg = Config::new()
        .with_window(w)
        .with_custom_head(quick::head())
        .with_background_color((0, 0, 0, 0))
        .with_menu(None)
        .with_close_behaviour(WindowCloseBehaviour::WindowHides)
        .with_disable_context_menu(true);
    let dom = VirtualDom::new_with_props(
        QuickRoot,
        quick::QuickRootProps {
            shared: shared.clone(),
        },
    );
    let pending = shared.main.new_window(dom, cfg);
    let shared = shared.clone();
    spawn(async move {
        let p = pending.resolve().await;
        popup.set(Some(p.clone()));
        reveal(&p, &shared);
    });
}

fn reveal(p: &DesktopContext, shared: &Shared) {
    place(p, HEIGHT.load(Ordering::Relaxed));
    let mut epoch = shared.epoch;
    epoch += 1;
    p.set_visible(true);
    p.set_focus();
}

/// Size the quick menu to `height` (logical px) and put it next to the tray icon, fully on
/// screen, above the icon when the taskbar is at the bottom and below it otherwise.
pub fn place(p: &DesktopContext, height: u32) {
    HEIGHT.store(height, Ordering::Relaxed);
    let Some(a) = *ANCHOR.lock().unwrap_or_else(|e| e.into_inner()) else {
        return;
    };
    let (cx, cy) = (a.x + a.w / 2.0, a.y + a.h / 2.0);
    let mon = p
        .available_monitors()
        .find(|m| {
            let (pos, size) = (m.position(), m.size());
            cx >= f64::from(pos.x)
                && cx < f64::from(pos.x) + f64::from(size.width)
                && cy >= f64::from(pos.y)
                && cy < f64::from(pos.y) + f64::from(size.height)
        })
        .or_else(|| p.primary_monitor());
    let sf = mon
        .as_ref()
        .map_or_else(|| p.scale_factor(), |m| m.scale_factor());
    let (pw, ph) = (
        (quick::WIDTH * sf).round(),
        (f64::from(height) * sf).round(),
    );
    let gap = 8.0 * sf;
    let (mx, my, mw, mh) = mon.as_ref().map_or((0.0, 0.0, f64::MAX, f64::MAX), |m| {
        let (pos, size) = (m.position(), m.size());
        (
            f64::from(pos.x),
            f64::from(pos.y),
            f64::from(size.width),
            f64::from(size.height),
        )
    });
    let x = (cx - pw / 2.0).clamp(mx + gap, (mx + mw - pw - gap).max(mx + gap));
    let y = if cy > my + mh / 2.0 {
        a.y - ph - gap
    } else {
        a.y + a.h + gap
    }
    .clamp(my + gap, (my + mh - ph - gap).max(my + gap));
    p.set_inner_size(PhysicalSize::new(pw as u32, ph as u32));
    p.set_outer_position(PhysicalPosition::new(x, y));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_order() {
        let t = |c, b, v, h| session_text(c, b, v, h, Some("Home")).0;
        assert_eq!(
            t(true, Some("Launching…"), true, true),
            SessionKind::Crashed
        );
        assert_eq!(
            t(false, Some("Launching…"), false, false),
            SessionKind::Busy
        );
        assert_eq!(t(false, None, false, false), SessionKind::Closed);
        assert_eq!(t(false, None, true, true), SessionKind::InHub);
        assert_eq!(t(false, None, true, false), SessionKind::Elsewhere);
        assert_eq!(session_text(false, None, true, false, None).1, "In VRChat");
    }
}
