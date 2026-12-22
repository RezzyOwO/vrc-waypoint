//! Small shadcn-style components, styled by the vendored dioxus-components CSS
//! (`assets/style.css`). Written directly on `dioxus` (no primitives crate) to
//! keep the binary small.
use dioxus::prelude::*;

/// True while Windows asks apps to reduce motion (WebView2 reports it as `prefers-reduced-motion`).
/// CSS already follows that query; this covers motion the stylesheet can't reach (SVG dots, timers).
pub static REDUCED_MOTION: GlobalSignal<bool> = Signal::global(|| false);

/// Whether animations should play: the Settings switch AND the system setting.
pub fn motion(setting: bool) -> bool {
    setting && !REDUCED_MOTION()
}

/// Keeps `REDUCED_MOTION` in step with the system setting. Call once from the root component.
pub fn watch_reduced_motion() {
    use_future(|| async {
        let mut ev = dioxus::document::eval(
            "const m = matchMedia('(prefers-reduced-motion: reduce)'); dioxus.send(m.matches); m.addEventListener('change', e => dioxus.send(e.matches));",
        );
        while let Ok(v) = ev.recv::<bool>().await {
            *REDUCED_MOTION.write() = v;
        }
    });
}

/// Which way a view should enter: 1 when `pos` moved forward in its list, -1 when it moved back,
/// 0 at first. The answer stays the same until `pos` changes again, so a re-render while the
/// enter animation plays does not make it jump.
pub fn use_direction(pos: usize) -> i32 {
    let last = use_hook(|| std::rc::Rc::new(std::cell::Cell::new((pos, 0))));
    let (old, dir) = last.get();
    let dir = match pos.cmp(&old) {
        std::cmp::Ordering::Greater => 1,
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => dir,
    };
    last.set((pos, dir));
    dir
}

/// Focus an element that has just been added. The short wait matters: a dialog's own focus call
/// and the enter animation come first, and `autofocus` only works when a page loads.
pub fn focus_soon(e: MountedEvent) {
    let el = e.data();
    spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        let _ = el.set_focus(true).await;
    });
}

#[derive(Copy, Clone, PartialEq, Default)]
pub enum Variant {
    #[default]
    Primary,
    Secondary,
    Outline,
    Ghost,
    Destructive,
    #[allow(dead_code)]
    Go,
}

impl Variant {
    fn class(self) -> &'static str {
        match self {
            Variant::Primary => "primary",
            Variant::Secondary => "secondary",
            Variant::Outline => "outline",
            Variant::Ghost => "ghost",
            Variant::Destructive => "destructive",
            Variant::Go => "go",
        }
    }
}

#[derive(Copy, Clone, PartialEq, Default)]
pub enum Size {
    Sm,
    #[default]
    Default,
    IconSm,
}

impl Size {
    fn class(self) -> &'static str {
        match self {
            Size::Sm => "sm",
            Size::Default => "default",
            Size::IconSm => "icon-sm",
        }
    }
}

#[component]
pub fn Button(
    #[props(default)] variant: Variant,
    #[props(default)] size: Size,
    #[props(default)] disabled: bool,
    #[props(default)] title: String,
    #[props(default)] submit: bool,
    onclick: Option<EventHandler<MouseEvent>>,
    children: Element,
) -> Element {
    rsx! {
        button {
            class: "dx-button",
            r#type: if submit { "submit" } else { "button" },
            "data-style": variant.class(),
            "data-size": size.class(),
            disabled,
            "data-tip": if title.is_empty() { None } else { Some(title.clone()) },
            "aria-label": if title.is_empty() { None } else { Some(title.clone()) },
            onclick: move |e| {
                if let Some(f) = &onclick {
                    f.call(e);
                }
            },
            {children}
        }
    }
}

#[component]
pub fn TextInput(
    value: String,
    oninput: EventHandler<String>,
    #[props(default)] placeholder: String,
    #[props(default)] password: bool,
    #[props(default)] autofocus: bool,
    #[props(default = 200)] maxlength: u32,
    #[props(default)] numeric: bool,
) -> Element {
    rsx! {
        input {
            class: "dx-input",
            r#type: if password { "password" } else { "text" },
            inputmode: if numeric { "numeric" } else { "text" },
            value: "{value}",
            placeholder: "{placeholder}",
            maxlength: "{maxlength}",
            onmounted: move |e| {
                if autofocus {
                    focus_soon(e);
                }
            },
            spellcheck: "false",
            autocomplete: "off",
            oninput: move |e| oninput.call(e.value()),
        }
    }
}

#[component]
pub fn Switch(
    checked: bool,
    onchange: EventHandler<bool>,
    label: String,
    #[props(default)] disabled: bool,
) -> Element {
    rsx! {
        button {
            class: "dx-switch",
            r#type: "button",
            role: "switch",
            "aria-checked": "{checked}",
            "aria-label": "{label}",
            "data-state": if checked { "checked" } else { "unchecked" },
            "data-disabled": "{disabled}",
            disabled,
            onclick: move |_| onchange.call(!checked),
            span { class: "dx-switch-thumb" }
        }
    }
}

/// True while a dialog plays its close animation.
static DIALOG_CLOSING: GlobalSignal<bool> = Signal::global(|| false);

/// How long the close animation runs before the dialog is removed (matches `dialog-out`).
const DIALOG_OUT_MS: u64 = 170;

/// Close a dialog with its exit animation, then run `then` (usually clearing the state that
/// shows it). Use this for Cancel, Done and the like, so every way out animates the same way.
pub fn dismiss(then: impl FnOnce() + 'static) {
    if *DIALOG_CLOSING.peek() {
        return;
    }
    *DIALOG_CLOSING.write() = true;
    spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(DIALOG_OUT_MS)).await;
        then();
        *DIALOG_CLOSING.write() = false;
    });
}

/// Modal dialog: backdrop click, × and Escape close it (with a short exit animation). It takes
/// the keyboard focus when it opens, and Tab stays inside it.
#[component]
pub fn Dialog(
    title: String,
    #[props(default)] description: String,
    #[props(default)] class: String,
    onclose: EventHandler<()>,
    children: Element,
) -> Element {
    let state = if DIALOG_CLOSING() { "closed" } else { "open" };
    let mut root = use_signal(|| None::<std::rc::Rc<MountedData>>);
    // Tab past either end lands on one of the two edges, which send the focus back to the top
    let wrap = move |_| {
        let el = root.peek().clone();
        spawn(async move {
            if let Some(el) = el {
                let _ = el.set_focus(true).await;
            }
        });
    };
    rsx! {
        div { class: "dx-dialog-backdrop", "data-state": "{state}", onclick: move |_| dismiss(move || onclose.call(())) }
        div { class: "drag-top", onmousedown: crate::views::drag_window }
        div { class: "focus-edge", tabindex: "0", "aria-hidden": "true", onfocus: wrap }
        div {
            class: "dx-dialog {class}",
            "data-state": "{state}",
            role: "dialog",
            tabindex: "-1",
            onmounted: move |e| {
                root.set(Some(e.data()));
                async move { let _ = e.set_focus(true).await; }
            },
            "aria-modal": "true",
            "aria-label": "{title}",
            onkeydown: move |e: KeyboardEvent| {
                if e.key() == Key::Escape {
                    dismiss(move || onclose.call(()));
                }
            },
            button {
                class: "dx-dialog-close",
                r#type: "button",
                "aria-label": "Close",
                onclick: move |_| dismiss(move || onclose.call(())),
                "×"
            }
            h2 { class: "dx-dialog-title", "{title}" }
            if !description.is_empty() {
                p { class: "dx-dialog-description", "{description}" }
            }
            {children}
        }
        div { class: "focus-edge", tabindex: "0", "aria-hidden": "true", onfocus: wrap }
    }
}

#[component]
pub fn Field(label: String, children: Element) -> Element {
    rsx! {
        label { class: "field",
            span { "{label}" }
            {children}
        }
    }
}
