//! Browse screen: searchable, paginated card table with bulk actions.
//!
//! Search syntax (see `crates/srep-browse/src/query.rs`): `deck:`, `tag:`,
//! `is:due|new|suspended`, `prop:lapses>3`, quoted/free text. The server does
//! the parsing; this screen only sends the raw text and shows "not valid" on a
//! 400. Row text comes from the server's markup-stripped `frontText` and is
//! always rendered as text, never as HTML.

use leptos::{prelude::*, task::spawn_local};
use leptos_router::hooks::use_query_map;
use serde::Deserialize;
use serde_json::json;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{HtmlElement, KeyboardEvent};

use super::state::{StateKind, StatePanel};
use crate::api::{self, ApiError};

const PAGE_SIZE: usize = 50;

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct BrowseRow {
    card_id: String,
    note_id: String,
    deck_path: String,
    state: String,
    due: i64,
    lapses: i32,
    front_text: String,
    #[serde(default)]
    tags: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BrowseReply {
    rows: Vec<BrowseRow>,
    next_cursor: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct DeckOption {
    id: String,
    path: String,
    #[serde(rename = "archivedAt", default)]
    archived_at: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct DeckListReply {
    decks: Vec<DeckOption>,
}

#[derive(Clone, Copy)]
struct Signals {
    /// The text in the search box.
    query: RwSignal<String>,
    rows: RwSignal<Vec<BrowseRow>>,
    next_cursor: RwSignal<Option<String>>,
    /// Selected card ids.
    selected: RwSignal<Vec<String>>,
    /// Index of the keyboard-active row.
    active: RwSignal<usize>,
    decks: RwSignal<Vec<DeckOption>>,
    deck_choice: RwSignal<String>,
    tag_text: RwSignal<String>,
    loading: RwSignal<bool>,
    bad_query: RwSignal<bool>,
    /// Bulk-action and form errors (not retryable as a group).
    error: RwSignal<Option<String>>,
    /// The last page request failed; Retry repeats `last_query`.
    load_error: RwSignal<Option<String>>,
    /// The query the table currently reflects (not the text being typed).
    last_query: RwSignal<String>,
    status: RwSignal<String>,
    busy: RwSignal<bool>,
    delete_open: RwSignal<bool>,
    /// Bumped per request so a slow, stale response never overwrites a newer one.
    serial: RwSignal<u32>,
}

impl Signals {
    fn new() -> Self {
        Self {
            query: RwSignal::new(String::new()),
            rows: RwSignal::new(Vec::new()),
            next_cursor: RwSignal::new(None),
            selected: RwSignal::new(Vec::new()),
            active: RwSignal::new(0),
            decks: RwSignal::new(Vec::new()),
            deck_choice: RwSignal::new(String::new()),
            tag_text: RwSignal::new(String::new()),
            loading: RwSignal::new(true),
            bad_query: RwSignal::new(false),
            error: RwSignal::new(None),
            load_error: RwSignal::new(None),
            last_query: RwSignal::new(String::new()),
            status: RwSignal::new(String::new()),
            busy: RwSignal::new(false),
            delete_open: RwSignal::new(false),
            serial: RwSignal::new(0),
        }
    }
}

/// `/api/browse?q=…&limit=…[&cursor=…]` with the query percent-encoded.
fn browse_url(query: &str, cursor: Option<&str>) -> String {
    let encoded = String::from(js_sys::encode_uri_component(query));
    let mut url = format!("/api/browse?q={encoded}&limit={PAGE_SIZE}");
    if let Some(cursor) = cursor {
        url.push_str("&cursor=");
        url.push_str(&String::from(js_sys::encode_uri_component(cursor)));
    }
    url
}

/// Loads a page for `query`. `cursor = None` replaces the table; `Some`
/// appends the next page.
fn load(signals: Signals, query: String, cursor: Option<String>) {
    let serial = signals.serial.get_untracked().wrapping_add(1);
    signals.serial.set(serial);
    signals.loading.set(true);
    let append = cursor.is_some();
    if !append {
        signals.last_query.set(query.clone());
    }
    spawn_local(async move {
        let result = api::get_json::<BrowseReply>(&browse_url(&query, cursor.as_deref())).await;
        if signals.serial.get_untracked() != serial {
            return; // a newer request superseded this one
        }
        signals.loading.set(false);
        match result {
            Ok(reply) => {
                signals.bad_query.set(false);
                signals.error.set(None);
                signals.load_error.set(None);
                signals.next_cursor.set(reply.next_cursor);
                if append {
                    signals.rows.update(|rows| rows.extend(reply.rows));
                } else {
                    signals.active.set(0);
                    signals.rows.set(reply.rows);
                }
                // Drop selections whose rows are gone.
                let present: Vec<String> = signals
                    .rows
                    .with_untracked(|rows| rows.iter().map(|r| r.card_id.clone()).collect());
                signals
                    .selected
                    .update(|selected| selected.retain(|id| present.contains(id)));
            }
            Err(ApiError { status: 400, .. }) => {
                signals.bad_query.set(true);
                signals.error.set(None);
                signals.load_error.set(None);
                if !append {
                    signals.rows.set(Vec::new());
                    signals.next_cursor.set(None);
                }
            }
            Err(ApiError { status, .. }) => {
                signals.bad_query.set(false);
                signals
                    .load_error
                    .set(Some(format!("Could not load cards (HTTP {status}).")));
            }
        }
    });
}

fn selected_note_ids(signals: Signals) -> Vec<String> {
    let selected = signals.selected.get_untracked();
    let mut ids: Vec<String> = signals.rows.with_untracked(|rows| {
        rows.iter()
            .filter(|r| selected.contains(&r.card_id))
            .map(|r| r.note_id.clone())
            .collect()
    });
    ids.sort();
    ids.dedup();
    ids
}

/// POSTs a bulk action, then reloads the first page.
fn run_bulk(signals: Signals, path: &'static str, body: serde_json::Value, done: String) {
    if signals.busy.get_untracked() {
        return;
    }
    signals.busy.set(true);
    signals.status.set(String::new());
    signals.error.set(None);
    spawn_local(async move {
        let result = api::post_json_csrf::<serde_json::Value, _>(path, &body).await;
        signals.busy.set(false);
        match result {
            Ok(_) => {
                signals.delete_open.set(false);
                signals.selected.set(Vec::new());
                signals.status.set(done);
                load(signals, signals.query.get_untracked(), None);
            }
            Err(ApiError { status: 404, .. }) => signals.error.set(Some(
                "One selected card was not found. Nothing was changed.".to_string(),
            )),
            Err(ApiError { status, .. }) => signals
                .error
                .set(Some(format!("The action failed (HTTP {status})."))),
        }
    });
}

fn plural(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// Repeats the request that produced the table (first page).
fn retry_load(signals: Signals) {
    signals.load_error.set(None);
    load(signals, signals.last_query.get_untracked(), None);
}

/// Empties the search box and shows every card again.
fn clear_search(signals: Signals) {
    signals.query.set(String::new());
    signals.status.set(String::new());
    load(signals, String::new(), None);
}

fn format_due(row: &BrowseRow) -> String {
    if row.state == "new" || row.due <= 0 {
        return "—".to_string();
    }
    let iso = String::from(js_sys::Date::new(&JsValue::from_f64(row.due as f64)).to_iso_string());
    iso.get(..10).unwrap_or("—").to_string()
}

fn toggle(signals: Signals, card_id: &str, on: bool) {
    signals.selected.update(|selected| {
        selected.retain(|id| id != card_id);
        if on {
            selected.push(card_id.to_string());
        }
    });
}

fn event_target_is_control(event: &KeyboardEvent) -> bool {
    event
        .target()
        .and_then(|t| t.dyn_into::<HtmlElement>().ok())
        .is_some_and(|el| {
            matches!(
                el.tag_name().as_str(),
                "INPUT" | "TEXTAREA" | "SELECT" | "BUTTON" | "A"
            )
        })
}

/// Grid keys: arrows / j / k / Home / End move, Space toggles the active row,
/// Ctrl+A selects all, Escape clears. Nothing here deletes or rates.
fn handle_grid_key(event: KeyboardEvent, signals: Signals) {
    if event_target_is_control(&event) || event.alt_key() || event.meta_key() {
        return;
    }
    let len = signals.rows.with_untracked(Vec::len);
    if len == 0 {
        return;
    }
    let key = event.key();
    let last = len - 1;
    let active = signals.active.get_untracked().min(last);
    if event.ctrl_key() {
        if key.eq_ignore_ascii_case("a") {
            event.prevent_default();
            let all = signals
                .rows
                .with_untracked(|rows| rows.iter().map(|r| r.card_id.clone()).collect());
            signals.selected.set(all);
        }
        return;
    }
    match key.as_str() {
        "ArrowDown" | "j" => {
            event.prevent_default();
            signals.active.set((active + 1).min(last));
        }
        "ArrowUp" | "k" => {
            event.prevent_default();
            signals.active.set(active.saturating_sub(1));
        }
        "Home" => {
            event.prevent_default();
            signals.active.set(0);
        }
        "End" => {
            event.prevent_default();
            signals.active.set(last);
        }
        " " => {
            event.prevent_default(); // keep the page from scrolling
            if let Some(id) = signals
                .rows
                .with_untracked(|rows| rows.get(active).map(|r| r.card_id.clone()))
            {
                let on = !signals.selected.with_untracked(|s| s.contains(&id));
                toggle(signals, &id, on);
            }
        }
        "Escape" => signals.selected.set(Vec::new()),
        _ => {}
    }
}

fn focus(node: NodeRef<leptos::html::Button>) {
    if let Some(el) = node.get().and_then(|el| el.dyn_into::<HtmlElement>().ok()) {
        let _ = el.focus();
    }
}

fn trap_dialog_tab(event: &KeyboardEvent, dialog: NodeRef<leptos::html::Div>) {
    let Some(dialog) = dialog.get().and_then(|d| d.dyn_into::<HtmlElement>().ok()) else {
        return;
    };
    let Ok(list) = dialog.query_selector_all("button:not([disabled])") else {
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
    let is = |el: &HtmlElement| {
        active
            .as_ref()
            .is_some_and(|a| JsValue::from(a.clone()) == JsValue::from(el.clone()))
    };
    if event.shift_key() && is(&first) {
        event.prevent_default();
        let _ = last.focus();
    } else if !event.shift_key() && is(&last) {
        event.prevent_default();
        let _ = first.focus();
    }
}

#[component]
pub fn BrowseScreen() -> impl IntoView {
    let signals = Signals::new();
    let url_query = use_query_map();
    let delete_button = NodeRef::<leptos::html::Button>::new();
    let cancel_button = NodeRef::<leptos::html::Button>::new();
    let dialog = NodeRef::<leptos::html::Div>::new();
    let grid = NodeRef::<leptos::html::Div>::new();

    Effect::new(move |_| {
        let initial = url_query.with_untracked(|q| q.get("q").unwrap_or_default());
        signals.query.set(initial.clone());
        load(signals, initial, None);
        spawn_local(async move {
            if let Ok(reply) = api::get_json::<DeckListReply>("/api/decks").await {
                let mut decks: Vec<DeckOption> = reply
                    .decks
                    .into_iter()
                    .filter(|d| d.archived_at.is_none())
                    .collect();
                decks.sort_by(|a, b| a.path.to_lowercase().cmp(&b.path.to_lowercase()));
                if let Some(first) = decks.first() {
                    signals.deck_choice.set(first.id.clone());
                }
                signals.decks.set(decks);
            }
        });
    });

    // A new `?q=` on the same screen (e.g. from the command palette) re-runs the
    // search without a page load. The first run is handled by the effect above.
    Effect::new(move |previous: Option<String>| {
        let q = url_query.with(|q| q.get("q").unwrap_or_default());
        if previous.is_some() && q != signals.query.get_untracked() {
            signals.query.set(q.clone());
            signals.status.set(String::new());
            load(signals, q.clone(), None);
        }
        q
    });

    let selected_count = move || signals.selected.with(Vec::len);
    let none_selected = move || selected_count() == 0 || signals.busy.get();

    let submit = move |event: leptos::ev::SubmitEvent| {
        event.prevent_default();
        signals.status.set(String::new());
        load(signals, signals.query.get_untracked(), None);
    };

    let tag_action = move |add: bool| {
        let tag = signals.tag_text.get_untracked().trim().to_string();
        if tag.is_empty() {
            signals.error.set(Some("Enter a tag first.".to_string()));
            return;
        }
        let notes = selected_note_ids(signals);
        let body = if add {
            json!({"noteIds": notes, "add": [tag], "remove": []})
        } else {
            json!({"noteIds": notes, "add": [], "remove": [tag]})
        };
        let done = if add { "Tag added." } else { "Tag removed." };
        run_bulk(signals, "/api/notes/tags", body, done.to_string());
    };
    let card_action = move |path: &'static str, done: &'static str| {
        let cards = signals.selected.get_untracked();
        run_bulk(signals, path, json!({ "cardIds": cards }), done.to_string());
    };
    let move_action = move |_| {
        let deck = signals.deck_choice.get_untracked();
        if deck.is_empty() {
            return;
        }
        let cards = signals.selected.get_untracked();
        run_bulk(
            signals,
            "/api/cards/move",
            json!({ "cardIds": cards, "deckId": deck }),
            "Cards moved.".to_string(),
        );
    };
    let confirm_delete = move |_| {
        let notes = selected_note_ids(signals);
        run_bulk(
            signals,
            "/api/notes/trash",
            json!({ "noteIds": notes }),
            "Notes moved to the trash.".to_string(),
        );
    };
    let close_dialog = move || {
        signals.delete_open.set(false);
        focus(delete_button);
    };
    // "Confirm delete" is disabled while the request is in flight, which drops
    // keyboard focus to <body>. When a failed delete leaves the dialog open,
    // put focus back inside it so Escape and the Tab trap keep working.
    Effect::new(move |was_busy: Option<bool>| {
        let busy = signals.busy.get();
        if was_busy == Some(true) && !busy && signals.delete_open.get_untracked() {
            focus(cancel_button);
        }
        busy
    });

    view! {
        <section
            class="screen-browse"
            on:keydown=move |ev: KeyboardEvent| {
                // Escape closes the delete dialog wherever focus currently is.
                if ev.key() == "Escape" && signals.delete_open.get_untracked() {
                    ev.prevent_default();
                    close_dialog();
                }
            }
        >
            <p class="tui-eyebrow">"Browse"</p>
            <h1 class="screen-title">"Browse"</h1>

            <form class="browse-search" role="search" on:submit=submit>
                <label class="browse-search-field">
                    <span class="visually-hidden">"Search"</span>
                    <input
                        type="text"
                        name="q"
                        aria-label="Search"
                        placeholder="deck:Spanish tag:animals is:due prop:lapses>3"
                        autocomplete="off"
                        spellcheck="false"
                        prop:value=move || signals.query.get()
                        on:input=move |ev| signals.query.set(event_target_value(&ev))
                        on:keydown=move |ev: KeyboardEvent| {
                            if ev.key() == "Escape" {
                                ev.prevent_default();
                                if signals.query.get_untracked().is_empty() {
                                    if let Some(t) = ev.target().and_then(|t| t.dyn_into::<HtmlElement>().ok()) {
                                        let _ = t.blur();
                                    }
                                } else {
                                    signals.query.set(String::new());
                                }
                            }
                        }
                    />
                </label>
                <button type="submit" class="browse-btn">"Search"</button>
            </form>

            {move || {
                signals.bad_query.get().then(|| {
                    view! {
                        <p class="error" role="alert">"The search is not valid."</p>
                        <p class="tui-dim browse-hint">
                            "Filters are deck:Name, tag:name, is:due, is:new, is:suspended and prop:lapses>3. Quote phrases that contain spaces."
                        </p>
                    }
                })
            }}
            {move || {
                signals.error.get().map(|msg| view! { <p class="error" role="alert">{msg}</p> })
            }}
            {move || {
                // With rows on screen a failed reload is a banner; with none it
                // replaces the empty table (below).
                let rows_present = signals.rows.with(|rows| !rows.is_empty());
                signals.load_error.get().filter(|_| rows_present).map(|msg| {
                    view! {
                        <div class="inline-alert">
                            <p class="error" role="alert">{msg}</p>
                            <button type="button" class="browse-btn" on:click=move |_| retry_load(signals)>
                                "Retry"
                            </button>
                        </div>
                    }
                })
            }}
            <p class="tui-dim browse-status" role="status" aria-live="polite">
                {move || signals.status.get()}
            </p>

            <div class="browse-bulk" role="group" aria-label="Bulk actions" hidden=move || signals.rows.with(Vec::is_empty)>
                <p class="tui-dim browse-selected" aria-live="polite">
                    {move || {
                        let n = selected_count();
                        if n == 0 { "No cards selected".to_string() } else { plural(n, "card selected", "cards selected") }
                    }}
                </p>
                <div class="browse-bulk-row">
                    <label class="browse-field">
                        <span>"Tag"</span>
                        <input
                            type="text"
                            aria-label="Tag"
                            autocomplete="off"
                            maxlength="100"
                            prop:value=move || signals.tag_text.get()
                            on:input=move |ev| signals.tag_text.set(event_target_value(&ev))
                        />
                    </label>
                    <button type="button" class="browse-btn" disabled=none_selected
                        on:click=move |_| tag_action(true)>"Add tag"</button>
                    <button type="button" class="browse-btn" disabled=none_selected
                        on:click=move |_| tag_action(false)>"Remove tag"</button>
                </div>
                <div class="browse-bulk-row">
                    <label class="browse-field">
                        <span>"Deck"</span>
                        <select
                            aria-label="Deck"
                            prop:value=move || signals.deck_choice.get()
                            on:change=move |ev| signals.deck_choice.set(event_target_value(&ev))
                        >
                            <For
                                each=move || signals.decks.get()
                                key=|d| d.id.clone()
                                children=move |d| view! { <option value=d.id.clone()>{d.path.clone()}</option> }
                            />
                        </select>
                    </label>
                    <button type="button" class="browse-btn" on:click=move_action
                        disabled=move || none_selected() || signals.deck_choice.get().is_empty()>
                        "Move"
                    </button>
                </div>
                <div class="browse-bulk-row">
                    <button type="button" class="browse-btn" disabled=none_selected
                        on:click=move |_| card_action("/api/cards/suspend", "Cards suspended.")>
                        "Suspend"
                    </button>
                    <button type="button" class="browse-btn" disabled=none_selected
                        on:click=move |_| card_action("/api/cards/unsuspend", "Cards unsuspended.")>
                        "Unsuspend"
                    </button>
                    <button
                        type="button"
                        class="browse-btn browse-btn-danger"
                        node_ref=delete_button
                        disabled=none_selected
                        on:click=move |_| {
                            signals.delete_open.set(true);
                            // Wait for the dialog to render, then focus Cancel.
                            let cb = wasm_bindgen::closure::Closure::once(move || focus(cancel_button));
                            if let Some(w) = web_sys::window() {
                                let _ = w.set_timeout_with_callback_and_timeout_and_arguments_0(
                                    cb.as_ref().unchecked_ref(), 0);
                                cb.forget();
                            }
                        }
                    >
                        "Delete"
                    </button>
                </div>
            </div>

            <div class="browse-grid-wrap" hidden=move || signals.rows.with(Vec::is_empty)>
                <div
                    class="browse-grid"
                    role="grid"
                    aria-label="Cards"
                    aria-multiselectable="true"
                    aria-busy=move || signals.loading.get().to_string()
                    aria-activedescendant=move || {
                        signals.rows.with(|rows| {
                            rows.get(signals.active.get()).map(|r| format!("browse-row-{}", r.card_id))
                        })
                    }
                    tabindex="0"
                    node_ref=grid
                    on:keydown=move |ev| handle_grid_key(ev, signals)
                >
                    <div class="browse-head" role="row">
                        <span role="columnheader" class="col-check"><span class="visually-hidden">"Select"</span></span>
                        <span role="columnheader" class="col-front">"Front"</span>
                        <span role="columnheader" class="col-deck">"Deck"</span>
                        <span role="columnheader" class="col-state">"State"</span>
                        <span role="columnheader" class="col-due">"Due"</span>
                        <span role="columnheader" class="col-lapses">"Lapses"</span>
                        <span role="columnheader" class="col-tags">"Tags"</span>
                    </div>
                    <For
                        each=move || signals.rows.get()
                        // The key covers everything a row shows, so a bulk action
                        // (suspend, move, tag) re-renders the rows it changed.
                        key=|r| {
                            format!(
                                "{}|{}|{}|{}|{}|{}",
                                r.card_id,
                                r.state,
                                r.deck_path,
                                r.due,
                                r.lapses,
                                r.tags.join("\u{1f}"),
                            )
                        }
                        children=move |row| {
                            let id = row.card_id.clone();
                            let row_id = format!("browse-row-{id}");
                            let is_selected = {
                                let id = id.clone();
                                move || signals.selected.with(|s| s.contains(&id))
                            };
                            let is_selected_row = is_selected.clone();
                            let is_active = {
                                let id = id.clone();
                                move || signals.rows.with(|rows| {
                                    rows.get(signals.active.get()).is_some_and(|r| r.card_id == id)
                                })
                            };
                            let click_id = id.clone();
                            let check_id = id.clone();
                            let label = format!("Select {}", row.front_text);
                            let due = format_due(&row);
                            let tags = row.tags.join(", ");
                            view! {
                                <div
                                    id=row_id
                                    role="row"
                                    class="browse-row"
                                    class:is-active=is_active.clone()
                                    class:is-selected=is_selected_row
                                    aria-selected=move || is_active().to_string()
                                    on:click=move |ev: leptos::ev::MouseEvent| {
                                        let idx = signals.rows.with_untracked(|rows| {
                                            rows.iter().position(|r| r.card_id == click_id)
                                        });
                                        if let Some(i) = idx { signals.active.set(i); }
                                        // Real pointer clicks hand focus to the grid so the
                                        // row keys work; keyboard-synthesised clicks
                                        // (detail 0) keep focus where it is.
                                        if ev.detail() > 0 {
                                            if let Some(el) = grid.get() {
                                                let _ = el.focus();
                                            }
                                        }
                                    }
                                >
                                    <span role="gridcell" class="col-check">
                                        <input
                                            type="checkbox"
                                            aria-label=label
                                            prop:checked=is_selected
                                            on:change=move |ev| toggle(signals, &check_id, event_target_checked(&ev))
                                        />
                                    </span>
                                    <span role="gridcell" class="col-front" title=row.front_text.clone()>{row.front_text.clone()}</span>
                                    <span role="gridcell" class="col-deck" title=row.deck_path.clone()>{row.deck_path.clone()}</span>
                                    <span role="gridcell" class="col-state">{row.state.clone()}</span>
                                    <span role="gridcell" class="col-due">{due}</span>
                                    <span role="gridcell" class="col-lapses">{row.lapses.to_string()}</span>
                                    <span role="gridcell" class="col-tags" title=tags.clone()>{tags.clone()}</span>
                                </div>
                            }
                        }
                    />
                </div>
            </div>

            {move || {
                let empty = signals.rows.with(Vec::is_empty);
                if !empty {
                    return signals
                        .loading
                        .get()
                        .then(|| view! { <p class="tui-dim">"Loading…"</p> }.into_any());
                }
                if signals.loading.get() {
                    return Some(
                        view! { <StatePanel kind=StateKind::Loading title="Loading cards…" /> }
                            .into_any(),
                    );
                }
                if signals.load_error.get().is_some() {
                    return Some(
                        view! {
                            <StatePanel kind=StateKind::Error title="Cards could not be loaded">
                                <p class="state-body">{move || signals.load_error.get()}</p>
                                <div class="state-actions">
                                    <button type="button" class="browse-btn btn-primary"
                                        on:click=move |_| retry_load(signals)>
                                        "Retry"
                                    </button>
                                </div>
                            </StatePanel>
                        }
                        .into_any(),
                    );
                }
                if signals.bad_query.get() {
                    return None;
                }
                let query = signals.last_query.get();
                Some(if query.trim().is_empty() {
                    view! {
                        <StatePanel kind=StateKind::Empty title="No cards yet">
                            <p class="state-body">
                                "Cards show up here once you add notes or import a package."
                            </p>
                        </StatePanel>
                    }
                    .into_any()
                } else {
                    view! {
                        <StatePanel kind=StateKind::Empty title="No cards match">
                            <p class="state-body"><code class="state-query">{query}</code></p>
                            <p class="state-body">
                                "Check the spelling, or search plain words from the front of a card. Filters: deck:, tag:, is:due, is:new, is:suspended, prop:lapses>3."
                            </p>
                            <div class="state-actions">
                                <button type="button" class="browse-btn btn-primary"
                                    on:click=move |_| clear_search(signals)>
                                    "Clear search"
                                </button>
                            </div>
                        </StatePanel>
                    }
                    .into_any()
                })
            }}
            {move || {
                signals.next_cursor.get().map(|cursor| {
                    view! {
                        <button type="button" class="browse-btn browse-more"
                            on:click=move |_| load(signals, signals.query.get_untracked(), Some(cursor.clone()))>
                            "Load more"
                        </button>
                    }
                })
            }}

            {move || {
                signals.delete_open.get().then(|| {
                    let notes = selected_note_ids(signals).len();
                    let cards = signals.selected.with_untracked(Vec::len);
                    view! {
                        <div class="browse-dialog-backdrop">
                            <div
                                node_ref=dialog
                                class="browse-dialog"
                                role="dialog"
                                aria-modal="true"
                                aria-label="Delete selected notes"
                                on:keydown=move |ev: KeyboardEvent| match ev.key().as_str() {
                                    "Escape" => { ev.prevent_default(); ev.stop_propagation(); close_dialog(); }
                                    "Tab" => trap_dialog_tab(&ev, dialog),
                                    _ => {}
                                }
                            >
                                <h2>"Delete selected notes"</h2>
                                <p>
                                    {format!(
                                        "Move {} ({}) to the trash? Deleting a note removes all of its cards.",
                                        plural(notes, "note", "notes"),
                                        plural(cards, "card", "cards"),
                                    )}
                                </p>
                                <div class="browse-dialog-actions">
                                    <button type="button" class="browse-btn" node_ref=cancel_button
                                        on:click=move |_| close_dialog()>"Cancel"</button>
                                    <button type="button" class="browse-btn browse-btn-danger"
                                        disabled=move || signals.busy.get()
                                        on:click=confirm_delete>"Confirm delete"</button>
                                </div>
                            </div>
                        </div>
                    }
                })
            }}
        </section>
    }
}
