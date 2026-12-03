//! Keyboard command palette: Ctrl/Cmd+K (or the topbar button) opens a modal
//! list of commands (navigate, switch theme, study a deck, search cards, log
//! out) filtered by a fuzzy match on what you type.
//!
//! Wiring: `App` provides one [`PaletteHandle`] for the whole app (each route
//! mounts its own `AppShell`, and route changes dispose the old one, so the
//! state must outlive any single shell). `AppShell` renders the
//! [`PaletteTrigger`] button in the topbar and mounts [`PaletteHost`] inside
//! the auth gate, so nothing here exists on the login/setup screens or before
//! the session is known to be valid.
//!
//! Keyboard ownership: the study screen already binds Ctrl+K (and `:`) to its
//! own commands overlay. Rather than fight it, the palette leaves Ctrl+K alone
//! on `/study` (Cmd+K and the button still work there) and never opens over
//! another modal dialog. While open, every key event is stopped at the dialog
//! so screen shortcuts behind it (study ratings, browse j/k) cannot fire.

mod commands;
mod fuzzy;

use leptos::{prelude::*, task::spawn_local};
use leptos_router::hooks::{use_location, use_navigate};
use serde::Deserialize;
use wasm_bindgen::JsCast;
use web_sys::{HtmlElement, KeyboardEvent};

use crate::api;
use crate::themes::{self, ThemeHandle};
use commands::{Action, Command, DeckEntry, Hit};

const LIST_ID: &str = "palette-list";

/// Shared palette state, provided once by `App`.
#[derive(Clone, Copy)]
pub struct PaletteHandle {
    /// Number of mounted signed-in screens (the palette is only offered while
    /// there is one). A count, not a flag: during a route change the new
    /// screen can mount before the old one is cleaned up.
    hosts: RwSignal<u32>,
    open: RwSignal<bool>,
    /// Element that had focus when the palette opened; focus returns to it.
    previous: StoredValue<Option<HtmlElement>, LocalStorage>,
}

impl PaletteHandle {
    /// Create the handle and provide it as context. Call once, in `App`.
    pub fn provide() -> Self {
        let handle = Self {
            hosts: RwSignal::new(0),
            open: RwSignal::new(false),
            previous: StoredValue::new_local(None),
        };
        provide_context(handle);
        handle
    }

    fn open(self) {
        if self.open.get_untracked() {
            return;
        }
        let active = web_sys::window()
            .and_then(|w| w.document())
            .and_then(|d| d.active_element())
            // A just-closed palette can still hold focus for a moment.
            .filter(|e| !inside_palette(e))
            .and_then(|e| e.dyn_into::<HtmlElement>().ok());
        self.previous.set_value(active);
        self.open.set(true);
    }

    /// The dialog stays in the DOM and is only hidden: listeners are attached
    /// per element, so removing it while the click or key event that closes it
    /// is still bubbling through it would call listener closures that were
    /// just dropped.
    fn close(self) {
        if !self.open.get_untracked() {
            return;
        }
        self.open.set(false);
        if let Some(element) = self.previous.try_update_value(Option::take).flatten() {
            if element.is_connected() {
                let _ = element.focus();
            }
        }
        // Focus must not stay in the hidden dialog, or it would keep
        // swallowing keys.
        if let Some(active) = web_sys::window()
            .and_then(|w| w.document())
            .and_then(|d| d.active_element())
            .filter(inside_palette)
            .and_then(|e| e.dyn_into::<HtmlElement>().ok())
        {
            let _ = active.blur();
        }
    }
}

fn inside_palette(element: &web_sys::Element) -> bool {
    element
        .closest(".palette-backdrop")
        .ok()
        .flatten()
        .is_some()
}

/// Focus is somewhere inside the palette dialog.
fn focus_in_palette() -> bool {
    web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.active_element())
        .is_some_and(|e| inside_palette(&e))
}

fn is_mac() -> bool {
    web_sys::window()
        .and_then(|w| w.navigator().platform().ok())
        .is_some_and(|platform| platform.contains("Mac"))
}

/// Shortcut text for the current screen, or `None` when the keyboard shortcut
/// is not available there (Ctrl+K belongs to the study screen's commands).
fn shortcut_hint(path: &str) -> Option<&'static str> {
    if is_mac() {
        Some("⌘K")
    } else if commands::on_screen(path, "/study") {
        None
    } else {
        Some("Ctrl K")
    }
}

fn is_palette_chord(event: &KeyboardEvent) -> bool {
    event.key().eq_ignore_ascii_case("k")
        && (event.ctrl_key() || event.meta_key())
        && !event.alt_key()
        && !event.shift_key()
}

/// Another modal dialog (study edit/commands, browse delete confirm) is open.
/// The palette's own dialog does not count: it stays in the DOM, hidden.
fn other_modal_open() -> bool {
    web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| {
            d.query_selector("[aria-modal='true']:not(.palette)")
                .ok()
                .flatten()
        })
        .is_some()
}

/// Topbar button: the way in without a keyboard. Hidden until signed in.
#[component]
pub fn PaletteTrigger() -> impl IntoView {
    let handle = expect_context::<PaletteHandle>();
    let location = use_location();
    let hint = move || shortcut_hint(&location.pathname.get());
    let available = move || handle.hosts.get() > 0;

    view! {
        <Show when=available>
            <button
                type="button"
                class="palette-trigger"
                aria-haspopup="dialog"
                aria-label="Search / commands"
                aria-keyshortcuts=move || {
                    hint().map(|h| if h == "⌘K" { "Meta+K" } else { "Control+K" })
                }
                on:click=move |_| handle.open()
            >
                <svg
                    class="palette-trigger-icon"
                    viewBox="0 0 20 20"
                    width="16"
                    height="16"
                    fill="none"
                    stroke="currentColor"
                    stroke-width="1.8"
                    stroke-linecap="round"
                    aria-hidden="true"
                >
                    <circle cx="8.5" cy="8.5" r="5.5" />
                    <path d="M13 13l4 4" />
                </svg>
                <span class="palette-trigger-label">
                    <span class="palette-trigger-long">"Search / commands"</span>
                    <span class="palette-trigger-short">"Search"</span>
                </span>
                {move || hint().map(|h| view! { <kbd class="palette-kbd">{h}</kbd> })}
            </button>
        </Show>
    }
}

/// Global shortcut listener and the dialog itself. Mount it only for
/// signed-in screens.
#[component]
pub fn PaletteHost() -> impl IntoView {
    let handle = expect_context::<PaletteHandle>();
    let location = use_location();
    handle.hosts.update(|n| *n += 1);
    on_cleanup(move || {
        handle.hosts.try_update(|n| *n = n.saturating_sub(1));
        handle.open.try_set(false);
    });

    Effect::new(move |_| {
        let listener = window_event_listener(leptos::ev::keydown, move |event| {
            if event.key() == "Escape" && handle.open.get_untracked() {
                // Focus can still be on its way into the dialog.
                event.prevent_default();
                handle.close();
                return;
            }
            if !is_palette_chord(&event) || event.is_composing() || event.repeat() {
                return;
            }
            if handle.open.get_untracked() {
                event.prevent_default();
                handle.close();
                return;
            }
            // Ctrl+K is the study screen's own commands shortcut.
            let on_study = commands::on_screen(&location.pathname.get_untracked(), "/study");
            if on_study && !event.meta_key() {
                return;
            }
            if other_modal_open() {
                return;
            }
            event.prevent_default();
            handle.open();
        });
        on_cleanup(move || listener.remove());
    });

    view! { <PaletteDialog handle=handle /> }
}

#[derive(Clone, Debug, PartialEq)]
enum DeckState {
    Loading,
    Ready(Vec<DeckEntry>),
    Failed,
}

#[derive(Deserialize)]
struct DeckRow {
    id: String,
    path: String,
    #[serde(rename = "archivedAt", default)]
    archived_at: Option<i64>,
}

#[derive(Deserialize)]
struct DeckList {
    decks: Vec<DeckRow>,
}

async fn fetch_decks() -> DeckState {
    match api::get_json::<DeckList>("/api/decks").await {
        Ok(list) => DeckState::Ready(
            list.decks
                .into_iter()
                .filter(|d| d.archived_at.is_none())
                .map(|d| DeckEntry {
                    id: d.id,
                    path: d.path,
                })
                .collect(),
        ),
        Err(_) => DeckState::Failed,
    }
}

fn option_id(index: usize) -> String {
    format!("palette-opt-{index}")
}

/// The label with the matched characters wrapped in `<mark>`.
fn highlighted(label: &str, positions: &[usize]) -> Vec<AnyView> {
    let mut out: Vec<AnyView> = Vec::new();
    let mut run = String::new();
    let mut run_marked = false;
    let flush = |run: &mut String, marked: bool, out: &mut Vec<AnyView>| {
        if run.is_empty() {
            return;
        }
        let text = std::mem::take(run);
        if marked {
            out.push(view! { <mark class="palette-hit">{text}</mark> }.into_any());
        } else {
            out.push(text.into_any());
        }
    };
    for (index, ch) in label.chars().enumerate() {
        let marked = positions.binary_search(&index).is_ok();
        if marked != run_marked {
            flush(&mut run, run_marked, &mut out);
            run_marked = marked;
        }
        run.push(ch);
    }
    flush(&mut run, run_marked, &mut out);
    out
}

/// Keep the keyboard-active option inside the scrolling list.
fn scroll_option_into_view(index: usize) {
    let Some(document) = web_sys::window().and_then(|w| w.document()) else {
        return;
    };
    let (Some(list), Some(option)) = (
        document
            .get_element_by_id(LIST_ID)
            .and_then(|e| e.dyn_into::<HtmlElement>().ok()),
        document
            .get_element_by_id(&option_id(index))
            .and_then(|e| e.dyn_into::<HtmlElement>().ok()),
    ) else {
        return;
    };
    let top = option.offset_top();
    let bottom = top + option.offset_height();
    if top < list.scroll_top() {
        list.set_scroll_top(top);
    } else if bottom > list.scroll_top() + list.client_height() {
        list.set_scroll_top(bottom - list.client_height());
    }
}

fn trap_tab(event: &KeyboardEvent, dialog: NodeRef<leptos::html::Div>) {
    let Some(dialog) = dialog.get_untracked() else {
        return;
    };
    let Ok(list) = dialog.query_selector_all("input, button:not([disabled])") else {
        return;
    };
    let (Some(first), Some(last)) = (
        list.item(0).and_then(|n| n.dyn_into::<HtmlElement>().ok()),
        list.item(list.length().saturating_sub(1))
            .and_then(|n| n.dyn_into::<HtmlElement>().ok()),
    ) else {
        return;
    };
    let active = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.active_element());
    let is = |el: &HtmlElement| active.as_ref().is_some_and(|a| *a == **el);
    if event.shift_key() && is(&first) {
        event.prevent_default();
        let _ = last.focus();
    } else if !event.shift_key() && is(&last) {
        event.prevent_default();
        let _ = first.focus();
    }
}

fn apply_theme(theme: ThemeHandle, id: &'static str) {
    theme.set(id);
    themes::persist_theme(id);
    themes::apply_body_theme(id);
}

#[component]
fn PaletteDialog(handle: PaletteHandle) -> impl IntoView {
    let theme = expect_context::<ThemeHandle>();
    let location = use_location();
    let navigate = StoredValue::new_local(use_navigate());
    let query = RwSignal::new(String::new());
    let active = RwSignal::new(0usize);
    let decks = RwSignal::new(DeckState::Loading);
    let notice = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let input = NodeRef::<leptos::html::Input>::new();
    let dialog = NodeRef::<leptos::html::Div>::new();

    // Each time the palette opens: start from a clean slate, reload the decks
    // (they may have changed) and put the cursor in the box.
    let generation = StoredValue::new(0u32);
    Effect::new(move |was_open: Option<bool>| {
        let is_open = handle.open.get();
        if is_open && was_open != Some(true) {
            query.set(String::new());
            active.set(0);
            notice.set(None);
            busy.set(false);
            decks.set(DeckState::Loading);
            generation.update_value(|g| *g += 1);
            let mine = generation.get_value();
            spawn_local(async move {
                let state = fetch_decks().await;
                // Ignore an answer for an earlier opening, or after unmount.
                if generation.try_get_value() == Some(mine) {
                    decks.try_set(state);
                }
            });
            // The backdrop may not be visible yet (a hidden element cannot take
            // focus), so try again once it is. That second try must only
            // fill a gap: if focus already reached the dialog, the person may
            // have moved on (Tab to the close button) before the timer fired,
            // and pulling focus back to the box would undo it.
            if let Some(element) = input.get_untracked() {
                let _ = element.focus();
            }
            set_timeout(
                move || {
                    if handle.open.try_get_untracked() != Some(true) || focus_in_palette() {
                        return;
                    }
                    if let Some(element) = input.try_get_untracked().flatten() {
                        let _ = element.focus();
                    }
                },
                std::time::Duration::ZERO,
            );
        }
        is_open
    });

    let all_commands = Memo::new(move |_| {
        let mut list = commands::static_commands(&location.pathname.get(), &theme.id.get());
        if let DeckState::Ready(entries) = decks.get() {
            list.extend(commands::deck_commands(&entries));
        }
        list
    });
    let hits = Memo::new(move |_| commands::search(&all_commands.get(), &query.get()));
    let current = move || active.get().min(hits.with(Vec::len).saturating_sub(1));
    let matching = move || hits.with(|h| h.iter().filter(|hit| !hit.is_search).count());

    Effect::new(move |_| scroll_option_into_view(current()));

    let run = move |hit: Hit| {
        if !handle.open.get_untracked() {
            return; // already closing
        }
        let Command { action, .. } = hit.command;
        match action {
            Action::Go(url) => {
                let go = navigate.get_value();
                let here = location.pathname.get_untracked();
                // Navigating replaces the page this dialog lives in, so wait
                // until the click/key event that ran the command has finished.
                handle.close();
                set_timeout(
                    move || {
                        if commands::path_of(&url) == here && here != "/browse" {
                            // Study reads its URL query once on mount, so a full
                            // load is the reliable way to apply a new one on the
                            // same screen. Browse reacts to `?q=` changes itself.
                            if let Some(window) = web_sys::window() {
                                let _ = window.location().set_href(&url);
                            }
                        } else {
                            go(&url, Default::default());
                        }
                    },
                    std::time::Duration::ZERO,
                );
            }
            Action::Theme(id) => {
                apply_theme(theme, id);
                handle.close();
            }
            Action::Logout => {
                if busy.get_untracked() {
                    return;
                }
                busy.set(true);
                notice.set(Some("Logging out…".to_string()));
                spawn_local(async move {
                    let result = api::post_json_csrf::<serde_json::Value, _>(
                        "/api/auth/logout",
                        &serde_json::json!({}),
                    )
                    .await;
                    match result {
                        Ok(_) => {
                            if let Some(window) = web_sys::window() {
                                let _ = window.location().set_href("/login");
                            }
                        }
                        Err(_) => {
                            busy.try_set(false);
                            notice.try_set(Some("Could not log out. Try again.".to_string()));
                        }
                    }
                });
            }
        }
    };

    let on_keydown = move |event: KeyboardEvent| {
        if !handle.open.get_untracked() {
            return;
        }
        // Nothing typed in here may reach the shortcuts of the screen behind.
        event.stop_propagation();
        if event.is_composing() {
            return;
        }
        let key = event.key();
        let len = hits.with(Vec::len);
        if is_palette_chord(&event) {
            event.prevent_default();
            handle.close();
            return;
        }
        match key.as_str() {
            "Escape" => {
                event.prevent_default();
                handle.close();
            }
            "ArrowDown" if len > 0 => {
                event.prevent_default();
                active.set((current() + 1) % len);
            }
            "ArrowUp" if len > 0 => {
                event.prevent_default();
                active.set((current() + len - 1) % len);
            }
            "Enter" => {
                // Enter on the close button is its normal click.
                let on_button = event
                    .target()
                    .and_then(|t| t.dyn_into::<HtmlElement>().ok())
                    .is_some_and(|el| el.tag_name() == "BUTTON");
                if on_button {
                    return;
                }
                event.prevent_default();
                if let Some(hit) = hits.with(|h| h.get(current()).cloned()) {
                    run(hit);
                }
            }
            "Tab" => trap_tab(&event, dialog),
            _ => {}
        }
    };

    view! {
        <div
            class="palette-backdrop"
            hidden=move || !handle.open.get()
            on:click=move |_| handle.close()
            on:keydown=on_keydown
        >
            <div
                class="palette"
                role="dialog"
                aria-modal="true"
                aria-label="Command palette"
                node_ref=dialog
                on:click=move |ev| ev.stop_propagation()
            >
                <div class="palette-head">
                    <input
                        node_ref=input
                        type="text"
                        class="palette-input"
                        role="combobox"
                        aria-label="Search commands"
                        aria-expanded="true"
                        aria-controls=LIST_ID
                        aria-autocomplete="list"
                        aria-activedescendant=move || option_id(current())
                        placeholder="Type a command or search cards…"
                        autocomplete="off"
                        autocapitalize="off"
                        spellcheck="false"
                        enterkeyhint="go"
                        prop:value=move || query.get()
                        on:input=move |ev| {
                            query.set(event_target_value(&ev));
                            active.set(0);
                            notice.set(None);
                        }
                    />
                    <button
                        type="button"
                        class="palette-close"
                        aria-label="Close command palette"
                        on:click=move |_| handle.close()
                    >
                        <span aria-hidden="true">"Esc"</span>
                    </button>
                </div>
                {move || {
                    (matching() == 0 && !query.with(|q| q.trim().is_empty()))
                        .then(|| {
                            view! {
                                <p class="palette-empty" role="status">"No matching commands"</p>
                            }
                        })
                }}
                <ul class="palette-list" id=LIST_ID role="listbox" aria-label="Commands">
                    {move || {
                        hits.get()
                            .into_iter()
                            .enumerate()
                            .map(|(index, hit)| {
                                let label = highlighted(&hit.command.label, &hit.positions);
                                let category = hit.command.category;
                                let is_active = move || current() == index;
                                view! {
                                    <li
                                        id=option_id(index)
                                        role="option"
                                        class=move || {
                                            if is_active() {
                                                "palette-option is-active"
                                            } else {
                                                "palette-option"
                                            }
                                        }
                                        aria-selected=move || is_active().to_string()
                                        on:mousedown=move |ev| ev.prevent_default()
                                        on:mousemove=move |_| {
                                            if active.get_untracked() != index {
                                                active.set(index);
                                            }
                                        }
                                        on:click=move |_| run(hit.clone())
                                    >
                                        <span class="palette-label">{label}</span>
                                        <span class="palette-tag">{category}</span>
                                    </li>
                                }
                            })
                            .collect_view()
                    }}
                </ul>
                {move || match decks.get() {
                    DeckState::Loading => {
                        Some(view! { <p class="palette-note" role="status">"Loading decks…"</p> })
                    }
                    DeckState::Failed => {
                        Some(
                            view! {
                                <p class="palette-note" role="status">
                                    "Could not load decks. Deck commands are unavailable."
                                </p>
                            },
                        )
                    }
                    DeckState::Ready(_) => None,
                }}
                {move || {
                    notice
                        .get()
                        .map(|text| view! { <p class="palette-note" role="status">{text}</p> })
                }}
                <div class="palette-foot">
                    <span class="palette-count" role="status">
                        {move || {
                            let n = matching();
                            format!("{n} {}", if n == 1 { "command" } else { "commands" })
                        }}
                    </span>
                    <span class="palette-keys" aria-hidden="true">
                        "↑↓ move · Enter run · Esc close"
                    </span>
                </div>
            </div>
        </div>
    }
}
