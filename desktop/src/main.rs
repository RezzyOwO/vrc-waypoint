//! VRC Waypoint desktop app, built with Dioxus: UI and logic in Rust.
//!
//! Security notes: no remote pages, no app-defined JS;
//! data is rendered as text; every value is validated by the core crate's strict
//! parsers; VRChat cookies stay in Rust / Credential Manager.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod discord;
mod glass;
mod icons;
mod images;
mod notices;
mod onboarding;
mod online;
mod palette;
mod quick;
mod settings;
mod single;
mod starter;
mod state;
mod statecache;
mod status;
mod tray;
mod ui;
mod update_ui;
mod updater;
mod views;
mod vrwin;
#[cfg(windows)]
mod webview2;
mod worldcache;

use dioxus::desktop::tao::dpi::LogicalSize;
use dioxus::desktop::tao::event::{Event, WindowEvent};
use dioxus::desktop::tao::window::{Icon as WindowIcon, Theme};
use dioxus::desktop::{
    use_asset_handler, use_window, use_wry_event_handler, Config, WindowBuilder,
    WindowCloseBehaviour,
};
use dioxus::prelude::*;
use futures_util::StreamExt;

use state::*;

const CSS: &str = concat!(
    include_str!("../assets/style.css"),
    include_str!("../assets/motion.css")
);
/// Inter (SIL OFL 1.1, assets/fonts/LICENSE-Inter-OFL.txt), served from memory.
const INTER: &[u8] = include_bytes!("../assets/fonts/inter-latin-wght.woff2");
const ICON64: &[u8] = include_bytes!("../icons/icon64.rgba");
/// The dev launcher has a gold tile so it is easy to tell from the main one.
const ICON64_DEV: &[u8] = include_bytes!("../icons/icon64-dev.rgba");

fn main() {
    // started by the uninstaller: put Steam launch options back, remove our traces, quit
    if std::env::args().nth(1).as_deref() == Some(vrcwaypoint::cleanup::ARG) {
        let delete_data = std::env::args().any(|a| a == vrcwaypoint::cleanup::ARG_DELETE_DATA);
        std::process::exit(vrcwaypoint::cleanup::run(delete_data).exit_code());
    }
    // started by the updater to put a new version in place: do that and quit
    if vrcwaypoint::update::apply_if_asked() {
        return;
    }
    // started by Steam's Play button through the starter: find the hub's instance and quit
    if std::env::args().nth(1).as_deref() == Some(vrcwaypoint::play::REFRESH_ARG) {
        starter::refresh();
        return;
    }
    // already running (maybe hidden in the tray): show that window instead of a second app
    let invite = single::invite_arg(std::env::args());
    let req = invite.map_or(single::Request::Show, single::Request::Join);
    if !single::claim(&req) {
        return;
    }
    #[cfg(windows)]
    if !webview2::ready() {
        return;
    }
    if let Err(e) = vrcwaypoint::waypoint::leave_dev_server() {
        vrcwaypoint::sys::log(&format!("moving to the production server: {e:#}"));
    }
    // No system title bar: the app draws its own (views::TitleBar), so the
    // window frame and the app look like one surface.
    let window = WindowBuilder::new()
        .with_title(if vrcwaypoint::sys::is_dev() {
            "VRC Waypoint (Dev)"
        } else {
            "VRC Waypoint"
        })
        .with_inner_size(LogicalSize::new(views::WIN_MAX.0, views::WIN_MAX.1))
        .with_min_inner_size(LogicalSize::new(views::WIN_MIN.0, views::WIN_MIN.1))
        .with_max_inner_size(LogicalSize::new(views::WIN_MAX.0, views::WIN_MAX.1))
        .with_maximizable(false)
        .with_decorations(false)
        // started with Windows: begin in the tray (the tray code shows the window if there is no tray)
        .with_visible(!std::env::args().any(|a| a == vrcwaypoint::update::TRAY_ARG))
        // see-through window (rounded corners)
        .with_transparent(true)
        .with_theme(Some(Theme::Dark))
        .with_window_icon(
            WindowIcon::from_rgba(
                if vrcwaypoint::sys::is_dev() {
                    ICON64_DEV
                } else {
                    ICON64
                }
                .to_vec(),
                64,
                64,
            )
            .ok(),
        );
    // rounded, see-through window: no system shadow around the square frame
    #[cfg(windows)]
    let window = {
        use dioxus::desktop::tao::platform::windows::WindowBuilderExtWindows;
        window.with_undecorated_shadow(false)
    };

    let head = format!(r#"<meta name="color-scheme" content="dark"><style>{CSS}</style>"#);
    let cfg = Config::new()
        .with_window(window)
        .with_custom_head(head)
        .with_background_color((0, 0, 0, 0))
        .with_menu(None)
        .with_close_behaviour(WindowCloseBehaviour::WindowHides)
        // left click on the tray icon opens the quick menu (tray.rs), not the whole app
        .with_tray_icon_show_window_on_click(false)
        .with_disable_context_menu(!cfg!(debug_assertions));

    dioxus::LaunchBuilder::desktop().with_cfg(cfg).launch(App);
}

#[component]
fn App() -> Element {
    let initial = use_hook(initial_config);
    // what the last run knew: shown at once, refreshed in the background
    let saved = use_hook(statecache::load);
    use_hook(|| statecache::set_seeded(saved.is_some()));
    let store = use_context_provider(|| AppStore {
        cfg: Signal::new(initial.0.clone()),
        user: Signal::new(saved.as_ref().map(|s| s.me.clone())),
        procs: Signal::new(Procs::default()),
        counts: Signal::new(saved.as_ref().map(|s| s.counts.clone()).unwrap_or_default()),
        feed: Signal::new(Vec::new()),
        busy: Signal::new(None),
        toast: Signal::new(None),
        page: Signal::new(Page::Home),
        login_open: Signal::new(false),
        gate: Signal::new(Gate::Checking),
        editor: Signal::new(None),
        confirm_delete: Signal::new(None),
        steam_msg: Signal::new(None),
        people: Signal::new(saved.as_ref().map(|s| s.people.clone()).unwrap_or_default()),
        worlds: Signal::new(initial_worlds()),
        invite: Signal::new(None),
        global: Signal::new(false),
        global_id: Signal::new(None),
        confirm_delete_global: Signal::new(None),
        view: Signal::new(None),
        members_open: Signal::new(true),
        palette: Signal::new(false),
        settings_tab: Signal::new(SettingsTab::Launch),
        back_page: Signal::new(Page::Home),
        width: Signal::new(1360.0),
        update: Signal::new(updater::initial()),
        toast_hold: Signal::new(false),
        steam_pending: Signal::new(None),
        steam_ask: Signal::new(None),
        confirm_kick: Signal::new(None),
        // started by an invite link: the Join dialog opens once the user is logged in
        join_code: Signal::new(single::invite_arg(std::env::args())),
        crash: Signal::new(None),
        params_open: Signal::new(false),
        wp: Signal::new(Default::default()),
        booted: Signal::new(false),
        boot_out: Signal::new(false),
        status: Signal::new(Default::default()),
    });
    boot_watch(store);

    use_asset_handler("img", images::handle);
    use_asset_handler("font", |_req, responder| {
        if let Ok(r) = dioxus::desktop::wry::http::Response::builder()
            .header("Content-Type", "font/woff2")
            .header("Cache-Control", "max-age=31536000")
            .body(INTER.to_vec())
        {
            responder.respond(r);
        }
    });

    // background monitor -> signals
    use_hook(move || {
        let (tx, mut rx) = futures_channel::mpsc::unbounded();
        online::start_sync(tx.clone());
        status::start(tx.clone());
        start_monitor(tx);
        let mut procs = store.procs;
        let mut counts = store.counts;
        let mut people = store.people;
        let mut user = store.user;
        let mut worlds = store.worlds;
        spawn(async move {
            while let Some(m) = rx.next().await {
                match m {
                    Msg::Procs(p) => {
                        if *procs.peek() != p {
                            let steam_closed = procs.peek().steam && !p.steam;
                            if !procs.peek().vrchat && p.vrchat {
                                let boot = store.cfg.peek().boot.clone();
                                if boot.shrink_vr_window && !boot.desktop {
                                    vrwin::shrink_when_ready();
                                }
                            }
                            if procs.peek().vrchat != p.vrchat {
                                // the hubs should see it now, not at the next round
                                online::SYNC_NOW.store(true, std::sync::atomic::Ordering::SeqCst);
                            }
                            procs.set(p);
                            if steam_closed {
                                state::steam_closed(store);
                            }
                        }
                    }
                    Msg::Crashed(loc) => {
                        let cfg = store.cfg.peek();
                        let hub = hub_label_for(&cfg, &loc);
                        let on = cfg.boot.crash_return;
                        drop(cfg);
                        // only inside a hub's instance, and not when VRChat is already back
                        if let (true, Some(label), false) = (on, hub, procs.peek().vrchat) {
                            tray::show_main(&dioxus::desktop::window());
                            let mut crash = store.crash;
                            crash.set(Some(CrashAsk {
                                label,
                                location: loc,
                            }));
                        }
                    }
                    Msg::Counts(c) => {
                        if *counts.peek() != c {
                            {
                                let old = counts.peek();
                                if old.known {
                                    let now = state::now_epoch();
                                    let ev = store
                                        .cfg
                                        .peek()
                                        .homeworlds
                                        .iter()
                                        .filter_map(|h| {
                                            let n = c.per.get(&h.id).copied().unwrap_or(0);
                                            state::reopen_event(
                                                &h.id,
                                                old.per.get(&h.id).copied().or(Some(0)),
                                                n,
                                                now,
                                            )
                                        })
                                        .collect();
                                    store.push_feed(ev);
                                }
                            }
                            counts.set(c);
                            save_state(store);
                        }
                    }
                    Msg::Wp(m) => online::handle(store, m),
                    Msg::Status(m) => status::handle(store, m),
                    Msg::People(mut p) => {
                        // what the Waypoint server said about members is not part of the monitor's data
                        {
                            let cur = people.peek();
                            p.launcher = cur.launcher.clone();
                            p.in_game = cur.in_game.clone();
                            p.home = cur.home.clone();
                        }
                        if *people.peek() != p {
                            announce_arrivals(store, &people.peek(), &p);
                            people.set(p);
                            save_state(store);
                        }
                    }
                    Msg::Me(me) => {
                        // only while still logged in as that user
                        let same = user
                            .peek()
                            .as_ref()
                            .is_some_and(|u| u.id == me.id && *u != me);
                        if same {
                            user.set(Some(me));
                            save_state(store);
                        }
                    }
                    Msg::World(w) => {
                        if worlds.peek().get(&w.id) != Some(&w) {
                            images::prefetch(images::world_keys(w.image.clone()));
                            worlds.write().insert(w.id.clone(), w);
                            let all = worlds.peek().clone();
                            std::thread::spawn(move || worldcache::save(&all));
                        }
                    }
                }
            }
        });
        check_session(store);
        updater::start(store);
        update_ui::load_news(store);
        if let Some(e) = &initial.1 {
            store.toast(e.clone(), true);
        }
    });

    // the sync thread needs to know who is logged in to VRChat
    use_effect(move || online::set_me(store.user.read().as_ref()));

    // window width drives the responsive layout
    let window = use_window();
    let w2 = window.clone();
    let mut width = store.width;
    let logical_width = move |w: &dioxus::desktop::DesktopContext| {
        let size = w.inner_size();
        (f64::from(size.width) / w.scale_factor()).round()
    };
    let w3 = window.clone();
    use_hook(move || width.set(logical_width(&w3)));
    use_wry_event_handler(move |e, _| {
        if let Event::WindowEvent {
            event: WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. },
            ..
        } = e
        {
            let lw = logical_width(&w2);
            if *width.peek() != lw {
                width.set(lw);
            }
        }
    });

    // Steam's Play button follows the active hub: joining, switching and leaving all land here
    let last_inputs = use_hook(|| std::rc::Rc::new(std::cell::RefCell::new(None)));
    use_effect(move || {
        let now = state::steam_inputs(&store.cfg.read());
        let prev = last_inputs.replace(Some(now.clone()));
        if let Some(prev) = prev {
            state::steam_follow(store, prev, now);
        }
    });
    // the instance of a global hub changes more often: only the starter's file follows it
    let number = use_memo(move || store.cfg.read().global_main.as_ref().map(|g| g.number));
    use_effect(move || {
        if number().is_some() {
            std::thread::spawn(starter::follow_number);
        }
    });
    // The starter behind Steam's Play button is the user's choice, and so is the older way with
    // Steam's debugging port: nothing is switched on here, users who never chose are asked once.
    use_hook(move || {
        spawn(async move {
            if state::bg(starter::at_start).await {
                state::steam_action(store, true, false);
            }
            if let Some(q) = state::bg(state::live_at_start).await {
                let mut ask = store.steam_ask;
                ask.set(Some(q));
            }
        });
        std::thread::spawn(|| {
            if let Err(e) = vrcwaypoint::sys::register_links() {
                vrcwaypoint::sys::log(&format!("invite links not registered: {e}"));
            }
        });
    });
    // in the tray nobody looks at the lists: the server is asked less often
    let seen = window.clone();
    use_hook(move || {
        spawn(async move {
            loop {
                online::set_window_shown(seen.is_visible() && !seen.is_minimized());
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
        });
    });
    // an invite link was opened: show it in the Join dialog as soon as nothing is in the way
    use_effect(move || {
        let ready = store.join_code.read().is_some()
            && store.user.read().is_some()
            && (store.booted)()
            && !online::discord_needed(store)
            && !store.dialog_open();
        if ready {
            let mut editor = store.editor;
            editor.set(Some(Editor::Import));
        }
    });

    // Discord Rich Presence follows the app state
    use_effect(move || {
        let cfg = store.cfg.read();
        let wanted =
            cfg.discord.enabled && !cfg.server.appear_offline && store.user.read().is_some();
        let global = cfg.global_main.as_ref().map(|g| g.label.clone());
        let in_global = store.in_main_global();
        let hub = match &global {
            Some(g) => Some(g.clone()),
            None => store.active_peek().map(|(h, _)| h.label),
        };
        let in_game = store.procs.read().vrchat;
        let (mut kind, mut party) = (
            if in_game {
                discord::Kind::InGame
            } else {
                discord::Kind::Launcher
            },
            None,
        );
        if wanted && in_global {
            kind = discord::Kind::Home;
        } else if wanted && in_game && global.is_none() {
            if let Some((hw, _)) = store.active_peek() {
                let user = store.user.read().clone();
                let people = store.people.read();
                let all = crew_members(&hw, &people, user.as_ref(), true);
                if all.iter().any(|m| m.is_me && m.presence == Presence::Home) {
                    kind = discord::Kind::Home;
                    let n = all.iter().filter(|m| m.presence == Presence::Home).count() as u32;
                    party = Some((n, all.len() as u32));
                }
            }
        }
        discord::set(wanted.then(|| discord::presence(&cfg.discord, kind, hub, party)));
    });

    // tray icon: right-click menu, left-click quick menu, clean Quit
    tray::install(store, window.clone());
    // a second start of the exe brings this window back
    let shown = window.clone();
    use_hook(move || {
        if let Some(mut rx) = single::requests() {
            spawn(async move {
                while let Some(req) = rx.next().await {
                    if let single::Request::Join(code) = req {
                        let mut waiting = store.join_code;
                        waiting.set(Some(code));
                    }
                    shown.set_visible(true);
                    shown.set_minimized(false);
                    shown.set_focus();
                }
            });
        }
    });
    rsx! {
        views::Shell {}
    }
}

/// Keeps the loading screen up after login until the update check, first members, counts and hub
/// pictures have arrived (or 10 s passed), then fades it out.
fn boot_watch(store: AppStore) {
    let mut started = use_signal(|| false);
    use_effect(move || {
        let has_user = store.user.read().is_some();
        let people = store.people.read().known;
        let counts = store.counts.read().known;
        // with saved state on screen the update check no longer holds the start-up back
        let checked = statecache::seeded()
            || !matches!(
                *store.update.read(),
                updater::UpdateState::Idle
                    | updater::UpdateState::Checking
                    | updater::UpdateState::Building { .. }
            );
        let worlds_ok = {
            let w = store.worlds.read();
            store.cfg.read().homeworlds.iter().all(|h| {
                vrcwaypoint::instance::Instance::parse_location(&h.location)
                    .map_or(true, |i| w.contains_key(i.world.as_str()))
            })
        };
        if !has_user || *store.booted.peek() {
            return;
        }
        if !*started.peek() {
            started.set(true);
            spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(10)).await;
                finish_boot(store).await;
            });
        }
        if people && counts && worlds_ok && checked {
            spawn(async move {
                // a moment for the first pictures to land (cached ones are there already)
                let ms = if statecache::seeded() { 60 } else { 350 };
                tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
                finish_boot(store).await;
            });
        }
    });
}

/// Write the current user, people and counts to disk without blocking the UI.
fn save_state(store: AppStore) {
    let Some(me) = store.user.peek().clone() else {
        return;
    };
    let (people, counts) = (store.people.peek().clone(), store.counts.peek().clone());
    std::thread::spawn(move || statecache::save(&me, &people, &counts));
}

async fn finish_boot(store: AppStore) {
    let (mut out, mut booted) = (store.boot_out, store.booted);
    if *booted.peek() || *out.peek() || store.user.peek().is_none() {
        return;
    }
    out.set(true);
    tokio::time::sleep(std::time::Duration::from_millis(380)).await;
    booted.set(true);
}

/// Records who joined or left each hub's home instance in the activity feed, and toasts
/// "Alex arrived in the hub" for the active hub.
fn announce_arrivals(store: AppStore, old: &People, new: &People) {
    // saved data from the last run is not "who was here a moment ago"
    if !old.known || old.cached {
        return;
    }
    let active = store.active_peek().map(|(h, _)| h.id);
    let user = store.user.peek().clone();
    let vrchat = store.procs.peek().vrchat;
    let now = state::now_epoch();
    let hubs = store.cfg.peek().homeworlds.clone();
    for hw in &hubs {
        let home = |p: &People| -> Vec<(String, String)> {
            crew_members(hw, p, user.as_ref(), vrchat)
                .into_iter()
                .filter(|m| m.presence == Presence::Home && !m.is_me)
                .map(|m| (m.id, m.name))
                .collect()
        };
        let (before, after) = (home(old), home(new));
        let arrived: Vec<String> = after
            .iter()
            .filter(|(id, _)| !before.iter().any(|(b, _)| b == id))
            .map(|(_, n)| n.clone())
            .collect();
        let left = before
            .iter()
            .filter(|(id, _)| !after.iter().any(|(a, _)| a == id))
            .map(|(_, n)| n.clone());
        let ev = |kind, who: String| state::FeedEvent {
            hub: hw.id.clone(),
            kind,
            who,
            at: now,
        };
        let mut events: Vec<state::FeedEvent> =
            left.map(|n| ev(state::FeedKind::Left, n)).collect();
        events.extend(
            arrived
                .iter()
                .cloned()
                .map(|n| ev(state::FeedKind::Joined, n)),
        );
        store.push_feed(events);
        if active.as_deref() == Some(hw.id.as_str()) {
            match arrived.as_slice() {
                [] => {}
                [one] => store.toast(format!("{one} arrived in {}.", hw.label), false),
                many => store.toast(
                    format!("{} people arrived in {}.", many.len(), hw.label),
                    false,
                ),
            }
        }
    }
}

/// Worlds from the last run, so Home shows them before the network answers;
/// their pictures start loading into memory right away.
fn initial_worlds() -> std::collections::HashMap<String, vrcwaypoint::vrcapi::WorldInfo> {
    let w = worldcache::load();
    images::prefetch(images::world_keys(
        w.values().filter_map(|w| w.image.clone()),
    ));
    w
}
