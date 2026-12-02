//! Browser WebAuthn ceremonies.
//!
//! The server speaks webauthn-rs JSON (base64url strings for binary fields).
//! The browser API wants `ArrayBuffer`s, so the conversion lives in a small
//! inline JS module: it is shorter and safer than re-creating the whole
//! credential object graph through `web-sys`. Rust only sees JSON strings.

use wasm_bindgen::prelude::*;

#[wasm_bindgen(inline_js = r#"
function fromB64u(value) {
  const base64 = value.replace(/-/g, '+').replace(/_/g, '/');
  const padded = base64.padEnd(base64.length + ((4 - (base64.length % 4)) % 4), '=');
  const binary = atob(padded);
  return Uint8Array.from(binary, (char) => char.charCodeAt(0)).buffer;
}

function toB64u(buffer) {
  let binary = '';
  for (const byte of new Uint8Array(buffer)) {
    binary += String.fromCharCode(byte);
  }
  return btoa(binary).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

export function webauthnSupported() {
  return (
    typeof window.PublicKeyCredential !== 'undefined' &&
    !!navigator.credentials &&
    typeof navigator.credentials.create === 'function'
  );
}

export async function createCredential(optionsJson, crossPlatform) {
  const parsed = JSON.parse(optionsJson);
  const publicKey = parsed.publicKey ?? parsed;
  publicKey.challenge = fromB64u(publicKey.challenge);
  publicKey.user.id = fromB64u(publicKey.user.id);
  publicKey.excludeCredentials = (publicKey.excludeCredentials ?? []).map((c) => ({
    ...c,
    id: fromB64u(c.id),
  }));
  if (crossPlatform) {
    publicKey.authenticatorSelection = {
      ...(publicKey.authenticatorSelection ?? {}),
      authenticatorAttachment: 'cross-platform',
    };
  }
  const credential = await navigator.credentials.create({ publicKey });
  const attestation = credential.response;
  return JSON.stringify({
    id: credential.id,
    rawId: toB64u(credential.rawId),
    type: credential.type,
    response: {
      attestationObject: toB64u(attestation.attestationObject),
      clientDataJSON: toB64u(attestation.clientDataJSON),
      transports:
        typeof attestation.getTransports === 'function' ? attestation.getTransports() : [],
    },
    extensions: credential.getClientExtensionResults(),
  });
}

export async function getAssertion(optionsJson) {
  const parsed = JSON.parse(optionsJson);
  const publicKey = parsed.publicKey ?? parsed;
  publicKey.challenge = fromB64u(publicKey.challenge);
  publicKey.allowCredentials = (publicKey.allowCredentials ?? []).map((c) => ({
    ...c,
    id: fromB64u(c.id),
  }));
  const credential = await navigator.credentials.get({ publicKey });
  const assertion = credential.response;
  return JSON.stringify({
    id: credential.id,
    rawId: toB64u(credential.rawId),
    type: credential.type,
    response: {
      authenticatorData: toB64u(assertion.authenticatorData),
      clientDataJSON: toB64u(assertion.clientDataJSON),
      signature: toB64u(assertion.signature),
      userHandle: assertion.userHandle ? toB64u(assertion.userHandle) : null,
    },
    extensions: credential.getClientExtensionResults(),
  });
}
"#)]
extern "C" {
    #[wasm_bindgen(js_name = webauthnSupported)]
    fn webauthn_supported() -> bool;

    #[wasm_bindgen(js_name = createCredential, catch)]
    async fn create_credential(
        options_json: &str,
        cross_platform: bool,
    ) -> Result<JsValue, JsValue>;

    #[wasm_bindgen(js_name = getAssertion, catch)]
    async fn get_assertion(options_json: &str) -> Result<JsValue, JsValue>;
}

/// Why a ceremony did not produce a credential.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CeremonyError {
    Unsupported,
    /// The user dismissed the prompt, or it timed out.
    Cancelled,
    /// The authenticator is already enrolled.
    AlreadyEnrolled,
    Failed,
}

impl CeremonyError {
    pub fn message(self) -> &'static str {
        match self {
            Self::Unsupported => "This browser does not support passkeys.",
            Self::Cancelled => "The request was cancelled or timed out.",
            Self::AlreadyEnrolled => "This authenticator is already enrolled.",
            Self::Failed => "The authenticator could not finish the request.",
        }
    }
}

fn classify(error: &JsValue) -> CeremonyError {
    let name = js_sys::Reflect::get(error, &JsValue::from_str("name"))
        .ok()
        .and_then(|value| value.as_string())
        .unwrap_or_default();
    match name.as_str() {
        "NotAllowedError" | "AbortError" => CeremonyError::Cancelled,
        "InvalidStateError" => CeremonyError::AlreadyEnrolled,
        _ => CeremonyError::Failed,
    }
}

/// Run `navigator.credentials.create` for server-issued registration options.
/// Returns the JSON body to post back as `response`.
pub async fn register(
    options: &serde_json::Value,
    cross_platform: bool,
) -> Result<serde_json::Value, CeremonyError> {
    if !webauthn_supported() {
        return Err(CeremonyError::Unsupported);
    }
    let options_json = options.to_string();
    let value = create_credential(&options_json, cross_platform)
        .await
        .map_err(|e| classify(&e))?;
    parse_reply(value)
}

/// Run `navigator.credentials.get` for server-issued login options.
pub async fn authenticate(options: &serde_json::Value) -> Result<serde_json::Value, CeremonyError> {
    if !webauthn_supported() {
        return Err(CeremonyError::Unsupported);
    }
    let options_json = options.to_string();
    let value = get_assertion(&options_json)
        .await
        .map_err(|e| classify(&e))?;
    parse_reply(value)
}

fn parse_reply(value: JsValue) -> Result<serde_json::Value, CeremonyError> {
    value
        .as_string()
        .and_then(|text| serde_json::from_str(&text).ok())
        .ok_or(CeremonyError::Failed)
}
