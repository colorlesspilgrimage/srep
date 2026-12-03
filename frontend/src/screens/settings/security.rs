//! Settings → Security: registered credentials (add / rename / revoke),
//! recovery codes (status and regeneration) and session sign-out.

use leptos::{prelude::*, task::spawn_local};
use serde::Deserialize;
use serde_json::{json, Value};

use super::browser_io;
use crate::screens::state::{StateKind, StatePanel};
use crate::{
    api::{self, ApiError},
    webauthn::{self, CeremonyError},
};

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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RegeneratedReply {
    recovery_codes: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChallengeReply {
    options: Value,
    challenge_id: String,
}

/// `2025-01-31 14:05` (UTC) from epoch milliseconds.
pub(super) fn format_ms(ms: i64) -> String {
    let date = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(ms as f64));
    let iso = String::from(date.to_iso_string());
    iso.chars().take(16).collect::<String>().replace('T', " ")
}

/// How long one read of the credential list or the recovery-code count may
/// take. Short on purpose: both are tiny, and the person is looking at a
/// "checking" line until the answer or the error arrives.
const READ_TIMEOUT_MS: u32 = 10_000;

/// The recovery-codes status line: `unused` is the last known count, `failed`
/// says the latest check ended without an answer.
fn recovery_status_text(unused: Option<u32>, failed: bool) -> String {
    match unused {
        None if failed => "Could not check the recovery codes.".to_string(),
        None => "Checking recovery codes…".to_string(),
        Some(0) => "No unused recovery codes. Create a new set before you need one.".to_string(),
        Some(1) => "1 unused recovery code left.".to_string(),
        Some(n) => format!("{n} unused recovery codes."),
    }
}

/// A read that got no answer at all (status 0: dropped, aborted or timed out)
/// says nothing about the server's state, so it is worth one more try; an
/// HTTP error is an answer and is shown as it is.
fn worth_retrying(error: &ApiError, tries_so_far: u32) -> bool {
    error.status == 0 && tries_so_far < 1
}

/// The number of unused recovery codes. Never waits forever: each attempt is
/// bounded by [`READ_TIMEOUT_MS`] and a lost one is repeated once.
async fn fetch_unused_count() -> Result<u32, ApiError> {
    let mut tries = 0;
    loop {
        match api::get_json_within::<RecoveryReply>("/api/auth/recovery", READ_TIMEOUT_MS).await {
            Ok(reply) => return Ok(reply.unused_count),
            Err(error) if worth_retrying(&error, tries) => tries += 1,
            Err(error) => return Err(error),
        }
    }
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

/// User-facing text for a failed call on this pane.
fn call_error(error: &ApiError) -> String {
    match (error.status, error.code().unwrap_or_default().as_str()) {
        (0, _) => "The server did not answer. Check your connection and try again.".to_string(),
        (429, _) => "Too many attempts. Wait a few minutes and try again.".to_string(),
        (_, "invalid_nickname") => "The nickname must have 1 to 64 characters.".to_string(),
        (_, "duplicate_credential") => {
            "This passkey or key is already registered. Use a different one.".to_string()
        }
        (_, "verification_failed") => {
            "The browser answer was not accepted. Nothing was added. Try again.".to_string()
        }
        (_, "challenge_expired" | "challenge_invalid") => {
            "The request expired. Try again.".to_string()
        }
        (401 | 403, _) => "Your session has ended. Log in again, then retry.".to_string(),
        _ => "Something went wrong. Try again.".to_string(),
    }
}

fn ceremony_error(error: CeremonyError) -> String {
    match error {
        CeremonyError::Unsupported => "This browser does not support passkeys.".to_string(),
        CeremonyError::Cancelled => {
            "The request was cancelled or timed out. Nothing was added.".to_string()
        }
        CeremonyError::AlreadyEnrolled => {
            "This passkey or key is already registered. Use a different one.".to_string()
        }
        CeremonyError::Failed => {
            "The device could not finish the request. Nothing was added.".to_string()
        }
    }
}

async fn enroll(kind: &str, nickname: &str) -> Result<(), String> {
    let challenge: ChallengeReply = api::post_json_csrf(
        "/api/auth/credentials/options",
        &json!({ "kind": kind, "nickname": nickname }),
    )
    .await
    .map_err(|e| call_error(&e))?;
    let response = webauthn::register(&challenge.options, kind == "security_key")
        .await
        .map_err(ceremony_error)?;
    api::post_json_csrf::<Value, _>(
        "/api/auth/credentials/verify",
        &json!({
            "challengeId": challenge.challenge_id,
            "response": response,
            "kind": kind,
            "nickname": nickname,
        }),
    )
    .await
    .map_err(|e| call_error(&e))?;
    Ok(())
}

#[component]
fn AddCredential(reload: Callback<()>) -> impl IntoView {
    let nickname = RwSignal::new(String::new());
    let kind = RwSignal::new("passkey".to_string());
    let busy = RwSignal::new(false);
    let result = RwSignal::new(None::<Result<String, String>>);

    let submit = move |event: leptos::ev::SubmitEvent| {
        event.prevent_default();
        if busy.get_untracked() {
            return;
        }
        let name = nickname.get_untracked().trim().to_string();
        if name.is_empty() || name.chars().count() > 64 {
            result.set(Some(Err(
                "Give the credential a nickname of 1 to 64 characters.".to_string(),
            )));
            return;
        }
        busy.set(true);
        result.set(None);
        let kind = kind.get_untracked();
        spawn_local(async move {
            let outcome = enroll(&kind, &name).await;
            busy.set(false);
            match outcome {
                Ok(()) => {
                    nickname.set(String::new());
                    result.set(Some(Ok(format!("Added “{name}”."))));
                    reload.run(());
                }
                Err(message) => result.set(Some(Err(message))),
            }
        });
    };

    view! {
        <h3>"Add a credential"</h3>
        <p class="tui-dim">
            "Register another passkey or security key so you can still log in if one is lost. A passkey lives on a device or in a password manager; a security key is a separate physical key."
        </p>
        <form class="cred-add" on:submit=submit aria-busy=move || busy.get().to_string()>
            <label>
                "Nickname"
                <input
                    type="text"
                    maxlength="64"
                    autocomplete="off"
                    placeholder="Phone, work laptop, YubiKey…"
                    disabled=move || busy.get()
                    prop:value=move || nickname.get()
                    on:input=move |event| nickname.set(event_target_value(&event))
                />
            </label>
            <label>
                "Credential type"
                <select
                    disabled=move || busy.get()
                    prop:value=move || kind.get()
                    on:change=move |event| kind.set(event_target_value(&event))
                >
                    <option value="passkey" selected=move || kind.get() == "passkey">"Passkey"</option>
                    <option value="security_key" selected=move || kind.get() == "security_key">
                        "Security key"
                    </option>
                </select>
            </label>
            <div class="cred-actions">
                <button type="submit" class="browse-btn" disabled=move || busy.get()>
                    {move || if busy.get() { "Waiting for your device…" } else { "Add credential" }}
                </button>
            </div>
        </form>
        <div aria-live="polite">
            {move || {
                result.get().map(|outcome| match outcome {
                    Ok(text) => view! { <p class="settings-ok" role="status">{text}</p> }.into_any(),
                    Err(text) => view! { <p class="error" role="alert">{text}</p> }.into_any(),
                })
            }}
        </div>
    }
}

#[derive(Clone)]
enum Regen {
    Idle,
    Confirming,
    Working,
    /// The fresh codes, on screen until the person says they saved them.
    Showing(Vec<String>),
}

#[component]
fn RecoveryCodes(
    unused: RwSignal<Option<u32>>,
    check_failed: RwSignal<bool>,
    check: Callback<()>,
) -> impl IntoView {
    let stage = RwSignal::new(Regen::Idle);
    let error = RwSignal::new(None::<String>);
    let note = RwSignal::new(String::new());

    let regenerate = move |_| {
        if matches!(stage.get_untracked(), Regen::Working) {
            return;
        }
        stage.set(Regen::Working);
        error.set(None);
        note.set(String::new());
        spawn_local(async move {
            let result = api::post_json_csrf::<RegeneratedReply, _>(
                "/api/auth/recovery/regenerate",
                &json!({}),
            )
            .await;
            match result {
                Ok(reply) => {
                    unused.set(Some(reply.recovery_codes.len() as u32));
                    stage.set(Regen::Showing(reply.recovery_codes));
                }
                Err(e) => {
                    error.set(Some(call_error(&e)));
                    stage.set(Regen::Idle);
                }
            }
        });
    };

    view! {
        <h3>"Recovery codes"</h3>
        <p role="status" aria-label="Recovery codes">
            {move || recovery_status_text(unused.get(), check_failed.get())}
        </p>
        {move || {
            (unused.get().is_none() && check_failed.get()).then(|| view! {
                <div class="cred-actions">
                    <button type="button" class="browse-btn" on:click=move |_| check.run(())>
                        "Check again"
                    </button>
                </div>
            })
        }}
        {move || match stage.get() {
            Regen::Idle => view! {
                <p class="tui-dim">
                    "Each code logs you in once if you lose every passkey and key. You can replace the whole set at any time."
                </p>
                <div class="cred-actions">
                    <button type="button" class="browse-btn" on:click=move |_| stage.set(Regen::Confirming)>
                        "Regenerate recovery codes"
                    </button>
                </div>
            }
            .into_any(),
            Regen::Confirming => view! {
                <p class="settings-warn" role="alert">
                    "This replaces every recovery code, used or not. Codes you saved before stop working."
                </p>
                <div class="cred-actions">
                    <button type="button" class="browse-btn danger" on:click=regenerate>
                        "Confirm regenerate"
                    </button>
                    <button type="button" class="browse-btn" on:click=move |_| stage.set(Regen::Idle)>
                        "Cancel"
                    </button>
                </div>
            }
            .into_any(),
            Regen::Working => view! {
                <p class="tui-dim" role="status" aria-busy="true">"Creating new codes…"</p>
            }
            .into_any(),
            Regen::Showing(codes) => {
                let text = codes.join("\n");
                let copy_text = text.clone();
                let file_text = format!(
                    "srep recovery codes, created {} UTC\nEach code logs you in once. Older codes no longer work.\n\n{}\n",
                    browser_io::now_label(),
                    text
                );
                view! {
                    <p class="settings-warn" role="status">
                        "Save these codes now. They are shown once and cannot be looked up later. The old codes no longer work."
                    </p>
                    <pre class="recovery-codes" aria-label="New recovery codes">{text}</pre>
                    <div class="cred-actions">
                        <button
                            type="button"
                            class="browse-btn"
                            on:click=move |_| {
                                let copy_text = copy_text.clone();
                                spawn_local(async move {
                                    let ok = browser_io::copy_to_clipboard(&copy_text).await;
                                    note.set(if ok {
                                        "Codes copied to the clipboard.".to_string()
                                    } else {
                                        "The browser would not copy them. Select the codes and copy by hand, or download the file.".to_string()
                                    });
                                });
                            }
                        >
                            "Copy codes"
                        </button>
                        <button
                            type="button"
                            class="browse-btn"
                            on:click=move |_| {
                                browser_io::save_text_file(&file_text, "srep-recovery-codes.txt");
                                note.set("Downloaded srep-recovery-codes.txt.".to_string());
                            }
                        >
                            "Download codes"
                        </button>
                        <button type="button" class="data-primary" on:click=move |_| {
                            stage.set(Regen::Idle);
                            note.set(String::new());
                        }>
                            "I saved these codes"
                        </button>
                    </div>
                    {move || {
                        let text = note.get();
                        (!text.is_empty()).then(|| view! { <p class="tui-dim" role="status">{text}</p> })
                    }}
                }
                .into_any()
            }
        }}
        {move || {
            error.get().map(|text| view! { <p class="error" role="alert">{text}</p> })
        }}
    }
}

#[component]
pub fn SecurityPane() -> impl IntoView {
    let credentials = RwSignal::new(Vec::<Credential>::new());
    let loaded = RwSignal::new(false);
    let load_error = RwSignal::new(false);
    let unused = RwSignal::new(None::<u32>);
    let unused_failed = RwSignal::new(false);
    let message = RwSignal::new(String::new());
    let signing_out = RwSignal::new(false);

    let reload = Callback::new(move |()| {
        spawn_local(async move {
            match api::get_json_within::<CredentialsReply>("/api/auth/credentials", READ_TIMEOUT_MS)
                .await
            {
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
    // Only the newest check may report: "Check again" can overlap one that is
    // still waiting, and the pane can be gone before an answer arrives.
    let latest_check = StoredValue::new(0u32);
    let check_unused = Callback::new(move |()| {
        unused_failed.set(false);
        latest_check.update_value(|n| *n += 1);
        let mine = latest_check.get_value();
        spawn_local(async move {
            let result = fetch_unused_count().await;
            if latest_check.try_get_value() != Some(mine) {
                return;
            }
            match result {
                Ok(count) => {
                    unused.try_set(Some(count));
                }
                Err(_) => {
                    unused_failed.try_set(true);
                }
            }
        });
    });
    check_unused.run(());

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
                    view! {
                        <StatePanel kind=StateKind::Error title="Could not load credentials." flat=true>
                            <div class="state-actions">
                                <button type="button" class="browse-btn" on:click=move |_| reload.run(())>
                                    "Retry"
                                </button>
                            </div>
                        </StatePanel>
                    }.into_any()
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
            <AddCredential reload=reload />
            <RecoveryCodes unused=unused check_failed=unused_failed check=check_unused />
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
                (!text.is_empty()).then(|| message_view(text))
            }}
        </div>
    }
}

/// Outcome line under a pane: failures are alerts, confirmations are status.
pub(super) fn message_view(text: String) -> AnyView {
    let failed = text.starts_with("Could not")
        || text.starts_with("Enter ")
        || text.starts_with("That ")
        || text.contains("locked out");
    if failed {
        view! { <p class="error" role="alert">{text}</p> }.into_any()
    } else {
        view! { <p role="status">{text}</p> }.into_any()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn error(status: u16) -> ApiError {
        ApiError {
            status,
            body: String::new(),
        }
    }

    #[test]
    fn status_text_covers_every_state() {
        assert_eq!(
            recovery_status_text(None, false),
            "Checking recovery codes…"
        );
        assert_eq!(
            recovery_status_text(None, true),
            "Could not check the recovery codes."
        );
        assert_eq!(
            recovery_status_text(Some(0), false),
            "No unused recovery codes. Create a new set before you need one."
        );
        assert_eq!(
            recovery_status_text(Some(1), false),
            "1 unused recovery code left."
        );
        assert_eq!(
            recovery_status_text(Some(10), false),
            "10 unused recovery codes."
        );
    }

    #[test]
    fn a_known_count_wins_over_an_old_failure() {
        assert_eq!(
            recovery_status_text(Some(3), true),
            "3 unused recovery codes."
        );
    }

    #[test]
    fn only_unanswered_reads_are_retried_and_only_once() {
        assert!(worth_retrying(&error(0), 0));
        assert!(!worth_retrying(&error(0), 1));
        assert!(!worth_retrying(&error(401), 0));
        assert!(!worth_retrying(&error(500), 0));
    }
}
