//! Everything the updater shows: the small button in the navigation, the update window, the
//! screen that stays until a copy that is too old has been updated, and "What's new" afterwards.
use dioxus::prelude::*;
use vrcwaypoint::sys;
use vrcwaypoint::update::{self, Changes};

use crate::icons::{Icon, I};
use crate::state::{bg, AppStore};
use crate::ui::*;
use crate::updater::{self, Mode, UpdateState, RESTART_IN};
use crate::views::{drag_window, gate_dots, gate_net};

/// Is the update window open? Closed, an update is only the small button in the navigation.
static UPDATE_OPEN: GlobalSignal<bool> = Signal::global(|| false);

/// The update as a small button. Opens the update window. With automatic updates off, an
/// available version is only shown in Settings > About.
#[component]
pub fn UpdatePill() -> Element {
    let store = use_context::<AppStore>();
    let auto = store.cfg.read().updates.auto;
    let (kind, label, short) = match &*store.update.read() {
        UpdateState::Available { .. } if auto => ("available", "Update available", String::new()),
        UpdateState::Building { pct, .. } => ("building", "Updating", format!("{}%", *pct as u32)),
        UpdateState::Ready { .. } => ("ready", "Restart to update", String::new()),
        UpdateState::Failed {
            commit: Some(_), ..
        } => ("failed", "Update failed", String::new()),
        _ => return rsx! {},
    };
    rsx! {
        button {
            class: "upd-pill",
            r#type: "button",
            "data-kind": "{kind}",
            "aria-label": "{label} {short}",
            title: "{label} {short}",
            onclick: move |_| *UPDATE_OPEN.write() = true,
            match kind {
                "building" => rsx! { span { class: "spinner sm" } },
                "failed" => rsx! { Icon { i: I::TriangleAlert, size: 16 } },
                _ => rsx! { Icon { i: I::Download, size: 16 } },
            }
            span { class: "upd-pill-t", "{label}" }
            if !short.is_empty() { span { class: "upd-pill-n", "{short}" } }
        }
    }
}

/// The update window: a card over a blurred, frosted copy of the app. It opens by itself once,
/// when an update is about to restart the app or has failed. Downloading never gets in the way.
#[component]
pub fn UpdateWindow() -> Element {
    let store = use_context::<AppStore>();
    let news = use_memo(move || match &*store.update.read() {
        UpdateState::Ready { .. } => "ready",
        UpdateState::Failed {
            commit: Some(_), ..
        } => "failed",
        _ => "",
    });
    use_effect(move || {
        if !news.read().is_empty() {
            *UPDATE_OPEN.write() = true;
        }
    });
    let installing = matches!(*store.update.read(), UpdateState::Installing);
    if !store.update.read().window() || !(UPDATE_OPEN() || installing) {
        return rsx! {};
    }
    rsx! {
        div { class: "upd-scrim", onmousedown: drag_window,
            UpdateCard { required: false }
        }
    }
}

/// Instead of the app, while this copy is older than the oldest version that may be used. The
/// update can be cancelled here too, but the app opens only after it.
#[component]
pub fn UpdateRequired() -> Element {
    let store = use_context::<AppStore>();
    let net = gate_net(motion(store.cfg.read().ui.animations));
    rsx! {
        div { class: "gate", onmousedown: drag_window,
            div { class: "gate-bg", "aria-hidden": "true",
                div { class: "gate-net", dangerous_inner_html: "{net}" }
                for d in gate_dots() {
                    span { key: "{d.0}", class: "gate-dot", style: "{d.1}" }
                }
            }
            UpdateCard { required: true }
        }
    }
}

fn hide() {
    updater::later();
    *UPDATE_OPEN.write() = false;
}

#[component]
fn UpdateCard(required: bool) -> Element {
    let store = use_context::<AppStore>();
    let shown = use_eased_progress(store);
    let st = store.update.read().clone();
    // (what it is about, title, line below it)
    let (kind, title, note) = match &st {
        UpdateState::Building { .. } => (
            "busy",
            "Updating VRC Waypoint".to_owned(),
            format!("{}%", shown().floor() as u32),
        ),
        UpdateState::Ready { .. } => match RESTART_IN() {
            Some(n) => (
                "ready",
                "Update ready".to_owned(),
                format!("Restarting in {n}"),
            ),
            None => (
                "ready",
                "Update ready".to_owned(),
                "Restart to finish. It takes a few seconds.".to_owned(),
            ),
        },
        UpdateState::Installing => ("busy", "Restarting".to_owned(), "One moment".to_owned()),
        UpdateState::Checking => (
            "wait",
            "Update needed".to_owned(),
            "Looking for the newest version".to_owned(),
        ),
        UpdateState::Failed { error, .. } => {
            ("failed", "The update didn't work".to_owned(), error.clone())
        }
        UpdateState::UpToDate if required => (
            "wait",
            "Update needed".to_owned(),
            "The new version isn't out yet. Try again in a few minutes.".to_owned(),
        ),
        _ if required => (
            "wait",
            "Update needed".to_owned(),
            "This version is too old to be used. Update to continue.".to_owned(),
        ),
        _ => (
            "wait",
            "Update available".to_owned(),
            "It takes a moment, then the app restarts.".to_owned(),
        ),
    };
    let failed = match &st {
        UpdateState::Failed { commit, error } => Some((commit.clone(), error.clone())),
        _ => None,
    };
    let track = matches!(
        st,
        UpdateState::Building { .. } | UpdateState::Ready { .. } | UpdateState::Installing
    );
    let checking = matches!(st, UpdateState::Checking);
    rsx! {
        div { class: "upd-card", "data-kind": "{kind}", role: "alertdialog", "aria-modal": "true", "aria-labelledby": "upd-title",
            tabindex: "-1",
            onmounted: focus_soon,
            onkeydown: move |e: KeyboardEvent| if e.key() == Key::Escape { hide() },
            span { class: "upd-mark", Icon { i: I::Logo, size: 34 } }
            // keyed one-item list: a new title mounts a new element, so its animation plays
            for t in [title] {
                h2 { key: "{t}", id: "upd-title", class: "upd-title", "{t}" }
            }
            p { class: "upd-note", role: "status", "{note}" }
            if track {
                UpdateTrack { pct: shown(), restarting: matches!(st, UpdateState::Installing) }
            }
            // the buttons are not a place to drag the window from
            div { class: "upd-foot", onmousedown: move |e| e.stop_propagation(),
                match &st {
                    UpdateState::Building { .. } => rsx! {
                        Button { variant: Variant::Outline, onclick: move |_| updater::cancel(store), "Cancel" }
                        if !required {
                            Button { onclick: move |_| hide(), "Continue in background" }
                        }
                    },
                    UpdateState::Ready { .. } => rsx! {
                        if required {
                            if RESTART_IN().is_some() {
                                Button { variant: Variant::Outline, onclick: move |_| updater::later(), "Not now" }
                            }
                        } else {
                            Button { variant: Variant::Outline, onclick: move |_| hide(), "Later" }
                        }
                        Button { onclick: move |_| updater::install(store), "Restart now" }
                    },
                    UpdateState::Installing => rsx! {},
                    _ => rsx! {
                        if !required {
                            Button { variant: Variant::Outline, onclick: move |_| hide(), "Not now" }
                        }
                        if let Some((Some(commit), error)) = failed.clone() {
                            Button { variant: Variant::Outline, title: "Opens a GitHub issue with the details filled in", onclick: move |_| updater::report_issue(Some(commit.clone()), error.clone()), "Report" }
                        }
                        Button { disabled: checking, onclick: move |_| updater::update_now(store),
                            if checking { span { class: "spinner sm" } }
                            if failed.is_some() { "Try again" } else { "Update now" }
                        }
                    },
                }
            }
            // a private repo needs its token, and Settings can't be reached from here
            if required && failed.is_some() {
                div { class: "upd-token", onmousedown: move |e| e.stop_propagation(), UpdateToken {} }
            }
        }
    }
}

/// Small dots between two steps.
const LINK_DOTS: usize = 7;

/// Download, Build (or Verify), Install and Restart, joined by dots that light up one after
/// another as the work gets done.
#[component]
fn UpdateTrack(pct: f32, restarting: bool) -> Element {
    let labels = match updater::mode() {
        Mode::Release => ["Download", "Verify", "Install", "Restart"],
        Mode::Source => ["Download", "Build", "Install", "Restart"],
    };
    let steps = track_steps(pct, updater::stops());
    rsx! {
        div { class: "upd-track", role: "progressbar", "aria-valuenow": "{pct.floor()}", "aria-valuemin": "0", "aria-valuemax": "100",
            for (i, (label, (state, lit))) in labels.into_iter().zip(steps).enumerate() {
                Fragment { key: "{i}",
                    span { class: "upd-node", "data-state": "{state}", "data-spin": "{state == \"now\" && (i < 3 || restarting)}",
                        span { class: "upd-ring",
                            if state == "done" { Icon { i: I::Check, size: 14 } } else { span { class: "upd-core" } }
                        }
                        span { class: "upd-label", "{label}" }
                    }
                    if i < 3 {
                        span { class: "upd-link", "aria-hidden": "true",
                            for d in 0..LINK_DOTS {
                                i { key: "{d}", "data-on": "{d < lit}", "data-head": "{state == \"now\" && d == lit}" }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// For each step: its state, and how many of the dots after it are lit.
fn track_steps(pct: f32, stops: [f32; 4]) -> [(&'static str, usize); 4] {
    std::array::from_fn(|i| {
        let from = stops[i];
        let Some(to) = stops.get(i + 1) else {
            return (if pct >= from { "now" } else { "next" }, 0);
        };
        if pct >= *to {
            ("done", LINK_DOTS)
        } else if pct >= from {
            let part = (pct - from) / (to - from);
            ("now", (part * LINK_DOTS as f32) as usize)
        } else {
            ("next", 0)
        }
    })
}

/// The progress for the screen. The work reports it in jumps (a crate compiled, a chunk
/// downloaded); this eases toward the newest value every frame and creeps a little between
/// reports, so it never sits frozen and never runs ahead by more than 1.5 points.
fn use_eased_progress(store: AppStore) -> Signal<f32> {
    let target = move || match &*store.update.peek() {
        UpdateState::Building { pct, .. } => *pct,
        UpdateState::Ready { .. } | UpdateState::Installing => 100.0,
        _ => 0.0,
    };
    let mut shown = use_signal(target);
    use_future(move || async move {
        let mut prev = std::time::Instant::now();
        loop {
            tokio::time::sleep(std::time::Duration::from_millis(33)).await;
            let now = std::time::Instant::now();
            let dt = (now - prev).as_secs_f32().min(0.25);
            prev = now;
            let target = target();
            let cur = *shown.peek();
            let next = if !motion(store.cfg.peek().ui.animations) || target < cur - 3.0 {
                target
            } else {
                let chase = cur + (target - cur) * (1.0 - (-dt / 0.4).exp());
                let ceiling = (target + 1.5).min(99.0).max(target);
                let n = chase.max((cur + 0.35 * dt).min(ceiling));
                if target >= 100.0 && 100.0 - n < 0.05 {
                    100.0
                } else {
                    n
                }
            };
            if (next - cur).abs() > 0.005 {
                shown.set(next);
            }
        }
    });
    shown
}

// ======================= what's new =======================

/// The changes that came with the last update, until the window is closed.
static NEWS: GlobalSignal<Option<Changes>> = Signal::global(|| None);

/// Subscribes.
pub fn news_open() -> bool {
    NEWS.read().is_some()
}

/// After an update: get what changed from GitHub and show it. Without a connection it is tried
/// again at the next start.
pub fn load_news(store: AppStore) {
    let me = update::current();
    let seen = store.cfg.peek().updates.seen_build.clone();
    let updated = std::env::args().any(|a| a == "--updated");
    if me.is_local() || seen == me.build {
        return;
    }
    let done = move || {
        let _ = store.update_cfg(|c| {
            me.build.clone_into(&mut c.updates.seen_build);
            Ok(())
        });
    };
    // a first install, or a copy someone builds and runs: nothing was updated
    if (seen.is_empty() && !updated) || matches!(*store.update.peek(), UpdateState::Off(_)) {
        return done();
    }
    spawn(async move {
        match bg(move || updater::changes_since(&seen)).await {
            Ok(c) => {
                done();
                if !c.list.is_empty() {
                    *NEWS.write() = Some(c);
                }
            }
            Err(_) if updated => store.toast("VRC Waypoint was updated.", false),
            Err(_) => {}
        }
    });
}

#[component]
pub fn WhatsNew() -> Element {
    let news = NEWS.read().clone();
    let Some(c) = news else {
        return rsx! {};
    };
    let version = update::current().version;
    let more = c.total.saturating_sub(c.list.len());
    let close = move || *NEWS.write() = None;
    rsx! {
        Dialog { title: "What's new", description: "VRC Waypoint {version}", class: "news", onclose: move |()| close(),
            ul { class: "news-list", tabindex: "0", "aria-label": "Changes",
                for (i, n) in c.list.iter().enumerate() {
                    li { key: "{i}", class: "news-item", style: "--i: {i.min(8)}",
                        div { class: "news-top",
                            h3 { "{n.title}" }
                            time { "{nice_date(&n.date)}" }
                        }
                        if !n.points.is_empty() {
                            ul { class: "news-points",
                                for (j, p) in n.points.iter().enumerate() { li { key: "{j}", "{p}" } }
                            }
                        }
                    }
                }
                if more > 0 { li { class: "news-more", "and {more} more" } }
            }
            div { class: "btns", Button { onclick: move |_| dismiss(close), "Got it" } }
        }
    }
}

/// `2026-12-21` as `21 Dec` (as it came if it isn't a date).
fn nice_date(iso: &str) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let mut p = iso.split('-').skip(1).map(str::parse::<usize>);
    match (p.next(), p.next()) {
        (Some(Ok(m @ 1..=12)), Some(Ok(d))) => format!("{d} {}", MONTHS[m - 1]),
        _ => iso.to_owned(),
    }
}

/// Access token for updates from a private repo (kept in Windows Credential Manager, sent only to
/// api.github.com). A public repo needs none, so users see this only while there is a token or
/// GitHub shows no release at all.
#[component]
pub fn UpdateToken() -> Element {
    let store = use_context::<AppStore>();
    let mut set = use_signal(update::token::is_set);
    let mut text = use_signal(String::new);
    let blocked = matches!(&*store.update.read(), UpdateState::Failed { error, .. } if error.contains(update::NOT_FOUND));
    if updater::mode() != Mode::Release || !(sys::is_dev() || set() || blocked) {
        return rsx! {};
    }
    let save = move |_| {
        let t = text();
        match update::token::save(&t) {
            Ok(()) => {
                text.set(String::new());
                set.set(true);
                spawn(updater::check(store));
            }
            Err(e) => store.toast(format!("{e:#}"), true),
        }
    };
    rsx! {
        div { class: "s-kv", span { class: "s-k", "Update token" }
            span { class: "s-v",
                if set() {
                    "Saved "
                    Button { variant: Variant::Outline, size: Size::Sm, onclick: move |_| {
                        let _ = update::token::delete();
                        set.set(false);
                    }, "Remove" }
                } else {
                    TextInput { value: text(), password: true, maxlength: 255, placeholder: "github_pat_\u{2026} (private repo only)".to_string(), oninput: move |v| text.set(v) }
                    Button { variant: Variant::Outline, size: Size::Sm, disabled: text().trim().is_empty(), onclick: save, "Save" }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dots_follow_the_progress() {
        let stops = [0.0, 14.0, 97.0, 100.0];
        let states = |pct| track_steps(pct, stops).map(|s| s.0);
        assert_eq!(states(0.0), ["now", "next", "next", "next"]);
        assert_eq!(states(14.0), ["done", "now", "next", "next"]);
        assert_eq!(states(98.0), ["done", "done", "now", "next"]);
        assert_eq!(states(100.0), ["done", "done", "done", "now"]);
        // half way through the build: three of the seven dots after it
        assert_eq!(track_steps(55.5, stops)[1], ("now", 3));
        assert_eq!(track_steps(55.5, stops)[0].1, LINK_DOTS);
    }

    #[test]
    fn dates_are_short() {
        assert_eq!(nice_date("2026-12-21"), "21 Dec");
        assert_eq!(nice_date("2026-01-05"), "5 Jan");
        assert_eq!(nice_date("2026-13-05"), "2026-13-05");
        assert_eq!(nice_date(""), "");
    }
}
