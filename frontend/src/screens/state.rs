//! Shared markup for empty, loading and error states.
//!
//! One component so every screen says "nothing here", "working" and "failed"
//! the same way. Styling lives in the `states` block of `site/app.css`.

use leptos::prelude::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StateKind {
    /// Nothing to show; not a failure.
    Empty,
    /// A request is in flight (announced politely).
    Loading,
    /// A request failed (announced as an alert).
    Error,
}

impl StateKind {
    fn modifier(self) -> &'static str {
        match self {
            Self::Empty => "state-empty",
            Self::Loading => "state-loading",
            Self::Error => "state-error",
        }
    }

    fn role(self) -> Option<&'static str> {
        match self {
            Self::Empty => None,
            Self::Loading => Some("status"),
            Self::Error => Some("alert"),
        }
    }
}

/// A titled message with optional body and actions (the children).
///
/// `flat` drops the card chrome, for use inside a panel that already has one
/// (stats and settings panes), so cards are never nested.
#[component]
pub fn StatePanel(
    kind: StateKind,
    #[prop(into)] title: String,
    #[prop(optional)] flat: bool,
    #[prop(optional)] children: Option<Children>,
) -> impl IntoView {
    let class = if flat {
        format!("state-panel {} state-flat", kind.modifier())
    } else {
        format!("state-panel {}", kind.modifier())
    };
    view! {
        <div class=class role=kind.role()>
            {(kind == StateKind::Loading)
                .then(|| view! { <span class="state-spinner" aria-hidden="true"></span> })}
            <p class="state-title">{title}</p>
            {children.map(|children| children())}
        </div>
    }
}
