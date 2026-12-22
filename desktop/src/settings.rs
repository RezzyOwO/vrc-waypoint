//! Building blocks of the Settings screen: a titled card, and the rows inside it.
//! Cards are as tall as their content; the styles are the `s-` rules in `style.css`.
use dioxus::prelude::*;

use crate::icons::{Icon, I};

/// A heading (with an optional note on the right) over a bordered card.
#[component]
pub fn Sec(
    title: String,
    #[props(default)] note: String,
    #[props(default)] tone: &'static str,
    #[props(default)] class: String,
    children: Element,
) -> Element {
    rsx! {
        section { class: "s-sec",
            h3 { class: "s-h", "{title}"
                if !note.is_empty() { em { "data-tone": "{tone}", "{note}" } }
            }
            div { class: "s-card {class}", {children} }
        }
    }
}

/// The small square that holds a row's icon.
#[component]
pub fn IconBox(icon: I) -> Element {
    rsx! {
        span { class: "s-li", Icon { i: icon, size: 15 } }
    }
}

/// Title and description on the left, a control on the right.
#[component]
pub fn Row(
    title: String,
    #[props(default)] desc: String,
    #[props(default)] icon: Option<I>,
    #[props(default)] children: Element,
) -> Element {
    rsx! {
        div { class: "s-row",
            if let Some(i) = icon {
                IconBox { icon: i }
            }
            div { class: "s-tx",
                div { class: "s-t", "{title}" }
                if !desc.is_empty() {
                    div { class: "s-d", "{desc}" }
                }
            }
            div { class: "s-ctl", {children} }
        }
    }
}

/// A quiet label with its value on the right.
#[component]
pub fn Kv(label: String, children: Element) -> Element {
    rsx! {
        div { class: "s-kv",
            span { class: "s-k", "{label}" }
            span { class: "s-v", {children} }
        }
    }
}
