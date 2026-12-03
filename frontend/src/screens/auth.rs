use leptos::{prelude::*, task::spawn_local};
use leptos_router::{components::A, hooks::use_navigate};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{
    api::{self, ApiError},
    webauthn::{self, CeremonyError},
};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AuthStatus {
    setup_complete: bool,
    authenticated: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChallengeReply {
    options: Value,
    challenge_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetupReply {
    recovery_codes: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Passkey,
    SecurityKey,
}

impl Kind {
    fn api(self) -> &'static str {
        match self {
            Self::Passkey => "passkey",
            Self::SecurityKey => "security_key",
        }
    }

    fn from_form(value: &str) -> Self {
        if value == "security_key" {
            Self::SecurityKey
        } else {
            Self::Passkey
        }
    }
}

/// User-facing text for a server error code (kept in step with the v1 client).
fn message_for(code: &str) -> &'static str {
    match code {
        "setup_token_invalid" => "The setup token is not correct.",
        "setup_locked" => "Setup is already done.",
        "setup_required" => "Setup is not done yet.",
        "rate_limited" => "Too many attempts. Wait a few minutes and try again.",
        "verification_failed" => "The browser answer was not accepted. Try again.",
        "login_failed" => "Login failed.",
        "recovery_failed" => "The recovery code is not valid or was used before.",
        "no_security_key" => "No security key is enrolled.",
        "challenge_expired" => "The request expired. Try again.",
        "challenge_invalid" => "The request is not valid. Try again.",
        "invalid_nickname" => "The nickname must have 1 to 64 characters.",
        "duplicate_credential" => "This credential is already enrolled.",
        _ => "Something went wrong. Try again.",
    }
}

fn api_message(error: &ApiError) -> String {
    if error.status == 0 {
        return "The server did not answer.".to_owned();
    }
    if error.status == 429 {
        return message_for("rate_limited").to_owned();
    }
    message_for(&error.code().unwrap_or_default()).to_owned()
}

fn ceremony_message(error: CeremonyError) -> String {
    error.message().to_owned()
}

async fn fetch_status() -> Option<AuthStatus> {
    api::get_json_within::<AuthStatus>("/api/auth/status", api::SHORT_TIMEOUT_MS)
        .await
        .ok()
}

/// Gate for the signed-in shell: renders its children once the session is
/// known to be valid, and sends everyone else to `/setup` or `/login`.
///
/// If the status request itself cannot be answered (offline cold launch, the
/// server is down) the children render anyway: the study screen has its own
/// offline fallback and the API will reject unauthenticated calls regardless.
#[component]
pub fn AuthGate(children: ChildrenFn) -> impl IntoView {
    let ready = RwSignal::new(false);
    let navigate = use_navigate();

    Effect::new(move |_| {
        let navigate = navigate.clone();
        spawn_local(async move {
            match fetch_status().await {
                Some(status) if !status.authenticated => {
                    let target = if status.setup_complete {
                        "/login"
                    } else {
                        "/setup"
                    };
                    navigate(target, Default::default());
                }
                _ => ready.set(true),
            }
        });
    });

    view! {
        <Show when=move || ready.get()>
            {children()}
        </Show>
    }
}

#[component]
pub fn LoginScreen() -> impl IntoView {
    let navigate = use_navigate();
    let error = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let recovery_code = RwSignal::new(String::new());

    {
        let navigate = navigate.clone();
        Effect::new(move |_| {
            let navigate = navigate.clone();
            spawn_local(async move {
                if let Some(status) = fetch_status().await {
                    if !status.setup_complete {
                        navigate("/setup", Default::default());
                    } else if status.authenticated {
                        navigate("/", Default::default());
                    }
                }
            });
        });
    }

    let login_with = {
        let navigate = navigate.clone();
        move |kind: Kind| {
            if busy.get_untracked() {
                return;
            }
            busy.set(true);
            error.set(None);
            let navigate = navigate.clone();
            spawn_local(async move {
                match run_login(kind).await {
                    Ok(()) => navigate("/", Default::default()),
                    Err(message) => {
                        error.set(Some(message));
                        busy.set(false);
                    }
                }
            });
        }
    };
    let login_passkey = {
        let login_with = login_with.clone();
        move |_| login_with(Kind::Passkey)
    };
    let login_key = move |_| login_with(Kind::SecurityKey);

    let submit_recovery = {
        let navigate = navigate.clone();
        move |event: leptos::ev::SubmitEvent| {
            event.prevent_default();
            if busy.get_untracked() {
                return;
            }
            let code = recovery_code.get_untracked().trim().to_owned();
            if code.is_empty() {
                error.set(Some("Enter a recovery code.".to_owned()));
                return;
            }
            busy.set(true);
            error.set(None);
            let navigate = navigate.clone();
            spawn_local(async move {
                let result = api::post_json::<Value, _>(
                    "/api/auth/recovery/login",
                    &json!({ "code": code }),
                )
                .await;
                match result {
                    Ok(_) => navigate("/", Default::default()),
                    Err(e) => {
                        error.set(Some(api_message(&e)));
                        busy.set(false);
                    }
                }
            });
        }
    };

    view! {
        <main class="auth-panel" aria-busy=move || busy.get().to_string()>
            <p class="auth-brand">
                <span class="app-icon" aria-hidden="true">"◆"</span>
                <span>"srep"</span>
            </p>
            <p class="auth-eyebrow">"Sign in"</p>
            <h1>"Log in"</h1>
            <p class="auth-lead">
                "Passwordless access with a passkey or security key for this instance."
            </p>
            <div class="auth-actions">
                <button
                    type="button"
                    class="auth-primary"
                    disabled=move || busy.get()
                    on:click=login_passkey
                >
                    "Log in with a passkey"
                </button>
                <button type="button" disabled=move || busy.get() on:click=login_key>
                    "Log in with a security key"
                </button>
            </div>
            <details class="auth-details">
                <summary>"Use a recovery code"</summary>
                <form class="auth-form" on:submit=submit_recovery>
                    <label class="field">
                        "Recovery code"
                        <input
                            type="text"
                            autocomplete="off"
                            autocapitalize="characters"
                            spellcheck="false"
                            maxlength="64"
                            prop:value=move || recovery_code.get()
                            on:input=move |event| recovery_code.set(event_target_value(&event))
                        />
                    </label>
                    <button type="submit" disabled=move || busy.get()>
                        "Log in with code"
                    </button>
                </form>
            </details>
            {move || {
                error
                    .get()
                    .map(|text| view! { <p class="error" role="alert">{text}</p> })
            }}
        </main>
    }
}

async fn run_login(kind: Kind) -> Result<(), String> {
    let challenge: ChallengeReply =
        api::post_json("/api/auth/login/options", &json!({ "kind": kind.api() }))
            .await
            .map_err(|e| api_message(&e))?;
    let response = webauthn::authenticate(&challenge.options)
        .await
        .map_err(ceremony_message)?;
    api::post_json::<Value, _>(
        "/api/auth/login/verify",
        &json!({ "challengeId": challenge.challenge_id, "response": response }),
    )
    .await
    .map_err(|e| api_message(&e))?;
    Ok(())
}

async fn run_setup(token: String, nickname: String, kind: Kind) -> Result<Vec<String>, String> {
    let challenge: ChallengeReply = api::post_json(
        "/api/auth/setup/options",
        &json!({ "setupToken": token, "kind": kind.api(), "nickname": nickname }),
    )
    .await
    .map_err(|e| api_message(&e))?;
    let response = webauthn::register(&challenge.options, kind == Kind::SecurityKey)
        .await
        .map_err(ceremony_message)?;
    let reply: SetupReply = api::post_json(
        "/api/auth/setup/verify",
        &json!({
            "setupToken": token,
            "challengeId": challenge.challenge_id,
            "response": response,
            "kind": kind.api(),
            "nickname": nickname,
        }),
    )
    .await
    .map_err(|e| api_message(&e))?;
    Ok(reply.recovery_codes)
}

#[component]
pub fn SetupScreen() -> impl IntoView {
    let navigate = use_navigate();
    let token = RwSignal::new(String::new());
    let nickname = RwSignal::new(String::new());
    let kind = RwSignal::new(Kind::Passkey);
    let error = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    // Set once enrolment succeeds; the codes are shown a single time.
    let recovery_codes = RwSignal::new(None::<Vec<String>>);

    {
        let navigate = navigate.clone();
        Effect::new(move |_| {
            let navigate = navigate.clone();
            spawn_local(async move {
                if let Some(status) = fetch_status().await {
                    // Setup is permanently locked once complete. (Skip while
                    // the one-time recovery codes are on screen.)
                    if status.setup_complete && recovery_codes.get_untracked().is_none() {
                        navigate("/", Default::default());
                    }
                }
            });
        });
    }

    let submit = move |event: leptos::ev::SubmitEvent| {
        event.prevent_default();
        if busy.get_untracked() {
            return;
        }
        let setup_token = token.get_untracked().trim().to_owned();
        let name = nickname.get_untracked().trim().to_owned();
        if setup_token.is_empty() {
            error.set(Some(
                "Enter the setup token from the server log.".to_owned(),
            ));
            return;
        }
        if name.is_empty() || name.chars().count() > 64 {
            error.set(Some(message_for("invalid_nickname").to_owned()));
            return;
        }
        busy.set(true);
        error.set(None);
        let kind = kind.get_untracked();
        spawn_local(async move {
            match run_setup(setup_token, name, kind).await {
                Ok(codes) => recovery_codes.set(Some(codes)),
                Err(message) => error.set(Some(message)),
            }
            busy.set(false);
        });
    };

    let finish = {
        let navigate = navigate.clone();
        move |_| {
            // Forget the codes before leaving the screen.
            recovery_codes.set(None);
            navigate("/", Default::default());
        }
    };

    view! {
        <main class="auth-panel" aria-busy=move || busy.get().to_string()>
            <p class="auth-brand">
                <span class="app-icon" aria-hidden="true">"◆"</span>
                <span>"srep"</span>
            </p>
            {move || match recovery_codes.get() {
                Some(codes) => {
                    let text = codes.join("\n");
                    view! {
                        <p class="auth-eyebrow">"Setup complete"</p>
                        <h1>"Recovery codes"</h1>
                        <p class="auth-lead" role="status">
                            "Save these codes now. They are shown once."
                        </p>
                        <p class="tui-dim">
                            "Each code logs you in one time if you lose your passkey or security key."
                        </p>
                        <pre class="recovery-codes" aria-label="Recovery codes">{text}</pre>
                        <p class="auth-actions">
                            <button type="button" class="auth-primary" on:click=finish.clone()>
                                "I saved the codes, continue"
                            </button>
                        </p>
                    }
                        .into_any()
                }
                None => {
                    view! {
                        <p class="auth-eyebrow">"First run"</p>
                        <h1>"Set up srep"</h1>
                        <p class="auth-lead">
                            "Enroll the first credential with the setup token from the server log."
                        </p>
                        <form class="auth-form" on:submit=submit>
                            <label class="field">
                                "Setup token"
                                <input
                                    type="password"
                                    autocomplete="off"
                                    prop:value=move || token.get()
                                    on:input=move |event| token.set(event_target_value(&event))
                                />
                            </label>
                            <label class="field">
                                "Nickname"
                                <input
                                    type="text"
                                    autocomplete="off"
                                    maxlength="64"
                                    prop:value=move || nickname.get()
                                    on:input=move |event| nickname.set(event_target_value(&event))
                                />
                            </label>
                            <label class="field">
                                "Credential type"
                                <select
                                    on:change=move |event| {
                                        kind.set(Kind::from_form(&event_target_value(&event)))
                                    }
                                >
                                    <option value="passkey" selected=true>"Passkey"</option>
                                    <option value="security_key">"Security key"</option>
                                </select>
                            </label>
                            <p class="auth-actions">
                                <button
                                    type="submit"
                                    class="auth-primary"
                                    disabled=move || busy.get()
                                >
                                    "Create"
                                </button>
                            </p>
                        </form>
                        {move || {
                            error
                                .get()
                                .map(|text| view! { <p class="error" role="alert">{text}</p> })
                        }}
                        <p class="tui-dim">
                            "Locked out? Run "
                            <code>"srep reset-auth --yes"</code>
                            " on the server to get a new setup token."
                        </p>
                        <p>
                            <A href="/login">"Already enrolled? Log in"</A>
                        </p>
                    }
                        .into_any()
                }
            }}
        </main>
    }
}
