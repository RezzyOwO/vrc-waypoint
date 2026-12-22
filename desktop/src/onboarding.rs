//! First-run setup: after VRChat login and Discord link, pick a hub and put the starter behind
//! Steam's Play button. Steam is never touched without a click.
use std::time::Duration;

use dioxus::prelude::*;

use crate::icons::{Icon, I};
use crate::state::*;
use crate::ui::*;

/// Show the setup: logged in, loaded, Discord linked, and not finished or skipped before.
pub fn needed(store: AppStore) -> bool {
    store.user.read().is_some()
        && (store.booted)()
        && !crate::online::discord_needed(store)
        && !store.cfg.read().ui.onboarded
}

#[derive(Clone, Copy, PartialEq)]
enum Step {
    Hub,
    Steam,
}

/// `asked`: the starter was offered, so leaving without a yes counts as a no.
fn finish(store: AppStore, asked: bool) {
    if let Err(e) = store.update_cfg(|c| {
        c.ui.onboarded = true;
        if asked {
            c.steam.starter.get_or_insert(false);
            c.steam.live.get_or_insert(false);
        }
        Ok(())
    }) {
        store.toast(e, true);
    }
}

#[component]
pub fn Onboarding() -> Element {
    let store = use_context::<AppStore>();
    // players who already have hubs set up before this screen existed skip it
    let had_hubs = use_hook(|| !store.cfg.peek().homeworlds.is_empty());
    use_hook(move || {
        if had_hubs {
            finish(store, false);
        }
    });
    if had_hubs {
        return rsx! {};
    }

    let mut step = use_signal(|| Step::Hub);
    let hub = store.active().map(|(h, _)| h.label);
    let me = store
        .user
        .read()
        .as_ref()
        .map(|u| u.display_name.clone())
        .unwrap_or_default();
    let discord = store.cfg.read().server.discord.clone();
    let s = step();
    let items: [(&str, Option<String>, bool, bool); 4] = [
        ("Sign in", Some(me), true, false),
        ("Discord", discord, true, false),
        ("Hub", hub.clone(), s != Step::Hub, s == Step::Hub),
        ("Steam", None, false, s == Step::Steam),
    ];

    rsx! {
        div { class: "onb",
            div { class: "drag-fill", onmousedown: |e| {
                if e.trigger_button() == Some(dioxus::html::input_data::MouseButton::Primary) {
                    dioxus::desktop::window().drag();
                }
            } }
            div { class: "onb-card",
                div { class: "onb-brand",
                    span { class: "gate-mark", Icon { i: I::Logo, size: 30 } }
                    span { class: "gate-name", "Set up " b { "VRC Waypoint" } }
                }
                ol { class: "onb-steps", "aria-label": "Setup progress",
                    for (n, (label, detail, done, current)) in items.iter().enumerate() {
                        li {
                            class: "onb-step",
                            "data-done": "{done}",
                            "data-current": "{current}",
                            "aria-current": if *current { Some("step") } else { None },
                            span { class: "onb-dot",
                                if *done { Icon { i: I::Check, size: 14 } } else { "{n + 1}" }
                            }
                            span { class: "onb-step-text",
                                span { class: "onb-step-label", "{label}" }
                                if let Some(d) = detail {
                                    span { class: "onb-step-detail ellip", "{d}" }
                                }
                            }
                        }
                    }
                }
                for st in std::iter::once(s) {
                    div { key: "{(st == Step::Hub) as u8}", class: "onb-body",
                        match st {
                            Step::Hub => rsx! { HubStep { hub: hub.clone(), next: move |_| step.set(Step::Steam) } },
                            Step::Steam => rsx! { SteamStep { back: move |_| step.set(Step::Hub) } },
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn HubStep(hub: Option<String>, next: EventHandler<()>) -> Element {
    let mut store = use_context::<AppStore>();
    rsx! {
        h1 { "Choose your first hub" }
        p { class: "gate-sub",
            "A hub is a VRChat world instance you and your friends share. Create your own, or join a friend's with an invite link or code."
        }
        if let Some(h) = hub {
            div { class: "onb-ok",
                span { class: "onb-ok-ico", Icon { i: I::Check, size: 16 } }
                div {
                    div { class: "onb-ok-title ellip", "{h}" }
                    div { class: "onb-ok-sub", "Ready. Next, let Steam's Play button start VRChat here." }
                }
            }
        } else {
            div { class: "onb-choices",
                button { class: "onb-choice", r#type: "button", onclick: move |_| store.editor.set(Some(Editor::New)),
                    span { class: "onb-choice-ico", Icon { i: I::Plus, size: 18 } }
                    span { class: "onb-choice-title", "Create a hub" }
                    span { class: "onb-choice-sub", "Pick a world and who can join. You can invite friends afterwards." }
                }
                button { class: "onb-choice", r#type: "button", onclick: move |_| store.editor.set(Some(Editor::Import)),
                    span { class: "onb-choice-ico", Icon { i: I::UserPlus, size: 18 } }
                    span { class: "onb-choice-title", "Join a hub" }
                    span { class: "onb-choice-sub", "Paste an invite link or code a friend sent you." }
                }
            }
        }
        div { class: "onb-foot",
            if store.cfg.read().homeworlds.is_empty() {
                Button { variant: Variant::Ghost, onclick: move |_| next.call(()), "Skip for now" }
            } else {
                span {}
            }
            Button { disabled: store.cfg.read().homeworlds.is_empty(), onclick: move |_| next.call(()), "Continue" }
        }
    }
}

#[component]
fn SteamStep(back: EventHandler<()>) -> Element {
    let store = use_context::<AppStore>();
    let mut probe = use_signal(SteamProbe::default);
    let mut known = use_signal(|| false);
    let mut confirm = use_signal(|| false);
    // look at Steam every two seconds: it may be started, closed or restarted by the player too
    use_future(move || async move {
        loop {
            let p = bg(steam_probe).await;
            probe.set(p);
            known.set(true);
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    });
    let p = probe();
    let on = crate::starter::chosen(&store.cfg.read());
    let ready = on && p.starter;
    let offered = known() && p.found && crate::starter::available();
    let working = store.busy.read().is_some();
    let vrc = store.procs.read().vrchat;
    let hub = main_hub(&store.cfg.read()).map(|(label, _)| label);
    let failed = store
        .steam_msg
        .read()
        .clone()
        .and_then(|(m, bad)| bad.then_some(m));

    rsx! {
        h1 { "Start in your hub from Steam" }
        p { class: "gate-sub", "Press Play on VRChat in Steam and you land in your hub, where your friends are." }
        div { class: "onb-steam",
            if !known() {
                span { class: "chip-state", span { class: "dot" } "Checking Steam…" }
            } else if !offered {
                span { class: "chip-state wait", span { class: "dot" } "Steam not found" }
                p { class: "onb-note", "Waypoint couldn't find Steam on this PC. Finish now and turn this on in Settings once Steam is installed." }
            } else if !on {
                span { class: "chip-state ok", span { class: "dot" } "Recommended" }
                ul { class: "onb-gains",
                    li { Icon { i: I::Check, size: 14 } span { b { "Always the right hub. " } "Switch hubs and Play follows at once, even with Steam open." } }
                    li { Icon { i: I::Check, size: 14 } span { b { "Set up once. " } "Steam closes one time, then Waypoint leaves it alone." } }
                    li { Icon { i: I::Check, size: 14 } span { b { "Easy to undo. " } "Your own launch options are kept, and VRChat starts normally without a hub." } }
                }
                div { class: "btns",
                    Button { onclick: move |_| choose_starter(store, true), Icon { i: I::Play } "Turn it on" }
                }
            } else if ready {
                span { class: "chip-state ok", span { class: "dot" } "It's on" }
                p { class: "onb-note",
                    if let Some(h) = hub { "All set. Play in Steam now starts VRChat in \"{h}\", and follows you when you switch hubs." } else { "All set. Play in Steam starts VRChat in your hub as soon as you have one." }
                }
            } else if working {
                span { class: "chip-state wait", span { class: "dot" } "Setting it up…" }
                p { class: "onb-note", "This takes a few seconds. If Steam restarts, it opens again by itself." }
            } else if let Some(m) = failed {
                span { class: "chip-state wait", span { class: "dot" } "That didn't work" }
                p { class: "onb-note", "{m}" }
                div { class: "btns",
                    Button { variant: Variant::Secondary, onclick: move |_| steam_action(store, true, false), Icon { i: I::RefreshCw } "Try again" }
                }
            } else if confirm() {
                div { class: "onb-warn", role: "alert",
                    Icon { i: I::TriangleAlert, size: 16 }
                    div {
                        div { class: "onb-warn-title", "Steam will close and open again in a few seconds." }
                        div { class: "onb-note",
                            if vrc { "VRChat is running and may close with Steam. Finish what you are doing first." } else { "Anything you are downloading continues after it opens." }
                        }
                    }
                }
                div { class: "btns",
                    Button { variant: Variant::Outline, onclick: move |_| confirm.set(false), "Cancel" }
                    Button { onclick: move |_| { confirm.set(false); steam_action(store, true, true); }, Icon { i: I::RefreshCw } "Yes, restart Steam" }
                }
            } else if p.running {
                span { class: "chip-state wait", span { class: "dot" } "One step left" }
                p { class: "onb-note", "Steam takes the change only while it is closed, just this once. Restart it here, or close it yourself whenever you like." }
                div { class: "btns",
                    Button { onclick: move |_| confirm.set(true), Icon { i: I::RefreshCw } "Restart Steam…" }
                }
            } else {
                span { class: "chip-state wait", span { class: "dot" } "Almost there" }
                p { class: "onb-note", "Steam is closed, so it can be set up right now." }
                div { class: "btns",
                    Button { onclick: move |_| steam_action(store, true, false), "Set it up" }
                }
            }
        }
        div { class: "onb-foot",
            Button { variant: Variant::Ghost, onclick: move |_| back.call(()), "Back" }
            if ready || !offered {
                Button { onclick: move |_| finish(store, offered), "Finish" }
            } else if on {
                Button { variant: Variant::Outline, disabled: working, onclick: move |_| finish(store, true), "Do this later" }
            } else {
                Button { variant: Variant::Ghost, onclick: move |_| finish(store, true), "Continue without it" }
            }
        }
    }
}
