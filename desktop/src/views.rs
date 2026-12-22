//! Screens. Text from data is always rendered as text (never as HTML).
//! Pictures load through `/img/<key>` (see images.rs), never from a remote URL.

use dioxus::desktop::tao::dpi::LogicalSize;
use dioxus::desktop::tao::window::ResizeDirection;
use dioxus::desktop::window;
use dioxus::prelude::*;

use vrcwaypoint::instance::Instance;
use vrcwaypoint::vrcapi::{self, LoginResult, TwoFactor};
use vrcwaypoint::waypoint::GlobalHub;
use vrcwaypoint_shared::rules::clean_per_instance;

use crate::icons::{Icon, I};
use crate::images;
use crate::online::create_invite;
use crate::settings::{Kv, Row, Sec};
use crate::state::*;
use crate::ui::*;
use crate::update_ui::{UpdatePill, UpdateRequired, UpdateToken, UpdateWindow, WhatsNew};
use crate::updater::{self, UpdateState};

// ======================= window chrome =======================

/// Mouse down on a header: drag the window.
pub(crate) fn drag_window(e: MouseEvent) {
    if e.trigger_button() == Some(dioxus::html::input_data::MouseButton::Primary) {
        dioxus::desktop::window().drag();
    }
}

/// Empty layer behind a header that moves the window.
#[component]
pub(crate) fn DragFill() -> Element {
    rsx! {
        div { class: "drag-fill", onmousedown: drag_window }
    }
}

/// True while the window glides to a new size; the layout follows it without its own transitions.
static RESIZING: GlobalSignal<bool> = Signal::global(|| false);

/// Glide the window to a new size over about 380 ms (ease in-out, driven by the clock, so a
/// slow frame never makes it stutter or run long). `animate` off (Settings, or Windows reduced
/// motion) jumps straight there.
async fn resize_to(w: f64, h: f64, animate: bool) {
    let win = dioxus::desktop::window();
    let scale = win.scale_factor();
    let size = win.inner_size();
    let (w0, h0) = (
        f64::from(size.width) / scale,
        f64::from(size.height) / scale,
    );
    if animate {
        *RESIZING.write() = true;
        const MS: f64 = 380.0;
        let start = std::time::Instant::now();
        loop {
            let t = (start.elapsed().as_secs_f64() * 1000.0 / MS).min(1.0);
            if t >= 1.0 {
                break;
            }
            // cubic ease in-out
            let e = if t < 0.5 {
                4.0 * t * t * t
            } else {
                1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
            };
            win.set_inner_size(LogicalSize::new(w0 + (w - w0) * e, h0 + (h - h0) * e));
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }
    win.set_inner_size(LogicalSize::new(w, h));
    if animate {
        // let the layout settle before the normal transitions come back
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        *RESIZING.write() = false;
    }
}

#[component]
fn WindowControls() -> Element {
    let store = use_context::<AppStore>();
    // "Maximize" grows to the largest window we design for; pressing it again
    // shrinks to the smallest. Past the halfway width counts as large.
    let large = (store.width)() > (WIN_MIN.0 + WIN_MAX.0) / 2.0;
    let mut busy = use_signal(|| false);
    rsx! {
        div { class: "winctl",
            button {
                class: "wc",
                "aria-label": "Minimize",
                "data-tip": "Minimize",
                "data-tip-pos": "below",
                onclick: move |_| dioxus::desktop::window().set_minimized(true),
                Icon { i: I::Minus, size: 15 }
            }
            button {
                class: "wc",
                "aria-label": if large { "Smaller window" } else { "Larger window" },
                "data-tip": if large { "Smaller window" } else { "Larger window" },
                "data-tip-pos": "below",
                onclick: move |_| {
                    if busy() {
                        return;
                    }
                    let (w, h) = if large { WIN_MIN } else { WIN_MAX };
                    let animate = crate::ui::motion(store.cfg.peek().ui.animations);
                    spawn(async move {
                        busy.set(true);
                        resize_to(w, h, animate).await;
                        busy.set(false);
                    });
                },
                Icon { i: if large { I::Restore } else { I::Maximize }, size: 14 }
            }
            button {
                class: "wc close",
                "aria-label": "Close to tray",
                "data-tip": "Close to tray",
                "data-tip-pos": "below-left",
                onclick: move |_| dioxus::desktop::window().set_visible(false),
                Icon { i: I::X, size: 15 }
            }
        }
    }
}

/// Edges and corners for resizing the frameless window.
#[component]
fn ResizeHandles() -> Element {
    let edges: [(&'static str, ResizeDirection); 8] = [
        ("n", ResizeDirection::North),
        ("s", ResizeDirection::South),
        ("e", ResizeDirection::East),
        ("w", ResizeDirection::West),
        ("ne", ResizeDirection::NorthEast),
        ("nw", ResizeDirection::NorthWest),
        ("se", ResizeDirection::SouthEast),
        ("sw", ResizeDirection::SouthWest),
    ];
    rsx! {
        for (c, d) in edges {
            div {
                key: "{c}",
                class: "rz rz-{c}",
                onmousedown: move |_| {
                    let _ = dioxus::desktop::window().drag_resize_window(d);
                },
            }
        }
    }
}

/// Page header: title, subtitle, actions; drags the window.
#[component]
fn TopBar(
    title: String,
    #[props(default)] sub: String,
    #[props(default)] children: Element,
) -> Element {
    rsx! {
        header { class: "topbar",
            DragFill {}
            div { class: "tb-text",
                h1 { "{title}" }
                if !sub.is_empty() {
                    div { class: "sub", "{sub}" }
                }
            }
            div { class: "actions", {children} }
        }
    }
}

/// A number that counts up from 0 when it appears and eases to each new
/// value (about half a second, ~60 fps, cancelled when the value changes again).
#[component]
pub fn Num(value: u32) -> Element {
    let store = use_context::<AppStore>();
    let mut shown = use_signal(|| 0u32);
    let mut run = use_signal(|| 0u64);
    use_effect(use_reactive!(|value| {
        let id = *run.peek() + 1;
        run.set(id);
        let from = *shown.peek();
        if from == value || !crate::ui::motion(store.cfg.peek().ui.animations) {
            shown.set(value);
            return;
        }
        spawn(async move {
            const FRAMES: u32 = 32;
            for i in 1..=FRAMES {
                tokio::time::sleep(std::time::Duration::from_millis(16)).await;
                if *run.peek() != id {
                    return;
                }
                let t = f64::from(i) / f64::from(FRAMES);
                let eased = 1.0 - (1.0 - t).powi(3);
                let v = f64::from(from) + (f64::from(value) - f64::from(from)) * eased;
                shown.set(v.round().max(0.0) as u32);
            }
        });
    }));
    rsx! {
        span { class: "num", "{shown}" }
    }
}

/// Show a check on a button for a moment (instant feedback for copy and similar actions).
fn flash(mut flag: Signal<bool>) {
    flag.set(true);
    spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(1600)).await;
        flag.set(false);
    });
}

/// Grey shimmering placeholder while something loads.
#[component]
fn Skel(#[props(default = "100%")] w: &'static str, #[props(default = 12)] h: u32) -> Element {
    rsx! {
        span { class: "skel", style: "width: {w}; height: {h}px" }
    }
}

/// The world picture behind the Home hero. While the world is unknown or the
/// picture is still coming in, a quiet shimmer fills the card; the picture then
/// fades in over it. Pictures are cached on disk and in memory, so on a second
/// visit it is there at once.
#[component]
fn HeroImage(image: Option<String>, pending: bool) -> Element {
    // the key that has finished loading (or failed), and whether it worked
    let mut done = use_signal(|| (String::new(), false));
    let finished = image.as_ref().is_some_and(|k| done.read().0 == *k);
    let ready = finished && done.read().1;
    let waiting = pending || (image.is_some() && !finished);
    rsx! {
        div { class: "hero-skel", "data-done": "{!waiting}", "aria-hidden": "true" }
        // one-item keyed loop: a new picture gets a fresh element and a fresh fade
        for k in image.clone() {
            img {
                key: "{k}",
                class: "hero-img",
                "data-ready": "{ready}",
                src: "/img/{k}",
                alt: "",
                draggable: "false",
                decoding: "async",
                onload: {
                    let k = k.clone();
                    move |_| done.set((k.clone(), true))
                },
                onerror: {
                    let k = k.clone();
                    move |_| done.set((k.clone(), false))
                },
            }
        }
    }
}

// ======================= shell =======================

/// Smallest and largest window size in logical pixels (same limits as the window builder).
pub const WIN_MIN: (f64, f64) = (760.0, 520.0);
pub const WIN_MAX: (f64, f64) = (1360.0, 820.0);

/// Below this window width the member list shows pictures only.
const MEMBERS_FULL_WIDTH: f64 = 1120.0;

#[component]
pub fn Shell() -> Element {
    let store = use_context::<AppStore>();
    let page = (store.page)();
    let width = (store.width)();
    let ui = store.cfg.read().ui.clone();
    crate::ui::watch_reduced_motion();
    // a page enters from the side its sidebar entry is on
    let page_dir = crate::ui::use_direction(match page {
        Page::Home => 0,
        Page::Hubs => 1,
        Page::Settings => 2,
    });
    // Remember the page Settings was opened from, for its Back button.
    use_effect(move || {
        let p = (store.page)();
        if p != Page::Settings {
            store.back_page.clone().set(p);
        }
    });
    let mem_rail = !(store.members_open)() || width < MEMBERS_FULL_WIDTH;
    // the toast sits over the content column only (not the nav or member lists)
    let (toast_l, toast_r) = if store.user.read().is_some() {
        (
            if width < 900.0 { 64 } else { 224 },
            if mem_rail { 88 } else { 256 },
        )
    } else {
        (0, 0)
    };
    // too old to be used: nothing but the update screen is there
    let locked = updater::locked(store);
    let gated = store.user.read().is_none()
        || !(store.booted)()
        || crate::online::discord_needed(store)
        || crate::onboarding::needed(store);
    // false on a Windows version that can't blur behind a window
    let mut frosted = use_signal(|| false);
    let want_glass = ui.glass;
    use_effect(use_reactive!(|want_glass| {
        let ok = crate::glass::set(&window(), want_glass);
        frosted.set(ok && want_glass);
    }));
    // When a dialog or the palette closes, its focused element goes away; take focus back
    // so keyboard shortcuts keep working.
    let mut root = use_signal(|| None::<std::rc::Rc<MountedData>>);
    let any_open = store.dialog_open() || (store.palette)();
    use_effect(use_reactive!(|any_open| {
        if !any_open {
            if let Some(r) = root.peek().clone() {
                spawn(async move {
                    let _ = r.set_focus(true).await;
                });
            }
        }
    }));
    rsx! {
        div {
            class: "window",
            "data-anim": "{crate::ui::motion(ui.animations)}",
            "data-theme": "{vrcwaypoint::config::theme_or_default(&ui.theme)}",
            "data-see": "{ui.opacity_pct() < 100}",
            "data-glass": "{frosted}",
            style: "--op: {ui.opacity_pct()}%",
            // focusable so Ctrl+K reaches it from anywhere in the window
            tabindex: "-1",
            onmounted: move |e| { root.set(Some(e.data())); async move { let _ = e.set_focus(true).await; } },
            onkeydown: move |e: KeyboardEvent| {
                if e.modifiers().ctrl() && matches!(e.key(), Key::Character(ref c) if c.eq_ignore_ascii_case("k")) {
                    e.prevent_default();
                    let ready = store.user.peek().is_some()
                        && *store.booted.peek()
                        && !updater::locked(store);
                    if ready && !store.dialog_open() {
                        let open = *store.palette.peek();
                        store.palette.clone().set(!open);
                    }
                }
            },
            if locked {
                UpdateRequired {}
            } else {
            if store.user.read().is_some() {
            div { class: "app", "data-settings": "{page == Page::Settings}", "data-mem": if mem_rail { "rail" } else { "full" }, "data-nav": if width < 900.0 { "rail" } else { "full" },
                NavSidebar {}
                main { class: "content",
                    // One wrapper per page, so a page switch mounts a fresh element and the
                    // enter animation plays again.
                    // A keyed one-item list: a lone element would be reused between pages.
                    for p in std::iter::once(page) {
                        div { key: "{p:?}", class: "page-anim", style: "--dir: {page_dir}",
                            match p {
                                Page::Home => rsx! { HomePage {} },
                                Page::Hubs => rsx! { CrewsPage {} },
                                Page::Settings => rsx! { SettingsPage {} },
                            }
                        }
                    }
                }
                MembersPanel {}
            }
            }
            if store.user.read().is_none() || !(store.booted)() {
                LoginGate {}
            }
            if store.user.read().is_some() && crate::online::discord_needed(store) {
                crate::online::DiscordGate {}
            }
            if crate::onboarding::needed(store) {
                crate::onboarding::Onboarding {}
            }
            UpdateWindow {}
            // no navigation on the full-page screens, so the update button floats there
            if gated { div { class: "upd-float", UpdatePill {} } }
            if !gated { WhatsNew {} }
            if let Some(ed) = (store.editor)() {
                EditorDialog { key: "{editor_key(&ed)}", editor: ed }
            }
            if (store.confirm_delete)().is_some() {
                DeleteDialog {}
            }
            if let Some(id) = (store.confirm_delete_global)() {
                DeleteGlobalDialog { id }
            }
            if (store.confirm_kick)().is_some() {
                KickDialog {}
            }
            if let (Some(ask), false) = ((store.steam_ask)(), gated) {
                SteamAskDialog { key: "{ask:?}", ask }
            }
            if let Some(ask) = (store.crash)() {
                CrashDialog { key: "{ask.location}", ask }
            }
            if (store.params_open)() {
                ParamsDialog {}
            }
            if let Some(crew) = (store.invite)() {
                InviteDialog { key: "{crew}", crew }
            }
            if (store.palette)() && store.user.read().is_some() && (store.booted)() {
                crate::palette::Palette {}
            }
            }
            WindowControls {}
            ResizeHandles {}
            // Keyed one-item lists: a new key mounts a new element, so the enter
            // animation replays (a key on a lone element is not enough).
            for t in (store.toast)() {
                div {
                    key: "{t.id}",
                    class: "toast",
                    role: if t.err { "alert" } else { "status" },
                    "data-err": "{t.err}",
                    "data-leaving": "{t.leaving}",
                    style: "--dur: {t.ms}ms; --tl: {toast_l}px; --tr: {toast_r}px",
                    onmouseenter: move |_| store.toast_hold.clone().set(true),
                    onmouseleave: move |_| store.toast_hold.clone().set(false),
                    span { class: "toast-ico", Icon { i: if t.err { I::Info } else { I::Check }, size: 16 } }
                    div { class: "toast-text",
                        span { class: "toast-msg", "{t.msg}" }
                        if let Some(h) = t.hint.clone() {
                            span { class: "toast-hint", "{h}" }
                        }
                    }
                    if let Some(a) = t.action.clone() {
                        button {
                            class: "toast-act",
                            onclick: {
                                let a = a.clone();
                                move |_| store.run_toast_action(a.clone())
                            },
                            "{a.label()}"
                        }
                    }
                    button {
                        class: "toast-x",
                        "aria-label": "Dismiss",
                        onclick: move |_| store.close_toast(t.id),
                        Icon { i: I::X, size: 14 }
                    }
                    span { class: "toast-bar" }
                }
            }
        }
    }
}

fn editor_key(e: &Editor) -> String {
    match e {
        Editor::New => "new".into(),
        Editor::Import => "import".into(),
        Editor::Edit(id) => format!("edit-{id}"),
        Editor::EditGlobal(id) => format!("global-{id}"),
    }
}

// ======================= avatar =======================

/// Bumped by "Refresh pictures" so every picture on screen is requested again.
pub static PIC_EPOCH: GlobalSignal<u32> = Signal::global(|| 0);

/// Round picture with initials underneath (shown until / unless the picture loads)
/// and an optional status dot.
#[component]
pub fn Avatar(
    image: Option<String>,
    name: String,
    #[props(default = 32)] size: u32,
    #[props(default)] status: &'static str,
) -> Element {
    let mut failed = use_signal(|| None::<String>);
    let show = image.clone().filter(|k| failed.read().as_ref() != Some(k));
    rsx! {
        div { class: "av", style: "--s: {size}px",
            span { class: "av-init", "{initials(&name)}" }
            if let Some(k) = show {
                img {
                    src: "/img/{k}?r={PIC_EPOCH}",
                    alt: "",
                    draggable: "false",
                    onerror: move |_| failed.set(Some(k.clone())),
                }
            }
            if !status.is_empty() {
                span { class: "av-dot {status}" }
            }
        }
    }
}

// ======================= nav sidebar =======================

#[component]
fn NavSidebar() -> Element {
    let mut store = use_context::<AppStore>();
    let user = store.user.read().clone();
    let n_crews = store.cfg.read().homeworlds.len();
    let vrchat = store.procs.read().vrchat;

    rsx! {
        aside { class: "nav-side",
            div { class: "brand",
                DragFill {}
                div { class: "brand-logo", Icon { i: I::Logo, size: 24 } }
                div { class: "brand-text",
                    div { class: "brand-name", span { class: "brand-vrc", "VRC" } "Waypoint" }
                }
            }
            nav { class: "nav", "aria-label": "Main",
                // one indicator that slides between items
                {
                    let idx = match (store.page)() { Page::Home => Some(0), Page::Hubs => Some(1), Page::Settings => None };
                    let y = idx.unwrap_or(0) * 44;
                    let o = u8::from(idx.is_some());
                    rsx! {
                        span { class: "nav-ind", style: "transform: translateY({y}px); opacity: {o}" }
                    }
                }
                NavItem { page: Page::Home, icon: I::House, label: "Home" }
                NavItem { page: Page::Hubs, icon: I::Users, label: "Hubs", count: n_crews as u32 }
            }
            div { class: "spacer" }
            UpdatePill {}
            button {
                class: "nav-search",
                "aria-label": "Open the command palette",
                onclick: move |_| store.palette.set(true),
                Icon { i: I::Search, size: 15 }
                span { class: "ns-text", "Search" }
                span { class: "kbd ns-kbd", "Ctrl K" }
            }
            div { class: "account",
                match &user {
                    Some(u) => {
                        let p = if vrchat { Presence::InGame } else { Presence::Offline };
                        let line = if !u.status_description.is_empty() {
                            u.status_description.clone()
                        } else if vrchat {
                            "In VRChat".into()
                        } else {
                            "VRChat closed".into()
                        };
                        rsx! {
                            button {
                                class: "account-btn",
                                "data-tip": "Your VRChat account",
                                "data-tip-pos": "above",
                                onclick: move |_| { store.settings_tab.set(SettingsTab::Account); store.page.set(Page::Settings); },
                                Avatar { image: u.picture(), name: u.display_name.clone(), size: 32, status: status_class(&u.status, p) }
                                div { class: "account-text",
                                    div { class: "account-name", "{u.display_name}" }
                                    div { class: "account-sub", "{line}" }
                                }
                            }
                        }
                    }
                    None => rsx! {
                        button { class: "account-btn", onclick: move |_| store.login_open.set(true),
                            div { class: "av", style: "--s: 32px", span { class: "av-init", Icon { i: I::CircleUser, size: 18 } } }
                            div { class: "account-text",
                                div { class: "account-name", "Not logged in" }
                                div { class: "account-sub accent", "Log in to VRChat" }
                            }
                        }
                    },
                }
                {
                    let st = store.status.read().clone();
                    rsx! {
                        button {
                            class: "status-btn",
                            "data-tone": "{st.tone().attr()}",
                            "data-tip": "{st.tip()}",
                            "data-tip-pos": "above",
                            "aria-label": "Server status",
                            onclick: move |_| { store.settings_tab.set(SettingsTab::About); store.page.set(Page::Settings); },
                            span { class: "status-dot" }
                        }
                    }
                }
                button {
                    class: "icon-btn spin-hover",
                    "data-active": "{(store.page)() == Page::Settings}",
                    "aria-label": "Settings",
                    "data-tip": "Settings",
                    "data-tip-pos": "above-left",
                    onclick: move |_| store.page.set(Page::Settings),
                    Icon { i: I::Settings, size: 18 }
                }
            }
        }
    }
}

#[component]
fn NavItem(page: Page, icon: I, label: &'static str, #[props(default)] count: u32) -> Element {
    let mut store = use_context::<AppStore>();
    let active = (store.page)() == page;
    rsx! {
        button {
            class: "nav-item",
            "data-tip": "{label}",
            "data-tip-pos": "right",
            "data-active": "{active}",
            "aria-current": if active { "page" } else { "false" },
            onclick: move |_| store.page.set(page),
            Icon { i: icon, size: 18 }
            span { class: "nav-label", "{label}" }
            if count > 0 {
                span { class: "count", Num { value: count } }
            }
        }
    }
}

// ======================= members panel =======================

/// Centered icon + one line of text for empty places.
#[component]
fn EmptyState(icon: I, text: String, #[props(default)] children: Element) -> Element {
    rsx! {
        div { class: "empty-state",
            span { class: "empty-ico", Icon { i: icon, size: 20 } }
            p { "{text}" }
            {children}
        }
    }
}

#[component]
fn MembersPanel() -> Element {
    let mut store = use_context::<AppStore>();
    let global = (store.global)() && (store.page)() == Page::Home;
    let active = if global { None } else { store.viewed() };
    let user = store.user.read().clone();
    let people = store.people.read().clone();
    let vrchat = store.procs.read().vrchat;
    let open = (store.members_open)();

    let members = active
        .as_ref()
        .map(|(hw, _)| crew_members(hw, &people, user.as_ref(), vrchat))
        .unwrap_or_default();
    let home: Vec<&MemberView> = members
        .iter()
        .filter(|m| m.presence == Presence::Home)
        .collect();
    let in_game: Vec<&MemberView> = members
        .iter()
        .filter(|m| m.presence == Presence::InGame)
        .collect();
    let offline: Vec<&MemberView> = members
        .iter()
        .filter(|m| m.presence == Presence::Offline)
        .collect();
    let members_all = members.len();
    let crew_id = active.as_ref().map(|(hw, _)| hw.id.clone());
    let crew_id2 = crew_id.clone();

    rsx! {
        aside { class: "members", "aria-label": "Hub members",
            header { class: "mem-head",
                DragFill {}
                div { class: "mem-title",
                    div { class: "eyebrow", "Members" }
                    div { class: "mem-name ellip",
                        match &active {
                            Some((hw, _)) => rsx! { "{hw.label}" },
                            None if global => rsx! { { store.shown_global().map_or("Global Hub".to_string(), |g| g.name) } },
                            None => rsx! { "No hub" },
                        }
                    }
                }
                if (store.width)() >= MEMBERS_FULL_WIDTH {
                button {
                    class: "icon-btn mem-toggle",
                    "aria-label": "Toggle member list",
                    "data-tip": if open { "Collapse" } else { "Expand" },
                    "data-tip-pos": "below-left",
                    onclick: move |_| store.members_open.set(!open),
                    Icon { i: I::PanelLeft, size: 16 }
                }
                }
            }
            if active.is_some() {
                div { class: "mem-summary",
                    span { class: "pill pill-home", Num { value: home.len() as u32 } " in the hub" }
                    span { class: "pill", Num { value: (home.len() + in_game.len()) as u32 } " in VRChat" }
                }
            }
            div { class: "mem-list",
                if global {
                    EmptyState { icon: I::Globe, text: "Global hubs are open to everyone, so they show how many people are there, not who." }
                } else if active.is_none() {
                    EmptyState { icon: I::Users, text: "Pick or create a hub to see who's in it." }
                } else if user.is_some() && !people.known {
                    div { class: "mem-section",
                        for i in 0..5 {
                            div { key: "{i}", class: "mem-row",
                                span { class: "skel round", style: "width: 32px; height: 32px" }
                                div { class: "mem-text skel-lines",
                                    Skel { w: "70%", h: 11 }
                                    Skel { w: "45%", h: 9 }
                                }
                            }
                        }
                    }
                } else {
                    if user.is_none() {
                        p { class: "mem-empty",
                            "Log in to VRChat to see who's in the game."
                            button { class: "link-btn", onclick: move |_| store.login_open.set(true), "Log in" }
                        }
                    }
                    if user.is_some() && members_all <= 1 {
                        EmptyState { icon: I::UserPlus, text: "It's just you so far. Invite a friend and they will show up here.".to_string() }
                    }
                    MemberSection { title: "In the hub", members: home.into_iter().cloned().collect::<Vec<_>>(), crew: crew_id.clone().unwrap_or_default() }
                    MemberSection { title: "In VRChat", members: in_game.into_iter().cloned().collect::<Vec<_>>(), crew: crew_id.clone().unwrap_or_default() }
                    MemberSection { title: "Offline", members: offline.into_iter().cloned().collect::<Vec<_>>(), crew: crew_id.clone().unwrap_or_default() }
                }
            }
            if let Some(id) = crew_id2 {
                div { class: "mem-foot",
                    button {
                        class: "add-member",
                        "data-tip": "Invite with a link or code",
                        "data-tip-pos": "above",
                        onclick: move |_| store.invite.set(Some(id.clone())),
                        Icon { i: I::UserPlus, size: 16 }
                        span { "Invite" }
                    }
                }
            }
        }
    }
}

#[component]
fn MemberSection(title: &'static str, members: Vec<MemberView>, crew: String) -> Element {
    if members.is_empty() {
        return rsx! {};
    }
    rsx! {
        div { class: "mem-section",
            div { class: "mem-sec-title", "{title} · {members.len()}" }
            for m in members {
                MemberRow { key: "{m.id}", m, crew: crew.clone() }
            }
        }
    }
}

#[component]
fn MemberRow(m: MemberView, crew: String) -> Element {
    let store = use_context::<AppStore>();
    let id = m.id.clone();
    // local hubs: you own the list; shared hubs: owner or admin only
    let can_remove = store
        .cfg
        .read()
        .homeworlds
        .iter()
        .find(|h| h.id == crew)
        .is_none_or(|h| h.remote.as_ref().is_none_or(|r| r.role.can_edit()));
    // Each app tells the server which VRChat account it belongs to; nobody checks that.
    let shared = store
        .cfg
        .read()
        .homeworlds
        .iter()
        .any(|h| h.id == crew && h.remote.is_some());
    let tip = if shared && !m.is_me {
        format!(
            "{} · {}\nThe name comes from their app and is not checked with VRChat.",
            m.name, m.line
        )
    } else {
        format!("{} · {}", m.name, m.line)
    };
    rsx! {
        div { class: "mem-row", "data-presence": "{m.presence:?}", title: "{tip}",
            Avatar { image: m.image.clone(), name: m.name.clone(), size: 32, status: status_class(&m.status, m.presence) }
            div { class: "mem-text",
                div { class: "mem-row-name",
                    span { class: "ellip", "{m.name}" }
                    if m.is_owner {
                        span { class: "crown", title: "Instance owner", Icon { i: I::Crown, size: 12 } }
                    }
                    if m.is_me {
                        span { class: "you", "you" }
                    }
                }
                div { class: "mem-line ellip", "{m.line}" }
            }
            div { class: "mem-acts",
                if !m.is_me {
                    button {
                        class: "icon-btn mem-act",
                        "aria-label": "View profile",
                        title: "View profile on vrchat.com",
                        onclick: {
                            let id = id.clone();
                            move |_| open_profile(&id)
                        },
                        Icon { i: I::ExternalLink, size: 14 }
                    }
                }
                button {
                    class: "icon-btn mem-act",
                    "aria-label": "Copy name",
                    title: "Copy name",
                    onclick: {
                        let name = m.name.clone();
                        move |_| match copy_text(&name) {
                            Ok(()) => store.toast("Name copied.", false),
                            Err(e) => store.toast(e, true),
                        }
                    },
                    Icon { i: I::Copy, size: 14 }
                }
                if can_remove && m.listed && !m.is_me {
                    button {
                        class: "icon-btn mem-act danger",
                        "aria-label": "Remove from hub",
                        title: "Remove from hub",
                        onclick: {
                            let ask = KickAsk { crew: crew.clone(), id: id.clone(), name: m.name.clone() };
                            move |_| store.confirm_kick.clone().set(Some(ask.clone()))
                        },
                        Icon { i: I::X, size: 14 }
                    }
                }
            }
        }
    }
}

/// Invites: both people need the app, so hubs are joined with an invite link
/// or code from the Waypoint server.
#[component]
fn InviteDialog(crew: String) -> Element {
    let mut store = use_context::<AppStore>();
    let hw = store
        .cfg
        .read()
        .homeworlds
        .iter()
        .find(|h| h.id == crew)
        .cloned();
    let label = hw.as_ref().map(|h| h.label.clone()).unwrap_or_default();
    let link = hw
        .as_ref()
        .and_then(|h| Instance::parse_location(&h.location).ok())
        .map(|i| i.launch_url());
    // "Copied" shows on the button for a moment instead of a toast (toasts sit over this dialog)
    let mut copied = use_signal(|| false);
    rsx! {
        Dialog {
            class: "invite",
            title: "Invite to {label}",
            description: "Friends join a hub with an invite link or code. Both of you need VRC Waypoint, so the app can keep everyone's hub in sync.",
            onclose: move |_| store.invite.set(None),
            crate::online::InviteOnline { crew: crew.clone() }
            if let Some(l) = link {
                section { class: "inv-card plain", style: "--i: 1",
                    div { class: "inv-head",
                        span { class: "inv-label", "Home link" }
                    }
                    p { class: "inv-desc", "The VRChat link of the hub's instance. Friends can paste it under Join a hub, but an invite keeps their hub in sync." }
                    div { class: "inv-link",
                        Icon { i: I::Link, size: 16 }
                        span { class: "inv-url mono ellip", "{l}" }
                        button {
                            class: "inv-copy",
                            r#type: "button",
                            "data-copied": "{copied()}",
                            onclick: {
                                let l = l.clone();
                                move |_| match copy_text(&l) {
                                    Ok(()) => {
                                        copied.set(true);
                                        spawn(async move {
                                            tokio::time::sleep(std::time::Duration::from_millis(1800)).await;
                                            copied.set(false);
                                        });
                                    }
                                    Err(e) => store.toast(e, true),
                                }
                            },
                            // one-item keyed loops replay the small icon swap each time
                            for c in [copied()] {
                                span { key: "{c}", class: "inv-ico",
                                    Icon { i: if c { I::Check } else { I::Copy }, size: 16 }
                                }
                            }
                            span { class: "inv-copy-text", if copied() { "Copied" } else { "Copy link" } }
                        }
                    }
                }
            }
            div { class: "btns end inv-foot", style: "--i: 2",
                Button { onclick: move |_| dismiss(move || store.invite.set(None)), "Done" }
            }
        }
    }
}

// ======================= home =======================

/// One-click switcher: Global Hub, then your hubs.
#[component]
fn HubSwitcher() -> Element {
    let mut store = use_context::<AppStore>();
    let global = (store.global)();
    let hubs = store.cfg.read().homeworlds.clone();
    let active = store.cfg.read().active.clone();
    let viewed = store.viewed().map(|(h, _)| h.id);
    let counts = store.counts.read().clone();
    let worlds = store.worlds.read().clone();
    let globals = store.wp.read().globals.clone();
    // with none (yet), one entry still says that there is such a thing
    let tabs: Vec<Option<GlobalHub>> = if globals.is_empty() {
        vec![store.shown_global()]
    } else {
        globals.iter().cloned().map(Some).collect()
    };
    let several = globals.len() > 1;
    let shown = store.shown_global().map(|g| g.id);
    let main = store.cfg.read().global_main.clone();
    let global_main = main.is_some();
    rsx! {
        div { class: "switcher", role: "tablist", "aria-label": "Switch hub",
            for gh in tabs {
                {
                    let id = gh.as_ref().map(|g| g.id.clone());
                    let on = global && shown == id;
                    let is_main = main.as_ref().is_some_and(|m| m.id.is_none() || m.id == id);
                    let name = match &gh {
                        Some(g) if several => g.name.clone(),
                        _ => "Global Hub".to_string(),
                    };
                    let img = gh
                        .as_ref()
                        .and_then(|g| Instance::parse_location(&g.location).ok())
                        .and_then(|i| worlds.get(i.world.as_str()).and_then(|w| w.image.clone()));
                    let n = gh.as_ref().map_or(0, |g| match &g.place {
                        Some(p) => p.here,
                        None => counts.per.get(&global_key(&g.id)).copied().unwrap_or(0),
                    });
                    let soon = gh.is_none() && store.wp.read().link == crate::online::Link::Online;
                    rsx! {
                        button {
                            key: "{id.clone().unwrap_or_default()}",
                            class: "sw-item global",
                            role: "tab",
                            "aria-selected": "{on}",
                            "data-active": "{on}",
                            "data-home": "{is_main}",
                            title: "{name}",
                            onclick: move |_| {
                                store.global_id.set(id.clone());
                                store.global.set(true);
                            },
                            span { class: "sw-ico",
                                if let Some(k) = img.map(|k| crate::images::thumb(&k)) {
                                    img { src: "/img/{k}", alt: "", draggable: "false", decoding: "async" }
                                } else {
                                    Icon { i: I::Globe, size: 15 }
                                }
                            }
                            span { class: "sw-name ellip", "{name}" }
                            if soon {
                                // the server answered and has no global hub yet
                                span { class: "tag soon", "Soon" }
                            } else if n > 0 {
                                span { class: "sw-live", span { class: "dot on" } Num { value: n } }
                            }
                        }
                    }
                }
            }
            span { class: "sw-sep" }
            for hw in hubs {
                {
                    let selected = !global && viewed.as_deref() == Some(hw.id.as_str());
                    let is_home = !global_main && active.as_deref() == Some(hw.id.as_str());
                    let n = counts.per.get(&hw.id).copied().unwrap_or(0);
                    let img = Instance::parse_location(&hw.location)
                        .ok()
                        .and_then(|i| worlds.get(i.world.as_str()).and_then(|w| w.image.clone()));
                    let id = hw.id.clone();
                    rsx! {
                        button {
                            key: "{hw.id}",
                            class: "sw-item",
                            role: "tab",
                            "aria-selected": "{selected}",
                            "data-active": "{selected}",
                            "data-home": "{is_home}",
                            title: "{hw.label}",
                            onclick: move |_| {
                                store.global.set(false);
                                store.view.set(Some(id.clone()));
                            },
                            span { class: "sw-ico",
                                if let Some(k) = img.map(|k| crate::images::thumb(&k)) {
                                    img { src: "/img/{k}", alt: "", draggable: "false", decoding: "async" }
                                } else {
                                    Icon { i: I::MapPin, size: 14 }
                                }
                            }
                            span { class: "sw-name ellip", "{hw.label}" }
                            if n > 0 {
                                span { class: "sw-live", span { class: "dot on" } Num { value: n } }
                            }
                        }
                    }
                }
            }
            button { class: "sw-item add", "aria-label": "New hub", title: "New hub", onclick: move |_| store.editor.set(Some(Editor::New)),
                Icon { i: I::Plus, size: 15 }
            }
        }
    }
}

#[component]
fn HomePage() -> Element {
    let mut store = use_context::<AppStore>();
    let copied = use_signal(|| false);
    let mut inviting = use_signal(|| false);
    let global = (store.global)();
    let active = store.viewed();
    let is_home = active.as_ref().is_some_and(|(h, _)| {
        let c = store.cfg.read();
        c.global_main.is_none() && c.active.as_deref() == Some(h.id.as_str())
    });
    let procs = (store.procs)();
    let busy = (store.busy)();
    let counts = store.counts.read().clone();
    let desktop = store.cfg.read().boot.desktop;
    let user = store.user.read().clone();
    let people = store.people.read().clone();
    let worlds = store.worlds.read().clone();
    let gh = store.shown_global();
    let global_main = store.cfg.read().global_main.as_ref().is_some_and(|m| {
        gh.as_ref()
            .is_some_and(|g| m.id.is_none() || m.id.as_ref() == Some(&g.id))
    });
    let developer = store.wp.read().developer;
    let ghi = gh
        .as_ref()
        .and_then(|g| Instance::parse_location(&g.location).ok());

    let status = if procs.vrchat {
        if user.is_some() {
            "VRChat is open. Join now sends you an invite"
        } else {
            "VRChat is open. Log in to use Join now"
        }
    } else if procs.steam {
        "Launch starts VRChat straight into the hub"
    } else {
        "Steam is closed. Launch starts it first"
    };

    rsx! {
        header { class: "topbar home-top",
            DragFill {}
            HubSwitcher {}
        }
        div { class: "home",
            crate::online::AnnouncementBanners {}
            if global {
                section { class: "hero global-hero",
                    HeroImage { image: ghi.as_ref().and_then(|i| worlds.get(i.world.as_str())).and_then(|w| w.image.clone()), pending: gh.is_some() && user.is_some() && ghi.as_ref().is_none_or(|i| !worlds.contains_key(i.world.as_str())) }
                    div { class: "hero-shade" }
                    div { class: "hero-body",
                        div { class: "eyebrow", "Global Hub" }
                        match &gh {
                            Some(g) => rsx! {
                                h2 { class: "hub-name", "{g.name}" }
                                p { class: "hero-world", "Open to everyone using VRC Waypoint. Launch puts you together with everyone else here. When an instance is full, the next one opens." }
                                div { class: "chips",
                                    if let Some(i) = ghi.clone() {
                                        span { class: "chip", Icon { i: I::Shield, size: 13 } "{access_label(&i.access)}" }
                                        span { class: "chip", Icon { i: I::Compass, size: 13 } "{region_label(i.region)}" }
                                    }
                                    if let Some(p) = &g.place {
                                        span { class: "chip", Icon { i: I::Users, size: 13 } Num { value: p.here } " here now" }
                                        if p.instances > 1 {
                                            span { class: "chip", Icon { i: I::Hash, size: 13 } Num { value: p.instances } " instances" }
                                        }
                                    } else {
                                        span { class: "chip", Icon { i: I::Signal, size: 13 } Num { value: g.online } " online in Waypoint" }
                                    }
                                }
                            },
                            None => rsx! {
                                h2 { class: "hub-name", "Everyone, one place" }
                                p { class: "hero-world", "There is no Global Hub yet, or the Waypoint server cannot be reached. It shows up here as soon as there is one." }
                            },
                        }
                    }
                    div { class: "hero-foot",
                        div {}
                        div { class: "go-wrap",
                            if let (Some(g), true) = (gh.clone(), developer) {
                                button {
                                    class: "glass-btn",
                                    "aria-label": "Delete global hub",
                                    "data-tip": "Delete for everyone",
                                    "data-tip-pos": "above",
                                    onclick: {
                                        let id = g.id.clone();
                                        move |_| store.confirm_delete_global.set(Some(id.clone()))
                                    },
                                    Icon { i: I::Trash, size: 16 }
                                }
                                button {
                                    class: "glass-btn",
                                    "aria-label": "Edit global hub",
                                    "data-tip": "Edit for everyone",
                                    "data-tip-pos": "above",
                                    onclick: move |_| store.editor.set(Some(Editor::EditGlobal(g.id.clone()))),
                                    Icon { i: I::Pencil, size: 16 }
                                }
                            }
                            if let (Some(g), false) = (gh.clone(), global_main) {
                                button {
                                    class: "go switch",
                                    onclick: move |_| {
                                        let main = vrcwaypoint::config::GlobalMain {
                                            id: Some(g.id.clone()).filter(|i| !i.is_empty()),
                                            label: g.name.clone(),
                                            location: g.location.clone(),
                                            number: g.number(),
                                        };
                                        let mut view = store.view;
                                        view.set(None);
                                        if let Err(e) = store.update_cfg(|c| {
                                            c.global_main = Some(main);
                                            Ok(())
                                        }) {
                                            store.toast(e, true);
                                        }
                                    },
                                    Icon { i: I::Check, size: 18 }
                                    span { "Switch" }
                                }
                            } else if gh.is_some() {
                                button {
                                    class: "go",
                                    "data-join": "{procs.vrchat}",
                                    "data-busy": "{busy.is_some()}",
                                    disabled: busy.is_some(),
                                    onclick: move |_| go_home(store),
                                    if let Some(b) = busy {
                                        span { class: "spinner" }
                                        span { "{b}" }
                                    } else {
                                        Icon { i: I::Globe, size: 18 }
                                        span { if procs.vrchat { "Join now" } else { "Launch" } }
                                    }
                                }
                            } else {
                                button { class: "go", disabled: true, Icon { i: I::Globe, size: 18 } span { "Not available" } }
                            }
                        }
                    }
                }
            } else {
                match &active {
                    None => rsx! {
                        section { class: "welcome",
                            div { class: "wl-main",
                                span { class: "wl-ico", Icon { i: I::Users, size: 20 } }
                                h2 { class: "wl-title", "Start your first hub" }
                                p { class: "wl-lead", "A hub is a group of friends who share one home instance. Everyone who launches it lands in the same place." }
                                div { class: "btns",
                                    Button { onclick: move |_| store.editor.set(Some(Editor::New)), Icon { i: I::Plus } "New hub" }
                                    Button { variant: Variant::Outline, onclick: move |_| store.editor.set(Some(Editor::Import)), Icon { i: I::Download } "Join a hub" }
                                }
                                p { class: "wl-note", "Got an invite link or code? Choose Join a hub." }
                            }
                            ol { class: "wl-steps", "aria-label": "How hubs work",
                                li { class: "wl-step",
                                    span { class: "wl-num", "1" }
                                    div { class: "wl-text",
                                        div { class: "wl-head", "Create a hub" }
                                        p { "Pick a world, who can join and a region." }
                                    }
                                }
                                li { class: "wl-step",
                                    span { class: "wl-num", "2" }
                                    div { class: "wl-text",
                                        div { class: "wl-head", "Invite friends" }
                                        p { "Share a link or invite code. Everyone needs VRC Waypoint." }
                                    }
                                }
                                li { class: "wl-step",
                                    span { class: "wl-num", "3" }
                                    div { class: "wl-text",
                                        div { class: "wl-head", "Launch together" }
                                        p { "One click starts VRChat in the shared instance." }
                                    }
                                }
                            }
                        }
                    },
                    Some((hw, inst)) => {
                        let world = inst.as_ref().and_then(|i| worlds.get(i.world.as_str()).cloned());
                        let members = crew_members(hw, &people, user.as_ref(), procs.vrchat);
                        let home: Vec<MemberView> = members.iter().filter(|m| m.presence == Presence::Home).cloned().collect();
                        let here = counts.per.get(&hw.id).copied();
                        let can_invite = hw.remote.as_ref().is_some_and(|r| r.role.can_invite());
                        let world_line = match &world {
                            Some(w) if !w.author.is_empty() => Some(format!("{} · by {}", w.name, w.author)),
                            Some(w) => Some(w.name.clone()),
                            None if user.is_some() => None,
                            None => Some("Log in to VRChat to see the world's name and picture.".to_string()),
                        };
                        let image = world.as_ref().and_then(|w| w.image.clone());
                        let home_line = match (home.len(), here) {
                            (0, Some(n)) if n > 0 => format!("{n} in the instance, none of your hub members yet"),
                            (0, _) => "Nobody's home yet. Be the first.".to_string(),
                            (h, _) => format!("{h} of {} hub members are home", members.len()),
                        };
                        rsx! {
                            for hid in std::iter::once(hw.id.clone()) {
                            section { key: "{hid}", class: "hero",
                                HeroImage { image: image.clone(), pending: world.is_none() && user.is_some() }
                                div { class: "hero-shade" }
                                div { class: "hero-body",
                                    div { class: "eyebrow",
                                        Icon { i: I::Check, size: 13 }
                                        if is_home { "Active hub" } else { "Hub" }
                                    }
                                    h2 { class: "hub-name ellip", "{hw.label}" }
                                    match world_line.clone() {
                                        Some(l) => rsx! { p { class: "hero-world ellip", "{l}" } },
                                        None => rsx! { p { class: "hero-world", Skel { w: "220px", h: 12 } } },
                                    }
                                    if inst.is_none() {
                                        p { class: "err", "This hub's home is invalid. Edit or delete it." }
                                    }
                                }
                                div { class: "hero-foot",
                                    if let Some(i) = inst {
                                        div { class: "chips",
                                            span { class: "chip", Icon { i: I::Shield, size: 13 } "{access_label(&i.access)}" }
                                            span { class: "chip", Icon { i: I::Compass, size: 13 } "{region_label(i.region)}" }
                                            span { class: "chip", Icon { i: I::Hash, size: 13 } "{i.name}" }
                                        }
                                    } else {
                                        div {}
                                    }
                                    div { class: "go-wrap",
                                        if can_invite {
                                            button {
                                                class: "glass-btn",
                                                "aria-label": "Copy invite link",
                                                "data-tip": "Copy invite link",
                                                "data-tip-pos": "above",
                                                "data-copied": "{copied()}",
                                                disabled: inviting(),
                                                onclick: {
                                                    let hid = hid.clone();
                                                    move |_| {
                                                    let id = hid.clone();
                                                    inviting.set(true);
                                                    spawn(async move {
                                                        let r = bg(move || create_invite(id)).await;
                                                        inviting.set(false);
                                                        match r.and_then(|n| copy_text(&n.link)) {
                                                            Ok(()) => { flash(copied); store.toast("Invite link copied. It works for 7 days and 10 people.", false) }
                                                            Err(e) => store.toast(e, true),
                                                        }
                                                    });
                                                    }
                                                },
                                                for c in [copied()] {
                                                    span { key: "{c}", class: "inv-ico", Icon { i: if c { I::Check } else { I::UserPlus }, size: 16 } }
                                                }
                                            }
                                        }
                                        if !is_home {
                                            button {
                                                class: "go switch",
                                                disabled: inst.is_none(),
                                                onclick: {
                                                    let id = hid.clone();
                                                    move |_| set_active(store, id.clone())
                                                },
                                                Icon { i: I::Check, size: 18 }
                                                span { "Switch" }
                                            }
                                        } else {
                                            button {
                                                class: "go",
                                                "data-join": "{procs.vrchat}",
                                                "data-busy": "{busy.is_some()}",
                                                "data-tip": if procs.vrchat { "Join now" } else { "Launch" },
                                                "data-tip-pos": "above",
                                                disabled: busy.is_some() || inst.is_none(),
                                                onclick: move |_| go_home(store),
                                                if let Some(b) = busy {
                                                    span { class: "spinner" }
                                                    span { "{b}" }
                                                } else if procs.vrchat {
                                                    Icon { i: I::Send, size: 18 }
                                                    span { "Join now" }
                                                } else {
                                                    Icon { i: I::Play, size: 18 }
                                                    span { "Launch" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            }
                            div { class: "home-cards",
                                InstanceCard { here, capacity: world.as_ref().map_or(0, |w| w.capacity), home: home.clone(), line: home_line.clone() }
                                LaunchCard { status: status.to_string(), live: procs.vrchat, desktop }
                                ActivityCard { hub: hw.id.clone() }
                            }
                        }
                    }
                }
            }
            if global {
                div { class: "home-cards",
                    InstanceCard {
                        here: gh.as_ref().and_then(|g| counts.per.get(&global_key(&g.id)).copied()),
                        capacity: ghi
                            .as_ref()
                            .and_then(|i| worlds.get(i.world.as_str()))
                            .map_or(0, |w| w.capacity),
                        home: Vec::new(),
                        line: match gh.as_ref().map_or(1, GlobalHub::number) {
                            1 => "In the instance you would join now".to_string(),
                            n => format!("In instance {n}, the one you would join now"),
                        },
                    }
                    LaunchCard { status: status.to_string(), live: procs.vrchat, desktop }
                }
            }
        }
    }
}

/// How full the hub's instance is and which members are there.
#[component]
fn InstanceCard(here: Option<u32>, capacity: u32, home: Vec<MemberView>, line: String) -> Element {
    let n = here.unwrap_or(0);
    let pct = (n.min(capacity) * 100).checked_div(capacity).unwrap_or(0);
    rsx! {
        div { class: "card inst-card",
            div { class: "card-label", Icon { i: I::Users, size: 14 } "In the instance" }
            div { class: "inst-row",
                div { class: "inst-fig",
                    if here.is_some() {
                        span { class: "inst-n", Num { value: n } }
                    } else {
                        Skel { w: "44px", h: 32 }
                    }
                    if capacity > 0 {
                        span { class: "inst-cap", "/ {capacity}" }
                    }
                }
                div { class: "inst-who",
                    if !home.is_empty() {
                        div { class: "stack-av small",
                            for m in home.iter().take(5) {
                                Avatar { key: "{m.id}", image: m.image.clone(), name: m.name.clone(), size: 24 }
                            }
                        }
                    }
                    if here.is_none() {
                        div { class: "skel-lines", style: "flex: 1",
                            Skel { w: "70%", h: 11 }
                            Skel { w: "40%", h: 9 }
                        }
                    } else {
                        span { class: "inst-line ellip", "{line}" }
                    }
                }
            }
            div { class: "cap-bar", role: "meter", "aria-label": "Instance capacity", "aria-valuenow": "{n}", "aria-valuemax": "{capacity}",
                div { class: "cap-fill", style: "transform: scaleX({pct}%)" }
            }
        }
    }
}

/// The latest joins, leaves and reopenings of this hub's instance (this run only).
#[component]
fn ActivityCard(hub: String) -> Element {
    let store = use_context::<AppStore>();
    // the "5 min ago" labels move on without new events
    let mut tick = use_signal(|| 0u32);
    use_future(move || async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            tick += 1;
        }
    });
    let _ = tick();
    let now = now_epoch();
    let rows: Vec<FeedEvent> = store
        .feed
        .read()
        .iter()
        .filter(|e| e.hub == hub)
        .take(3)
        .cloned()
        .collect();
    rsx! {
        div { class: "card feed-card",
            div { class: "card-label", Icon { i: I::Activity, size: 14 } "Activity" }
            if rows.is_empty() {
                p { class: "card-note", "Joins and leaves show up here while the app is open." }
            } else {
                ul { class: "feed", "aria-label": "Recent activity",
                    for (e, key) in rows.iter().map(|e| (e, format!("{}-{}-{:?}", e.at, e.who, e.kind))) {
                        li { key: "{key}", class: "feed-row", "data-kind": "{e.kind:?}",
                            span { class: "feed-dot" }
                            span { class: "feed-text ellip", "{e.text()}" }
                            span { class: "feed-ago", "{ago_label((now - e.at).max(0))}" }
                        }
                    }
                }
            }
        }
    }
}

/// VR or desktop, plus what Launch will do right now.
#[component]
fn LaunchCard(status: String, live: bool, desktop: bool) -> Element {
    let store = use_context::<AppStore>();
    let set = move |v: bool| {
        if let Err(e) = store.update_cfg(|c| {
            c.boot.desktop = v;
            Ok(())
        }) {
            store.toast(e, true);
        }
    };
    rsx! {
        div { class: "card launch-card",
            div { class: "card-label", Icon { i: I::Zap, size: 14 } "Launch in" }
            div { class: "seg", role: "radiogroup", "aria-label": "Launch in",
                button { class: "seg-item", role: "radio", "aria-checked": "{!desktop}", "data-on": "{!desktop}", onclick: move |_| set(false), Icon { i: I::Glasses, size: 14 } "VR" }
                button { class: "seg-item", role: "radio", "aria-checked": "{desktop}", "data-on": "{desktop}", onclick: move |_| set(true), Icon { i: I::Monitor, size: 14 } "Desktop" }
            }
            div { class: "launch-status",
                span { class: if live { "dot on" } else { "dot" } }
                span { "{status}" }
            }
        }
    }
}

pub(crate) fn set_active(store: AppStore, id: String) {
    let mut view = store.view;
    view.set(None);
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
}

// ======================= crews =======================

#[component]
fn CrewsPage() -> Element {
    let mut store = use_context::<AppStore>();
    let mut crews = store.cfg.read().homeworlds.clone();
    // the active hub always comes first (the sort is stable: the rest keep their order)
    let active = store.cfg.read().own_main().map(str::to_owned);
    crews.sort_by_key(|h| active.as_deref() != Some(h.id.as_str()));
    let sub = match crews.len() {
        0 => "Everyone in a hub launches the same home".to_string(),
        1 => "1 hub".to_string(),
        n => format!("{n} hubs"),
    };
    rsx! {
        TopBar { title: "Hubs", sub,
            Button { variant: Variant::Outline, onclick: move |_| store.editor.set(Some(Editor::Import)), Icon { i: I::Download } "Join a hub" }
            Button { onclick: move |_| store.editor.set(Some(Editor::New)), Icon { i: I::Plus } "New hub" }
        }
        div { class: "hubs",
            if crews.is_empty() {
                div { class: "hubs-empty",
                    div { class: "he-inner",
                        span { class: "wl-ico", Icon { i: I::Users, size: 20 } }
                        h2 { class: "he-title", "No hubs yet" }
                        p { class: "he-text", "Start one for your friends, or join one with a link or code they shared." }
                        div { class: "btns",
                            Button { onclick: move |_| store.editor.set(Some(Editor::New)), Icon { i: I::Plus } "New hub" }
                            Button { variant: Variant::Outline, onclick: move |_| store.editor.set(Some(Editor::Import)), Icon { i: I::Download } "Join a hub" }
                        }
                    }
                }
            } else {
                for hw in crews.iter() {
                    HubRow { key: "{hw.id}", id: hw.id.clone() }
                }
            }
        }
    }
}

/// What the hub's world and instance look like, from the saved location.
fn hub_world(store: AppStore, location: &str) -> (Option<Instance>, Option<vrcapi::WorldInfo>) {
    let inst = Instance::parse_location(location).ok();
    let world = inst
        .as_ref()
        .and_then(|i| store.worlds.read().get(i.world.as_str()).cloned());
    (inst, world)
}

/// One hub as a wide row: world picture, name and world, live numbers, actions.
#[component]
fn HubRow(id: String) -> Element {
    let mut store = use_context::<AppStore>();
    let Some(hw) = store
        .cfg
        .read()
        .homeworlds
        .iter()
        .find(|h| h.id == id)
        .cloned()
    else {
        return rsx! {};
    };
    let active = store.cfg.read().own_main() == Some(id.as_str());
    let here = store.counts.read().per.get(&id).copied();
    let copied = use_signal(|| false);
    let (inst, world) = hub_world(store, &hw.location);
    let members = crew_members(
        &hw,
        &store.people.read(),
        store.user.read().as_ref(),
        store.procs.read().vrchat,
    );
    let world_line = match &world {
        Some(w) if !w.author.is_empty() => Some(format!("{} · by {}", w.name, w.author)),
        Some(w) => Some(w.name.clone()),
        None => None,
    };
    let link = inst.as_ref().map(Instance::launch_url);
    let image = world.as_ref().and_then(|w| w.image.clone());
    let (id_use, id_edit, id_del, id_mem) = (id.clone(), id.clone(), id.clone(), id.clone());
    let can_edit = hw.remote.as_ref().is_none_or(|r| r.role.can_edit());
    let shared = hw.remote.is_some();
    rsx! {
        section { class: if inst.is_some() { "hub-row" } else { "hub-row bad" }, "data-active": "{active}",
            div { class: "hr-pic", "data-img": "{image.is_some()}",
                HeroImage { image: image.clone(), pending: world.is_none() && store.user.read().is_some() }
                if image.is_none() && world.is_some() { Icon { i: I::MapPin, size: 22 } }
            }
            div { class: "hr-main",
                div { class: "hr-name",
                    h2 { class: "ellip", "{hw.label}" }
                    if active { span { class: "tag active-tag", Icon { i: I::Check, size: 12 } "Active" } }
                }
                match world_line {
                    Some(l) => rsx! { p { class: "hr-world ellip", "{l}" } },
                    None => rsx! { p { class: "hr-world", Skel { w: "128px", h: 10 } } },
                }
                if hw.pending_location.is_some() {
                    p { class: "hr-moved", Icon { i: I::TriangleAlert, size: 14 } "Moved to another world. Your answer is needed on the Home page." }
                }
                if let Some(i) = inst.clone() {
                    div { class: "chips",
                        span { class: "chip", Icon { i: I::Shield, size: 13 } "{access_label(&i.access)}" }
                        span { class: "chip", Icon { i: I::Compass, size: 13 } "{region_label(i.region)}" }
                        span { class: "chip", Icon { i: I::Hash, size: 13 } "{i.name}" }
                    }
                } else {
                    p { class: "err", "This hub's home is invalid. Edit or delete it." }
                }
                div { class: "hr-actions",
                    if !active && inst.is_some() {
                        Button { onclick: move |_| set_active(store, id_use.clone()), "Make active" }
                    }
                    Button { variant: Variant::Outline, title: "Invite", onclick: move |_| store.invite.set(Some(id_mem.clone())), Icon { i: I::UserPlus } span { class: "btn-t", "Invite" } }
                    if inst.is_some() && can_edit {
                        Button { variant: Variant::Outline, title: "Edit", onclick: move |_| store.editor.set(Some(Editor::Edit(id_edit.clone()))), Icon { i: I::Pencil } span { class: "btn-t", "Edit" } }
                    }
                    if let Some(l) = link {
                        Button {
                            variant: Variant::Ghost, size: Size::IconSm, title: "Copy link",
                            onclick: move |_| match copy_text(&l) {
                                Ok(()) => flash(copied),
                                Err(e) => store.toast(e, true),
                            },
                            for c in [copied()] {
                                span { key: "{c}", class: "inv-ico", Icon { i: if c { I::Check } else { I::Copy } } }
                            }
                        }
                    }
                    Button {
                        variant: Variant::Ghost, size: Size::IconSm, title: if shared { "Leave or delete" } else { "Delete" },
                        onclick: move |_| store.confirm_delete.set(Some(id_del.clone())),
                        Icon { i: I::Trash }
                    }
                }
            }
            div { class: "hr-stats",
                div { class: "hd-stat",
                    span { class: "card-label", Icon { i: I::Users, size: 14 } "In the instance" }
                    span { class: "hd-fig",
                        span { class: if here.unwrap_or(0) > 0 { "dot on" } else { "dot" } }
                        match here { Some(n) => rsx! { Num { value: n } }, None => rsx! { "–" } }
                    }
                }
                div { class: "hd-stat",
                    span { class: "card-label", Icon { i: I::UserPlus, size: 14 } "Members" }
                    span { class: "hd-fig",
                        div { class: "stack-av small",
                            for m in members.iter().take(4) {
                                Avatar { key: "{m.id}", image: m.image.clone(), name: m.name.clone(), size: 24 }
                            }
                        }
                        span { class: "hd-count", "{members.len()}" }
                    }
                }
            }
        }
    }
}

/// Developers only.
#[component]
fn DeleteGlobalDialog(id: String) -> Element {
    let mut store = use_context::<AppStore>();
    let mut busy = use_signal(|| false);
    let hubs = store.wp.read().globals.clone();
    let name = hubs
        .iter()
        .find(|g| g.id == id)
        .map(|g| g.name.clone())
        .unwrap_or_default();
    rsx! {
        Dialog {
            title: "Delete global hub?",
            description: format!("\"{name}\" disappears for everyone using VRC Waypoint. Players who are in VRChat stay where they are. This can't be undone."),
            onclose: move |_| store.confirm_delete_global.set(None),
            div { class: "btns end",
                Button { variant: Variant::Outline, onclick: move |_| dismiss(move || store.confirm_delete_global.set(None)), "Cancel" }
                Button {
                    variant: Variant::Destructive,
                    disabled: busy(),
                    onclick: move |_| {
                        let id = id.clone();
                        busy.set(true);
                        spawn(async move {
                            let r = bg(move || crate::online::delete_global(id)).await;
                            store.confirm_delete_global.set(None);
                            match r {
                                Ok(()) => store.toast("Global hub deleted for everyone.", false),
                                Err(e) => store.toast(e, true),
                            }
                        });
                    },
                    "Delete for everyone"
                }
            }
        }
    }
}

#[component]
fn DeleteDialog() -> Element {
    let mut store = use_context::<AppStore>();
    let id = (store.confirm_delete)().unwrap_or_default();
    let found = store
        .cfg
        .read()
        .homeworlds
        .iter()
        .position(|h| h.id == id)
        .map(|i| (i, store.cfg.read().homeworlds[i].clone()));
    let label = found
        .as_ref()
        .map(|f| f.1.label.clone())
        .unwrap_or_default();
    let owner = found
        .as_ref()
        .and_then(|f| f.1.remote.as_ref())
        .is_some_and(|r| r.role.can_delete_hub());
    let shared = found.as_ref().is_some_and(|f| f.1.remote.is_some());
    let verb = if shared && !owner { "Leave" } else { "Delete" };
    rsx! {
        Dialog {
            title: "{verb} hub?",
            description: if shared && owner {
                format!("\"{label}\" is deleted for everyone in it, and its invites stop working. You can undo this for a few seconds.")
            } else if shared {
                format!("You leave \"{label}\" and it is removed from this PC. You can undo this for a few seconds, or join again later with a new invite.")
            } else {
                format!("\"{label}\" and its member list are removed from this PC. You can undo this for a few seconds.")
            },
            onclose: move |_| store.confirm_delete.set(None),
            div { class: "btns end",
                Button { variant: Variant::Outline, onclick: move |_| dismiss(move || store.confirm_delete.set(None)), "Cancel" }
                Button {
                    variant: Variant::Destructive,
                    onclick: move |_| {
                        let id = id.clone();
                        let snapshot = found.clone();
                        store.confirm_delete.set(None);
                        // gone from this PC at once; the server hears about it only when the
                        // Undo toast has gone, so Undo is a real undo
                        let remote = match crate::online::forget_hub(&id) {
                            Ok(r) => r,
                            Err(e) => {
                                store.toast(e, true);
                                return;
                            }
                        };
                        let mut cfg = store.cfg;
                        if let Ok(fresh) = vrcwaypoint::config::Config::load() {
                            cfg.set(fresh);
                        }
                        crate::state::REFRESH_COUNTS.store(true, std::sync::atomic::Ordering::SeqCst);
                        let toast_id = match snapshot {
                            Some((at, hw)) => {
                                let msg = if remote.is_some() && !owner {
                                    format!("Left \"{}\".", hw.label)
                                } else {
                                    format!("Deleted \"{}\".", hw.label)
                                };
                                store.toast_undo(msg, crate::state::ToastAction::RestoreHub(Box::new(hw), at))
                            }
                            None => 0,
                        };
                        if let Some(r) = remote {
                            // spawn_forever: closing the dialog unmounts this component, and a
                            // plain spawn would be cancelled with it before the call ran.
                            dioxus::core::spawn_forever(async move {
                                // wait until the Undo toast is over (closed, expired or replaced)
                                while toast_id != 0 && !store.toast_gone(toast_id) {
                                    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                                }
                                if !crate::online::still_gone(&r.id) {
                                    return; // undone
                                }
                                if let Err(e) = bg(move || crate::online::tell_server_gone(r)).await {
                                    store.toast(e, true);
                                }
                            });
                        }
                    },
                    "{verb}"
                }
            }
        }
    }
}

/// All startup parameters VRChat understands: presets, and a card per parameter.
#[component]
fn ParamsDialog() -> Element {
    use std::collections::BTreeMap;
    let store = use_context::<AppStore>();
    let cur = store.cfg.read().boot.clone();
    let mut desktop = use_signal(|| cur.desktop);
    let mut vals = use_signal(|| cur.params.clone());
    let close = move || store.params_open.clone().set(false);
    let mut preset = move |d: bool, p: &'static [(&'static str, &'static str)]| {
        desktop.set(d);
        vals.set(
            p.iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect::<BTreeMap<_, _>>(),
        );
    };
    let save = move |_| {
        let b = vrcwaypoint::launch::BootOptions {
            desktop: desktop(),
            params: vals(),
        };
        if let Err(e) = b.validate() {
            store.toast(e.to_string(), true);
            return;
        }
        match store.update_cfg(|c| {
            c.boot.desktop = b.desktop;
            c.boot.params = b.params.clone();
            Ok(())
        }) {
            Ok(()) => {
                store.params_open.clone().set(false);
                store.toast("Saved.", false);
            }
            Err(e) => store.toast(e, true),
        }
    };
    rsx! {
        Dialog {
            title: "Additional startup parameters",
            description: "Extra options VRChat starts with. They stay on your PC and are used by Launch and by Steam's Play button.",
            class: "params",
            onclose: move |_| close(),
            div { class: "params-presets",
                span { class: "params-presets-label", "Presets" }
                Button { variant: Variant::Outline, size: Size::Sm, onclick: move |_| preset(false, &[]), "Daily VR" }
                Button { variant: Variant::Outline, size: Size::Sm, onclick: move |_| preset(true, &[("fps", "90")]), "Desktop 90 FPS" }
                Button { variant: Variant::Outline, size: Size::Sm, onclick: move |_| preset(desktop(), &[("debug_gui", ""), ("sdk_logs", ""), ("udon_debug", ""), ("watch_worlds", ""), ("watch_avatars", "")]), "Creator debug" }
                Button { variant: Variant::Outline, size: Size::Sm, onclick: move |_| preset(true, &[("profile", "1")]), "Second client" }
            }
            div { class: "params-grid",
                div { class: "pcard", "data-on": "{desktop()}",
                    div { class: "pcard-top",
                        div { class: "pcard-title", "Force Desktop" span { class: "pcard-flag", "--no-vr" } }
                        Switch { checked: desktop(), label: "Force Desktop", onchange: move |v: bool| desktop.set(v) }
                    }
                    div { class: "pcard-desc", "Starts in Desktop mode even if a VR headset is connected." }
                }
                for p in vrcwaypoint::launch::PARAMS.iter() {
                    {
                        let on = vals.read().contains_key(p.id);
                        let value = vals.read().get(p.id).cloned().unwrap_or_default();
                        let flag = if p.flag.is_empty() { "-screen-width/-height".to_string() } else { p.flag.to_string() };
                        let has_value = !matches!(p.kind, vrcwaypoint::launch::Kind::Flag);
                        rsx! {
                            div { key: "{p.id}", class: "pcard", "data-on": "{on}",
                                div { class: "pcard-top",
                                    div { class: "pcard-title", "{p.label}" span { class: "pcard-flag", "{flag}" } }
                                    Switch {
                                        checked: on,
                                        label: p.label.to_string(),
                                        onchange: move |v: bool| {
                                            let mut m = vals.write();
                                            if v {
                                                // hardware decoding can't be both on and off
                                                match p.id {
                                                    "hw_on" => { m.remove("hw_off"); }
                                                    "hw_off" => { m.remove("hw_on"); }
                                                    _ => {}
                                                }
                                                m.insert(p.id.to_string(), p.default.to_string());
                                            } else {
                                                m.remove(p.id);
                                            }
                                        },
                                    }
                                }
                                div { class: "pcard-desc", "{p.desc}" }
                                if on && has_value {
                                    match p.kind {
                                        vrcwaypoint::launch::Kind::Choice(list) => rsx! {
                                            select {
                                                class: "pcard-in",
                                                value: "{value}",
                                                onchange: move |e| { vals.write().insert(p.id.to_string(), e.value()); },
                                                for o in list.iter() { option { value: "{o}", selected: *o == value, "{o}" } }
                                            }
                                        },
                                        vrcwaypoint::launch::Kind::Int(lo, _) => rsx! {
                                            div { class: "pcard-in",
                                                TextInput { value: value.clone(), numeric: lo >= 0, maxlength: 6, oninput: move |v: String| { vals.write().insert(p.id.to_string(), p.sanitize(&v)); } }
                                            }
                                        },
                                        _ => rsx! {
                                            div { class: "pcard-in",
                                                TextInput { value: value.clone(), maxlength: 48, oninput: move |v: String| { vals.write().insert(p.id.to_string(), p.sanitize(&v)); } }
                                            }
                                        },
                                    }
                                }
                            }
                        }
                    }
                }
            }
            div { class: "btns end",
                Button { variant: Variant::Outline, onclick: move |_| dismiss(close), "Cancel" }
                Button { onclick: save, "Save" }
            }
        }
    }
}

/// Remove somebody from a hub. They still know the instance, so moving the hub is offered too.
#[component]
fn KickDialog() -> Element {
    let mut store = use_context::<AppStore>();
    let mut move_hub = use_signal(|| false);
    let Some(ask) = (store.confirm_kick)() else {
        return rsx! {};
    };
    let hw = store
        .cfg
        .read()
        .homeworlds
        .iter()
        .find(|h| h.id == ask.crew)
        .cloned();
    let label = hw.as_ref().map(|h| h.label.clone()).unwrap_or_default();
    let shared = hw.is_some_and(|h| h.remote.is_some());
    rsx! {
        Dialog {
            title: "Remove {ask.name}?",
            description: if shared {
                format!("They leave \"{label}\" and their old invites stop working. They can only come back with a new invite.")
            } else {
                format!("They are taken off the member list of \"{label}\" on this PC.")
            },
            onclose: move |_| store.confirm_kick.set(None),
            if shared {
                div { class: "s-rows",
                    Row { title: "Move the hub to a new instance", desc: "They still know the current one and could join it in VRChat. Everyone else follows by themselves.",
                        Switch { checked: move_hub(), label: "Move the hub to a new instance", onchange: move |v| move_hub.set(v) }
                    }
                }
            }
            div { class: "btns end",
                Button { variant: Variant::Outline, onclick: move |_| dismiss(move || store.confirm_kick.set(None)), "Cancel" }
                Button {
                    variant: Variant::Destructive,
                    onclick: move |_| {
                        store.confirm_kick.set(None);
                        remove_member(store, &ask.crew, &ask.id, move_hub());
                    },
                    "Remove"
                }
            }
        }
    }
}

/// What changing the Play button while Steam is open costs. Said the same way everywhere.
pub const LIVE_RISK: &str = "While this is on, Steam keeps a debugging port open on this PC. It can't be reached from the internet, but any program you run could use it to control Steam, including your account. Leave it off if you're not sure.";

/// What the starter is, said the same way everywhere.
pub const STARTER_WHAT: &str = "When you press Play in Steam, Waypoint's starter looks up your hub and starts VRChat there. Switch hubs and Play follows at once, even with Steam open.";
pub const STARTER_ONCE: &str =
    "Steam has to close once to set it up. After that, Waypoint leaves Steam alone.";

/// Questions about changing Steam's Play button while Steam is open. Nothing is switched on or
/// restarted without one of these clicks.
#[component]
fn SteamAskDialog(ask: SteamAsk) -> Element {
    let mut store = use_context::<AppStore>();
    let mut done = move || store.steam_ask.set(None);
    let starter = crate::starter::chosen(&store.cfg.read());
    let old_port = store.cfg.read().steam.live == Some(true);
    let (title, text) = match ask {
        SteamAsk::Starter => ("Let Steam's Play button follow your hub?", STARTER_WHAT),
        SteamAsk::Restart if starter => ("Restart Steam once?", "Steam takes the starter only while it is closed. This is needed once. You can also just close Steam later, and Waypoint sets it up then."),
        SteamAsk::TurnOn => ("Change the Play button right away?", "Normally a change waits until Steam closes. Waypoint can also change the Play button while Steam is open, after one Steam restart."),
        SteamAsk::Restart => ("Restart Steam once?", "Steam opens its port only when it starts. Until then a change waits for Steam to close. Waypoint never restarts Steam on its own."),
        SteamAsk::Keep => ("Keep changing Steam while it is open?", "An earlier version of Waypoint switched this on without asking. With it, the Play button changes at once. Without it, a change waits until Steam closes."),
    };
    // closing the window answers nothing: a question that matters comes back
    rsx! {
        Dialog {
            title: "{title}",
            description: "{text}",
            onclose: move |_| done(),
            if ask == SteamAsk::Starter {
                p { class: "steam-good", Icon { i: I::Check, size: 16 }
                    span {
                        "{STARTER_ONCE}"
                        if old_port { " It also closes the debugging port you use for this now." }
                    }
                }
            } else if ask != SteamAsk::Restart {
                p { class: "steam-risk", Icon { i: I::TriangleAlert, size: 16 } span { "{LIVE_RISK}" } }
            }
            div { class: "btns end",
                match ask {
                    SteamAsk::Starter => rsx! {
                        Button { variant: Variant::Outline, onclick: move |_| dismiss(move || { done(); choose_starter(store, false); }), "No thanks" }
                        Button { onclick: move |_| dismiss(move || { done(); choose_starter(store, true); }), "Turn on (recommended)" }
                    },
                    SteamAsk::TurnOn => rsx! {
                        Button { onclick: move |_| dismiss(move || { done(); choose_live(store, false); }), "Wait for Steam to close" }
                        Button { variant: Variant::Outline, onclick: move |_| dismiss(move || { done(); choose_live(store, true); }), "Turn on" }
                    },
                    SteamAsk::Restart => rsx! {
                        Button { variant: Variant::Outline, onclick: move |_| dismiss(done), "Not now" }
                        Button {
                            onclick: move |_| {
                                done();
                                match *store.steam_pending.peek() {
                                    Some(apply) => steam_action(store, apply, true),
                                    None => steam_restart_once(store),
                                }
                            },
                            "Restart Steam now"
                        }
                    },
                    SteamAsk::Keep => rsx! {
                        Button { variant: Variant::Outline, onclick: move |_| dismiss(move || { done(); choose_live(store, true); }), "Keep it on" }
                        Button { onclick: move |_| dismiss(move || { done(); choose_live(store, false); }), "Turn it off" }
                    },
                }
            }
        }
    }
}

/// VRChat closed without a normal quit while you were in a hub's instance. Counts down, then
/// takes you back; Cancel stops it.
#[component]
fn CrashDialog(ask: CrashAsk) -> Element {
    let mut store = use_context::<AppStore>();
    let mut left = use_signal(|| 15u32);
    let again = ask.clone();
    use_future(move || {
        let ask = again.clone();
        async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                if store.crash.peek().is_none() {
                    return;
                }
                let n = *left.peek();
                if n <= 1 {
                    crash_return(store, ask.clone());
                    return;
                }
                left.set(n - 1);
            }
        }
    });
    let go = ask.clone();
    rsx! {
        Dialog {
            title: "VRChat closed unexpectedly",
            description: "Going back to \"{ask.label}\" in {left} s. Cancel to stay out.",
            onclose: move |_| store.crash.set(None),
            div { class: "btns end",
                Button { variant: Variant::Outline, onclick: move |_| dismiss(move || store.crash.set(None)), "Cancel" }
                Button { onclick: move |_| crash_return(store, go.clone()), "Return now" }
            }
        }
    }
}

// ======================= editor dialog =======================

#[component]
fn EditorDialog(editor: Editor) -> Element {
    let mut store = use_context::<AppStore>();
    let me = store.user.read().as_ref().map(|u| u.id.clone());
    // as it was when the dialog opened: if somebody else changes it meanwhile, saving says so
    let edited_global = use_hook(|| match &editor {
        Editor::EditGlobal(id) => {
            let wp = store.wp.peek();
            wp.globals.iter().find(|g| &g.id == id).cloned()
        }
        _ => None,
    });
    let initial = match &editor {
        Editor::Edit(id) => store
            .cfg
            .read()
            .homeworlds
            .iter()
            .find(|h| &h.id == id)
            .map(|h| HwForm::from_homeworld(h, me.as_deref()))
            .unwrap_or_else(HwForm::new_default),
        Editor::EditGlobal(_) => edited_global
            .as_ref()
            .map(|g| {
                let hw = vrcwaypoint::config::Homeworld {
                    id: String::new(),
                    label: g.name.clone(),
                    location: g.location.clone(),
                    pending_location: None,
                    members: Vec::new(),
                    remote: None,
                };
                HwForm::from_homeworld(&hw, me.as_deref())
            })
            .unwrap_or_else(HwForm::new_default),
        _ => HwForm::new_default(),
    };
    let mut form = use_signal(|| initial);
    let mut error = use_signal(|| None::<String>);
    let was_global = edited_global.is_some();
    let mut global_hub = use_signal(|| was_global);
    // people per instance, as typed; empty: what the world holds
    let mut per_instance = use_signal(|| {
        edited_global
            .as_ref()
            .filter(|g| g.per_instance > 0)
            .map(|g| g.per_instance.to_string())
            .unwrap_or_default()
    });
    let mut busy = use_signal(|| false);
    // not while the server is answering: closing would cut that work off halfway
    let close = move |_| {
        if !busy() {
            store.editor.set(None);
        }
    };

    // world details above the form: from the cache, else asked from VRChat once the text holds
    // a valid world ID
    let wid = use_memo(move || {
        extract_world_id(&form.read().world)
            .ok()
            .map(|w| w.to_string())
    });
    let preview = use_resource(move || {
        let id = wid();
        async move {
            let id = id?;
            let cached = store.worlds.peek().get(&id).cloned();
            let r = match cached {
                Some(w) => Ok(w),
                None => {
                    bg({
                        let id = id.clone();
                        move || fetch_world(&id)
                    })
                    .await
                }
            };
            if let Ok(w) = &r {
                if store.worlds.peek().get(&w.id) != Some(w) {
                    images::prefetch(images::world_keys(w.image.clone()));
                    let mut worlds = store.worlds;
                    worlds.write().insert(w.id.clone(), w.clone());
                }
            }
            Some(r)
        }
    });

    if editor == Editor::Import {
        return rsx! { crate::online::JoinDialog { onclose: move |_| store.editor.set(None) } };
    }

    let edit_id = match &editor {
        Editor::Edit(id) => Some(id.clone()),
        _ => None,
    };
    let is_new = edit_id.is_none() && !was_global;
    let title = if was_global {
        "Edit global hub"
    } else if edit_id.is_some() {
        "Edit hub"
    } else {
        "New hub"
    };
    let access = form.read().access.clone();
    let region = form.read().region.clone();
    let name_idea = use_hook(|| {
        const IDEAS: [&str; 8] = [
            "Friday Night Crew",
            "Cozy Corner",
            "The Hangout",
            "Late Night Lounge",
            "Moonlit Club",
            "Home Base",
            "Sunday Chill",
            "The Clubhouse",
        ];
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        IDEAS[(n % IDEAS.len() as u64) as usize]
    });
    let same_as_world = match &*preview.read_unchecked() {
        Some(Some(Ok(w))) => {
            let l = form.read().label.trim().to_lowercase();
            !l.is_empty() && l == w.name.trim().to_lowercase()
        }
        _ => false,
    };
    let is_standard = ACCESS_TYPES.iter().any(|t| t.0 == access);
    let me2 = me.clone();
    let save = move |_| {
        // developers: a hub for everyone instead of a personal one
        if global_hub() && edit_id.is_none() {
            match form.read().build(me2.as_deref()) {
                Err(e) => error.set(Some(e)),
                Ok((label, inst)) => {
                    let loc = inst.location();
                    let world_max = store
                        .worlds
                        .peek()
                        .get(inst.world.as_str())
                        .map_or(0, |w| w.capacity);
                    let per = match per_instance.peek().trim() {
                        "" => Some(world_max).and_then(|c| clean_per_instance(c.min(80))),
                        typed => match typed.parse().ok().and_then(clean_per_instance) {
                            Some(n) => Some(n),
                            None => {
                                error.set(Some("People per instance: 1 to 80.".into()));
                                return;
                            }
                        },
                    };
                    let edited = edited_global.clone();
                    busy.set(true);
                    spawn(async move {
                        let was = edited.is_some();
                        let r = bg(move || match edited {
                            Some(g) => crate::online::edit_global(g, label, loc, per),
                            None => crate::online::create_global(label, loc, per),
                        })
                        .await;
                        busy.set(false);
                        match r {
                            Ok(()) => {
                                store.editor.set(None);
                                store.toast(
                                    if was {
                                        "Saved for everyone. It reaches all players within a few minutes."
                                    } else {
                                        "Global hub created. It shows up on everyone's Home soon."
                                    },
                                    false,
                                );
                            }
                            Err(e) => error.set(Some(e)),
                        }
                    });
                }
            }
            return;
        }
        let remote_edit = edit_id.clone().filter(|id| {
            store
                .cfg
                .peek()
                .homeworlds
                .iter()
                .any(|h| &h.id == id && h.remote.is_some())
        });
        if let Some(local) = remote_edit {
            // a shared hub: the server keeps the name and instance for everyone
            match form.read().build(me2.as_deref()) {
                Err(e) => error.set(Some(e)),
                Ok((label, inst)) => {
                    let loc = inst.location();
                    busy.set(true);
                    spawn(async move {
                        let r = bg(move || crate::online::edit_remote(local, label, loc)).await;
                        busy.set(false);
                        match r {
                            Ok(()) => {
                                let mut cfg = store.cfg;
                                if let Ok(fresh) = vrcwaypoint::config::Config::load() {
                                    cfg.set(fresh);
                                }
                                store.editor.set(None);
                                store.toast("Saved for everyone in the hub.", false);
                            }
                            Err(e) => error.set(Some(e)),
                        }
                    });
                }
            }
            return;
        }
        let r = form
            .read()
            .build(me2.as_deref())
            .and_then(|(label, inst)| save_homeworld(store, edit_id.clone(), label, &inst));
        match r {
            Ok(local) if edit_id.is_none() => {
                // every hub is online: create it on the server right away. If that fails the
                // hub is not kept, so nothing is left half-made on this PC.
                busy.set(true);
                spawn(async move {
                    let l2 = local.clone();
                    match bg(move || crate::online::share_hub(l2)).await {
                        Ok(()) => {
                            let _ = store.update_cfg(|_| Ok(()));
                            store.editor.set(None);
                            store.toast("Hub created. Open Invite to add friends.", false);
                        }
                        Err(e) => {
                            let _ = store.update_cfg(|c| {
                                c.homeworlds.retain(|h| h.id != local);
                                Ok(())
                            });
                            busy.set(false);
                            error.set(Some(format!("Could not create the hub online: {e}")));
                        }
                    }
                });
            }
            Ok(_) => {
                store.editor.set(None);
                store.toast("Saved.", false);
            }
            Err(e) => error.set(Some(e)),
        }
    };
    let create_label = if global_hub() {
        "Create global hub"
    } else {
        "Create hub"
    };

    rsx! {
        Dialog { title: "{title}", class: "hubm", onclose: close,
            div { class: "hm-head",
                span { class: "hm-badge", Icon { i: if is_new { I::Sparkles } else { I::Pencil }, size: 16 } }
                div {
                    div { class: "hm-title", "{title}" }
                    div { class: "hm-sub", if is_new { "A shared home instance for you and your friends." } else if was_global { "Change the world or name for everyone." } else { "Change the world, name or who can join." } }
                }
            }
            // the world, looked up as soon as a valid ID or link is in the field below
            div { class: "hm-world", "data-has": "{matches!(&*preview.read_unchecked(), Some(Some(Ok(_))))}",
                match &*preview.read_unchecked() {
                    Some(Some(Ok(w))) => rsx! {
                        div { class: "hm-pic",
                            if let Some(k) = w.image.clone() {
                                img { key: "{k}", src: "/img/{k}", alt: "", draggable: "false", decoding: "async" }
                            } else {
                                Icon { i: I::Image, size: 22 }
                            }
                        }
                        div { class: "hm-info",
                            div { class: "hm-wname", "{w.name}" }
                            div { class: "hm-wmeta",
                                span { Icon { i: I::CircleUser, size: 13 } "{w.author}" }
                                if w.capacity > 0 {
                                    span { Icon { i: I::Users, size: 13 } "up to {w.capacity}" }
                                }
                            }
                        }
                        span { class: "hm-ok", title: "World found", Icon { i: I::Check, size: 14 } }
                    },
                    Some(Some(Err(e))) => rsx! {
                        div { class: "hm-pic", Icon { i: I::TriangleAlert, size: 20 } }
                        div { class: "hm-info",
                            div { class: "hm-wname", "Could not load this world" }
                            div { class: "hm-wmeta", "{e}" }
                        }
                    },
                    Some(None) => rsx! {
                        div { class: "hm-pic", Icon { i: I::Image, size: 22 } }
                        div { class: "hm-info",
                            div { class: "hm-wname dim", "No world yet" }
                            div { class: "hm-wmeta", "Paste a world ID or link below and its picture shows up here." }
                        }
                    },
                    None => rsx! {
                        div { class: "hm-pic loading" }
                        div { class: "hm-info",
                            div { class: "hm-wname dim", "Looking up the world…" }
                            div { class: "hm-wmeta", span { class: "spinner xs" } "Asking VRChat" }
                        }
                    },
                }
            }
            label { class: "hm-field",
                span { class: "hm-lab", Icon { i: I::Globe, size: 14 } "World ID or link" }
                TextInput { value: form.read().world.clone(), maxlength: 200, autofocus: is_new, placeholder: "wrld_… or https://vrchat.com/home/world/wrld_…", oninput: move |v| form.write().world = v }
            }
            label { class: "hm-field",
                span { class: "hm-lab", Icon { i: I::Tag, size: 14 } "Hub name" }
                TextInput { value: form.read().label.clone(), maxlength: 40, placeholder: "{name_idea}", oninput: move |v| form.write().label = v }
                if same_as_world {
                    p { class: "hm-nudge", Icon { i: I::Sparkles, size: 13 } "That is the world's name. Pick one that is yours, so friends know it is your hub." }
                } else {
                    p { class: "hm-hint", "Name it after your crew or the vibe, like " b { "{name_idea}" } ". Friends see this name." }
                }
            }
            // global hubs: the server sets who owns the instance and lets everyone in
            if !global_hub() {
                div { class: "hm-field",
                    span { class: "hm-lab", Icon { i: I::Lock, size: 14 } "Who can join" }
                    div { class: "hm-types", role: "radiogroup", "aria-label": "Who can join",
                        for (code, name, desc, ico) in ACCESS_TYPES {
                            button {
                                key: "{code}",
                                class: "hm-type",
                                r#type: "button",
                                role: "radio",
                                "aria-checked": "{access == code}",
                                "data-on": "{access == code}",
                                onclick: move |_| form.write().access = code.to_string(),
                                span { class: "hm-type-ico", Icon { i: ico, size: 16 } }
                                span { class: "hm-type-text",
                                    span { class: "hm-type-name", "{name}" }
                                    span { class: "hm-type-desc", "{desc}" }
                                }
                            }
                        }
                    }
                    if !is_standard {
                        p { class: "hm-note", Icon { i: I::Info, size: 13 } "This hub keeps its current type until you pick one of the above." }
                    }
                }
            }
            div { class: "hm-row2",
                label { class: "hm-field",
                    span { class: "hm-lab", Icon { i: I::Hash, size: 14 } "Instance name" }
                    TextInput { value: form.read().name.clone(), maxlength: 32, oninput: move |v| form.write().name = v }
                }
                div { class: "hm-field",
                    span { class: "hm-lab", Icon { i: I::MapPin, size: 14 } "Region" }
                    div { class: "hm-regions", role: "radiogroup", "aria-label": "Region",
                        for (code, name) in [("eu", "EU"), ("use", "US East"), ("us", "US West"), ("jp", "JP")] {
                            button {
                                key: "{code}",
                                class: "hm-region",
                                r#type: "button",
                                role: "radio",
                                "aria-checked": "{region == code}",
                                "data-on": "{region == code}",
                                onclick: move |_| form.write().region = code.to_string(),
                                "{name}"
                            }
                        }
                    }
                }
            }
            p { class: "hm-owner", Icon { i: I::Crown, size: 13 } if global_hub() { "Runs through the Waypoint account: VRChat shows it as the host." } else if me.is_some() { "You are the owner of the instance." } else { "Log in to VRChat first: you will be the owner of the instance." } }
            if is_new && store.wp.read().developer {
                div { class: "hm-toggle",
                    span { class: "hm-type-ico", Icon { i: I::Globe, size: 16 } }
                    div { class: "set-text",
                        div { class: "set-title", "Global hub" }
                        div { class: "set-desc", "Developers only: everyone using VRC Waypoint gets it on Home." }
                    }
                    Switch { checked: global_hub(), label: "Global hub", onchange: move |v| global_hub.set(v) }
                }
            }
            if global_hub() {
                label { class: "hm-field",
                    span { class: "hm-lab", Icon { i: I::Users, size: 14 } "People per instance" }
                    TextInput { value: per_instance(), maxlength: 2, placeholder: "As many as the world holds", oninput: move |v: String| per_instance.set(v.chars().filter(char::is_ascii_digit).collect()) }
                    p { class: "hm-hint", "When an instance is full, the next people go to a second one, then a third." }
                }
            }
            if let Some(e) = error() { p { class: "err", Icon { i: I::TriangleAlert, size: 14 } "{e}" } }
            div { class: "btns end",
                Button { variant: Variant::Outline, onclick: move |_| dismiss(move || store.editor.set(None)), "Cancel" }
                Button { disabled: busy(), onclick: save,
                    Icon { i: if is_new { I::Plus } else { I::Check }, size: 14 }
                    if is_new { "{create_label}" } else { "Save changes" }
                }
            }
        }
    }
}

/// The instance types a hub can be created with: (code, name, what it means, icon).
const ACCESS_TYPES: [(&str, &str, &str, I); 4] = [
    (
        "friends-plus",
        "Friends+",
        "Friends of anyone in the instance",
        I::Users,
    ),
    ("friends", "Friends", "Only your friends", I::UserCheck),
    (
        "invite-plus",
        "Invite+",
        "By invite; guests can invite too",
        I::UserPlus,
    ),
    ("invite", "Invite", "By invite from you only", I::Lock),
];

// ======================= login dialog =======================

#[derive(Clone, Copy, PartialEq)]
enum Stage {
    Creds,
    Code(TwoFactor),
}

fn lcg(seed: u32) -> impl FnMut(i32, i32) -> i32 {
    let mut x = seed;
    move |lo, hi| {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        lo + (x % (hi - lo + 1) as u32) as i32
    }
}

/// Fixed pseudo-random ambient dots for the gate backdrop: (key, inline style). Each drifts on
/// its own path and timing (pure CSS, so it costs no Rust work while running).
pub(crate) fn gate_dots() -> Vec<(u32, String)> {
    let mut rnd = lcg(0x9E37_79B9);
    (0..22)
        .map(|i| {
            let style = format!(
                "left:{}%;top:{}%;--s:{}px;--o:{};--dx:{}px;--dy:{}px;--t:{}s;--d:-{}s",
                rnd(0, 100),
                rnd(0, 100),
                rnd(3, 12),
                f64::from(rnd(20, 50)) / 100.0,
                rnd(-120, 120),
                rnd(-120, 120),
                rnd(14, 34),
                rnd(0, 30),
            );
            (i, style)
        })
        .collect()
}

/// The connected "waypoints": nodes that drift and thin lines between near neighbours. The lines
/// use the same timing as their two end nodes (SMIL), so they stay attached with no script.
/// Static text only. Not animated when the Animations setting is off.
pub(crate) fn gate_net(animated: bool) -> String {
    let mut rnd = lcg(0xC0FF_EE11);
    struct N {
        x: i32,
        y: i32,
        dx: i32,
        dy: i32,
        t: i32,
        d: i32,
    }
    let nodes: Vec<N> = (0..18)
        .map(|_| N {
            x: rnd(20, 980),
            y: rnd(20, 580),
            dx: rnd(-70, 70),
            dy: rnd(-50, 50),
            t: rnd(18, 36),
            d: rnd(0, 30),
        })
        .collect();
    let anim = |attr: &str, a: i32, b: i32, n: &N| {
        if !animated {
            return String::new();
        }
        format!(
            r#"<animate attributeName="{attr}" values="{a};{b};{a}" keyTimes="0;.5;1" calcMode="spline" keySplines=".45 0 .55 1;.45 0 .55 1" dur="{}s" begin="-{}s" repeatCount="indefinite"/>"#,
            n.t, n.d
        )
    };
    let mut out = String::from(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1000 600" preserveAspectRatio="xMidYMid slice">"#,
    );
    // each node to its two nearest neighbours, every pair once
    let mut edges = std::collections::BTreeSet::new();
    for (i, a) in nodes.iter().enumerate() {
        let mut near: Vec<(i32, usize)> = nodes
            .iter()
            .enumerate()
            .filter(|(j, _)| *j != i)
            .map(|(j, b)| ((a.x - b.x).pow(2) + (a.y - b.y).pow(2), j))
            .collect();
        near.sort();
        for (_, j) in near.into_iter().take(2) {
            edges.insert((i.min(j), i.max(j)));
        }
    }
    for (i, j) in edges {
        let (a, b) = (&nodes[i], &nodes[j]);
        out += &format!(
            r##"<line x1="{}" y1="{}" x2="{}" y2="{}" stroke="#F5F7FF" stroke-opacity=".13" stroke-width="1">{}{}{}{}</line>"##,
            a.x,
            a.y,
            b.x,
            b.y,
            anim("x1", a.x, a.x + a.dx, a),
            anim("y1", a.y, a.y + a.dy, a),
            anim("x2", b.x, b.x + b.dx, b),
            anim("y2", b.y, b.y + b.dy, b),
        );
    }
    for n in &nodes {
        out += &format!(
            r##"<circle cx="{}" cy="{}" r="2.6" fill="#F5F7FF" fill-opacity=".55">{}{}</circle>"##,
            n.x,
            n.y,
            anim("cx", n.x, n.x + n.dx, n),
            anim("cy", n.y, n.y + n.dy, n),
        );
    }
    out + "</svg>"
}

#[component]
fn LoginGate() -> Element {
    let mut store = use_context::<AppStore>();
    let mut username = use_signal(String::new);
    let mut password = use_signal(String::new);
    let mut code = use_signal(String::new);
    let mut stage = use_signal(|| Stage::Creds);
    let mut error = use_signal(|| None::<String>);
    let mut working = use_signal(|| false);
    let mut show_pw = use_signal(|| false);
    // VRChat's own health check, repeated while the gate is up
    let mut health = use_signal(|| None::<bool>);
    use_future(move || async move {
        loop {
            let ok = bg(vrcapi::health).await;
            health.set(Some(ok));
            // look again soon after a failure
            tokio::time::sleep(std::time::Duration::from_secs(if ok { 30 } else { 5 })).await;
        }
    });
    let mut pending = use_signal(|| None::<vrcapi::Client>);

    let mut finish = move |client: vrcapi::Client, u: vrcapi::CurrentUser| -> Result<(), String> {
        if let Some(s) = client.session() {
            vrcapi::store::save(s).map_err(|e| format!("{e:#}"))?;
        }
        let name = u.display_name.clone();
        let mut client = client;
        let u = client.with_profile_pictures(u);
        // the gate turns into the loading screen until the app's data is in
        store.user.clone().set(Some(u.info));
        store.login_open.set(false);
        REFRESH_COUNTS.store(true, std::sync::atomic::Ordering::SeqCst);
        store.toast(format!("Logged in as {name}."), false);
        Ok(())
    };

    let mut submit_creds = move |_: ()| {
        if working() {
            return;
        }
        let (u, p) = (username().trim().to_owned(), password());
        password.set(String::new());
        if u.is_empty() || p.is_empty() {
            error.set(Some(
                "Enter your VRChat username (or e-mail) and password.".into(),
            ));
            return;
        }
        working.set(true);
        error.set(None);
        spawn(async move {
            let r = bg(move || {
                let mut c = vrcapi::Client::new();
                let r = c.login(&u, &p);
                drop(p);
                r.map(|r| (c, r)).map_err(|e| format!("{e:#}"))
            })
            .await;
            working.set(false);
            match r {
                Ok((c, LoginResult::LoggedIn(u))) => {
                    if let Err(e) = finish(c, *u) {
                        error.set(Some(e));
                    }
                }
                Ok((c, LoginResult::Needs2fa(methods))) => {
                    let m = if methods.contains(&TwoFactor::Totp) {
                        TwoFactor::Totp
                    } else if methods.contains(&TwoFactor::EmailOtp) {
                        TwoFactor::EmailOtp
                    } else {
                        TwoFactor::Otp
                    };
                    pending.set(Some(c));
                    stage.set(Stage::Code(m));
                }
                Err(e) => error.set(Some(e)),
            }
        });
    };

    let mut submit_code = move |_: ()| {
        let Stage::Code(method) = stage() else { return };
        if working() {
            return;
        }
        let Some(client) = pending.write().take() else {
            stage.set(Stage::Creds);
            return;
        };
        let c = code();
        working.set(true);
        error.set(None);
        spawn(async move {
            let (client, r) = bg(move || {
                let mut client = client;
                let r = client
                    .verify_2fa(method, &c)
                    .and_then(|()| client.current_user());
                (client, r.map_err(|e| format!("{e:#}")))
            })
            .await;
            working.set(false);
            match r {
                Ok(u) => {
                    if let Err(e) = finish(client, u) {
                        error.set(Some(e));
                    }
                }
                Err(e) => {
                    pending.set(Some(client));
                    error.set(Some(e));
                }
            }
        });
    };

    let loading = store.user.read().is_some();
    let leaving = (store.boot_out)();
    let checking = !loading && matches!((store.gate)(), Gate::Checking);
    let _ = store.update.read(); // re-render when the startup check ends
    let starting = !updater::startup_checked() && !crate::statecache::seeded();
    let offline = match (store.gate)() {
        Gate::Offline(m) => Some(m),
        _ => None,
    };

    // what the startup screen waits for, in the order it happens
    let steps: [(&str, bool); 4] = {
        // each step counts only once the ones before it are done
        let update_done = !starting;
        let signed_in = update_done && loading;
        let people = signed_in && store.people.read().known && store.counts.read().known;
        let worlds_ok = people && {
            let w = store.worlds.read();
            store.cfg.read().homeworlds.iter().all(|h| {
                vrcwaypoint::instance::Instance::parse_location(&h.location)
                    .map_or(true, |i| w.contains_key(i.world.as_str()))
            })
        };
        [
            ("Updates", update_done),
            ("VRChat session", signed_in),
            ("Hubs and members", people),
            ("World pictures", worlds_ok),
        ]
    };
    let done = steps.iter().filter(|s| s.1).count();
    let first_open = steps.iter().position(|s| !s.1);
    let animated = crate::ui::motion(store.cfg.read().ui.animations);
    let net = gate_net(animated);
    let version = vrcwaypoint::update::current().version;
    let creds = matches!(stage(), Stage::Creds);
    let offline_none = offline.is_none();
    let heading = if offline.is_some() {
        "Can't reach VRChat"
    } else if creds {
        "Log in to continue"
    } else {
        "Two-step verification"
    };
    let (code_label, code_boxes) = match stage() {
        Stage::Code(TwoFactor::Totp) => {
            ("Enter the 6-digit code from your authenticator app.", true)
        }
        Stage::Code(TwoFactor::EmailOtp) => (
            "Enter the 6-digit code from the e-mail VRChat just sent.",
            true,
        ),
        _ => ("Enter one of your recovery codes.", false),
    };
    let digits: Vec<char> = code().chars().collect();

    rsx! {
        div { class: "gate", "data-out": "{leaving}",
            div { class: "gate-bg", "aria-hidden": "true",
                div { class: "gate-net", dangerous_inner_html: "{net}" }
                for d in gate_dots() {
                    span { key: "{d.0}", class: "gate-dot", style: "{d.1}" }
                }
            }
            DragFill {}
            if starting || loading || checking {
                div { class: "splash", role: "status", "aria-live": "polite",
                    span { class: "splash-mark", Icon { i: I::Logo, size: 64 } }
                    div { class: "splash-name", "VRC " b { "Waypoint" } }
                    ul { class: "splash-steps",
                        for (i, (label, ok)) in steps.iter().enumerate() {
                            li { key: "{i}", class: "splash-step", "data-state": if *ok { "done" } else if first_open == Some(i) { "active" } else { "wait" },
                                span { class: "splash-ico",
                                    if *ok { Icon { i: I::Check, size: 12 } } else if first_open == Some(i) { span { class: "spinner xs" } }
                                }
                                span { "{label}" }
                            }
                        }
                    }
                    div { class: "splash-bar", span { style: "width: {done * 25}%" } }
                    if let UpdateState::Building { pct, .. } = &*store.update.read() {
                        div { class: "splash-upd",
                            "Updating, {*pct as u32}%"
                            button { class: "link-btn", r#type: "button", onclick: move |_| updater::cancel(store), "Cancel" }
                        }
                    } else {
                        div { class: "splash-ver", "v{version}" }
                    }
                }
            } else {
            div { class: "gate-shell",
                div { class: "gate-main",
                    div { class: "gate-brand g-in",
                        span { class: "gate-mark", Icon { i: I::Logo, size: 30 } }
                        span { class: "gate-name", "VRC " b { "Waypoint" } }
                    }
                    h1 { class: "g-in", "{heading}" }
                    if let Some(m) = offline {
                        p { class: "gate-sub g-in", "Your saved session couldn't be checked. Check your connection and try again." }
                        p { class: "gate-error", role: "alert", "{m}" }
                        if let Some(h) = crate::state::explain(&m).1 { p { class: "gate-hint", "{h}" } }
                        div { class: "btns gate-btns",
                            Button { onclick: move |_| check_session(store), "Try again" }
                            Button { variant: Variant::Outline, onclick: move |_| logout(store), "Use another account" }
                        }
                    } else {
                        form {
                            class: "gate-form",
                            onsubmit: move |e: FormEvent| {
                                e.prevent_default();
                                if creds { submit_creds(()) } else { submit_code(()) }
                            },
                            if creds {
                                p { class: "gate-sub g-in", "Sign in with your VRChat account to use VRC Waypoint." }
                                div { class: "g-in",
                                    Field { label: "Username or e-mail",
                                        TextInput { value: username(), autofocus: true, oninput: move |v| username.set(v) }
                                    }
                                }
                                div { class: "g-in",
                                    Field { label: "Password",
                                        div { class: "pw-wrap",
                                            TextInput { value: password(), password: !show_pw(), oninput: move |v| password.set(v) }
                                            button {
                                                class: "pw-eye",
                                                r#type: "button",
                                                "aria-label": if show_pw() { "Hide password" } else { "Show password" },
                                                onclick: move |_| show_pw.set(!show_pw()),
                                                Icon { i: if show_pw() { I::EyeOff } else { I::Eye }, size: 16 }
                                            }
                                        }
                                    }
                                }
                            } else {
                                p { class: "gate-sub g-in", "{code_label}" }
                                if code_boxes {
                                    div { class: "otp g-in",
                                        for i in 0..6usize {
                                            span { key: "{i}", class: "otp-box", "data-on": "{i == digits.len().min(5)}", "data-full": "{i < digits.len()}",
                                                if let Some(c) = digits.get(i) { "{c}" }
                                            }
                                        }
                                        input {
                                            class: "otp-in",
                                            r#type: "text",
                                            inputmode: "numeric",
                                            maxlength: "6",
                                            autofocus: true,
                                            autocomplete: "off",
                                            "aria-label": "Verification code",
                                            value: "{code}",
                                            oninput: move |e| {
                                                let v: String = e.value().chars().filter(char::is_ascii_digit).take(6).collect();
                                                let full = v.len() == 6;
                                                code.set(v);
                                                if full {
                                                    submit_code(());
                                                }
                                            },
                                        }
                                    }
                                } else {
                                    div { class: "g-in",
                                        TextInput { value: code(), autofocus: true, maxlength: 16, oninput: move |v| code.set(v) }
                                    }
                                }
                            }
                            if let Some(e) = error() {
                                p { class: "gate-error", role: "alert", "{e}" }
                            }
                            div { class: "btns gate-btns g-in",
                                Button { submit: true, disabled: working(),
                                    if working() { span { class: "spinner sm" } } else { Icon { i: I::LogIn } }
                                    if working() { if creds { "Signing in…" } else { "Verifying…" } } else if creds { "Log in" } else { "Verify" }
                                }
                                if !creds {
                                    Button { variant: Variant::Outline, onclick: move |_| { pending.set(None); code.set(String::new()); error.set(None); stage.set(Stage::Creds); }, "Back" }
                                }
                            }
                        }
                    }
                    div { class: "gate-foot g-in",
                        span { class: "net-chip", "data-ok": "{health().map_or(\"wait\".to_string(), |h| h.to_string())}",
                            span { class: "net-dot" }
                            match health() {
                                None => "Checking VRChat…",
                                Some(true) => "VRChat is online",
                                Some(false) => "VRChat is unreachable",
                            }
                        }
                        if creds && offline_none {
                            span {
                                "VRChat's guidelines tell apps not to ask for this login. "
                                a { class: "gate-link", href: "#", onclick: move |ev| { ev.prevent_default(); crate::online::open_legal("terms#vrchat"); }, "What this means" }
                            }
                        }
                        span { "Not affiliated with VRChat Inc.  ·  v{version}" }
                    }
                }
                aside { class: "gate-side",
                    div { class: "gate-side-mark", Icon { i: I::Logo, size: 84 } }
                    h2 { "Same instance, every time." }
                    p { class: "gate-sub", "Waypoint puts your friends into the same VRChat instance, so nobody hunts for an invite." }
                    ul { class: "gate-points",
                        li { span { class: "gp-ico", Icon { i: I::Users, size: 16 } } "Hubs for each group of friends" }
                        li { span { class: "gp-ico", Icon { i: I::Play, size: 16 } } "Launch or join in one tap" }
                        li { span { class: "gp-ico", Icon { i: I::Lock, size: 16 } } "Your password is never stored" }
                    }
                }
            }
            }
        }
    }
}

// ======================= settings =======================

#[component]
fn SettingsPage() -> Element {
    let mut store = use_context::<AppStore>();
    let tab = (store.settings_tab)();
    let mut tabs: Vec<(SettingsTab, &'static str)> = vec![
        (SettingsTab::Launch, "Launch"),
        (SettingsTab::Appearance, "Appearance"),
        (SettingsTab::Privacy, "Privacy"),
        (SettingsTab::Account, "Account"),
    ];
    if store.wp.read().developer {
        tabs.push((SettingsTab::Admin, "Admin"));
    }
    tabs.push((SettingsTab::About, "About"));
    let pos = tabs.iter().position(|(t, _)| *t == tab).unwrap_or(0);
    let idx = pos;
    // the panel enters from the side of the tab that was picked
    let dir = crate::ui::use_direction(pos);
    rsx! {
        TopBar { title: "Settings",
            Button { variant: Variant::Outline, title: "Back", onclick: move |_| store.page.set((store.back_page)()),
                Icon { i: I::ArrowLeft } span { class: "btn-t", "Back" }
            }
        }
        div { class: "settings",
            nav { class: "s-tabs", "aria-label": "Settings sections",
                for (t, label) in tabs {
                    button {
                        key: "{label}",
                        class: "s-tab",
                        r#type: "button",
                        "data-active": "{tab == t}",
                        onclick: move |_| store.settings_tab.set(t),
                        "{label}"
                    }
                }
            }
            for idx in std::iter::once(idx) {
            div { key: "{idx}", class: "s-panel tab-anim", style: "--dir: {dir}",
                match tab {
                    SettingsTab::Launch => rsx! { LaunchSettings {} },
                    SettingsTab::Appearance => rsx! { AppearanceSettings {} },
                    SettingsTab::Privacy => rsx! { crate::online::PrivacySettings {} },
                    SettingsTab::Account => rsx! { AccountSettings {} },
                    SettingsTab::Admin => rsx! { crate::online::AdminSettings {} },
                    SettingsTab::About => rsx! { AboutSettings {} },
                }
            }
            }
        }
    }
}

#[component]
fn LaunchSettings() -> Element {
    let store = use_context::<AppStore>();
    let boot = store.cfg.read().boot.clone();
    let mut autostart = use_signal(vrcwaypoint::sys::autostart_enabled);

    let params_summary = {
        let n = boot.params.len();
        match n {
            0 => "None. VRChat's own defaults.".to_string(),
            1..=3 => boot
                .params
                .keys()
                .filter_map(|id| vrcwaypoint::launch::param(id).map(|p| p.label))
                .collect::<Vec<_>>()
                .join(", "),
            _ => format!("{n} parameters on."),
        }
    };
    rsx! {
        div { class: "s-cols",
            div { class: "s-col",
                Sec { title: "VRChat start-up",
                    Row { title: "Desktop mode", desc: "Start without VR (--no-vr).",
                        Switch {
                            checked: boot.desktop,
                            label: "Desktop mode",
                            onchange: move |v: bool| {
                                if let Err(e) = store.update_cfg(|c| { c.boot.desktop = v; Ok(()) }) {
                                    store.toast(e, true);
                                }
                            },
                        }
                    }
                    if !boot.desktop {
                        Row { title: "Shrink the game window in VR", desc: "Makes VRChat's desktop window as small as Windows allows.",
                            Switch {
                                checked: boot.shrink_vr_window,
                                label: "Shrink the game window in VR",
                                onchange: move |v: bool| {
                                    if let Err(e) = store.update_cfg(|c| { c.boot.shrink_vr_window = v; Ok(()) }) {
                                        store.toast(e, true);
                                    }
                                },
                            }
                        }
                    }
                    Row { title: "Return after a crash", desc: "Offer to start VRChat again in the same instance.",
                        Switch {
                            checked: boot.crash_return,
                            label: "Return after a crash",
                            onchange: move |v: bool| {
                                if let Err(e) = store.update_cfg(|c| { c.boot.crash_return = v; Ok(()) }) {
                                    store.toast(e, true);
                                }
                            },
                        }
                    }
                    Row { title: "Additional startup parameters", desc: params_summary,
                        Button { variant: Variant::Outline, size: Size::Sm, onclick: move |_| store.params_open.clone().set(true), "Edit" }
                    }
                }
                Sec { title: "Waypoint",
                    Row { title: "Start with Windows", desc: "Starts hidden in the tray.",
                        Switch {
                            checked: autostart(),
                            label: "Start with Windows",
                            onchange: move |v: bool| match vrcwaypoint::sys::set_autostart(v) {
                                Ok(()) => autostart.set(v),
                                Err(e) => store.toast(e, true),
                            },
                        }
                    }
                }
            }
            div { class: "s-col",
                SteamSection {}
                LaunchPreview {}
            }
        }
    }
}

/// What Launch will do: where it goes and which startup parameters it adds.
#[component]
fn LaunchPreview() -> Element {
    let store = use_context::<AppStore>();
    let cfg = store.cfg.read();
    let hub = main_hub(&cfg).map(|(l, _)| l);
    let args = vrcwaypoint::launch::BootOptions {
        desktop: cfg.boot.desktop,
        params: cfg.boot.params.clone(),
    }
    .args();
    let vr = !cfg.boot.desktop;
    let shrink = vr && cfg.boot.shrink_vr_window;
    let procs = *store.procs.read();
    let params = args.join(" ");
    rsx! {
        Sec { title: "When you press Launch",
            Kv { label: "Goes to",
                match hub {
                    Some(h) => rsx! { "{h}" },
                    None => rsx! { span { class: "s-mut", "No main hub" } },
                }
            }
            Kv { label: "Mode", if vr { "VR" } else { "Desktop" } if shrink { " (small window)" } }
            Kv { label: "Startup parameters",
                if args.is_empty() {
                    span { class: "s-mut", "None. VRChat's own defaults." }
                } else {
                    span { class: "mono selectable", title: "{params}", "{params}" }
                }
            }
            Kv { label: "Steam",
                span { class: "s-state", "data-tone": if procs.steam { "ok" } else { "off" }, span { class: "s-dot" }
                    if procs.steam { "Running" } else { "Closed, Launch starts it first" }
                }
            }
            Kv { label: "VRChat",
                span { class: "s-state", "data-tone": if procs.vrchat { "ok" } else { "off" }, span { class: "s-dot" }
                    if procs.vrchat { "Running, Launch joins in it" } else { "Not running" }
                }
            }
        }
    }
}

#[component]
fn SteamSection() -> Element {
    let store = use_context::<AppStore>();
    let mut confirm = use_signal(|| None::<bool>);
    let busy = (store.busy)();
    let steam_msg = (store.steam_msg)();
    let pending = (store.steam_pending)();
    let managed = !store.cfg.read().steam.backups.is_empty();
    let main = main_hub(&store.cfg.read());
    let has_active = main
        .as_ref()
        .is_some_and(|(_, loc)| Instance::parse_location(loc).is_ok());
    let crew = main
        .map(|(label, _)| label)
        .unwrap_or_else(|| "No main hub".into());
    let steam_open = store.procs.read().steam;
    let sync = store.cfg.read().steam.sync;
    let live = store.cfg.read().steam.live == Some(true);
    let can_start = crate::starter::available();
    let starter = crate::starter::chosen(&store.cfg.read());
    let mut info = use_signal(|| false);
    let account = use_resource(|| async {
        bg(|| -> Option<(String, String, Option<String>)> {
            let st = vrcwaypoint::steam::Steam::locate(None).ok()?;
            let accounts = st.accounts().ok()?;
            let cfg = vrcwaypoint::config::Config::load().ok()?;
            let (a, _) = vrcwaypoint::steam::pick_account(&accounts, None, &cfg).ok()?;
            Some((
                a.persona.clone().unwrap_or_else(|| "Steam account".into()),
                a.id.to_string(),
                st.avatar_data_url(a.id),
            ))
        })
        .await
    });
    let (acc_name, acc_id, acc_pic) = match &*account.read() {
        Some(Some((n, i, pic))) => (n.clone(), format!("ID {i}"), pic.clone()),
        Some(None) => ("No Steam account found".to_string(), String::new(), None),
        None => ("Looking…".to_string(), String::new(), None),
    };
    let steam_line = if pending.is_some() && steam_open {
        if starter {
            "The starter is set up the moment Steam closes. That is needed once.".to_owned()
        } else {
            "The change is written the moment Steam closes.".to_owned()
        }
    } else if managed && has_active {
        format!("Play in Steam starts VRChat in \"{crew}\".")
    } else if has_active {
        "Play in Steam still starts VRChat on its own. Write now to send it to your hub.".to_owned()
    } else {
        "Play in Steam starts VRChat on its own until you pick a main hub.".to_owned()
    };
    let initial = acc_name
        .chars()
        .next()
        .unwrap_or('S')
        .to_uppercase()
        .to_string();
    rsx! {
        section { class: "s-sec",
            h3 { class: "s-h", "Steam Play button"
                em { "Waypoint never closes Steam." }
                button {
                    class: "help-btn",
                    r#type: "button",
                    "aria-label": "How live updates work",
                    "aria-expanded": "{info()}",
                    "data-on": "{info()}",
                    onclick: move |_| info.set(!info()),
                    Icon { i: I::CircleHelp, size: 16 }
                }
            }
            div { class: "s-card",
            if info() {
                div { class: "info-pop",
                    if can_start {
                        p { b { "With the starter: " } "{STARTER_WHAT} {STARTER_ONCE}" }
                        p { b { "Without it: " } "Waypoint writes each hub into Steam's launch options, and that waits until Steam closes." }
                    } else {
                        p { "Normally a change waits and is written the moment Steam closes. That needs nothing special." }
                    }
                    if !starter {
                        p { b { "Change it while Steam is open: " } "written at once, after one Steam restart. {LIVE_RISK}" }
                    }
                }
            }
            div { class: "steam-flow",
                div { class: "flow-node",
                    span { class: "flow-ico",
                        if let Some(src) = acc_pic.clone() {
                            img { src: "{src}", alt: "" }
                        } else {
                            "{initial}"
                        }
                    }
                    div { class: "flow-text",
                        span { class: "flow-k", "Steam account" }
                        span { class: "flow-name", "{acc_name}" }
                        if !acc_id.is_empty() { span { class: "flow-sub", "{acc_id}" } }
                    }
                }
                span { class: "flow-arrow", Icon { i: I::Play, size: 14 } }
                div { class: "flow-node",
                    span { class: "flow-ico hub", Icon { i: I::Globe, size: 16 } }
                    div { class: "flow-text",
                        span { class: "flow-k", "Play goes to" }
                        span { class: "flow-name", "{crew}" }
                    }
                }
                if pending.is_some() && steam_open {
                    span { class: "chip-state wait", span { class: "dot" } "Waiting for Steam" }
                } else if managed && has_active {
                    span { class: "chip-state ok", span { class: "dot" } "Set" }
                } else {
                    span { class: "chip-state", span { class: "dot" } "Not set yet" }
                }
            }
            div { class: "s-rows",
                if can_start {
                    Row { title: "Waypoint starter (recommended)", desc: "Play goes to the hub you are in, right after you switch, also while Steam is open. Set up once, no open port.",
                        Switch {
                            checked: starter,
                            label: "Use Waypoint's starter for Steam's Play button",
                            onchange: move |v: bool| choose_starter(store, v),
                        }
                    }
                }
                Row { title: "Keep it up to date", desc: "Updates as soon as you join, switch or leave a hub, or change the start-up options.",
                    Switch {
                        checked: sync,
                        label: "Keep Steam's Play button up to date",
                        onchange: move |v: bool| {
                            match store.update_cfg(|c| { c.steam.sync = v; Ok(()) }) {
                                Ok(()) if v => steam_action(store, true, false),
                                Ok(()) => {}
                                Err(e) => store.toast(e, true),
                            }
                        },
                    }
                }
                // the starter does the same without a port
                if !starter {
                    Row { title: "Change it while Steam is open", desc: "Off is safer. On keeps a port open that any program on this PC could use to control Steam.",
                        Switch {
                            checked: live,
                            label: "Change the Play button while Steam is open",
                            onchange: move |v: bool| if v { store.steam_ask.clone().set(Some(SteamAsk::TurnOn)) } else { choose_live(store, false) },
                        }
                    }
                }
            }
            div { class: "steam-actions",
                Button { variant: Variant::Secondary, size: Size::Sm, disabled: busy.is_some() || !has_active, onclick: move |_| steam_action(store, true, false), "Write now" }
                Button { variant: Variant::Outline, size: Size::Sm, disabled: busy.is_some() || !managed, title: "Your own launch options go back into Steam, and Waypoint leaves them alone", onclick: move |_| steam_restore(store), "Restore my options" }
                if has_active {
                    Button { variant: Variant::Outline, size: Size::Sm, disabled: busy.is_some(), title: "No main hub: Launch has nothing to start and Steam gets your own options back", onclick: move |_| clear_main_hub(store), "Clear main hub" }
                }
            }
            if let (Some(apply), true) = (pending, steam_open) {
                div { class: "s-rows",
                    Row {
                        title: if apply { "Waiting for Steam to close" } else { "Restore waits for Steam to close" },
                        desc: "Close Steam whenever you like and it's written right away. Or restart Steam now; Waypoint asks first.",
                        if confirm().is_some() {
                            div { class: "row-actions",
                                Button { variant: Variant::Outline, size: Size::Sm, onclick: move |_| confirm.set(None), "Cancel" }
                                Button { size: Size::Sm, onclick: move |_| { confirm.set(None); steam_action(store, apply, true); }, "Yes, restart Steam" }
                            }
                        } else {
                            div { class: "row-actions",
                                Button { variant: Variant::Outline, size: Size::Sm, onclick: move |_| { let mut p = store.steam_pending; p.set(None); }, "Cancel change" }
                                Button { variant: Variant::Secondary, size: Size::Sm, disabled: busy.is_some(), onclick: move |_| confirm.set(Some(apply)), "Restart Steam now" }
                            }
                        }
                    }
                }
            }
            if confirm().is_some() {
                p { class: "warn-msg", "Steam will close and open again in a few seconds. Games started through Steam may close too." }
            }
            if let Some(b) = busy {
                p { class: "s-note", "{b}" }
            }
            if let Some((m, err)) = steam_msg {
                p { class: if err { "s-note err" } else { "s-note ok-msg" },
                    Icon { i: if err { I::TriangleAlert } else { I::Check }, size: 14 }
                    span { "{m}" }
                }
            } else if busy.is_none() {
                p { class: "s-note",
                    Icon { i: I::Info, size: 14 }
                    span { "{steam_line}" }
                }
            }
            }
        }
    }
}

#[component]
fn AccountSettings() -> Element {
    let store = use_context::<AppStore>();
    let user = store.user.read().clone();
    let vrchat = store.procs.read().vrchat;
    // Pictures refresh by themselves: when this page opens and every 5 minutes while it is open.
    use_hook(move || {
        spawn(async move {
            loop {
                let fresh = bg(|| {
                    vrcapi::Client::from_store()
                        .and_then(|mut c| c.current_user().map(|u| c.with_profile_pictures(u).info))
                        .ok()
                })
                .await;
                if let Some(info) = fresh {
                    let changed = store.user.peek().as_ref().is_some_and(|u| {
                        u.image != info.image || u.banner != info.banner || u.avatar != info.avatar
                    });
                    if changed {
                        bg(images::clear_cache).await;
                        let mut epoch = PIC_EPOCH.signal();
                        epoch += 1;
                    }
                    let mut user = store.user;
                    user.set(Some(info));
                }
                tokio::time::sleep(std::time::Duration::from_secs(300)).await;
            }
        });
    });
    rsx! {
        match user {
            Some(u) => {
                let p = if vrchat { Presence::InGame } else { Presence::Offline };
                let status = match u.status.as_str() {
                    "join me" => "Join Me",
                    "ask me" => "Ask Me",
                    "busy" => "Do Not Disturb",
                    "offline" => "Offline",
                    _ => "Online",
                };
                rsx! {
                    div { class: "s-cols",
                        div { class: "s-col",
                            Sec { title: "Profile",
                                div { class: "s-profile",
                                    Avatar { image: u.picture(), name: u.display_name.clone(), size: 56, status: status_class(&u.status, p) }
                                    div { class: "s-tx",
                                        div { class: "s-name", "{u.display_name}" }
                                        div { class: "s-d", "{status}" if !u.status_description.is_empty() { " · {u.status_description}" } }
                                        div { class: "s-d mono selectable ellip", "{u.id}" }
                                    }
                                    Button { variant: Variant::Outline, size: Size::Sm, onclick: move |_| logout(store), Icon { i: I::LogOut } "Log out" }
                                }
                            }
                            crate::online::AccountHubs {}
                        }
                        div { class: "s-col",
                            crate::online::Connections {}
                            crate::online::DangerZone {}
                            if let Some(e) = images::last_error() {
                                p { class: "set-note selectable", "Last picture problem: {e}" }
                            }
                        }
                    }
                }
            }
            None => rsx! {},
        }
    }
}

#[component]
fn AboutSettings() -> Element {
    let store = use_context::<AppStore>();
    let me = vrcwaypoint::update::current();
    let st = store.update.read().clone();
    let auto = store.cfg.read().updates.auto;
    let from_source = updater::from_source();
    let (tone, title, desc) = match &st {
        UpdateState::Off(why) => ("off", "Updates are off".to_string(), why.clone()),
        UpdateState::Available { commit } => (
            "accent",
            "An update is available".to_string(),
            commit.subject.clone(),
        ),
        UpdateState::Idle if !auto => ("off", "Updates are off".to_string(), String::new()),
        UpdateState::Idle => (
            "ok",
            "Updates are on".to_string(),
            "VRC Waypoint looks for a newer version every 5 minutes.".to_string(),
        ),
        UpdateState::Checking => (
            "busy",
            "Checking for updates".to_string(),
            "Asking GitHub which version is newest.".to_string(),
        ),
        UpdateState::UpToDate => (
            "ok",
            "You're up to date".to_string(),
            if updater::mode() == updater::Mode::Release {
                "This is the newest published version."
            } else {
                "This is the newest version on the develop branch."
            }
            .to_string(),
        ),
        UpdateState::Building { pct, .. } => (
            "busy",
            "Updating".to_string(),
            format!("{}% done", *pct as u32),
        ),
        UpdateState::Ready { .. } => (
            "accent",
            "An update is ready".to_string(),
            "Restart to use it.".to_string(),
        ),
        UpdateState::Installing => ("busy", "Restarting".to_string(), String::new()),
        UpdateState::Failed { error, .. } => {
            ("bad", "The last update failed".to_string(), error.clone())
        }
    };
    let off = matches!(st, UpdateState::Off(_));
    let busy = st.busy();
    let commit_line = if me.is_local() {
        "Unknown (built without Git)".to_string()
    } else {
        me.build.chars().take(12).collect::<String>()
    };
    let channel = if me.is_local() {
        "Local build"
    } else if vrcwaypoint::sys::is_dev() {
        "Development"
    } else {
        "Stable"
    };
    rsx! {
        div { class: "s-cols s-even",
            div { class: "s-col",
                Sec { title: "Version",
                    div { class: "s-row s-app",
                        span { class: "s-mark", Icon { i: I::Logo, size: 30 } }
                        div { class: "s-tx",
                            div { class: "s-name", "VRC Waypoint" }
                            div { class: "s-d", "Gather your friends in one VRChat instance." }
                        }
                    }
                    div { class: "s-row",
                        div { class: "s-tx",
                            div { class: "s-state s-t", "data-tone": "{tone}",
                                if tone == "busy" { span { class: "spinner sm" } } else { span { class: "s-dot" } }
                                "{title}"
                            }
                            if tone != "ok" && !desc.is_empty() { div { class: "s-d ellip", title: "{desc}", "{desc}" } }
                        }
                        // a copy that can't update itself has nothing to check
                        match &st {
                            UpdateState::Off(_) => rsx! {},
                            UpdateState::Building { .. } => rsx! {
                                Button { variant: Variant::Outline, size: Size::Sm, onclick: move |_| updater::cancel(store), "Cancel" }
                            },
                            UpdateState::Available { .. } | UpdateState::Failed { commit: Some(_), .. } => rsx! {
                                Button { size: Size::Sm, onclick: move |_| updater::update_now(store),
                                    Icon { i: I::Download, size: 14 }
                                    "Update"
                                }
                            },
                            UpdateState::Ready { .. } => rsx! {
                                Button { size: Size::Sm, onclick: move |_| updater::install(store), "Restart" }
                            },
                            _ => rsx! {
                                Button {
                                    variant: Variant::Outline,
                                    size: Size::Sm,
                                    disabled: busy,
                                    onclick: move |_| { spawn(updater::check(store)); },
                                    Icon { i: I::RefreshCw, size: 14 }
                                    "Check"
                                }
                            },
                        }
                    }
                    if !off {
                        Kv { label: "Automatic updates",
                            Switch { checked: auto, label: "Automatic updates", onchange: move |v| updater::set_auto(store, v) }
                        }
                    }
                    Kv { label: "Version", span { class: "selectable", "{me.version}" } }
                    Kv { label: "Channel", "{channel}" }
                    Kv { label: "Commit", span { class: "mono selectable", "{commit_line}" } }
                    Kv { label: "Log file",
                        Button { variant: Variant::Outline, size: Size::Sm, onclick: move |_| updater::open_log(), "Open" }
                    }
                    if updater::can_choose_source() {
                        Kv { label: "Build updates on this PC",
                            Switch { checked: from_source, label: "Build updates on this PC (needs Git and Rust)", onchange: move |v| updater::set_from_source(store, v) }
                        }
                    }
                    UpdateToken {}
                }
                StatusCard {}
            }
            div { class: "s-col",
                Sec { title: "Help and links",
                    LinkRow { icon: I::MessageCircle, title: "Discord", desc: "Need help? Join the community.", action: "Join", url: "https://discord.gg/kBvcwRaCdw" }
                    LinkRow { icon: I::Globe, title: "Website", desc: "vrchat.rezzyowo.net", action: "Open", url: "https://vrchat.rezzyowo.net/" }
                    LinkRow { icon: I::Link, title: "Source code", desc: "See how Waypoint is made, on GitHub.", action: "Open", url: "https://github.com/RezzyOwO/vrc-waypoint" }
                    Row { icon: I::Lock, title: "Privacy and terms", desc: "What is stored, and the rules.",
                        div { class: "s-duo",
                            LegalButton { label: "Privacy", page: "privacy" }
                            LegalButton { label: "Terms", page: "terms" }
                        }
                    }
                    Row { icon: I::FileText, title: "Imprint and licences", desc: "Who runs Waypoint, and what is in it.",
                        div { class: "s-duo",
                            LegalButton { label: "Imprint", page: "imprint" }
                            Button {
                                variant: Variant::Outline,
                                size: Size::Sm,
                                onclick: move |_| {
                                    if let Err(e) = crate::notices::open() {
                                        store.toast(e, true);
                                    }
                                },
                                "Licences"
                            }
                        }
                    }
                    LinkRow { icon: I::BookOpen, title: "VRChat API docs", desc: "The community docs this app is built on.", action: "Open", url: "https://vrchat.community" }
                    p { class: "s-note s-foot", "Made with Dioxus and Rust. Not affiliated with VRChat Inc.; VRC Waypoint uses VRChat's unofficial API with your own login, like VRCX." }
                }
                SupportCard {}
            }
        }
    }
}

/// About > Support: who makes Waypoint and how to support it, in a moving rainbow border
/// (it stands still when animations are off).
#[component]
fn SupportCard() -> Element {
    let perks = [
        (I::Server, "Server", "Keeps Waypoint running"),
        (I::Sparkles, "Updates", "Pays for features and fixes"),
        (I::Lock, "Free for all", "No ads or tracking"),
    ];
    rsx! {
        Sec { title: "Support", class: "s-support",
            div { class: "s-dev",
                span { class: "s-devav", DevAvatar {} em { Icon { i: I::Heart, size: 10 } } }
                div { class: "s-tx",
                    div { class: "s-name", "RezzyOwO" }
                    div { class: "s-d", "Developer of VRC Waypoint" }
                }
            }
            p { class: "s-msg", "If you want to support my projects, consider supporting me." }
            div { class: "s-perks",
                for (icon, title, desc) in perks {
                    div { key: "{title}", class: "s-perk",
                        Icon { i: icon, size: 15 }
                        div { class: "s-t", "{title}" }
                        div { class: "s-d", "{desc}" }
                    }
                }
            }
            div { class: "s-cta",
                button {
                    class: "s-patreon",
                    r#type: "button",
                    onclick: move |_| updater::open_url("https://www.patreon.com/cw/RezzyOwO"),
                    Icon { i: I::Heart, size: 14 }
                    "Support on Patreon"
                    Icon { i: I::ExternalLink, size: 13 }
                }
            }
        }
    }
}

/// The developer's picture, loaded from GitHub through the picture cache (`/img/dev-avatar`).
#[component]
fn DevAvatar() -> Element {
    let mut failed = use_signal(|| false);
    rsx! {
        div { class: "ab-dev-av",
            span { "R" }
            if !failed() {
                img { src: "/img/{images::DEV_AVATAR_KEY}", alt: "", draggable: "false", onerror: move |_| failed.set(true) }
            }
        }
    }
}

#[component]
fn LinkRow(
    icon: I,
    title: &'static str,
    desc: &'static str,
    action: &'static str,
    url: &'static str,
) -> Element {
    rsx! {
        Row { icon, title, desc,
            Button { variant: Variant::Outline, size: Size::Sm, onclick: move |_| updater::open_url(url), "{action}" Icon { i: I::ExternalLink, size: 13 } }
        }
    }
}

/// Opens one of the legal pages of the Waypoint server.
#[component]
fn LegalButton(label: &'static str, page: &'static str) -> Element {
    rsx! {
        Button { variant: Variant::Outline, size: Size::Sm, onclick: move |_| crate::online::open_legal(page), "{label}" Icon { i: I::ExternalLink, size: 13 } }
    }
}

/// Theme picker cards: id, name, description, and the colours of the small preview
/// (background, panel, hairline, accent). The real colours live in style.css.
const THEME_CARDS: [(&str, &str, &str, &str, &str, &str, &str); 7] = [
    (
        "charcoal",
        "Charcoal",
        "Dark grey, pearl accent",
        "#121214",
        "#252528",
        "#2e2e32",
        "#f5f7ff",
    ),
    (
        "midnight",
        "Midnight",
        "Deep navy, cool blue accent",
        "#0e1118",
        "#202636",
        "#293043",
        "#8fb0ff",
    ),
    (
        "mocha",
        "Mocha",
        "Warm brown, sand accent",
        "#14110f",
        "#29231e",
        "#332c26",
        "#e8c9a0",
    ),
    (
        "onyx",
        "Onyx",
        "True black, silver-blue accent",
        "#000000",
        "#17181b",
        "#212327",
        "#a9b8d6",
    ),
    (
        "forest",
        "Forest",
        "Dark green, sage accent",
        "#0d1310",
        "#1e2a23",
        "#27352d",
        "#b4d6b0",
    ),
    (
        "rosewood",
        "Rosewood",
        "Dark wine, rose accent",
        "#150f11",
        "#2b1f23",
        "#37282d",
        "#f0b4bf",
    ),
    (
        "violet",
        "Violet",
        "Dark plum, lilac accent",
        "#121019",
        "#262236",
        "#312c45",
        "#c7b2ff",
    ),
];

#[component]
fn AppearanceSettings() -> Element {
    let store = use_context::<AppStore>();
    let ui = store.cfg.read().ui.clone();
    // setting the current state again tells whether this Windows version can do it
    let can_glass = use_hook(|| crate::glass::set(&window(), ui.glass));
    let set = move |f: Box<dyn FnOnce(&mut vrcwaypoint::config::UiPrefs)>| {
        if let Err(e) = store.update_cfg(|c| {
            f(&mut c.ui);
            Ok(())
        }) {
            store.toast(e, true);
        }
    };
    rsx! {
        Sec { title: "Theme", note: "Changes apply right away.",
            div { class: "theme-grid", role: "radiogroup", "aria-label": "App theme",
                for (id, name, desc, bg, panel, line, accent) in THEME_CARDS {
                    {
                        let on = vrcwaypoint::config::theme_or_default(&ui.theme) == id;
                        rsx! {
                            button {
                                key: "{id}",
                                class: "theme-card",
                                role: "radio",
                                "aria-checked": "{on}",
                                "data-on": "{on}",
                                onclick: move |_| set(Box::new(move |u| u.theme = id.to_string())),
                                div { class: "theme-prev", style: "background: {bg}; box-shadow: inset 0 0 0 1px {line};",
                                    span { class: "theme-side", style: "background: {panel};" }
                                    span { class: "theme-main",
                                        span { class: "theme-bar", style: "background: {panel};" }
                                        span { class: "theme-bar short", style: "background: {panel};" }
                                        span { class: "theme-dot", style: "background: {accent};" }
                                    }
                                }
                                div { class: "theme-name", "{name}" }
                                div { class: "theme-desc", "{desc}" }
                            }
                        }
                    }
                }
            }
        }
        Sec { title: "Window",
            Row { title: "Opacity", desc: "See the desktop through the window. Text and pictures stay solid.",
                div { class: "slider",
                    input {
                        r#type: "range",
                        min: "{vrcwaypoint::config::MIN_OPACITY}",
                        max: "100",
                        step: "5",
                        value: "{ui.opacity_pct()}",
                        "aria-label": "Window opacity",
                        oninput: move |e| {
                            if let Ok(v) = e.value().parse::<u8>() {
                                set(Box::new(move |u| u.opacity = v));
                            }
                        },
                    }
                    span { class: "slider-val", "{ui.opacity_pct()}%" }
                }
            }
            Row {
                title: "Frosted glass",
                desc: if can_glass { "Blurs the desktop behind the window. Lower the opacity to see more of it." } else { "Needs Windows 11, version 22H2 or later." },
                if can_glass {
                    Switch {
                        checked: ui.glass,
                        label: "Frosted glass",
                        onchange: move |v: bool| set(Box::new(move |u| u.set_glass(v))),
                    }
                } else {
                    span { class: "s-mut", "Not available" }
                }
            }
        }
        Sec { title: "Motion",
            Row { title: "Animations", desc: "Smooth transitions and counting numbers. Also off when Windows asks for less motion.",
                Switch {
                    checked: ui.animations,
                    label: "Animations",
                    onchange: move |v: bool| set(Box::new(move |u| u.animations = v)),
                }
            }
        }
    }
}

/// 1 = Jan 1 1970 based day number to (year, month, day), proleptic Gregorian.
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn day_label(days: i64) -> String {
    const M: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let (_, m, d) = civil(days);
    format!("{} {d}", M[(m - 1) as usize])
}

/// "Dec 3, 2026" for a day number (days since Jan 1 1970).
fn date_label(days: i64) -> String {
    let (y, _, _) = civil(days);
    format!("{}, {y}", day_label(days))
}

/// About > Status: the Waypoint server, VRChat's API, Discord and the 30 day uptime.
#[component]
fn StatusCard() -> Element {
    let store = use_context::<AppStore>();
    let st = store.status.read().clone();
    let wp = store.wp.read().clone();
    let (s_tone, s_line) = st.server_line();
    let tone = |t: crate::status::Tone| t.attr();
    let (v_tone, v_line) = match st.vrchat {
        None => ("wait", "Checking"),
        Some(true) => ("ok", "Online"),
        Some(false) => ("down", "Not answering"),
    };
    let discord = if wp.discord.is_empty() {
        store.cfg.read().server.discord.clone().unwrap_or_default()
    } else {
        wp.discord.clone()
    };
    let (d_tone, d_line) = if discord.is_empty() {
        ("warn", "Not linked".to_owned())
    } else {
        ("ok", "Linked".to_owned())
    };
    let rpc_on = store.cfg.read().discord.enabled;
    let (r_tone, r_line) = match (rpc_on, st.rpc) {
        (false, _) => ("off", "Off"),
        (true, true) => ("ok", "Connected"),
        (true, false) => ("idle", "Waiting"),
    };
    let reading = st.server.as_ref().and_then(|s| s.as_ref().ok()).cloned();
    let maintenance = reading
        .as_ref()
        .is_some_and(|r| r.status.level == vrcwaypoint_shared::status::Level::Maintenance);
    let down = matches!(st.server, Some(Err(_)));
    let (head_tone, head) = match (s_tone, st.vrchat) {
        (crate::status::Tone::Wait, _) => ("wait", "Checking"),
        (crate::status::Tone::Down, _) => ("down", "Waypoint is not reachable"),
        (crate::status::Tone::Warn, _) => (
            "warn",
            if maintenance {
                "Maintenance"
            } else {
                "Running slowly"
            },
        ),
        (crate::status::Tone::Ok, Some(false)) => ("warn", "VRChat is not answering"),
        (crate::status::Tone::Ok, _) => ("ok", "All systems operational"),
    };
    let rtt = reading
        .as_ref()
        .map(|r| format!("{} ms · ", r.rtt_ms))
        .unwrap_or_default();
    let server_sub = if st.last_sync > 0 {
        format!("{rtt}{}", crate::status::ago(st.last_sync))
    } else {
        rtt.trim_end_matches(' ')
            .trim_end_matches('·')
            .trim_end()
            .to_owned()
    };
    let uptime = reading.as_ref().and_then(|r| r.status.uptime_pct);
    let today = crate::status::now().div_euclid(86_400);
    let ticks: Vec<(String, &'static str)> = reading
        .as_ref()
        .map(|r| {
            let n = r.status.days.len() as i64;
            r.status
                .days
                .iter()
                .enumerate()
                .map(|(i, d)| {
                    let day = today - (n - 1 - i as i64);
                    let (cls, txt) = match d {
                        None => ("none", "No data".to_owned()),
                        Some(p) if *p >= 99.5 => ("ok", format!("{p}%")),
                        Some(p) if *p >= 95.0 => ("warn", format!("{p}%")),
                        Some(p) => ("down", format!("{p}%")),
                    };
                    (format!("{} · {txt}", day_label(day)), cls)
                })
                .collect()
        })
        .unwrap_or_default();
    let dash = || "\u{2013}".to_owned();
    let details: [(&str, String); 6] = [
        (
            "Response time",
            reading
                .as_ref()
                .map_or_else(dash, |r| format!("{} ms", r.rtt_ms)),
        ),
        (
            "Database check",
            reading
                .as_ref()
                .filter(|r| r.status.checked_at > 0)
                .map_or_else(dash, |r| format!("{} ms", r.status.check_ms)),
        ),
        (
            "Last server check",
            reading
                .as_ref()
                .filter(|r| r.status.checked_at > 0)
                .map_or_else(dash, |r| crate::status::ago(r.status.checked_at)),
        ),
        (
            "Last hub sync",
            if st.last_sync > 0 {
                crate::status::ago(st.last_sync)
            } else {
                "Not yet".to_owned()
            },
        ),
        (
            "Watched since",
            reading
                .as_ref()
                .filter(|r| r.status.since > 0)
                .map_or_else(dash, |r| date_label(r.status.since.div_euclid(86_400))),
        ),
        ("Your VRChat login", "Only sent to VRChat".to_owned()),
    ];
    let services: [(I, &str, String, &str, String); 4] = [
        (I::Server, "Waypoint", s_line, tone(s_tone), server_sub),
        (
            I::Globe,
            "VRChat API",
            v_line.to_owned(),
            v_tone,
            String::new(),
        ),
        (I::MessageCircle, "Discord", d_line, d_tone, discord),
        (
            I::Radio,
            "Rich Presence",
            r_line.to_owned(),
            r_tone,
            if rpc_on && !st.rpc {
                "Open the Discord app".to_owned()
            } else {
                String::new()
            },
        ),
    ];
    rsx! {
        Sec { title: "Status", class: "s-status",
            div { class: "s-sthead",
                span { class: "s-state s-big", "data-tone": "{head_tone}", span { class: "s-dot" } }
                div { class: "s-tx",
                    div { class: "s-name", "{head}" }
                    div { class: "s-d", "Checked every 5 minutes" }
                }
                div { class: "s-up",
                    b { match uptime { Some(p) => rsx! { "{p}%" }, None => rsx! { "–" } } }
                    span { class: "s-d", "30-day uptime" }
                }
            }
            if maintenance {
                div { class: "st-note", Icon { i: I::TriangleAlert, size: 14 }
                    "Waypoint is down for maintenance. Your hubs keep working from this PC and sync again afterwards."
                }
            } else if down {
                div { class: "st-note", Icon { i: I::TriangleAlert, size: 14 }
                    "Cannot reach the Waypoint server. Your hubs keep working from this PC."
                }
            }
            div { class: "s-svcs",
                for (icon, label, value, tone, sub) in services {
                    div { key: "{label}", class: "s-svc",
                        div { class: "s-svc-head", Icon { i: icon, size: 14 } span { "{label}" } }
                        div { class: "s-state s-t", "data-tone": "{tone}", span { class: "s-dot" } "{value}" }
                        if !sub.is_empty() { div { class: "s-d ellip", title: "{sub}", "{sub}" } }
                    }
                }
            }
            div { class: "s-hist",
                div { class: "st-bar", "aria-label": "Uptime per day, last 30 days",
                    if ticks.is_empty() {
                        for _ in 0..30 { span { class: "st-tick", "data-d": "none" } }
                    } else {
                        for (tip, cls) in ticks { span { class: "st-tick", "data-d": "{cls}", "data-tip": "{tip}", "data-tip-pos": "above" } }
                    }
                }
                div { class: "s-axis", span { "30 days ago" } span { "Today" } }
            }
            div { class: "s-facts",
                for (k, val) in details {
                    div { key: "{k}", span { class: "s-d", "{k}" } b { "{val}" } }
                }
            }
        }
    }
}
