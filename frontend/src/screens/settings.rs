use leptos::{prelude::*, task::spawn_local};
use serde::{Deserialize, Serialize};

use super::state::{StateKind, StatePanel};
use wasm_bindgen::JsValue;

use crate::{
    api,
    repository::{
        idb::ClientRepository,
        model::{DiagnosticExport, PersistenceStatus},
    },
    themes::{self, ThemeHandle, THEME_IDS},
};

mod browser_io;
mod data;
mod pair_app;
mod security;

use data::DataPane;
use pair_app::PairAppPane;
use security::SecurityPane;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct StudyDaySettings {
    rollover_hour: u8,
    timezone: String,
}

#[derive(Debug, Deserialize)]
struct StudyDayReply {
    settings: StudyDaySettings,
}

#[component]
pub fn SettingsScreen() -> impl IntoView {
    let theme = expect_context::<ThemeHandle>();
    let status = RwSignal::new(String::new());
    let timezone = RwSignal::new(String::new());
    let rollover_hour = RwSignal::new(0u8);
    let study_status = RwSignal::new(String::new());
    // The status line is an alert when the last attempt failed, a status otherwise.
    let study_failed = RwSignal::new(false);
    let saving = RwSignal::new(false);
    // Inputs stay disabled until the stored values are in, so a failed load can
    // never be saved over the real settings with an empty form.
    let study_loaded = RwSignal::new(false);
    let study_load_failed = RwSignal::new(false);
    // R17: offline-storage diagnostics (persistence + acked-ledger counts).
    let offline = RwSignal::new(None::<DiagnosticExport>);
    let offline_status = RwSignal::new(String::new());

    let load_study_day = move || {
        study_load_failed.set(false);
        spawn_local(async move {
            match api::get_json::<StudyDayReply>("/api/settings/study").await {
                Ok(reply) => {
                    timezone.set(reply.settings.timezone);
                    rollover_hour.set(reply.settings.rollover_hour);
                    study_loaded.set(true);
                }
                Err(_) => study_load_failed.set(true),
            }
        });
    };
    Effect::new(move |_| load_study_day());

    // R17: load the offline-storage diagnostics once, on mount.
    Effect::new(move |_| {
        spawn_local(async move {
            match ClientRepository::open().await {
                Ok((repo, _)) => {
                    let result = repo.export_diagnostics().await;
                    repo.close();
                    match result {
                        Ok(diagnostics) => offline.set(Some(diagnostics)),
                        Err(_) => {
                            offline_status.set("Could not load offline storage info.".to_string())
                        }
                    }
                }
                Err(_) => offline_status.set("Could not load offline storage info.".to_string()),
            }
        });
    });

    let save_study_day = move |_| {
        if saving.get_untracked() {
            return;
        }
        if rollover_hour.get_untracked() > 23 {
            study_failed.set(true);
            study_status.set("Rollover hour must be between 0 and 23.".to_string());
            return;
        }
        let request = StudyDaySettings {
            rollover_hour: rollover_hour.get_untracked(),
            timezone: timezone.get_untracked(),
        };
        saving.set(true);
        study_failed.set(false);
        study_status.set(String::new());
        spawn_local(async move {
            let result =
                api::put_json_csrf::<StudyDayReply, _>("/api/settings/study", &request).await;
            saving.set(false);
            match result {
                Ok(_) => study_status.set("Study day settings saved.".to_string()),
                Err(_) => {
                    study_failed.set(true);
                    study_status.set("Could not save study day settings.".to_string());
                }
            }
        });
    };

    let pick = move |id: &'static str| {
        theme.set(id);
        themes::persist_theme(id);
        themes::apply_body_theme(id);
        status.set(format!("Theme set to {}.", themes::theme_label(id)));
    };

    view! {
        <section class="screen-settings">
            <p class="tui-eyebrow">"Settings"</p>
            <h1 class="screen-title">"Preferences"</h1>
            <div class="settings-pane">
                <h2>"Appearance"</h2>
                <ul class="theme-list" role="listbox" aria-label="Theme">
                    {THEME_IDS
                        .iter()
                        .map(|&id| {
                            let active = move || theme.id.get() == id;
                            view! {
                                <li role="presentation">
                                    <button
                                        type="button"
                                        role="option"
                                        class=move || {
                                            if active() {
                                                "theme-pick is-active"
                                            } else {
                                                "theme-pick"
                                            }
                                        }
                                        aria-selected=move || active().to_string()
                                        on:click=move |_| pick(id)
                                    >
                                        {themes::theme_label(id)}
                                    </button>
                                </li>
                            }
                        })
                        .collect_view()}
                </ul>
                {move || {
                    let text = status.get();
                    (!text.is_empty()).then(|| view! { <p role="status">{text}</p> })
                }}
            </div>
            <div class="settings-pane">
                <h2>"Study day"</h2>
                {move || {
                    study_load_failed.get().then(|| view! {
                        <StatePanel
                            kind=StateKind::Error
                            title="Could not load study day settings."
                            flat=true
                        >
                            <div class="state-actions">
                                <button type="button" class="browse-btn" on:click=move |_| load_study_day()>
                                    "Retry"
                                </button>
                            </div>
                        </StatePanel>
                    })
                }}
                {move || {
                    (!study_loaded.get() && !study_load_failed.get()).then(|| view! {
                        <StatePanel kind=StateKind::Loading title="Loading…" flat=true />
                    })
                }}
                <label>
                    "Timezone"
                    <input
                        type="text"
                        disabled=move || !study_loaded.get()
                        prop:value=move || timezone.get()
                        on:input=move |event| timezone.set(event_target_value(&event))
                    />
                </label>
                <label>
                    "Rollover hour"
                    <input
                        type="number"
                        min="0"
                        max="23"
                        step="1"
                        disabled=move || !study_loaded.get()
                        prop:value=move || rollover_hour.get().to_string()
                        on:input=move |event| {
                            if let Ok(value) = event_target_value(&event).parse::<u8>() {
                                rollover_hour.set(value);
                            }
                        }
                    />
                </label>
                <button
                    type="button"
                    disabled=move || saving.get() || !study_loaded.get()
                    on:click=save_study_day
                >
                    "Save"
                </button>
                {move || {
                    let text = study_status.get();
                    (!text.is_empty()).then(|| {
                        if study_failed.get() {
                            view! { <p class="error" role="alert">{text}</p> }.into_any()
                        } else {
                            view! { <p role="status">{text}</p> }.into_any()
                        }
                    })
                }}
            </div>
            <SecurityPane />
            <PairAppPane />
            <DataPane />
            <div class="settings-pane">
                <h2>"Offline storage"</h2>
                <p>
                    "Offline reviews are stored on this device until they sync. Persistent storage means the browser will not delete them to free space."
                </p>
                {move || {
                    let text = offline_status.get();
                    (!text.is_empty()).then(|| view! { <p role="status">{text}</p> })
                }}
                {move || {
                    offline.get().map(|diagnostics| {
                        let persistence = match diagnostics.persistence {
                            PersistenceStatus::Granted => "Persistent storage: granted",
                            PersistenceStatus::NotGranted => {
                                "Persistent storage: not granted — the browser may delete offline data to free space"
                            }
                            PersistenceStatus::Unavailable => {
                                "Persistent storage: unavailable in this browser"
                            }
                        };
                        let last_check = if diagnostics.undo_cursor_ms == 0 {
                            "Last undo check: never".to_string()
                        } else {
                            format!(
                                "Last undo check: {}",
                                js_sys::Date::new(&JsValue::from_f64(
                                    diagnostics.undo_cursor_ms as f64
                                ))
                                .to_string()
                            )
                        };
                        view! {
                            <p>{persistence}</p>
                            <p>
                                {format!(
                                    "Synced reviews kept for undo checks: {} ({} superseded by an undo)",
                                    diagnostics.acked_review_count,
                                    diagnostics.superseded_review_count
                                )}
                            </p>
                            <p>{last_check}</p>
                        }
                    })
                }}
            </div>
        </section>
    }
}
