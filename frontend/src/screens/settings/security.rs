//! Settings → Security: registered credentials (rename / revoke), recovery
//! code status and session sign-out.

use leptos::{prelude::*, task::spawn_local};
use serde::Deserialize;

use crate::api::{self, ApiError};

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Credential {
    id: String,
    nickname: String,
    kind: String,
    created_at: i64,
    last_used_at: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct CredentialsReply {
    credentials: Vec<Credential>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RecoveryReply {
    unused_count: u32,
}

/// `2025-01-31 14:05` (UTC) from epoch milliseconds.
pub(super) fn format_ms(ms: i64) -> String {
    let date = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(ms as f64));
    let iso = String::from(date.to_iso_string());
    iso.chars().take(16).collect::<String>().replace('T', " ")
}

fn kind_label(kind: &str) -> &'static str {
    match kind {
        "security_key" => "Security key",
        _ => "Passkey",
    }
}

fn error_code(body: &str) -> String {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_string))
        .unwrap_or_default()
}

#[component]
fn CredentialRow(
    credential: Credential,
    reload: Callback<()>,
    message: RwSignal<String>,
) -> impl IntoView {
    let id = credential.id.clone();
    let editing = RwSignal::new(false);
    let confirming = RwSignal::new(false);
    let name = RwSignal::new(credential.nickname.clone());
    let busy = RwSignal::new(false);
    let nickname = credential.nickname.clone();

    let save = {
        let id = id.clone();
        move |_| {
            let value = name.get_untracked().trim().to_string();
            if value.is_empty() || busy.get_untracked() {
                message.set("Enter a name for the credential.".to_string());
                return;
            }
            busy.set(true);
            let id = id.clone();
            spawn_local(async move {
                let result = api::patch_json_csrf::<serde_json::Value, _>(
                    &format!("/api/auth/credentials/{id}"),
                    &serde_json::json!({ "nickname": value }),
                )
                .await;
                busy.set(false);
                match result {
                    Ok(_) => {
                        editing.set(false);
                        message.set("Credential renamed.".to_string());
                        reload.run(());
                    }
                    Err(_) => message.set("Could not rename the credential.".to_string()),
                }
            });
        }
    };

    let revoke = {
        let id = id.clone();
        move |_| {
            if busy.get_untracked() {
                return;
            }
            busy.set(true);
            let id = id.clone();
            spawn_local(async move {
                let result = api::delete_json_csrf::<serde_json::Value>(&format!(
                    "/api/auth/credentials/{id}"
                ))
                .await;
                busy.set(false);
                confirming.set(false);
                match result {
                    Ok(_) => {
                        message.set("Credential revoked.".to_string());
                        reload.run(());
                    }
                    Err(ApiError { status: 409, body })
                        if error_code(&body) == "last_credential" =>
                    {
                        message.set(
                            "This is your only credential. Add another before revoking it, or you would be locked out."
                                .to_string(),
                        );
                    }
                    Err(_) => message.set("Could not revoke the credential.".to_string()),
                }
            });
        }
    };

    let used = credential.last_used_at.map_or_else(
        || "never used".to_string(),
        |ms| format!("last used {}", format_ms(ms)),
    );
    let meta = format!(
        "{} · added {} · {}",
        kind_label(&credential.kind),
        format_ms(credential.created_at),
        used
    );
    let aria_name = nickname.clone();

    view! {
        <li class="cred-row">
            <div class="cred-main">
                {move || if editing.get() {
                    view! {
                        <input
                            type="text"
                            maxlength="64"
                            aria-label="Credential name"
                            prop:value=move || name.get()
                            on:input=move |ev| name.set(event_target_value(&ev))
                        />
                    }.into_any()
                } else {
                    view! { <strong>{nickname.clone()}</strong> }.into_any()
                }}
                <span class="tui-dim">{meta}</span>
            </div>
            <div class="cred-actions">
                {move || {
                    if editing.get() {
                        view! {
                            <button type="button" class="browse-btn" disabled=move || busy.get() on:click=save.clone()>"Save name"</button>
                            <button type="button" class="browse-btn" on:click=move |_| editing.set(false)>"Cancel"</button>
                        }.into_any()
                    } else if confirming.get() {
                        view! {
                            <button type="button" class="browse-btn danger" disabled=move || busy.get() on:click=revoke.clone()>"Confirm revoke"</button>
                            <button type="button" class="browse-btn" on:click=move |_| confirming.set(false)>"Cancel"</button>
                        }.into_any()
                    } else {
                        let rename_label = format!("Rename {aria_name}");
                        let revoke_label = format!("Revoke {aria_name}");
                        view! {
                            <button type="button" class="browse-btn" aria-label=rename_label on:click=move |_| editing.set(true)>"Rename"</button>
                            <button type="button" class="browse-btn" aria-label=revoke_label on:click=move |_| confirming.set(true)>"Revoke"</button>
                        }.into_any()
                    }
                }}
            </div>
        </li>
    }
}

#[component]
pub fn SecurityPane() -> impl IntoView {
    let credentials = RwSignal::new(Vec::<Credential>::new());
    let loaded = RwSignal::new(false);
    let load_error = RwSignal::new(false);
    let unused = RwSignal::new(None::<u32>);
    let message = RwSignal::new(String::new());
    let signing_out = RwSignal::new(false);

    let reload = Callback::new(move |()| {
        spawn_local(async move {
            match api::get_json::<CredentialsReply>("/api/auth/credentials").await {
                Ok(reply) => {
                    credentials.set(reply.credentials);
                    load_error.set(false);
                }
                Err(_) => load_error.set(true),
            }
            loaded.set(true);
        });
    });
    reload.run(());
    spawn_local(async move {
        if let Ok(reply) = api::get_json::<RecoveryReply>("/api/auth/recovery").await {
            unused.set(Some(reply.unused_count));
        }
    });

    let sign_out = move |everywhere: bool| {
        if signing_out.get_untracked() {
            return;
        }
        signing_out.set(true);
        let path = if everywhere {
            "/api/auth/logout-all"
        } else {
            "/api/auth/logout"
        };
        spawn_local(async move {
            let result =
                api::post_json_csrf::<serde_json::Value, _>(path, &serde_json::json!({})).await;
            signing_out.set(false);
            match result {
                Ok(_) => {
                    if let Some(window) = web_sys::window() {
                        let _ = window.location().set_href("/login");
                    }
                }
                Err(_) => message.set("Could not sign out. Try again.".to_string()),
            }
        });
    };

    view! {
        <div class="settings-pane" aria-label="Security">
            <h2>"Security"</h2>
            <h3>"Credentials"</h3>
            {move || {
                if load_error.get() {
                    view! { <p class="error" role="alert">"Could not load credentials."</p> }.into_any()
                } else if !loaded.get() {
                    view! { <p class="tui-dim">"Loading…"</p> }.into_any()
                } else {
                    view! {
                        <ul class="cred-list" aria-label="Credentials">
                            <For
                                each=move || credentials.get()
                                key=|c| format!("{}:{}", c.id, c.nickname)
                                children=move |c| view! { <CredentialRow credential=c reload=reload message=message /> }
                            />
                        </ul>
                    }.into_any()
                }
            }}
            <h3>"Recovery codes"</h3>
            <p role="status" aria-label="Recovery codes">
                {move || match unused.get() {
                    None => "Checking recovery codes…".to_string(),
                    Some(0) => "No unused recovery codes. Create a new set before you need one.".to_string(),
                    Some(1) => "1 unused recovery code left.".to_string(),
                    Some(n) => format!("{n} unused recovery codes."),
                }}
            </p>
            <h3>"Sessions"</h3>
            <div class="cred-actions">
                <button type="button" class="browse-btn" disabled=move || signing_out.get() on:click=move |_| sign_out(false)>
                    "Log out"
                </button>
                <button type="button" class="browse-btn" disabled=move || signing_out.get() on:click=move |_| sign_out(true)>
                    "Log out everywhere"
                </button>
            </div>
            {move || {
                let text = message.get();
                (!text.is_empty()).then(|| view! { <p role="status">{text}</p> })
            }}
        </div>
    }
}
