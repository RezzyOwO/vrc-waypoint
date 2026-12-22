//! The tray quick menu: a small borderless window that opens next to the tray icon on a
//! left click. It shows the active hub, a Launch / Join now button, who is in the hub, and
//! Open / Quit. It is built on first use and then only hidden and shown, and it shares the
//! app's state, so nothing is fetched twice.

use dioxus::desktop::tao::dpi::LogicalSize;
use dioxus::desktop::tao::event::{Event, WindowEvent};
use dioxus::desktop::{use_wry_event_handler, window, WindowBuilder};
use dioxus::prelude::*;

use crate::icons::{Icon, I};
use crate::state::*;
use crate::tray::{self, Shared};
use crate::views::Avatar;

pub const WIDTH: f64 = 300.0;
/// Most people listed before "+N more".
const MAX_ROWS: usize = 5;
/// Most hubs listed in the switcher.
const MAX_HUBS: usize = 6;

const QUICK_CSS: &str = include_str!("../assets/quick.css");

pub fn head() -> String {
    format!(
        r#"<meta name="color-scheme" content="dark"><style>{}{QUICK_CSS}</style>"#,
        crate::CSS
    )
}

pub fn window_builder(height: u32) -> WindowBuilder {
    let w = WindowBuilder::new()
        .with_title("VRC Waypoint quick menu")
        .with_inner_size(LogicalSize::new(WIDTH, f64::from(height)))
        .with_resizable(false)
        .with_decorations(false)
        .with_transparent(true)
        .with_always_on_top(true)
        .with_visible(false);
    #[cfg(windows)]
    let w = {
        use dioxus::desktop::tao::platform::windows::WindowBuilderExtWindows;
        w.with_skip_taskbar(true).with_undecorated_shadow(false)
    };
    w
}

#[component]
pub fn QuickRoot(shared: Shared) -> Element {
    let store = shared.store;
    let me = window();
    let mut picking = use_signal(|| false);

    use_asset_handler_for_quick();
    // lose focus = close, like any menu
    let w = me.clone();
    use_wry_event_handler(move |e, _| {
        if let Event::WindowEvent {
            event: WindowEvent::Focused(false),
            window_id,
            ..
        } = e
        {
            if *window_id == w.id() {
                tray::hide_quick(&w);
            }
        }
    });
    // every new open starts on the normal view
    let epoch_now = (shared.epoch)();
    use_effect(use_reactive!(|epoch_now| {
        let _ = epoch_now;
        picking.set(false);
    }));

    let ui = store.cfg.read().ui.clone();
    let hubs = store.cfg.read().homeworlds.clone();
    let desktop = store.cfg.read().boot.desktop;
    let active = store.active();
    let procs = (store.procs)();
    let busy = (store.busy)();
    let user = store.user.read().clone();
    let people = store.people.read().clone();
    let counts = store.counts.read().clone();
    let toast = store.toast.read().clone();
    let epoch = (shared.epoch)();
    // a global hub is the main hub: nobody's name is known there, only how many people are in it
    let global = store.cfg.read().global_main.clone();
    let here = (store.wp.read().globals.iter())
        .find(|g| {
            global
                .as_ref()
                .is_some_and(|m| m.id.as_ref() == Some(&g.id))
        })
        .and_then(|g| g.place.as_ref())
        .map_or(0, |p| p.here);
    let active = active.filter(|_| global.is_none());
    let can_pick = hubs.len() > 1 || (global.is_some() && !hubs.is_empty());
    let pick = picking() && can_pick;

    let (home, elsewhere) = active
        .as_ref()
        .map(|(hw, _)| {
            let all = crew_members(hw, &people, user.as_ref(), procs.vrchat);
            let home: Vec<MemberView> = all
                .iter()
                .filter(|m| m.presence == Presence::Home)
                .cloned()
                .collect();
            let elsewhere = all
                .iter()
                .filter(|m| !m.is_me && m.presence == Presence::InGame)
                .count();
            (home, elsewhere)
        })
        .unwrap_or_default();
    let shown = home.len().min(MAX_ROWS);
    let more = home.len() - shown;

    let place = main_place(&store.cfg.read());
    let hub = main_hub(&store.cfg.read()).map(|(label, _)| label);
    let link = place.as_ref().map(|(_, i)| i.launch_url());
    let can_go = link.is_some();
    let (kind, status) = tray::session_status(store);
    let in_hub = if global.is_some() {
        here as usize
    } else {
        home.len()
    };
    let sub = match (&hub, in_hub) {
        _ if kind == tray::SessionKind::Crashed => status,
        (None, _) => "No hub yet. Add one in the app".to_string(),
        _ if kind != tray::SessionKind::Closed => status,
        (_, 0) => "Nobody in the hub right now".to_string(),
        (_, 1) => "1 person in the hub".to_string(),
        (_, n) => format!("{n} people in the hub"),
    };

    // window height: the rows below are fixed-height, so this adds up exactly
    let mut h = 16 + 44; // padding, head
    if pick {
        h += 24 + 34 * hubs.len().min(MAX_HUBS) as u32;
    } else {
        h += 44 + 40; // launch button, VR / Desktop
        if hub.is_some() {
            h += 24; // "In the hub" label
            h += if home.is_empty() {
                32
            } else {
                36 * shown as u32
            };
            if more > 0 {
                h += 32;
            }
            if elsewhere > 0 && !home.is_empty() {
                h += 32;
            }
        }
    }
    h += 13 + 34 * 3; // separator, Copy link, Open, Quit
    if toast.is_some() {
        h += 32;
    }
    use_effect(use_reactive!(|h| tray::place(&window(), h)));

    let go_label = if let Some(b) = busy {
        b.to_string()
    } else if procs.vrchat {
        "Join now".to_string()
    } else {
        "Launch".to_string()
    };

    let (s_open, s_quit) = (shared.clone(), shared);
    let (w_open, w_quit) = (me.clone(), me.clone());
    let open = use_callback(move |()| {
        tray::hide_quick(&w_open);
        tray::show_main(&s_open.main);
    });
    let quit = use_callback(move |()| {
        tray::hide_quick(&w_quit);
        tray::request_quit(&s_quit);
    });
    let copy = use_callback({
        let link = link.clone();
        move |()| match &link {
            Some(l) => match copy_text(l) {
                Ok(()) => store.toast("Hub link copied.", false),
                Err(e) => store.toast(e, true),
            },
            None => store.toast("This hub has no link yet.", true),
        }
    });
    let set_desktop = use_callback(move |v: bool| {
        if let Err(e) = store.update_cfg(|c| {
            c.boot.desktop = v;
            Ok(())
        }) {
            store.toast(e, true);
        }
    });
    let choose = use_callback(move |id: String| {
        if let Err(e) = store.update_cfg(|c| {
            if c.homeworlds.iter().any(|h| h.id == id) {
                c.active = Some(id);
                c.global_main = None;
                Ok(())
            } else {
                Err("That hub no longer exists.".into())
            }
        }) {
            store.toast(e, true);
        }
        store.global.clone().set(false);
        picking.set(false);
    });
    let active_id = active.as_ref().map(|(hw, _)| hw.id.clone());

    rsx! {
        div {
            class: "qm",
            tabindex: "-1",
            "data-anim": "{ui.animations}",
            "data-theme": "{vrcwaypoint::config::theme_or_default(&ui.theme)}",
            onmounted: move |e| async move {
                let _ = e.set_focus(true).await;
            },
            onkeydown: move |e: KeyboardEvent| {
                if e.key() == Key::Escape {
                    if picking() {
                        picking.set(false);
                    } else {
                        tray::hide_quick(&window());
                    }
                }
            },
            // one-item keyed list: a new key replays the enter animation on every open
            for k in [epoch] {
                div { key: "{k}", class: "qm-in",
                    button {
                        class: "qm-head",
                        "data-pick": "{can_pick}",
                        "aria-expanded": "{pick}",
                        "aria-label": "Switch hub",
                        onclick: move |_| if can_pick { picking.set(!picking()) },
                        div { class: "qm-logo", Icon { i: I::Logo, size: 20 } }
                        div { class: "qm-title",
                            div { class: "qm-name ellip", { hub.clone().unwrap_or_else(|| "VRC Waypoint".to_string()) } }
                            div { class: "qm-sub ellip", "{sub}" }
                        }
                        if can_pick { span { class: "qm-chev", "data-open": "{pick}" } }
                    }
                    if pick {
                        div { class: "qm-label", "Switch hub" }
                        for hw in hubs.iter().take(MAX_HUBS) {
                            {
                                let id = hw.id.clone();
                                let n = counts.per.get(&hw.id).copied().unwrap_or(0);
                                let on = active_id.as_deref() == Some(hw.id.as_str());
                                rsx! {
                                    button { key: "{hw.id}", class: "qm-item", "data-on": "{on}", onclick: move |_| choose.call(id.clone()),
                                        if on { Icon { i: I::Check, size: 16 } } else { Icon { i: I::MapPin, size: 16 } }
                                        span { class: "ellip", style: "flex: 1", "{hw.label}" }
                                        if n > 0 { span { class: "qm-count", "{n}" } }
                                    }
                                }
                            }
                        }
                    } else {
                        button {
                            class: "qm-go",
                            "data-join": "{procs.vrchat}",
                            disabled: busy.is_some() || !can_go,
                            onclick: move |_| go_home(store),
                            if busy.is_some() {
                                span { class: "spinner" }
                            } else if procs.vrchat {
                                Icon { i: I::Send, size: 16 }
                            } else {
                                Icon { i: I::Play, size: 16 }
                            }
                            span { "{go_label}" }
                        }
                        div { class: "qm-seg", role: "radiogroup", "aria-label": "Launch in",
                            button { role: "radio", "aria-checked": "{!desktop}", "data-on": "{!desktop}", onclick: move |_| set_desktop.call(false), "VR" }
                            button { role: "radio", "aria-checked": "{desktop}", "data-on": "{desktop}", onclick: move |_| set_desktop.call(true),
                                Icon { i: I::Monitor, size: 14 }
                                "Desktop"
                            }
                        }
                        if hub.is_some() {
                            div { class: "qm-label", "In the hub" }
                            if home.is_empty() {
                                div { class: "qm-note",
                                    if global.is_some() { "{here} with VRC Waypoint" } else if user.is_none() { "Log in to see who is here" } else { "Nobody is home yet" }
                                }
                            }
                            for m in home.iter().take(MAX_ROWS) {
                                div { key: "{m.id}", class: "qm-mem", title: "{m.name} · {m.line}",
                                    Avatar { image: m.image.clone(), name: m.name.clone(), size: 24, status: status_class(&m.status, m.presence) }
                                    span { class: "qm-mem-name ellip", "{m.name}" }
                                    if m.is_me { span { class: "you", "you" } }
                                }
                            }
                            if more > 0 {
                                div { class: "qm-note", "+{more} more in the hub" }
                            }
                            if elsewhere > 0 && !home.is_empty() {
                                div { class: "qm-note", "{elsewhere} more in VRChat elsewhere" }
                            }
                        }
                    }
                    div { class: "qm-spacer" }
                    div { class: "qm-sep" }
                    button { class: "qm-item", disabled: !can_go, onclick: move |_| copy.call(()),
                        Icon { i: I::Copy, size: 16 }
                        span { "Copy hub link" }
                    }
                    button { class: "qm-item", onclick: move |_| open.call(()),
                        Icon { i: I::House, size: 16 }
                        span { "Open VRC Waypoint" }
                    }
                    button { class: "qm-item", onclick: move |_| quit.call(()),
                        Icon { i: I::LogOut, size: 16 }
                        span { "Quit" }
                    }
                    if let Some(t) = toast.clone() {
                        div { class: "qm-status", "data-err": "{t.err}", span { class: "ellip", "{t.msg}" } }
                    }
                }
            }
        }
    }
}

/// The popup is its own webview: it needs the picture and font handlers too.
fn use_asset_handler_for_quick() {
    use dioxus::desktop::use_asset_handler;
    use_asset_handler("img", crate::images::handle);
    use_asset_handler("font", |_req, responder| {
        if let Ok(r) = dioxus::desktop::wry::http::Response::builder()
            .header("Content-Type", "font/woff2")
            .header("Cache-Control", "max-age=31536000")
            .body(crate::INTER.to_vec())
        {
            responder.respond(r);
        }
    });
}
