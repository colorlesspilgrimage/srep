//! Settings → Pair app: short-lived pairing code (with QR) and the list of
//! paired app tokens (rename / revoke).

use leptos::{prelude::*, task::spawn_local};
use qrcode::{Color, EcLevel, QrCode};
use serde::Deserialize;

use super::security::{format_ms, message_view};
use crate::api::{self, ApiError};
use crate::screens::state::{StateKind, StatePanel};

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiToken {
    id: String,
    name: String,
    created_at: i64,
    last_used_at: Option<i64>,
    revoked_at: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct TokensReply {
    tokens: Vec<ApiToken>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PairingCode {
    code: String,
    expires_at: i64,
    qr_payload: serde_json::Value,
}

/// SVG path data for a QR matrix: one square per dark module, plus the quiet zone.
fn qr_svg(payload: &str) -> Option<(String, usize)> {
    let code = QrCode::with_error_correction_level(payload.as_bytes(), EcLevel::M).ok()?;
    let width = code.width();
    let colors = code.to_colors();
    let mut path = String::new();
    for (i, color) in colors.iter().enumerate() {
        if *color == Color::Dark {
            let (x, y) = (i % width + 4, i / width + 4);
            path.push_str(&format!("M{x} {y}h1v1h-1z"));
        }
    }
    Some((path, width + 8))
}

#[component]
fn TokenRow(token: ApiToken, reload: Callback<()>, message: RwSignal<String>) -> impl IntoView {
    let id = token.id.clone();
    let editing = RwSignal::new(false);
    let confirming = RwSignal::new(false);
    let name = RwSignal::new(token.name.clone());
    let busy = RwSignal::new(false);
    let token_name = token.name.clone();
    let revoked = token.revoked_at.is_some();

    let save = {
        let id = id.clone();
        move |_| {
            let value = name.get_untracked().trim().to_string();
            if value.is_empty() || busy.get_untracked() {
                message.set("Enter a name for the app.".to_string());
                return;
            }
            busy.set(true);
            let id = id.clone();
            spawn_local(async move {
                let result = api::patch_json_csrf::<serde_json::Value, _>(
                    &format!("/api/auth/tokens/{id}"),
                    &serde_json::json!({ "name": value }),
                )
                .await;
                busy.set(false);
                match result {
                    Ok(_) => {
                        editing.set(false);
                        message.set("App renamed.".to_string());
                        reload.run(());
                    }
                    Err(_) => message.set("Could not rename the app.".to_string()),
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
                let result =
                    api::delete_json_csrf::<serde_json::Value>(&format!("/api/auth/tokens/{id}"))
                        .await;
                busy.set(false);
                confirming.set(false);
                match result {
                    Ok(_) => {
                        message.set("App access revoked.".to_string());
                        reload.run(());
                    }
                    Err(ApiError { .. }) => message.set("Could not revoke the app.".to_string()),
                }
            });
        }
    };

    let status = if let Some(ms) = token.revoked_at {
        format!("revoked {}", format_ms(ms))
    } else {
        token.last_used_at.map_or_else(
            || "never used".to_string(),
            |ms| format!("last used {}", format_ms(ms)),
        )
    };
    let meta = format!("paired {} · {}", format_ms(token.created_at), status);
    let aria_name = token_name.clone();

    view! {
        <li class="cred-row">
            <div class="cred-main">
                {move || if editing.get() {
                    view! {
                        <input type="text" maxlength="64" aria-label="App name"
                            prop:value=move || name.get()
                            on:input=move |ev| name.set(event_target_value(&ev)) />
                    }.into_any()
                } else {
                    view! { <strong>{token_name.clone()}</strong> }.into_any()
                }}
                <span class="tui-dim">{meta}</span>
            </div>
            <div class="cred-actions">
                {move || {
                    if revoked {
                        ().into_any()
                    } else if editing.get() {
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
pub fn PairAppPane() -> impl IntoView {
    let tokens = RwSignal::new(Vec::<ApiToken>::new());
    let loaded = RwSignal::new(false);
    let load_error = RwSignal::new(false);
    let pairing = RwSignal::new(None::<PairingCode>);
    let device_name = RwSignal::new(String::new());
    let generating = RwSignal::new(false);
    let message = RwSignal::new(String::new());

    let reload = Callback::new(move |()| {
        spawn_local(async move {
            match api::get_json::<TokensReply>("/api/auth/tokens").await {
                Ok(reply) => {
                    tokens.set(reply.tokens);
                    load_error.set(false);
                }
                Err(_) => load_error.set(true),
            }
            loaded.set(true);
        });
    });
    reload.run(());

    let generate = move |_| {
        if generating.get_untracked() {
            return;
        }
        generating.set(true);
        message.set(String::new());
        let name = device_name.get_untracked().trim().to_string();
        let body = if name.is_empty() {
            serde_json::json!({})
        } else {
            serde_json::json!({ "name": name })
        };
        spawn_local(async move {
            let result =
                api::post_json_csrf::<PairingCode, _>("/api/auth/pairing/code", &body).await;
            generating.set(false);
            match result {
                Ok(code) => pairing.set(Some(code)),
                Err(ApiError { body, .. }) => {
                    message.set(if body.contains("invalid_nickname") {
                        "That device name is not valid.".to_string()
                    } else {
                        "Could not create a pairing code.".to_string()
                    });
                }
            }
        });
    };

    view! {
        <div class="settings-pane" aria-label="Pair app">
            <h2>"Pair app"</h2>
            <p class="tui-dim">
                "Create a one-time code, then scan the QR code or type the code in the mobile app. "
                "Codes expire after a few minutes and work once."
            </p>
            <label class="browse-field">
                <span>"Device name (optional)"</span>
                <input type="text" maxlength="64" prop:value=move || device_name.get()
                    on:input=move |ev| device_name.set(event_target_value(&ev)) />
            </label>
            <button type="button" class="browse-btn" disabled=move || generating.get() on:click=generate>
                "Create pairing code"
            </button>
            {move || pairing.get().map(|p| {
                let payload = p.qr_payload.to_string();
                let qr = qr_svg(&payload);
                view! {
                    <div class="pair-code" role="group" aria-label="Pairing code">
                        {match qr {
                            Some((path, size)) => view! {
                                <svg class="pair-qr" role="img" aria-label="Pairing QR code"
                                    viewBox=format!("0 0 {size} {size}") width="192" height="192"
                                    shape-rendering="crispEdges">
                                    <rect width=size height=size fill="#fff" />
                                    <path d=path fill="#000" />
                                </svg>
                            }.into_any(),
                            None => ().into_any(),
                        }}
                        <p class="pair-code-text"><code>{p.code.clone()}</code></p>
                        <p class="tui-dim">{format!("Expires {} UTC.", format_ms(p.expires_at))}</p>
                    </div>
                }
            })}
            <h3>"Paired apps"</h3>
            {move || {
                if load_error.get() {
                    view! {
                        <StatePanel kind=StateKind::Error title="Could not load paired apps." flat=true>
                            <div class="state-actions">
                                <button type="button" class="browse-btn" on:click=move |_| reload.run(())>
                                    "Retry"
                                </button>
                            </div>
                        </StatePanel>
                    }.into_any()
                } else if !loaded.get() {
                    view! { <p class="tui-dim">"Loading…"</p> }.into_any()
                } else if tokens.with(Vec::is_empty) {
                    view! { <p class="tui-dim">"No apps paired yet."</p> }.into_any()
                } else {
                    view! {
                        <ul class="cred-list" aria-label="Paired apps">
                            <For
                                each=move || tokens.get()
                                key=|t| format!("{}:{}:{}", t.id, t.name, t.revoked_at.is_some())
                                children=move |t| view! { <TokenRow token=t reload=reload message=message /> }
                            />
                        </ul>
                    }.into_any()
                }
            }}
            {move || {
                let text = message.get();
                (!text.is_empty()).then(|| message_view(text))
            }}
        </div>
    }
}
