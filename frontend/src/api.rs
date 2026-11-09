use std::{cell::Cell, rc::Rc};

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use wasm_bindgen::{closure::Closure, JsCast, JsValue};

use crate::repository::model::UndoEventsResponse;
use wasm_bindgen_futures::JsFuture;
use web_sys::{AbortController, Request, RequestInit, Response};

/// How long the small session and status reads may take before they are
/// abandoned with a status-0 [`ApiError`]. A request that never settles
/// (a connection the browser lost track of, a stalled worker) would otherwise
/// leave a screen in its "loading" state with no way out.
pub const SHORT_TIMEOUT_MS: u32 = 15_000;

#[derive(Clone, Debug)]
pub struct ApiError {
    pub status: u16,
    pub body: String,
}

/// R17: fetch the undo tombstones at or after `since_ms` (server time).
pub async fn get_undo_events(since_ms: i64) -> Result<UndoEventsResponse, ApiError> {
    get_json(&format!("/api/study/undo-events?since={since_ms}")).await
}

pub async fn get_json<T: DeserializeOwned>(path: &str) -> Result<T, ApiError> {
    let reply = fetch("GET", path, &[], None, None).await?;
    decode_json(&reply)
}

/// [`get_json`] that gives up after `timeout_ms` with a status-0 error whose
/// body is [`TIMEOUT_BODY`]. For small reads a screen waits on.
pub async fn get_json_within<T: DeserializeOwned>(
    path: &str,
    timeout_ms: u32,
) -> Result<T, ApiError> {
    let reply = fetch("GET", path, &[], None, Some(timeout_ms)).await?;
    decode_json(&reply)
}

/// Body of the [`ApiError`] returned when a request ran out of time.
pub const TIMEOUT_BODY: &str = "timed out";

/// POST without a CSRF token, for the pre-authentication endpoints
/// (setup, login, recovery login). The server skips origin/CSRF checks until
/// a session exists, and there is no token to fetch yet.
pub async fn post_json<T, B>(path: &str, body: &B) -> Result<T, ApiError>
where
    T: DeserializeOwned,
    B: Serialize + ?Sized,
{
    let payload = serde_json::to_string(body).map_err(|e| ApiError {
        status: 0,
        body: format!("Could not encode request: {e}"),
    })?;
    let response = fetch(
        "POST",
        path,
        &[("Content-Type", "application/json")],
        Some(payload),
        None,
    )
    .await?;
    decode_json(&response)
}

impl ApiError {
    /// The `error` code from a JSON error body such as `{"error":"setup_locked"}`.
    pub fn code(&self) -> Option<String> {
        serde_json::from_str::<serde_json::Value>(&self.body)
            .ok()?
            .get("error")?
            .as_str()
            .map(str::to_owned)
    }
}

pub async fn post_json_csrf<T, B>(path: &str, body: &B) -> Result<T, ApiError>
where
    T: DeserializeOwned,
    B: Serialize + ?Sized,
{
    #[derive(Deserialize)]
    struct AuthStatus {
        #[serde(rename = "csrfToken")]
        csrf_token: String,
    }

    let status: AuthStatus = get_json_within("/api/auth/status", SHORT_TIMEOUT_MS).await?;
    let payload = serde_json::to_string(body).map_err(|e| ApiError {
        status: 0,
        body: format!("Could not encode request: {e}"),
    })?;
    let response = fetch(
        "POST",
        path,
        &[
            ("Content-Type", "application/json"),
            ("x-srep-csrf", status.csrf_token.as_str()),
        ],
        Some(payload),
        None,
    )
    .await?;
    decode_json(&response)
}

async fn method_json_csrf<T, B>(method: &str, path: &str, body: &B) -> Result<T, ApiError>
where
    T: DeserializeOwned,
    B: Serialize + ?Sized,
{
    #[derive(Deserialize)]
    struct AuthStatus {
        #[serde(rename = "csrfToken")]
        csrf_token: String,
    }

    let status: AuthStatus = get_json_within("/api/auth/status", SHORT_TIMEOUT_MS).await?;
    let payload = serde_json::to_string(body).map_err(|e| ApiError {
        status: 0,
        body: format!("Could not encode request: {e}"),
    })?;
    let response = fetch(
        method,
        path,
        &[
            ("Content-Type", "application/json"),
            ("x-srep-csrf", status.csrf_token.as_str()),
        ],
        Some(payload),
        None,
    )
    .await?;
    decode_json(&response)
}

/// `DELETE` with the CSRF header and no body.
pub async fn delete_json_csrf<T: DeserializeOwned>(path: &str) -> Result<T, ApiError> {
    #[derive(Deserialize)]
    struct AuthStatus {
        #[serde(rename = "csrfToken")]
        csrf_token: String,
    }

    let status: AuthStatus = get_json_within("/api/auth/status", SHORT_TIMEOUT_MS).await?;
    let response = fetch(
        "DELETE",
        path,
        &[("x-srep-csrf", status.csrf_token.as_str())],
        None,
        None,
    )
    .await?;
    decode_json(&response)
}

pub async fn put_json_csrf<T, B>(path: &str, body: &B) -> Result<T, ApiError>
where
    T: DeserializeOwned,
    B: Serialize + ?Sized,
{
    method_json_csrf("PUT", path, body).await
}

pub async fn patch_json_csrf<T, B>(path: &str, body: &B) -> Result<T, ApiError>
where
    T: DeserializeOwned,
    B: Serialize + ?Sized,
{
    method_json_csrf("PATCH", path, body).await
}

/// A completed exchange: status plus the whole body.
struct Reply {
    status: u16,
    text: String,
}

/// Aborts the request when the deadline passes; cancels the timer when
/// dropped, so a request that finished in time leaves nothing behind. It lives
/// until the body has been read, because an abort also cuts a body that is
/// still arriving.
struct Deadline {
    window: web_sys::Window,
    handle: i32,
    expired: Rc<Cell<bool>>,
    _callback: Closure<dyn FnMut()>,
}

impl Deadline {
    fn start(window: &web_sys::Window, controller: &AbortController, ms: u32) -> Option<Self> {
        let expired = Rc::new(Cell::new(false));
        let callback = {
            let expired = Rc::clone(&expired);
            let controller = controller.clone();
            Closure::<dyn FnMut()>::new(move || {
                expired.set(true);
                controller.abort();
            })
        };
        let handle = window
            .set_timeout_with_callback_and_timeout_and_arguments_0(
                callback.as_ref().unchecked_ref(),
                i32::try_from(ms).unwrap_or(i32::MAX),
            )
            .ok()?;
        Some(Self {
            window: window.clone(),
            handle,
            expired,
            _callback: callback,
        })
    }
}

impl Drop for Deadline {
    fn drop(&mut self) {
        self.window.clear_timeout_with_handle(self.handle);
    }
}

fn aborted(deadline: &Option<Deadline>, otherwise: ApiError) -> ApiError {
    if deadline.as_ref().is_some_and(|d| d.expired.get()) {
        ApiError {
            status: 0,
            body: TIMEOUT_BODY.to_string(),
        }
    } else {
        otherwise
    }
}

async fn fetch(
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<String>,
    timeout_ms: Option<u32>,
) -> Result<Reply, ApiError> {
    let init = RequestInit::new();
    init.set_method(method);
    if let Some(body) = body {
        init.set_body(&JsValue::from_str(&body));
    }

    let window = web_sys::window().ok_or(ApiError {
        status: 0,
        body: "no window".to_string(),
    })?;
    let controller = AbortController::new().ok();
    let deadline = match (&controller, timeout_ms) {
        (Some(controller), Some(ms)) => {
            init.set_signal(Some(&controller.signal()));
            Deadline::start(&window, controller, ms)
        }
        _ => None,
    };

    let request = Request::new_with_str_and_init(path, &init).map_err(|e| ApiError {
        status: 0,
        body: format!("request: {e:?}"),
    })?;
    for (name, value) in headers {
        request.headers().set(name, value).map_err(|e| ApiError {
            status: 0,
            body: format!("header: {e:?}"),
        })?;
    }

    let value = JsFuture::from(window.fetch_with_request(&request))
        .await
        .map_err(|e| {
            aborted(
                &deadline,
                ApiError {
                    status: 0,
                    body: format!("fetch: {e:?}"),
                },
            )
        })?;
    let response: Response = value.dyn_into().map_err(|e| ApiError {
        status: 0,
        body: format!("response: {e:?}"),
    })?;

    let status = response.status();
    let text = response_text(&response)
        .await
        .map_err(|e| aborted(&deadline, e));
    if !response.ok() {
        let text = text.unwrap_or_default();
        let body = if text.is_empty() {
            format!("Request failed with HTTP {status}")
        } else {
            text
        };
        return Err(ApiError { status, body });
    }

    Ok(Reply {
        status,
        text: text?,
    })
}

fn decode_json<T: DeserializeOwned>(reply: &Reply) -> Result<T, ApiError> {
    serde_json::from_str(&reply.text).map_err(|e| ApiError {
        status: reply.status,
        body: format!("json: {e}; body={}", reply.text),
    })
}

async fn response_text(response: &Response) -> Result<String, ApiError> {
    let promise = response.text().map_err(|e| ApiError {
        status: 0,
        body: format!("text: {e:?}"),
    })?;
    let value = JsFuture::from(promise).await.map_err(|e| ApiError {
        status: 0,
        body: format!("text: {e:?}"),
    })?;
    value.as_string().ok_or(ApiError {
        status: 0,
        body: "Response was not text".to_string(),
    })
}
