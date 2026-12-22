//! The Ctrl+K command palette: switch hubs, launch, invite, open pages and settings
//! from the keyboard. Commands are built from the current state each time it opens.
use dioxus::prelude::*;

use crate::icons::{Icon, I};
use crate::state::*;
use crate::views::set_active;

const MAX_ROWS: usize = 8;

#[derive(Clone, PartialEq)]
enum Act {
    Go,
    Hub(String),
    Global(String),
    Invite(String),
    NewHub,
    JoinHub,
    Page(Page),
    Tab(SettingsTab),
}

#[derive(Clone, PartialEq)]
struct Cmd {
    label: String,
    hint: String,
    /// extra words that also match
    words: &'static str,
    icon: I,
    act: Act,
}

fn cmd(
    label: impl Into<String>,
    hint: impl Into<String>,
    words: &'static str,
    icon: I,
    act: Act,
) -> Cmd {
    Cmd {
        label: label.into(),
        hint: hint.into(),
        words,
        icon,
        act,
    }
}

fn commands(store: AppStore) -> Vec<Cmd> {
    let vrchat = store.procs.read().vrchat;
    let cfg = store.cfg.read();
    let main = cfg.global_main.as_ref();
    // what Launch starts, whatever Home shows at the moment
    let active = cfg.active.clone().filter(|_| main.is_none());
    let mut out = Vec::new();

    let (go_label, go_hint) = match crate::state::main_hub(&cfg) {
        Some((name, _)) if vrchat => ("Join now", name),
        Some((name, _)) => ("Launch VRChat", name),
        None => ("", String::new()),
    };
    if !go_label.is_empty() {
        out.push(cmd(go_label, go_hint, "play start join", I::Play, Act::Go));
    }
    if let Some(id) = &active {
        out.push(cmd(
            "Invite people",
            "Link or code",
            "share add member",
            I::UserPlus,
            Act::Invite(id.clone()),
        ));
    }
    for hw in &cfg.homeworlds {
        if active.as_deref() == Some(hw.id.as_str()) {
            continue;
        }
        out.push(cmd(
            format!("Switch to {}", hw.label),
            "Hub",
            "change hub",
            I::MapPin,
            Act::Hub(hw.id.clone()),
        ));
    }
    for g in &store.wp.read().globals {
        if main.is_some_and(|m| m.id.as_ref() == Some(&g.id)) {
            continue;
        }
        out.push(cmd(
            format!("Switch to {}", g.name),
            "Global hub",
            "change hub everyone",
            I::Globe,
            Act::Global(g.id.clone()),
        ));
    }
    out.push(cmd("New hub", "Create", "add create", I::Plus, Act::NewHub));
    out.push(cmd(
        "Join a hub",
        "Invite link or code",
        "import redeem",
        I::Download,
        Act::JoinHub,
    ));
    out.push(cmd(
        "Go to Home",
        "Page",
        "dashboard",
        I::House,
        Act::Page(Page::Home),
    ));
    out.push(cmd(
        "Go to Hubs",
        "Page",
        "list manage",
        I::Users,
        Act::Page(Page::Hubs),
    ));
    for (tab, label, icon, words) in [
        (
            SettingsTab::Launch,
            "Launch settings",
            I::Play,
            "steam vr desktop options",
        ),
        (
            SettingsTab::Appearance,
            "Appearance settings",
            I::Monitor,
            "theme animations",
        ),
        (
            SettingsTab::Privacy,
            "Privacy settings",
            I::Lock,
            "data discord rich presence appear offline hide",
        ),
        (
            SettingsTab::Account,
            "Account",
            I::CircleUser,
            "login logout discord vrchat",
        ),
        (
            SettingsTab::About,
            "About and updates",
            I::Info,
            "version status server update",
        ),
    ] {
        out.push(cmd(label, "Settings", words, icon, Act::Tab(tab)));
    }
    out
}

fn matches(c: &Cmd, q: &str) -> bool {
    let hay = format!("{} {} {}", c.label, c.hint, c.words).to_lowercase();
    q.split_whitespace().all(|t| hay.contains(t))
}

fn run(store: AppStore, act: Act) {
    let mut store = store;
    store.palette.set(false);
    match act {
        Act::Go => go_home(store),
        Act::Hub(id) => {
            store.global.set(false);
            store.page.set(Page::Home);
            set_active(store, id);
        }
        Act::Global(id) => {
            store.global_id.set(Some(id));
            store.global.set(true);
            store.page.set(Page::Home);
        }
        Act::Invite(id) => store.invite.set(Some(id)),
        Act::NewHub => store.editor.set(Some(Editor::New)),
        Act::JoinHub => store.editor.set(Some(Editor::Import)),
        Act::Page(p) => store.page.set(p),
        Act::Tab(t) => {
            store.settings_tab.set(t);
            store.page.set(Page::Settings);
        }
    }
}

#[component]
pub fn Palette() -> Element {
    let mut store = use_context::<AppStore>();
    let mut query = use_signal(String::new);
    let mut sel = use_signal(|| 0usize);

    let q = query.read().to_lowercase();
    let shown: Vec<Cmd> = commands(store)
        .into_iter()
        .filter(|c| matches(c, &q))
        .take(MAX_ROWS)
        .collect();
    let n = shown.len();
    let cur = (*sel.read()).min(n.saturating_sub(1));
    let picked = shown.get(cur).map(|c| c.act.clone());

    rsx! {
        div { class: "dx-dialog-backdrop pal-back", "data-state": "open", onclick: move |_| store.palette.set(false) }
        div { class: "drag-top", onmousedown: crate::views::drag_window }
        div {
            class: "pal",
            role: "dialog",
            "aria-modal": "true",
            "aria-label": "Command palette",
            div { class: "pal-field",
                Icon { i: I::Search, size: 16 }
                input {
                    class: "pal-input",
                    r#type: "text",
                    placeholder: "Search hubs, actions and settings",
                    value: "{query}",
                    maxlength: "60",
                    spellcheck: "false",
                    autocomplete: "off",
                    role: "combobox",
                    "aria-expanded": "true",
                    "aria-controls": "pal-list",
                    onmounted: move |e| async move { let _ = e.set_focus(true).await; },
                    oninput: move |e| { query.set(e.value()); sel.set(0); },
                    onkeydown: move |e: KeyboardEvent| match e.key() {
                        Key::Escape => store.palette.set(false),
                        Key::ArrowDown => { e.prevent_default(); if n > 0 { sel.set((cur + 1) % n); } }
                        Key::ArrowUp => { e.prevent_default(); if n > 0 { sel.set((cur + n - 1) % n); } }
                        Key::Enter => { if let Some(a) = picked.clone() { run(store, a); } }
                        _ => {}
                    },
                }
                span { class: "pal-esc", "Esc" }
            }
            div { class: "pal-list", id: "pal-list", role: "listbox",
                if n == 0 {
                    p { class: "pal-none", "Nothing matches “{query}”." }
                }
                for (i, c) in shown.into_iter().enumerate() {
                    {
                        let act = c.act.clone();
                        rsx! {
                            button {
                                key: "{c.label}",
                                class: "pal-row",
                                role: "option",
                                tabindex: "-1",
                                "aria-selected": "{i == cur}",
                                "data-sel": "{i == cur}",
                                onmouseenter: move |_| sel.set(i),
                                onclick: move |_| run(store, act.clone()),
                                span { class: "pal-ico", Icon { i: c.icon, size: 15 } }
                                span { class: "pal-label ellip", "{c.label}" }
                                span { class: "pal-hint ellip", "{c.hint}" }
                            }
                        }
                    }
                }
            }
            div { class: "pal-foot",
                span { span { class: "kbd", "↑" } span { class: "kbd", "↓" } " move" }
                span { span { class: "kbd", "Enter" } " run" }
                span { span { class: "kbd", "Esc" } " close" }
            }
        }
    }
}
