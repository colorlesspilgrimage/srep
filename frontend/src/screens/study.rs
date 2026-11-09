use leptos::{prelude::*, task::spawn_local};
use leptos_router::{components::A, hooks::use_query_map};
use serde::{Deserialize, Serialize};
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{HtmlElement, KeyboardEvent};

use super::state::{StateKind, StatePanel};
use crate::{
    api, offline_pack,
    repository::{model::ConflictRecord, StoredPack},
    sanitize,
    study_controller::{
        back_repeats_front, NextReply, OnlineStudyController, StudyCard, StudyController,
    },
    sync::{self, SyncStatus},
};

#[derive(Clone, Debug)]
enum StudyLoad {
    Loading,
    Ready(NextReply),
    Error(String),
    /// The `deck` query parameter is not a UUID; retrying cannot help.
    InvalidDeck,
    OfflinePack(StoredPack, usize),
}

/// Extra context for the "nothing left to study" screen, fetched after the
/// study queue reports `done`. Failures leave the defaults and the screen
/// simply shows less.
#[derive(Clone, Debug, Default, PartialEq)]
struct DoneInfo {
    /// `Some(true)` when the library has no active decks at all.
    no_decks: Option<bool>,
    /// First upcoming day with reviews scheduled, and how many.
    next_day: Option<(String, u32)>,
}

#[derive(Debug, Deserialize)]
struct DeckListReply {
    decks: Vec<DeckSummary>,
}

#[derive(Debug, Deserialize)]
struct DeckSummary {
    #[serde(rename = "archivedAt", default)]
    archived_at: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct ForecastReply {
    days: Vec<ForecastDay>,
}

#[derive(Debug, Deserialize)]
struct ForecastDay {
    date: String,
    due: u32,
}

#[derive(Clone, Copy)]
struct StudySignals {
    state: RwSignal<StudyLoad>,
    revealed: RwSignal<bool>,
    submitting: RwSignal<bool>,
    shown_at: RwSignal<f64>,
    offline_enabled: RwSignal<bool>,
    offline_pending: RwSignal<usize>,
    offline_can_cancel: RwSignal<bool>,
    refresh: RwSignal<u32>,
    conflicts: RwSignal<Vec<ConflictRecord>>,
    status_message: RwSignal<Option<String>>,
    last_next: RwSignal<Option<String>>,
    done_info: RwSignal<DoneInfo>,
    edit_open: RwSignal<bool>,
    edit_loading: RwSignal<bool>,
    edit_saving: RwSignal<bool>,
    edit_error: RwSignal<Option<String>>,
    edit_fields: RwSignal<Vec<String>>,
    edit_note_id: RwSignal<Option<String>>,
    commands_open: RwSignal<bool>,
    /// Bumped by every (re)load of the queue; a load response that finds it
    /// changed has been superseded and must not touch the screen.
    load_epoch: StoredValue<Epoch>,
    /// Bumped when the URL moves the screen to another deck (or offline mode),
    /// and when the screen unmounts. Answers, edits and other actions started
    /// in an earlier session must not touch the new one.
    session_epoch: StoredValue<Epoch>,
}

impl StudySignals {
    fn begin_load(&self) -> u64 {
        self.load_epoch
            .try_update_value(Epoch::advance)
            .unwrap_or_default()
    }

    fn load_is_current(&self, token: u64) -> bool {
        self.load_epoch
            .try_with_value(|epoch| epoch.is_current(token))
            .unwrap_or(false)
    }

    fn session_token(&self) -> u64 {
        self.session_epoch
            .try_with_value(Epoch::current)
            .unwrap_or_default()
    }

    fn session_is_current(&self, token: u64) -> bool {
        self.session_epoch
            .try_with_value(|epoch| epoch.is_current(token))
            .unwrap_or(false)
    }

    /// Forgets everything that belongs to the previous deck: the queue and its
    /// counts, the revealed side, the pending submit, the edit dialog, the
    /// commands overlay and the offline-pack bookkeeping. The conflict list is
    /// library-wide and stays.
    fn reset_session(&self) {
        self.session_epoch.update_value(|epoch| {
            epoch.advance();
        });
        self.state.set(StudyLoad::Loading);
        self.revealed.set(false);
        self.submitting.set(false);
        self.shown_at.set(0.0);
        self.offline_pending.set(0);
        self.offline_can_cancel.set(false);
        self.status_message.set(None);
        self.last_next.set(None);
        self.done_info.set(DoneInfo::default());
        self.edit_open.set(false);
        self.edit_loading.set(false);
        self.edit_saving.set(false);
        self.edit_error.set(None);
        self.edit_fields.set(Vec::new());
        self.edit_note_id.set(None);
        self.commands_open.set(false);
    }
}

/// Which queue the URL asks for. Two URLs with the same scope show the same
/// session; a different scope starts a new one.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Scope {
    deck: Option<String>,
    offline: bool,
}

impl Scope {
    fn from_query(deck: Option<String>, offline: Option<&str>) -> Self {
        Self {
            deck,
            offline: offline == Some("1"),
        }
    }

    /// True when `self` replaces a different, earlier scope.
    fn replaces(&self, previous: Option<&Scope>) -> bool {
        previous.is_some_and(|previous| previous != self)
    }
}

/// A counter that tells a response whether it is still wanted: take a token
/// before the request, compare it afterwards.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Epoch(u64);

impl Epoch {
    fn current(&self) -> u64 {
        self.0
    }

    fn advance(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(1);
        self.0
    }

    fn is_current(&self, token: u64) -> bool {
        self.0 == token
    }
}

#[derive(Debug, Deserialize)]
struct NoteReply {
    note: NoteData,
}

#[derive(Debug, Deserialize)]
struct NoteData {
    fields: Vec<String>,
}

#[derive(Serialize)]
struct UpdateNoteRequest {
    fields: Vec<String>,
}

#[derive(Clone, Copy)]
enum CardOperation {
    Suspend,
    Bury,
}

#[derive(Clone, Copy)]
enum StudyCommand {
    Reveal,
    Rate(u8),
    Undo,
    Suspend,
    Bury,
    Edit,
}

const COMMANDS: [(StudyCommand, &str); 9] = [
    (StudyCommand::Reveal, "Reveal Space"),
    (StudyCommand::Rate(1), "Again 1"),
    (StudyCommand::Rate(2), "Hard 2"),
    (StudyCommand::Rate(3), "Good 3"),
    (StudyCommand::Rate(4), "Easy 4"),
    (StudyCommand::Undo, "Undo u"),
    (StudyCommand::Suspend, "Suspend s"),
    (StudyCommand::Bury, "Bury b"),
    (StudyCommand::Edit, "Edit e"),
];

fn current_card(state: &StudyLoad) -> Option<StudyCard> {
    match state {
        StudyLoad::Ready(NextReply::Card { card, .. }) => Some(card.clone()),
        _ => None,
    }
}

#[component]
pub fn StudyScreen() -> impl IntoView {
    let query = use_query_map();
    let controller = OnlineStudyController;
    let signals = StudySignals {
        state: RwSignal::new(StudyLoad::Loading),
        revealed: RwSignal::new(false),
        submitting: RwSignal::new(false),
        shown_at: RwSignal::new(0.0),
        offline_enabled: RwSignal::new(false),
        offline_pending: RwSignal::new(0),
        offline_can_cancel: RwSignal::new(false),
        refresh: RwSignal::new(0u32),
        conflicts: RwSignal::new(Vec::new()),
        status_message: RwSignal::new(None),
        last_next: RwSignal::new(None),
        done_info: RwSignal::new(DoneInfo::default()),
        edit_open: RwSignal::new(false),
        edit_loading: RwSignal::new(false),
        edit_saving: RwSignal::new(false),
        edit_error: RwSignal::new(None),
        edit_fields: RwSignal::new(Vec::new()),
        edit_note_id: RwSignal::new(None),
        commands_open: RwSignal::new(false),
        load_epoch: StoredValue::new(Epoch::default()),
        session_epoch: StoredValue::new(Epoch::default()),
    };
    // Responses that arrive after the screen is gone are dropped.
    on_cleanup(move || {
        signals.session_epoch.try_update_value(Epoch::advance);
        signals.load_epoch.try_update_value(Epoch::advance);
    });
    let edit_dialog = NodeRef::<leptos::html::Div>::new();
    let edit_button = NodeRef::<leptos::html::Button>::new();

    // Runs on mount, on every refresh and whenever the URL changes (the command
    // palette moves between decks without leaving this screen). It returns the
    // scope it loaded so the next run can tell a new deck from a plain reload.
    Effect::new(move |previous: Option<Scope>| {
        signals.refresh.get();
        let scope = Scope::from_query(
            query.with(|query| query.get("deck")),
            query.with(|query| query.get("offline")).as_deref(),
        );
        let load = signals.begin_load();
        signals.offline_enabled.set(scope.offline);
        if scope.replaces(previous.as_ref()) {
            signals.reset_session();
        }

        if let Some(deck) = scope.deck.as_deref() {
            if !is_valid_uuid(deck) {
                signals.revealed.set(false);
                signals.submitting.set(false);
                signals.state.set(StudyLoad::InvalidDeck);
                return scope;
            }
        }
        let deck = scope.deck.clone();

        signals.revealed.set(false);
        signals.submitting.set(false);
        signals.commands_open.set(false);
        signals.status_message.set(None);
        signals.done_info.set(DoneInfo::default());
        signals.state.set(StudyLoad::Loading);

        let online = web_sys::window()
            .map(|window| window.navigator().on_line())
            .unwrap_or(true);

        spawn_local(async move {
            sync::refresh_conflicts(signals.conflicts).await;
            if !signals.load_is_current(load) {
                return;
            }

            if online {
                // Design §5: upload existing offline work before issuing a new
                // online answer or replacing the stored pack. Fail-fast: this
                // drain must never block the offline fallback on a retry loop
                // when the server is unreachable (navigator.onLine is only a
                // hint — it can read true while the network is down).
                let report = sync::drain_outbox_fail_fast().await;
                sync::refresh_conflicts(signals.conflicts).await;
                // R17: reconcile acked offline reviews against the
                // server's undo tombstones before showing the next card.
                // Log-only on failure: next() still loads from server
                // state, so a failed reconcile never blocks study.
                if let Err(error) = sync::reconcile_undo_events().await {
                    web_sys::console::warn_1(&JsValue::from_str(&format!(
                        "Undo reconciliation failed: {error}"
                    )));
                }
                if !signals.load_is_current(load) {
                    return;
                }
                match &report.status {
                    SyncStatus::Failed { reason } => {
                        // Do not return here: next() retains its existing error
                        // path into load_offline_fallback.
                        signals.status_message.set(Some(format!(
                            "Offline reviews have not synced yet: {reason}"
                        )));
                    }
                    SyncStatus::AuthFailed => {
                        signals
                            .status_message
                            .set(Some("Sign in again to sync offline reviews".to_owned()));
                    }
                    SyncStatus::Drained | SyncStatus::Empty => {}
                }

                let reply = controller.next(deck.clone()).await;
                // A reply for the deck we have since left must not overwrite
                // the new deck's state (or its error, or its offline fallback).
                if !signals.load_is_current(load) {
                    return;
                }
                match reply {
                    Ok(reply) => {
                        let is_done = matches!(reply, NextReply::Done { .. });
                        signals.shown_at.set(js_sys::Date::now());
                        signals.state.set(StudyLoad::Ready(reply));
                        if is_done {
                            spawn_local(load_done_info(signals, load, deck.is_none()));
                        }
                        spawn_local(async move {
                            // The stored pack is the one offline mode shows
                            // next, so a pack for a deck we left must not
                            // replace the new deck's.
                            let _ = offline_pack::fetch_and_store_pack(deck, move || {
                                signals.load_is_current(load)
                            })
                            .await;
                        });
                    }
                    Err(_) => load_offline_fallback(signals, load).await,
                }
            } else {
                load_offline_fallback(signals, load).await;
            }
        });

        scope
    });

    Effect::new(move |_| {
        let conflicts = signals.conflicts;
        let refresh = signals.refresh;

        let online_handle = window_event_listener_untyped("online", move |_| {
            spawn_local(async move {
                let report = sync::drain_outbox().await;
                sync::refresh_conflicts(conflicts).await;

                let emptied = report.left_pending == 0
                    && matches!(report.status, SyncStatus::Drained | SyncStatus::Empty);

                if emptied {
                    // Re-run the normal load so next(), counts, and the fresh
                    // pack all reflect the server after the upload.
                    refresh.update(|value| *value = value.wrapping_add(1));
                }
            });
        });

        // __srepR16.drain() does not pass through the online listener. This
        // event keeps the visible conflict list correct after test-handle
        // drains too.
        let drained_handle = window_event_listener_untyped(sync::SREP_DRAINED_EVENT, move |_| {
            spawn_local(async move {
                sync::refresh_conflicts(conflicts).await;
            });
        });

        on_cleanup(move || {
            online_handle.remove();
            drained_handle.remove();
        });
    });

    Effect::new(move |_| {
        let handle = window_event_listener(leptos::ev::keydown, move |event| {
            handle_study_key(event, controller, signals, edit_dialog, edit_button);
        });
        on_cleanup(move || handle.remove());
    });

    Effect::new(move |_| {
        if signals.edit_open.get() && !signals.edit_loading.get() {
            focus_first(edit_dialog);
        }
    });

    view! {
        <section class="screen-study">
            <h1>"Study"</h1>
            <sync::ConflictSection
                conflicts=signals.conflicts
                on_resolved=Callback::new(move |_| {
                    signals
                        .refresh
                        .update(|value| *value = value.wrapping_add(1));
                })
            />
            {move || match signals.state.get() {
                StudyLoad::Loading => {
                    view! { <StatePanel kind=StateKind::Loading title="Loading your cards…" /> }
                        .into_any()
                }
                StudyLoad::Error(message) => error_view(message, signals),
                StudyLoad::InvalidDeck => view! {
                    <StatePanel kind=StateKind::Error title="Study is unavailable">
                        <p class="state-body">"That deck id is not valid."</p>
                        <div class="state-actions">
                            <A href="/" attr:class="browse-btn btn-primary">"Back to decks"</A>
                        </div>
                    </StatePanel>
                }
                .into_any(),
                StudyLoad::Ready(reply) => ready_view(reply, controller, signals, edit_button),
                StudyLoad::OfflinePack(pack, index) => offline_pack_view(pack, index, signals),
            }}
            {move || signals.status_message.get().map(|message| {
                view! { <p role="status">{message}</p> }
            })}
            {move || commands_view(controller, signals)}
            {move || edit_view(signals, edit_dialog, edit_button)}
        </section>
    }
}

fn error_view(message: String, signals: StudySignals) -> AnyView {
    view! {
        <StatePanel kind=StateKind::Error title="Study is unavailable">
            <p class="state-body">{message}</p>
            <div class="state-actions">
                <button
                    type="button"
                    class="browse-btn btn-primary"
                    on:click=move |_| signals.refresh.update(|value| *value = value.wrapping_add(1))
                >
                    "Retry"
                </button>
                <A href="/" attr:class="browse-btn">"Back to decks"</A>
            </div>
        </StatePanel>
    }
    .into_any()
}

/// Fills [`DoneInfo`] after the queue reports `done`. The deck list and the
/// forecast are library-wide, so a single-deck session only asks nothing.
async fn load_done_info(signals: StudySignals, load: u64, whole_library: bool) {
    if !whole_library {
        return;
    }
    let mut info = DoneInfo::default();
    if let Ok(reply) = api::get_json::<DeckListReply>("/api/decks").await {
        info.no_decks = Some(reply.decks.iter().all(|deck| deck.archived_at.is_some()));
    }
    if info.no_decks != Some(true) {
        if let Ok(reply) = api::get_json::<ForecastReply>("/api/stats/forecast?days=30").await {
            info.next_day = reply
                .days
                .into_iter()
                .find(|day| day.due > 0)
                .map(|day| (day.date, day.due));
        }
    }
    if signals.load_is_current(load) {
        signals.done_info.set(info);
    }
}

async fn load_offline_fallback(signals: StudySignals, load: u64) {
    let loaded = offline_pack::load_latest_pack().await;
    if !signals.load_is_current(load) {
        return;
    }
    match loaded {
        Ok(Some(pack)) => {
            let answering = signals.offline_enabled.get_untracked();
            let index = if answering {
                let (pending, can_cancel) = offline_pack::pending_answer_state(&pack.pack.pack_id)
                    .await
                    .unwrap_or((0, false));
                if !signals.load_is_current(load) {
                    return;
                }
                signals.offline_pending.set(pending);
                signals.offline_can_cancel.set(can_cancel);
                pack.cards
                    .iter()
                    .position(|card| !card.answered)
                    .unwrap_or(pack.cards.len())
            } else {
                signals.offline_pending.set(0);
                signals.offline_can_cancel.set(false);
                0
            };
            signals.revealed.set(false);
            signals.shown_at.set(js_sys::Date::now());
            signals.state.set(StudyLoad::OfflinePack(pack, index));
        }
        Ok(None) | Err(_) => {
            signals
                .state
                .set(StudyLoad::Error("Could not load study cards.".to_string()));
        }
    }
}

fn offline_pack_view(pack: StoredPack, index: usize, signals: StudySignals) -> AnyView {
    let card_count = pack.cards.len();
    let answering = signals.offline_enabled.get();
    let generated_at = pack
        .pack
        .payload
        .get("generatedAt")
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(pack.pack.server_time_ms);
    let stale = offline_pack::is_stale(pack.pack.server_time_ms, js_sys::Date::now() as i64);
    let body = match pack.cards.get(index) {
        None => view! { <p class="offline-pack-end">"End of offline pack."</p> }.into_any(),
        Some(record) => match offline_pack::study_card_from_payload(&record.payload) {
            Ok(card) => offline_card_view(card, pack.clone(), index, signals),
            Err(_) => {
                view! { <p role="alert">"This offline card could not be read."</p> }.into_any()
            }
        },
    };
    let previous_pack = pack.clone();
    let next_pack = pack.clone();
    let cancel_pack = pack.clone();

    view! {
        <div class="offline-pack" data-offline-pack="true">
            <h2>"Offline pack"</h2>
            <p>{format!("Generated {}", format_date(generated_at as f64))}</p>
            {stale.then(|| view! {
                <p class="offline-pack-stale">
                    "This pack is more than a day old; its cards may be out of date."
                </p>
            })}
            {body}
            {move || {
                if answering {
                    view! {
                        <p class="offline-pack-pending">
                            {format!(
                                "{} answer(s) queued — will sync when you're back online",
                                signals.offline_pending.get()
                            )}
                        </p>
                    }
                    .into_any()
                } else {
                    ().into_any()
                }
            }}
            {move || {
                if answering && signals.offline_can_cancel.get() {
                    let pack = cancel_pack.clone();
                    view! {
                        <button
                            type="button"
                            on:click=move |_| cancel_offline_answer(pack.clone(), signals)
                        >
                            "Cancel last answer"
                        </button>
                    }
                    .into_any()
                } else {
                    ().into_any()
                }
            }}
            <div class="offline-pack-nav">
                <button
                    type="button"
                    aria-label="Previous card"
                    on:click=move |_| {
                        show_offline_card(signals, previous_pack.clone(), index.saturating_sub(1));
                    }
                >
                    "Previous"
                </button>
                <button
                    type="button"
                    aria-label="Next card"
                    on:click=move |_| {
                        let next = index.saturating_add(1).min(card_count);
                        show_offline_card(signals, next_pack.clone(), next);
                    }
                >
                    "Next"
                </button>
            </div>
        </div>
    }
    .into_any()
}

fn offline_card_view(
    card: StudyCard,
    pack: StoredPack,
    index: usize,
    signals: StudySignals,
) -> AnyView {
    let front = sanitize::card_html(&card.front);
    let back = sanitize::card_html(&card.back);
    let back_has_front = back_repeats_front(&card.front, &card.back);
    let long_front = is_long_text(&front);
    let long_back = is_long_text(&back);
    let answering = signals.offline_enabled.get();
    let answered = answering && pack.cards.get(index).is_some_and(|record| record.answered);

    let rating_buttons = [1u8, 2, 3, 4]
        .into_iter()
        .map(|rating| {
            let name = match rating {
                1 => "Again",
                2 => "Hard",
                3 => "Good",
                _ => "Easy",
            };
            let label = format!("{name} {}", preview_interval(&card, rating));
            let answer_card = card.clone();
            let answer_pack = pack.clone();
            view! {
                <button
                    type="button"
                    class="study-rate offline-study-rate"
                    on:click=move |_| {
                        submit_offline_answer(
                            answer_card.clone(),
                            rating,
                            answer_pack.clone(),
                            index,
                            signals,
                        );
                    }
                >
                    {label}
                </button>
            }
        })
        .collect_view();

    view! {
        <div class="study-card">
            {study_front(front, long_front, back_has_front, signals)}
            {answered.then(|| view! {
                <p class="offline-card-queued">"Queued for sync"</p>
            })}
            {move || {
                if signals.revealed.get() {
                    let ratings = if answering && !answered {
                        view! { <div class="study-ratings">{rating_buttons.clone()}</div> }
                            .into_any()
                    } else {
                        ().into_any()
                    };
                    view! {
                        <div class="study-back" class:is-long=long_back inner_html=back.clone()></div>
                        {ratings}
                    }
                    .into_any()
                } else {
                    ().into_any()
                }
            }}
            <div class="study-actions">
                {move || {
                    if signals.revealed.get() {
                        ().into_any()
                    } else {
                        view! {
                            <button type="button" class="study-reveal" on:click=move |_| signals.revealed.set(true)>
                                "Reveal"
                            </button>
                        }
                        .into_any()
                    }
                }}
            </div>
        </div>
    }
    .into_any()
}

fn show_offline_card(signals: StudySignals, pack: StoredPack, index: usize) {
    // A no-op advance must not re-set state: setting the same value still
    // notifies subscribers and re-renders, which would sustain a loop if a
    // handler ever fired again for the already-current index.
    if let StudyLoad::OfflinePack(_, current) = signals.state.get_untracked() {
        if current == index {
            return;
        }
    }
    signals.revealed.set(false);
    signals.shown_at.set(js_sys::Date::now());
    signals.state.set(StudyLoad::OfflinePack(pack, index));
}

fn submit_offline_answer(
    card: StudyCard,
    rating: u8,
    pack: StoredPack,
    index: usize,
    signals: StudySignals,
) {
    if signals.submitting.get_untracked()
        || !signals.offline_enabled.get_untracked()
        || !signals.revealed.get_untracked()
        || pack.cards.get(index).is_none_or(|record| record.answered)
    {
        return;
    }
    signals.submitting.set(true);
    let session = signals.session_token();
    let elapsed_ms = (js_sys::Date::now() - signals.shown_at.get_untracked())
        .max(0.0)
        .round() as u64;

    spawn_local(async move {
        let queued =
            offline_pack::queue_offline_answer(&pack.pack.pack_id, &card, rating, elapsed_ms).await;
        if !signals.session_is_current(session) {
            // The answer is in the outbox for its own pack and will sync; the
            // screen now belongs to another deck.
            return;
        }
        match queued {
            Ok(_) => {
                let mut updated = pack.clone();
                if let Some(record) = updated.cards.get_mut(index) {
                    record.answered = true;
                }
                signals.submitting.set(false);
                signals.status_message.set(None);
                signals.offline_pending.update(|count| *count += 1);
                signals.offline_can_cancel.set(true);
                let next = updated
                    .cards
                    .iter()
                    .position(|record| !record.answered)
                    .unwrap_or(updated.cards.len());
                show_offline_card(signals, updated, next);
            }
            Err(_) => {
                signals.submitting.set(false);
                signals
                    .status_message
                    .set(Some("Could not queue your answer.".to_string()));
            }
        }
    });
}

fn cancel_offline_answer(pack: StoredPack, signals: StudySignals) {
    if signals.submitting.get_untracked() || !signals.offline_can_cancel.get_untracked() {
        return;
    }
    signals.submitting.set(true);
    signals.status_message.set(None);
    let session = signals.session_token();
    spawn_local(async move {
        let cancelled = offline_pack::cancel_latest_answer(&pack.pack.pack_id).await;
        if !signals.session_is_current(session) {
            return;
        }
        match cancelled {
            Ok(Some(record)) => {
                let (pending, can_cancel) = offline_pack::pending_answer_state(&pack.pack.pack_id)
                    .await
                    .unwrap_or((0, false));
                if !signals.session_is_current(session) {
                    return;
                }
                signals.offline_pending.set(pending);
                signals.offline_can_cancel.set(can_cancel);
                let mut updated = pack.clone();
                if let Some(index) = updated
                    .cards
                    .iter()
                    .position(|card| card.card_id.as_str() == record.card_id.as_str())
                {
                    updated.cards[index].answered = false;
                    signals.revealed.set(false);
                    signals.shown_at.set(js_sys::Date::now());
                    signals.submitting.set(false);
                    signals.state.set(StudyLoad::OfflinePack(updated, index));
                } else {
                    signals.submitting.set(false);
                }
            }
            Ok(None) => {
                signals.submitting.set(false);
                signals.offline_can_cancel.set(false);
            }
            Err(_) => {
                signals.submitting.set(false);
                signals
                    .status_message
                    .set(Some("Could not cancel your last answer.".to_string()));
            }
        }
    });
}

fn ready_view(
    reply: NextReply,
    controller: OnlineStudyController,
    signals: StudySignals,
    edit_button: NodeRef<leptos::html::Button>,
) -> AnyView {
    let counts = reply.counts().clone();
    let body = match reply {
        NextReply::Done { .. } => done_view(signals),
        NextReply::Wait { until, .. } => view! {
            <StatePanel kind=StateKind::Empty title="The next card is not due yet">
                <p class="state-body">{format!("Available at {}.", format_date(until))}</p>
                <div class="state-actions">
                    <A href="/" attr:class="browse-btn">"Back to decks"</A>
                </div>
            </StatePanel>
        }
        .into_any(),
        NextReply::Card { card, .. } => card_view(card, controller, signals, edit_button),
    };

    view! {
        <div class="study-counts">
            <span>{format!("New {}", counts.new)}</span>
            <span>{format!("Learning {}", counts.learning)}</span>
            <span>{format!("Due {}", counts.review)}</span>
        </div>
        {body}
    }
    .into_any()
}

fn done_view(signals: StudySignals) -> AnyView {
    let next = signals.last_next.get();
    let info = signals.done_info.get();
    if info.no_decks == Some(true) {
        return view! {
            <StatePanel kind=StateKind::Empty title="No decks to study">
                <p class="state-body">
                    "The library has no decks yet. Import a package or create a deck from the CLI, then come back to study."
                </p>
                <div class="state-actions">
                    <A href="/" attr:class="browse-btn btn-primary">"Open decks"</A>
                </div>
            </StatePanel>
        }
        .into_any();
    }
    let next_day = match (&next, info.next_day) {
        (None, Some((date, due))) => Some(format!(
            "Next reviews: {}, {}.",
            format_iso_day(&date),
            if due == 1 {
                "1 card".to_string()
            } else {
                format!("{due} cards")
            }
        )),
        _ => None,
    };
    view! {
        <StatePanel kind=StateKind::Empty title="All caught up">
            <p class="state-body">"No cards left."</p>
            {next.map(|interval| view! { <p class="state-body">{format!("Next due in {interval}")}</p> })}
            {next_day.map(|text| view! { <p class="state-body">{text}</p> })}
            <div class="state-actions">
                <A href="/" attr:class="browse-btn btn-primary">"Back to decks"</A>
                <A href="/browse" attr:class="browse-btn">"Browse cards"</A>
            </div>
        </StatePanel>
    }
    .into_any()
}

fn card_view(
    card: StudyCard,
    controller: OnlineStudyController,
    signals: StudySignals,
    edit_button: NodeRef<leptos::html::Button>,
) -> AnyView {
    // Fields are raw HTML by server contract. Sanitize with a deliberately small
    // allowlist: BASIC's <hr> and formatting survive; active content does not.
    let front = sanitize::card_html(&card.front);
    let back = sanitize::card_html(&card.back);
    let back_has_front = back_repeats_front(&card.front, &card.back);
    let long_front = is_long_text(&front);
    let long_back = is_long_text(&back);
    let rating_buttons = [1u8, 2, 3, 4]
        .into_iter()
        .map(|rating| {
            let name = match rating {
                1 => "Again",
                2 => "Hard",
                3 => "Good",
                _ => "Easy",
            };
            let label = format!("{name} {}", preview_interval(&card, rating));
            let answer_card = card.clone();
            view! {
                <button
                    type="button"
                    class="study-rate"
                    disabled=move || signals.submitting.get() || signals.edit_open.get()
                    on:click=move |_| {
                        submit_answer(answer_card.clone(), rating, controller, signals)
                    }
                >
                    {label}
                </button>
            }
        })
        .collect_view();
    let undo_card = card.clone();
    let suspend_card = card.clone();
    let edit_card = card.clone();

    view! {
        <div class="study-card">
            {study_front(front, long_front, back_has_front, signals)}
            {move || {
                if signals.revealed.get() {
                    view! {
                        <div class="study-back" class:is-long=long_back inner_html=back.clone()></div>
                        <div class="study-ratings">{rating_buttons.clone()}</div>
                    }
                    .into_any()
                } else {
                    ().into_any()
                }
            }}
            <div class="study-actions">
                {move || {
                    if signals.revealed.get() {
                        ().into_any()
                    } else {
                        view! {
                            <button type="button" class="study-reveal" on:click=move |_| signals.revealed.set(true)>
                                "Reveal"
                            </button>
                        }
                        .into_any()
                    }
                }}
                <button
                    type="button"
                    class="study-quiet"
                    disabled=move || signals.submitting.get() || signals.edit_open.get()
                    on:click=move |_| {
                        let _ = &undo_card;
                        undo_answer(controller, signals);
                    }
                >
                    "Undo"
                </button>
                <button
                    type="button"
                    class="study-quiet"
                    disabled=move || signals.submitting.get() || signals.edit_open.get()
                    on:click=move |_| operate_card(
                        suspend_card.clone(),
                        CardOperation::Suspend,
                        controller,
                        signals,
                    )
                >
                    "Suspend"
                </button>
                <button
                    node_ref=edit_button
                    type="button"
                    class="study-quiet"
                    disabled=move || signals.submitting.get() || signals.edit_open.get()
                    on:click=move |_| open_edit(edit_card.note_id.clone(), signals)
                >
                    "Edit"
                </button>
            </div>
        </div>
    }
    .into_any()
}

/// The question. After Reveal it is dropped when the back side already repeats
/// it (the built-in `{{Front}}<hr>{{Back}}` template), so the question shows once;
/// templates whose back omits the front keep it on screen.
fn study_front(
    front: String,
    long: bool,
    back_has_front: bool,
    signals: StudySignals,
) -> impl IntoView {
    move || {
        (!(back_has_front && signals.revealed.get()))
            .then(|| view! { <div class="study-front" class:is-long=long inner_html=front.clone()></div> })
    }
}

fn commands_view(controller: OnlineStudyController, signals: StudySignals) -> AnyView {
    if !signals.commands_open.get() {
        return ().into_any();
    }

    let buttons = COMMANDS
        .into_iter()
        .map(|(command, label)| {
            view! {
                <button
                    type="button"
                    disabled=move || command_disabled(command, signals)
                    on:click=move |_| run_command(command, controller, signals)
                >
                    {label}
                </button>
            }
        })
        .collect_view();

    view! {
        <div class="study-dialog-backdrop">
            <div class="study-dialog commands-dialog" role="dialog" aria-modal="true" aria-label="Commands">
                <h2>"Commands"</h2>
                <div class="command-list">{buttons}</div>
            </div>
        </div>
    }
    .into_any()
}

fn command_disabled(command: StudyCommand, signals: StudySignals) -> bool {
    let card = current_card(&signals.state.get());
    match command {
        StudyCommand::Reveal => card.is_none() || signals.revealed.get(),
        StudyCommand::Rate(_) => {
            card.is_none() || !signals.revealed.get() || signals.submitting.get()
        }
        StudyCommand::Undo => signals.submitting.get(),
        StudyCommand::Suspend | StudyCommand::Bury | StudyCommand::Edit => {
            card.is_none() || signals.submitting.get()
        }
    }
}

fn run_command(command: StudyCommand, controller: OnlineStudyController, signals: StudySignals) {
    signals.commands_open.set(false);
    let card = current_card(&signals.state.get_untracked());
    match command {
        StudyCommand::Reveal => {
            if card.is_some() {
                signals.revealed.set(true);
            }
        }
        StudyCommand::Rate(rating) => {
            if signals.revealed.get_untracked() {
                if let Some(card) = card {
                    submit_answer(card, rating, controller, signals);
                }
            }
        }
        StudyCommand::Undo => undo_answer(controller, signals),
        StudyCommand::Suspend => {
            if let Some(card) = card {
                operate_card(card, CardOperation::Suspend, controller, signals);
            }
        }
        StudyCommand::Bury => {
            if let Some(card) = card {
                operate_card(card, CardOperation::Bury, controller, signals);
            }
        }
        StudyCommand::Edit => {
            if let Some(card) = card {
                open_edit(card.note_id, signals);
            }
        }
    }
}

fn edit_view(
    signals: StudySignals,
    edit_dialog: NodeRef<leptos::html::Div>,
    edit_button: NodeRef<leptos::html::Button>,
) -> AnyView {
    if !signals.edit_open.get() {
        return ().into_any();
    }

    view! {
        <div class="study-dialog-backdrop">
            <div
                node_ref=edit_dialog
                class="study-dialog edit-dialog"
                role="dialog"
                aria-modal="true"
                aria-label="Edit note"
            >
                <h2>"Edit note"</h2>
                {move || signals.edit_loading.get().then(|| view! { <p>"Loading..."</p> })}
                {move || signals.edit_error.get().map(|error| {
                    view! { <p role="alert">{error}</p> }
                })}
                <div class="edit-fields">
                    {move || signals.edit_fields.get().into_iter().enumerate().map(|(index, value)| {
                        view! {
                            <label>
                                {format!("Field {}", index + 1)}
                                <input
                                    type="text"
                                    prop:value=value
                                    on:input=move |event| {
                                        let value = event_target_value(&event);
                                        signals.edit_fields.update(|fields| {
                                            if let Some(field) = fields.get_mut(index) {
                                                *field = value;
                                            }
                                        });
                                    }
                                />
                            </label>
                        }
                    }).collect_view()}
                </div>
                <button
                    type="button"
                    disabled=move || signals.edit_loading.get() || signals.edit_saving.get()
                    on:click=move |_| save_edit(signals, edit_button)
                >
                    "Save"
                </button>
            </div>
        </div>
    }
    .into_any()
}

fn handle_study_key(
    event: KeyboardEvent,
    controller: OnlineStudyController,
    signals: StudySignals,
    edit_dialog: NodeRef<leptos::html::Div>,
    edit_button: NodeRef<leptos::html::Button>,
) {
    let key = event.key();
    if signals.commands_open.get_untracked() {
        if key == "Escape" {
            event.prevent_default();
            signals.commands_open.set(false);
        }
        return;
    }
    if signals.edit_open.get_untracked() {
        match key.as_str() {
            "Escape" => {
                event.prevent_default();
                close_edit(signals, edit_button);
            }
            "Tab" => trap_focus(&event, edit_dialog),
            "Enter" => {
                event.prevent_default();
                save_edit(signals, edit_button);
            }
            _ => {
                // Ctrl+K is a control chord (it never types text), so it opens
                // the commands overlay even from inside a field. ':' is a
                // printable character: it opens commands only when the user is
                // not typing in a field.
                if (event.ctrl_key() && key.eq_ignore_ascii_case("k"))
                    || (key == ":" && !event_target_is_text_input(&event))
                {
                    event.prevent_default();
                    signals.commands_open.set(true);
                }
            }
        }
        return;
    }
    if let StudyLoad::OfflinePack(pack, index) = signals.state.get_untracked() {
        if event_target_is_text_input(&event)
            || event.ctrl_key()
            || event.meta_key()
            || event.alt_key()
        {
            return;
        }

        let card_count = pack.cards.len();
        let offline_answering = signals.offline_enabled.get_untracked();
        match key.as_str() {
            " " | "Spacebar" | "Enter" => {
                if index < card_count && !signals.revealed.get_untracked() {
                    event.prevent_default();
                    signals.revealed.set(true);
                }
            }
            "1" | "2" | "3" | "4" if offline_answering => {
                if signals.revealed.get_untracked() && !signals.submitting.get_untracked() {
                    if let Some(record) = pack.cards.get(index) {
                        if !record.answered {
                            if let Ok(card) = offline_pack::study_card_from_payload(&record.payload)
                            {
                                let rating = key.parse::<u8>().unwrap_or(1);
                                submit_offline_answer(card, rating, pack.clone(), index, signals);
                            }
                        }
                    }
                }
            }
            "u" if offline_answering => {
                event.prevent_default();
                cancel_offline_answer(pack, signals);
            }
            "ArrowLeft" => {
                if index > 0 {
                    event.prevent_default();
                    show_offline_card(signals, pack, index - 1);
                }
            }
            "ArrowRight" => {
                if index < card_count {
                    event.prevent_default();
                    show_offline_card(signals, pack, index + 1);
                }
            }
            _ => {}
        }
        return;
    }
    if event_target_is_form_control(&event) || signals.submitting.get_untracked() {
        return;
    }
    if event.ctrl_key() && key.eq_ignore_ascii_case("k") {
        event.prevent_default();
        signals.commands_open.set(true);
        return;
    }
    if event.ctrl_key() || event.meta_key() || event.alt_key() {
        return;
    }

    let card = current_card(&signals.state.get_untracked());
    match key.as_str() {
        " " | "Spacebar" | "Enter" => {
            if card.is_some() && !signals.revealed.get_untracked() {
                event.prevent_default();
                signals.revealed.set(true);
            }
        }
        "1" | "2" | "3" | "4" => {
            if signals.revealed.get_untracked() {
                if let Some(card) = card {
                    let rating = key.parse::<u8>().unwrap_or(1);
                    submit_answer(card, rating, controller, signals);
                }
            }
        }
        "u" => undo_answer(controller, signals),
        "s" => {
            if let Some(card) = card {
                operate_card(card, CardOperation::Suspend, controller, signals);
            }
        }
        "b" => {
            if let Some(card) = card {
                operate_card(card, CardOperation::Bury, controller, signals);
            }
        }
        "e" => {
            if let Some(card) = card {
                open_edit(card.note_id, signals);
            }
        }
        ":" => signals.commands_open.set(true),
        "Escape" => {
            signals.commands_open.set(false);
            signals.edit_open.set(false);
        }
        _ => {}
    }
}

fn submit_answer(
    card: StudyCard,
    rating: u8,
    controller: OnlineStudyController,
    signals: StudySignals,
) {
    if signals.submitting.get_untracked() {
        return;
    }
    signals.submitting.set(true);
    signals.last_next.set(Some(preview_interval(&card, rating)));
    let session = signals.session_token();
    let elapsed_ms = (js_sys::Date::now() - signals.shown_at.get_untracked())
        .max(0.0)
        .round() as u64;

    spawn_local(async move {
        let answered = controller
            .answer(&card.id, rating, card.reps, elapsed_ms)
            .await;
        if !signals.session_is_current(session) {
            return;
        }
        if answered.is_err() {
            signals.submitting.set(false);
            signals.last_next.set(None);
            signals
                .state
                .set(StudyLoad::Error("Could not save your answer.".to_string()));
            return;
        }
        signals.submitting.set(false);
        signals.refresh.update(|value| *value += 1);
    });
}

fn undo_answer(controller: OnlineStudyController, signals: StudySignals) {
    if signals.submitting.get_untracked() {
        return;
    }
    signals.submitting.set(true);
    signals.status_message.set(None);
    let session = signals.session_token();
    spawn_local(async move {
        let undone = controller.undo().await;
        if !signals.session_is_current(session) {
            return;
        }
        match undone {
            Ok(()) => {
                signals.last_next.set(None);
                signals.submitting.set(false);
                signals.refresh.update(|value| *value += 1);
            }
            Err(error) if error.status == 404 => {
                signals.submitting.set(false);
                signals
                    .status_message
                    .set(Some("Nothing to undo.".to_string()));
            }
            Err(_) => {
                signals.submitting.set(false);
                signals
                    .state
                    .set(StudyLoad::Error("Could not undo your answer.".to_string()));
            }
        }
    });
}

fn operate_card(
    card: StudyCard,
    operation: CardOperation,
    controller: OnlineStudyController,
    signals: StudySignals,
) {
    if signals.submitting.get_untracked() {
        return;
    }
    signals.submitting.set(true);
    let session = signals.session_token();
    spawn_local(async move {
        let result = match operation {
            CardOperation::Suspend => controller.suspend(&card.id).await,
            CardOperation::Bury => controller.bury(&card.id).await,
        };
        if !signals.session_is_current(session) {
            return;
        }
        if result.is_err() {
            signals.submitting.set(false);
            signals
                .state
                .set(StudyLoad::Error("Could not update the card.".to_string()));
            return;
        }
        signals.last_next.set(None);
        signals.submitting.set(false);
        signals.refresh.update(|value| *value += 1);
    });
}

fn open_edit(note_id: String, signals: StudySignals) {
    if signals.edit_open.get_untracked() {
        return;
    }
    signals.edit_open.set(true);
    signals.edit_loading.set(true);
    signals.edit_error.set(None);
    signals.edit_fields.set(Vec::new());
    signals.edit_note_id.set(Some(note_id.clone()));
    let session = signals.session_token();

    spawn_local(async move {
        let loaded = api::get_json::<NoteReply>(&format!("/api/notes/{note_id}")).await;
        if !signals.session_is_current(session) {
            return;
        }
        match loaded {
            Ok(reply) => {
                signals.edit_fields.set(reply.note.fields);
                signals.edit_loading.set(false);
            }
            Err(_) => {
                signals.edit_loading.set(false);
                signals
                    .edit_error
                    .set(Some("Could not load the note.".to_string()));
            }
        }
    });
}

fn save_edit(signals: StudySignals, edit_button: NodeRef<leptos::html::Button>) {
    if signals.edit_loading.get_untracked() || signals.edit_saving.get_untracked() {
        return;
    }
    let Some(note_id) = signals.edit_note_id.get_untracked() else {
        return;
    };
    signals.edit_saving.set(true);
    signals.edit_error.set(None);
    let request = UpdateNoteRequest {
        fields: signals.edit_fields.get_untracked(),
    };
    let session = signals.session_token();

    spawn_local(async move {
        let saved =
            api::patch_json_csrf::<NoteReply, _>(&format!("/api/notes/{note_id}"), &request).await;
        if !signals.session_is_current(session) {
            // Saved, but the dialog and the queue it belonged to are gone.
            return;
        }
        match saved {
            Ok(_) => {
                close_edit(signals, edit_button);
                signals.status_message.set(Some("Note saved.".to_string()));
                signals.refresh.update(|value| *value += 1);
            }
            Err(_) => {
                signals.edit_saving.set(false);
                signals
                    .edit_error
                    .set(Some("Could not save the note.".to_string()));
            }
        }
    });
}

fn close_edit(signals: StudySignals, edit_button: NodeRef<leptos::html::Button>) {
    signals.edit_open.set(false);
    signals.edit_loading.set(false);
    signals.edit_saving.set(false);
    signals.edit_error.set(None);

    // The Edit button is disabled while the dialog is open, and Leptos only
    // clears the `disabled` attribute on its next render pass. Focusing
    // synchronously here would target a still-disabled button, which the
    // browser refuses to focus — so wait a tick for the render to land.
    let closure = wasm_bindgen::closure::Closure::once(move || {
        if let Some(button) = edit_button.get() {
            if let Ok(button) = button.dyn_into::<HtmlElement>() {
                let _ = button.focus();
            }
        }
    });
    if let Some(window) = web_sys::window() {
        let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(
            closure.as_ref().unchecked_ref(),
            0,
        );
        closure.forget();
    }
}

fn focus_first(dialog: NodeRef<leptos::html::Div>) {
    let Some(dialog) = dialog.get() else {
        return;
    };
    let Ok(dialog) = dialog.dyn_into::<HtmlElement>() else {
        return;
    };

    if let Ok(Some(first)) = dialog.query_selector("input:not([disabled]), button:not([disabled])")
    {
        if let Ok(first) = first.dyn_into::<HtmlElement>() {
            let _ = first.focus();
        }
    }
}

fn trap_focus(event: &KeyboardEvent, dialog: NodeRef<leptos::html::Div>) {
    let Some(dialog) = dialog.get() else {
        return;
    };
    let Ok(dialog) = dialog.dyn_into::<HtmlElement>() else {
        return;
    };
    let Ok(elements) =
        dialog.query_selector_all("input:not([disabled]), button:not([disabled]), [tabindex='0']")
    else {
        return;
    };
    if elements.length() == 0 {
        return;
    }

    let Some(first) = elements
        .item(0)
        .and_then(|element| element.dyn_into::<HtmlElement>().ok())
    else {
        return;
    };
    let Some(last) = elements
        .item(elements.length() - 1)
        .and_then(|element| element.dyn_into::<HtmlElement>().ok())
    else {
        return;
    };
    let active = web_sys::window()
        .and_then(|window| window.document())
        .and_then(|document| document.active_element());

    let at_first = active
        .as_ref()
        .is_some_and(|active| JsValue::from(active.clone()) == JsValue::from(first.clone()));
    let at_last = active
        .as_ref()
        .is_some_and(|active| JsValue::from(active.clone()) == JsValue::from(last.clone()));

    if event.shift_key() && at_first {
        event.prevent_default();
        let _ = last.focus();
    } else if !event.shift_key() && at_last {
        event.prevent_default();
        let _ = first.focus();
    }
}

fn event_target_is_text_input(event: &KeyboardEvent) -> bool {
    event
        .target()
        .and_then(|target| target.dyn_into::<HtmlElement>().ok())
        .is_some_and(|element| {
            matches!(element.tag_name().as_str(), "INPUT" | "TEXTAREA" | "SELECT")
                || element.is_content_editable()
        })
}

fn event_target_is_form_control(event: &KeyboardEvent) -> bool {
    // Buttons and links keep working with shortcuts (Space/Enter still
    // activate the focused button via its default click); only text-entry
    // targets swallow keys.
    event_target_is_text_input(event)
}

fn preview_interval(card: &StudyCard, rating: u8) -> String {
    // Previews are [due_timestamp_ms, interval_minutes] (see
    // preview_answers in crates/srep-study/src/fsrs_adapter.rs).
    card.previews
        .get(&rating.to_string())
        .map(|preview| {
            let minutes = preview[1];
            if !minutes.is_finite() || minutes < 0.0 {
                "0m".to_string()
            } else {
                format_interval(minutes as u32)
            }
        })
        .unwrap_or_else(|| "0m".to_string())
}

fn format_interval(minutes: u32) -> String {
    if minutes < 60 {
        format!("{minutes}m")
    } else if minutes < 1440 {
        if minutes % 60 == 0 {
            format!("{}h", minutes / 60)
        } else {
            format!("{minutes}m")
        }
    } else if minutes % 1440 == 0 {
        format!("{}d", minutes / 1440)
    } else {
        format!("{minutes}m")
    }
}

fn format_date(milliseconds: f64) -> String {
    let date = js_sys::Date::new(&JsValue::from_f64(milliseconds));
    let months = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let month = months[date.get_month() as usize];
    let hours = date.get_hours();
    let suffix = if hours < 12 { "AM" } else { "PM" };
    let hour = match hours % 12 {
        0 => 12,
        hour => hour,
    };

    format!(
        "{} {}, {}, {}:{:02} {}",
        month,
        date.get_date(),
        date.get_full_year(),
        hour,
        date.get_minutes(),
        suffix
    )
}

/// `2026-12-04` -> `Dec 4, 2026`. Anything else is returned unchanged.
fn format_iso_day(iso: &str) -> String {
    let months = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let mut parts = iso.split('-');
    let (Some(year), Some(month), Some(day), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return iso.to_string();
    };
    let (Ok(month), Ok(day)) = (month.parse::<usize>(), day.parse::<u32>()) else {
        return iso.to_string();
    };
    match months.get(month.wrapping_sub(1)) {
        Some(name) if year.len() == 4 && (1..=31).contains(&day) => {
            format!("{name} {day}, {year}")
        }
        _ => iso.to_string(),
    }
}

/// Long cards (pasted paragraphs, code) read badly centred at headline size;
/// the stylesheet switches them to left-aligned body text.
fn is_long_text(html: &str) -> bool {
    const LONG_CHARS: usize = 220;
    let mut in_tag = false;
    let mut count = 0usize;
    for ch in html.chars() {
        match ch {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => count += 1,
            _ => {}
        }
        if count > LONG_CHARS {
            return true;
        }
    }
    false
}

fn is_valid_uuid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

#[cfg(test)]
mod tests {
    use super::{format_iso_day, is_long_text, Epoch, Scope};

    const DECK_A: &str = "11111111-1111-4111-8111-111111111111";
    const DECK_B: &str = "22222222-2222-4222-8222-222222222222";

    fn scope(deck: Option<&str>, offline: Option<&str>) -> Scope {
        Scope::from_query(deck.map(str::to_owned), offline)
    }

    #[test]
    fn first_scope_is_not_a_replacement() {
        assert!(!scope(Some(DECK_A), None).replaces(None));
    }

    #[test]
    fn same_scope_is_a_reload_not_a_new_session() {
        let a = scope(Some(DECK_A), None);
        assert!(!scope(Some(DECK_A), None).replaces(Some(&a)));
        // Only `offline=1` turns offline answering on.
        assert!(!scope(Some(DECK_A), Some("0")).replaces(Some(&a)));
        assert!(!scope(Some(DECK_A), Some("yes")).replaces(Some(&a)));
    }

    #[test]
    fn another_deck_or_no_deck_starts_a_new_session() {
        let a = scope(Some(DECK_A), None);
        assert!(scope(Some(DECK_B), None).replaces(Some(&a)));
        assert!(scope(None, None).replaces(Some(&a)));
        assert!(scope(Some(DECK_A), None).replaces(Some(&scope(None, None))));
    }

    #[test]
    fn toggling_offline_answering_starts_a_new_session() {
        let online = scope(Some(DECK_A), None);
        let offline = scope(Some(DECK_A), Some("1"));
        assert!(offline.offline);
        assert!(offline.replaces(Some(&online)));
        assert!(online.replaces(Some(&offline)));
    }

    #[test]
    fn a_superseded_token_is_stale() {
        let mut epoch = Epoch::default();
        let first = epoch.advance();
        assert!(epoch.is_current(first));
        let second = epoch.advance();
        assert!(!epoch.is_current(first), "late response for the old deck");
        assert!(epoch.is_current(second));
        assert_eq!(epoch.current(), second);
    }

    #[test]
    fn tokens_stay_distinct_across_wraparound() {
        let mut epoch = Epoch(u64::MAX);
        let before = epoch.current();
        let after = epoch.advance();
        assert_ne!(before, after);
        assert!(!epoch.is_current(before));
    }

    #[test]
    fn iso_days_read_as_dates() {
        assert_eq!(format_iso_day("2026-12-04"), "Dec 4, 2026");
        assert_eq!(format_iso_day("2027-01-31"), "Jan 31, 2027");
    }

    #[test]
    fn malformed_days_are_returned_unchanged() {
        assert_eq!(format_iso_day("tomorrow"), "tomorrow");
        assert_eq!(format_iso_day("2026-13-04"), "2026-13-04");
        assert_eq!(format_iso_day("2026-12-04-01"), "2026-12-04-01");
        assert_eq!(format_iso_day(""), "");
    }

    #[test]
    fn markup_does_not_count_towards_card_length() {
        assert!(!is_long_text("<b>gato</b>"));
        assert!(!is_long_text(&format!(
            "<span class=\"{}\">x</span>",
            "c".repeat(400)
        )));
        assert!(is_long_text(&"word ".repeat(60)));
    }
}
